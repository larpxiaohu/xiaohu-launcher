//! DXIL emission (decision 0003, step 3): a console vertex, pixel, compute
//! or mesh shader as a PC DXIL container (SM 6.6) that host D3D12 accepts.
//! Compute shaders keep the console's thread-group size; one that depends
//! on the lane layout (cross-lane operations) declares the console's wave
//! size (`WaveSize`), so the host device must support it.
//!
//! What the host binds for a translated shader ([`HostShader`]):
//!
//! * **User data** at `b0, space 0` (32-bit root constants or a constant
//!   buffer, per stage): dword `index` holds a root parameter's value, as
//!   [`UserData`] lists. A root-constant dword is the constant. A view
//!   table (CBV/SRV/UAV) is the byte offset of its list in
//!   `t<`[`SLOT_TABLES`]`>` times 8 (below); a sampler table is the byte
//!   offset of its first descriptor in its heap, the descriptor index times
//!   16 (the console's descriptor size). The code adds offsets in the
//!   console's units (32 bytes a view descriptor, 16 a sampler). The heap
//!   bases of dynamic resources are 0 and not listed.
//! * **Descriptors** through SM 6.6 `ResourceDescriptorHeap[]` and
//!   `SamplerDescriptorHeap[]`. The root signature needs
//!   `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED`.
//!   - A view descriptor loaded through a root parameter of type `Table` is
//!     the view at the heap slot the host wrote in dword (address / 32) of
//!     the raw buffer `t<`[`SLOT_TABLES`]`>` in [`ROOT_CBV_SPACE`] (listed
//!     in [`HostShader::root_srvs`]): the stage's lists of host view slots,
//!     one per view table.
//!   - A table's constant view is no descriptor of its own: the dword of
//!     its list says where its constants lie, in the raw view of the title
//!     memory the card reads in place ([`heap_view_slot`], by offset:
//!     [`CONSTANTS_IN_HEAP`]) or at the start of a raw view the host made
//!     for them, and the scalar loads of the console code read raw bytes
//!     there.
//!   - A sampler descriptor through a table, and any descriptor through the
//!     heap itself (root types `ResourceHeap`, `SamplerHeap`: an index the
//!     program computes), is at the index the console address gives: the
//!     host heaps keep the title's order for the title's own slots. A
//!     computed view index is clamped to [`view_title_limit`], the null
//!     slot that ends the title's slots in the host heap.
//! * **Immediate samplers** as static samplers `s<n>, space 0`, `n` the
//!   position in [`HostShader::samplers`] (the console sampler words) and
//!   [`HostShader::static_samplers`] (the same decoded into a D3D12 static
//!   sampler description). Comparison sampling: an
//!   immediate sampler it uses has a comparison filter there (bit 0x80);
//!   a heap sampler it uses must be a comparison sampler on the host.
//! * **Root CBVs and root SRVs** (raw buffers) as root descriptors
//!   `b<i>` / `t<i>` in [`ROOT_CBV_SPACE`], `i` the title's root parameter
//!   index ([`HostShader::root_cbvs`], [`HostShader::root_srvs`]); the
//!   address the title sets is the buffer's.
//! * **Vertex fetch**. The title's mesh and
//!   vertex programs fetch vertices themselves with typed-format loads
//!   (`tbuffer_load_format_*`): the format (8_8_8_8 unorm, 16_16 snorm,
//!   2_10_10_10 unorm, 8_8_8_8 and 16_16_16_16 uint...) is in the
//!   instruction, so the translation reads raw bytes and converts them
//!   itself. Their descriptors are built around a root SRV (stride 1, no
//!   record limit): the host binds the root SRV `t<slot>` above with the
//!   address the title sets, nothing more. The vertex index, the stride
//!   and the attribute offset are the shader's own arithmetic on data in
//!   that buffer (per-stream headers), not descriptor fields.
//! * **Buffer views in the heap** are declared by how the shader reads
//!   them: raw (ByteAddressBuffer) for dword loads and stores, atomics and
//!   typed-format loads without an index; structured with the used-resource
//!   entry's stride when indexed; typed with four 32-bit float channels for
//!   `buffer_load_format_*` and `buffer_store_format_*`. The host's view at
//!   that index must be of that kind and start at the console descriptor's
//!   base address (raw: `R32_TYPELESS` with the raw flag), whatever kind the
//!   title's view description says. Typed-format loads from heap
//!   descriptors (1,024 world compute programs, ray-tracing material
//!   resolves) read raw views this way.
//!
//! * **Texture atomics** use a scalar integer UAV. The host binds R32_UINT
//!   for 32-bit operations and R32G32_UINT for 64-bit operations. The latter
//!   require SM 6.6 atomic support on typed and descriptor-heap resources.
//!
//! Entry points: [`translate`] (container bytes as the title passes them
//! at pipeline creation → [`HostShader`]), [`emit`] (the same with the
//! earlier stages already run). The root constants of each stage must
//! cover [`HostShader::user_data_dwords`]. Stability: these types and the
//! binding scheme are what pipeline creation builds on; changes are
//! announced.
//! * **Signatures** as the console container has them (same semantics,
//!   registers and masks), so the input layout and stage linking are the
//!   title's; pixel outputs are plain 32-bit values.
//! * **Mesh shaders** ([`HwStage::Ms`], `ms_6_6`): user data and
//!   descriptors as above (the root constants visible to the mesh stage);
//!   the pipeline is a mesh pipeline (pipeline-state stream, no input
//!   layout) with the title's pixel shader. The thread group is the
//!   console's in lanes (`[numthreads]` in the DXIL), the vertex and
//!   primitive maxima its own, triangles only, no wave size required. The
//!   console numbers groups in x only: the draw path passes the title's
//!   count as `DispatchMesh(x, 1, 1)`. Per-primitive outputs (`PSG1`) are
//!   the console's, without `SV_PrimitiveID` and `SV_CullPrimitive` (the
//!   console never exports them).
//! * **Rectangle lists** ([`rect_list_gs`], `gs_6_6`): the console draws a
//!   rectangle from three vertices; the host has no such topology. A
//!   pipeline the title makes for rectangles (topology type 19) gets a
//!   geometry shader of ours between the translated vertex and pixel
//!   shaders and draws triangle lists with the title's own vertex counts.
//!   It binds nothing.

mod alike;
mod bitcode;
/// Typed buffer accesses run on the host GPU (normalized codes, d16 data).
#[cfg(test)]
mod buffer_tests;
#[cfg(test)]
mod lower_tests;
/// Immediate sampler words decoded from synthetic samplers.
#[cfg(test)]
mod sampler_tests;
pub(crate) mod by_hash;
pub use by_hash::{code_key, rules_for};
pub mod sites;
mod bary_gs;
mod container;
mod counted;
mod direct;
#[cfg(any(feature = "host", all(test, windows)))]
pub mod fp16_probe;
#[cfg(any(feature = "host", all(test, windows)))]
pub mod host;
mod lower;
/// `XIAOHU_AMD_LOOP_EXIT`'s stuck flag is each invocation's own, run on the host GPU.
#[cfg(all(test, windows))]
mod loop_exit_tests;
mod made;
mod own_bits;
#[cfg(all(test, windows))]
mod rayquery_tests;
#[cfg(test)]
mod structural_tests;
mod rect;
mod sampler;
mod shader;
#[cfg(all(test, windows))]
mod tail_tests;
mod threading;
pub mod validator;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use direct::{
    DirectBindings, HIGHEST_DIRECT_BINDINGS, MAX_PROMOTED_CBVS, MAX_PROMOTED_RAW_SRVS,
    MAX_PROMOTED_SRVS, MAX_ROOT_SIGNATURE_DWORDS, PACKED_SHIFT_BIT, PACKED_SHIFT_MASK,
    PACKED_SLOT_MASK, PROMOTED_SPACE, PromotedCbv, PromotedSrv, direct_bindings,
    parse_direct_bindings, root_dwords_of, stage_root_cap, startup_direct_bindings,
    with_direct_bindings,
};
pub use sampler::{MIP_LOD_BIAS_MAX, MIP_LOD_BIAS_MIN, StaticSampler, lod_bias};
pub use bary_gs::{barycentric_gs, reads_emulated_barycentrics};
pub use bitcode::opt::{
    deriv_lanes, deriv_lanes_count, fp_class_stats, fp_clean_stats, known_bits_stats,
    plain_branch_stats, road_sample_grad, road_sample_grad_count,
};
pub use lower::{
    EMULATED_BARYCENTRICS, EMULATED_CORNER, EXPOSURE_TABLE_ATOMICS_HASHES, INTEL_COMMITTED_GUARD,
    INTEL_EVERY_THREAD_WAITS, INTEL_LDS_WAVE_FENCE, INTEL_MESH_FOLD, INTEL_TABLE_ATOMICS,
    TableAtomicsScope, barycentrics_emulated, every_thread_waits, intel_mesh_fold,
    parse_intel_group_forms, committed_guard_enabled, committed_guard_reason, parse_committed_guard_for,
    host_f32tof16, host_f32tof16_asked, host_float_bits, host_native16, host_nvidia,
    host_uses_wave32, intel_forms, lds_wave_fence_on, moves_user_data, nvidia_promoted_zero,
    nvidia_promoted_zero_count, nvidia_user_zero, effective_nvidia_user_zero, shift_words, shift_words_asked, shift_words_in,
    nvidia_user_zero_override, parse_nvidia_user_zero_override, parse_table_atomics_scope,
    ps_keep_waterfall_enabled, set_emulate_barycentrics, set_host_f32tof16, set_host_max_wave,
    set_host_native16, set_host_nvidia, set_ps_keep_waterfall_default, set_wave_lane_count_min,
    table_atomics, table_atomics_scope, table_atomics_scope_key, take_list_reads, user_data_dense,
    user_data_layout, user_data_layout_in, user_table_hot, user_table_swaps, user_table_words, user_words_cap, wave_lane_count_min,
    FUSED_ROW, with_console_layout, with_fused_groups, with_list_words,
};
pub use rect::rect_list_gs;
pub use shader::{
    BYTES_IN_HEAP, BYTES_PLACE, JOINED_SHIFT, JOINED_SHIFT_AT, joined_shift, CONSTANTS_IN_HEAP, CONSTANTS_REACH, MEMORY_FAULTS, MEMORY_PAGES, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_FAULTS, SLOT_MEMORY, SHIFT_STRUCTURE, SLOT_SHIFTS, SLOT_STRIDES,
    SLOT_STRIDES_COUNT, SLOT_TABLES, USER_DATA_SPACE, USER_GROUP_BASE, USER_MEMORY_BASE, USER_PROMOTED_SHIFTS, USER_QUAD_MASK, USER_TABLE_WORD, USER_ZERO,
    USER_VIEW_ADDRESS, USER_VIEW_BIAS, VIEW_ATOMIC_INT, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS,
    VIEW_STRIDE_BITS_ATOMIC, heap_view_slot, set_view_heap_limit, set_view_title_limit, view_heap_limit,
    view_title_limit,
};
pub use shader::{
    LOOP_REPORT_ENTRIES, flat_mesh_branches, folded_mesh_translations, loop_report_read, loop_report_slot,
    mesh_flat_asked, mesh_fold_asked,
};

/// The loop limit without an override: 2^20.
pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

/// The iteration count after which a translated loop is left, per lane and
/// per entry into the loop: [`DEFAULT_LOOP_LIMIT`].
///
/// With the `diagnostics` feature, `XIAOHU_SHADER_LOOP_LIMIT` (decimal or
/// `0x` hex, at least 1) sets it instead. A loop that hits the limit in
/// every lane of a full-screen pass still runs for seconds (2^20 times a
/// 4K screen is about 10^13 iterations); a much lower limit shows whether
/// such loops are what makes a frame slow. The value is part of the
/// translation, so the shader cache must key on it (`xiaohu-gpu`'s does).
pub fn loop_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(std::env::var("XIAOHU_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

/// Whether a lane stopped by the iteration limit ([`loop_limit`]) says so:
/// with the `diagnostics` feature and `XIAOHU_LOOP_REPORT` on,
/// the back edge that stops it stores the program's hash and the loop
/// header's console offset into the host's report buffer
/// ([`loop_report_slot`], `shader::Shader::report_loop`), and the host says
/// each loop once (`xiaohu-gpu`'s `loopreport`). So one run names every
/// program whose loop ends at the limit and not by its own test: a
/// translation that does not end (a value two host waves do not share), or
/// a count read from data the host has not got. The store changes the
/// translation, so the switch is part of the shader cache's key
/// ([`crate::SWITCHES`]); a pixel program with it writes a view, which the
/// card may run without early depth tests.
pub fn loop_report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(feature = "diagnostics") && xiaohu_core::switch::on("XIAOHU_LOOP_REPORT"))
}

/// The clean-up passes that run over a translated program before it is
/// written (`bitcode::opt`): a set of that module's pass bits. Every pass
/// is exact, so the switch is for telling a translator fault from a
/// clean-up fault, and for measuring what the clean-up is worth.
/// `XIAOHU_SHADER_OPT`:
/// - unset: the established passes (`255`); handle hoisting is opt-in.
/// - `0`: none (the module as the lowering made it).
/// - a number (decimal or `0x` hex): those passes; 1 dead code, 2 constants
///   and identities, 4 one instruction for one value, 8 what a branch taken
///   says about its condition, 16 one read for one place within a block,
///   32 a first-lane read of two host waves without the round that asks
///   which half has a lane (where every lane has one).
///   64 one read for one place of a buffer the program cannot change,
///   over the blocks above it.
///   128 loop-invariant code out of loops (`bitcode::opt::LICM`).
///   1024 a heap handle of a uniform index, and what its index is made
///   from, made once in a block above the loops and branches that use it
///   (opt-in; `1279` enables it with every established pass, as does
///   `XIAOHU_SHADER_HOIST=1` / `VICTORY_SHADER_HOIST=1` on top of this value).
///   2048 backward guarded-demand simplification: a use that a dominating
///   branch, select or conjunction already decides takes the decided arm
///   (`bitcode::opt::GUARDED`; opt-in: `2303` enables it with the
///   established passes).
///   4096 fold small pure scalar diamonds to selects (`bitcode::opt::DIAMONDS`),
///   8192 sink cheap scalar operations to the common dominator of their uses
///   (`bitcode::opt::SINK`); both opt-in (`15615` requests all module + `FIRST` passes).
///   16384 16-bit float code in SM 6.2 `half` where the host device passed
///   the check at start ([`host_native16`]; opt-in: `16639` enables it with
///   the established passes, `31999` with every pass).
///
/// Part of the translation: the shader cache keys on it (`xiaohu-gpu`'s
/// does).
pub fn shader_opt() -> u32 {
    #[cfg(test)]
    if let Some(mask) = TEST_SHADER_OPT.with(std::cell::Cell::get) {
        return mask;
    }
    static PASSES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PASSES.get_or_init(|| {
        effective_shader_opt(
            std::env::var("XIAOHU_SHADER_OPT").ok().as_deref(),
            env_var_os("XIAOHU_SHADER_HOIST", "VICTORY_SHADER_HOIST").as_deref(),
        )
    })
}

/// Whether the opt-in D2 memory passes (mesh fence pruning and same-block
/// raw SRV widening across LDS writes) run. Requires `LOADS` (bit 16 of
/// [`shader_opt`]) and `XIAOHU_SHADER_D2=1` (alias `VICTORY_SHADER_D2`).
/// Default OFF so translated DXIL stays unchanged unless requested.
pub fn shader_d2() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    shader_opt() & bitcode::opt::LOADS != 0
        && *ENABLED.get_or_init(|| {
            xiaohu_core::switch::asked_either("XIAOHU_SHADER_D2", "VICTORY_SHADER_D2")
                .unwrap_or(false)
        })
}

/// Whether [`shader_opt`] has the native 16-bit float pass (bit 16384).
pub fn native_f16_asked() -> bool {
    shader_opt() & bitcode::opt::NATIVE_F16 != 0
}

/// Whether translations use native `half` code: asked for, and the host
/// device gives the console's results with it.
pub fn native_f16() -> bool {
    native_f16_asked() && host_native16()
}

#[cfg(test)]
thread_local! {
    static TEST_SHADER_OPT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_shader_opt<R>(mask: u32, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<u32>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_SHADER_OPT.with(|c| c.set(self.0));
        }
    }
    let prev = TEST_SHADER_OPT.with(|c| c.replace(Some(mask)));
    let _guard = Reset(prev);
    f()
}

/// Whether mesh primitive exports strip edge flags from their vertex indices.
/// Only `XIAOHU_MESH_EDGE_FLAGS=1` enables this translation setting. Ignore
/// surrounding whitespace, including the space cmd keeps before `&&`.
pub fn mesh_edge_flags() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("XIAOHU_MESH_EDGE_FLAGS").is_ok_and(|v| v.trim() == "1"))
}

/// Effective optimizer mask for runtime translation and launcher readiness.
pub fn effective_shader_opt(opt: Option<&str>, hoist: Option<&std::ffi::OsStr>) -> u32 {
    let passes = parse_shader_opt(opt);
    if shader_hoist_asked(hoist) { passes | bitcode::opt::HOIST } else { passes }
}

/// Whether the CFG simplification pass (`bitcode::opt::CFG_SIMPLIFY`) is
/// enabled: opt-in via `XIAOHU_SHADER_CFG_SIMPLIFY=1` /
/// `VICTORY_SHADER_CFG_SIMPLIFY=1`, OFF by default so translated DXIL stays
/// byte-identical until explicitly enabled. Part of the shader cache key.
pub fn shader_cfg_simplify() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("XIAOHU_SHADER_CFG_SIMPLIFY")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_SHADER_CFG_SIMPLIFY")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| {
                v == "1"
                    || v.eq_ignore_ascii_case("on")
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("yes")
            })
    })
}

/// Whether the float-bitcast phi retyping and select folding pass
/// (`bitcode::opt::FLOAT_BITCAST_OPT`) is enabled: opt-in via
/// `XIAOHU_SHADER_FLOAT_BITCAST_OPT=1` / `VICTORY_SHADER_FLOAT_BITCAST_OPT=1`,
/// OFF by default so translated DXIL stays byte-identical until explicitly
/// enabled. Part of the shader cache key.
pub fn shader_float_bitcast_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("XIAOHU_SHADER_FLOAT_BITCAST_OPT")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_SHADER_FLOAT_BITCAST_OPT")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| {
                v == "1"
                    || v.eq_ignore_ascii_case("on")
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("yes")
            })
    })
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_SHADER_KNOWN_BITS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_SHADER_FP_CLEAN: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_SHADER_FP_CLASS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_SHADER_WAVE_MEM_OPT: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_SHADER_WAVE_UNIFORM: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Whether the bit-exact integer known-bits and unsigned-range simplification
/// pass (`bitcode::opt::KNOWN_BITS`, bit 32768) is enabled: opt-in via
/// `XIAOHU_SHADER_KNOWN_BITS=1` / `VICTORY_SHADER_KNOWN_BITS=1`, OFF by
/// default so translated DXIL stays byte-identical until explicitly enabled.
/// Part of the shader cache key.
pub fn shader_known_bits() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_SHADER_KNOWN_BITS.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SHADER_KNOWN_BITS").ok();
        let alias = std::env::var("VICTORY_SHADER_KNOWN_BITS").ok();
        parse_opt_in_flag(primary.as_deref(), alias.as_deref())
    })
}

/// Whether the bit-exact forward + backward f32 clean-up pass
/// (`bitcode::opt::FP_CLEAN`, bit 65536) is enabled: opt-in via
/// `XIAOHU_SHADER_FP_CLEAN=1` / `VICTORY_SHADER_FP_CLEAN=1`, OFF by default so
/// translated DXIL stays byte-identical until explicitly enabled. Part of the
/// shader cache key.
pub fn shader_fp_clean() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_SHADER_FP_CLEAN.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SHADER_FP_CLEAN").ok();
        let alias = std::env::var("VICTORY_SHADER_FP_CLEAN").ok();
        parse_opt_in_flag(primary.as_deref(), alias.as_deref())
    })
}

/// Whether the bit-exact float-class pass (`bitcode::opt::FP_CLASS`, bit
/// 262144) is enabled: the integer tests of an f32's exponent field and of
/// NaN are asked as float compares. Opt-in via `XIAOHU_SHADER_FP_CLASS=1` /
/// `VICTORY_SHADER_FP_CLASS=1`, OFF by default so translated DXIL stays
/// byte-identical until explicitly enabled. Part of the shader cache key.
pub fn shader_fp_class() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_SHADER_FP_CLASS.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SHADER_FP_CLASS").ok();
        let alias = std::env::var("VICTORY_SHADER_FP_CLASS").ok();
        parse_opt_in_flag(primary.as_deref(), alias.as_deref())
    })
}

/// Whether the wave-counter reservation and proven memory-read reuse
/// optimizations are enabled: opt-in via `XIAOHU_SHADER_WAVE_MEM_OPT=1` /
/// `VICTORY_SHADER_WAVE_MEM_OPT=1`, OFF by default so translated DXIL stays
/// byte-identical until explicitly enabled. Part of the shader cache key.
pub fn shader_wave_mem_opt() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_SHADER_WAVE_MEM_OPT.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SHADER_WAVE_MEM_OPT").ok();
        let alias = std::env::var("VICTORY_SHADER_WAVE_MEM_OPT").ok();
        parse_opt_in_flag(primary.as_deref(), alias.as_deref())
    })
}

/// Whether the wave-uniform first-lane read and redundant `nonUniformIndex`
/// heap-handle pass (`bitcode::opt::WAVE_UNIFORM_FOLD`, bit 524288) is enabled:
/// opt-in via `XIAOHU_SHADER_WAVE_UNIFORM=1` / `VICTORY_SHADER_WAVE_UNIFORM=1`,
/// OFF by default so translated DXIL stays byte-identical until explicitly enabled.
/// Part of the shader cache key when on.
pub fn shader_wave_uniform() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_SHADER_WAVE_UNIFORM.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SHADER_WAVE_UNIFORM").ok();
        let alias = std::env::var("VICTORY_SHADER_WAVE_UNIFORM").ok();
        parse_opt_in_flag(primary.as_deref(), alias.as_deref())
    })
}

#[cfg(test)]
pub(crate) fn with_shader_wave_uniform<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_SHADER_WAVE_UNIFORM.set(self.0);
        }
    }
    let _guard = Guard(TEST_SHADER_WAVE_UNIFORM.replace(Some(on)));
    f()
}

#[cfg(test)]
pub(crate) fn with_shader_wave_mem_opt<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_SHADER_WAVE_MEM_OPT.set(self.0);
        }
    }
    let _guard = Guard(TEST_SHADER_WAVE_MEM_OPT.replace(Some(on)));
    f()
}

#[cfg(test)]
pub(crate) fn with_shader_fp_class<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_SHADER_FP_CLASS.set(self.0);
        }
    }
    let _guard = Guard(TEST_SHADER_FP_CLASS.replace(Some(on)));
    f()
}

#[cfg(test)]
pub(crate) fn with_shader_known_bits<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_SHADER_KNOWN_BITS.set(self.0);
        }
    }
    let _guard = Guard(TEST_SHADER_KNOWN_BITS.replace(Some(on)));
    f()
}

#[cfg(test)]
pub(crate) fn with_shader_fp_clean<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_SHADER_FP_CLEAN.set(self.0);
        }
    }
    let _guard = Guard(TEST_SHADER_FP_CLEAN.replace(Some(on)));
    f()
}

/// Whether pixel-shader discard calls are deferred to a unified exit block.
/// This is an opt-in workaround for an AMD RDNA 2 DXIL compiler miscompile;
/// it leaves translations unchanged unless XIAOHU_DEFER_DISCARDS=1.
pub fn defer_pixel_discards() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("XIAOHU_DEFER_DISCARDS").or_else(|_| std::env::var("VICTORY_DEFER_DISCARDS")).is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on"
            )
        })
    })
}

/// Pure parser for `XIAOHU_EXTRA_SHADER_FIXES` / `VICTORY_EXTRA_SHADER_FIXES`
/// (default off). Accepts `1`/`on`/`true`/`yes` (case-insensitive, trimmed).
pub(crate) fn parse_extra_shader_fixes(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_EXTRA_SHADER_FIXES: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Whether opt-in per-program picture/stability shader fixes are enabled
/// (`XIAOHU_EXTRA_SHADER_FIXES=1` / `VICTORY_EXTRA_SHADER_FIXES=1`, default
/// off). Read once at startup; folded into the shader cache key.
pub fn extra_shader_fixes() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_EXTRA_SHADER_FIXES.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = env_var_os("XIAOHU_EXTRA_SHADER_FIXES", "VICTORY_EXTRA_SHADER_FIXES");
        parse_extra_shader_fixes(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    })
}

/// Pure parser for `XIAOHU_EARLY_DEPTH_RECOVER` / `VICTORY_EARLY_DEPTH_RECOVER`
/// (default off). Primary wins when non-blank; accepts `1`/`on`/`true`/`yes`
/// (case-insensitive, trimmed).
pub fn parse_early_depth_recover(primary: Option<&str>, alias: Option<&str>) -> bool {
    let raw = primary
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| alias.map(str::trim).filter(|v| !v.is_empty()));
    raw.is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_EARLY_DEPTH_RECOVER: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Whether opt-in pixel-shader hardware early-Z recovery (`EARLY_DEPTH`) and
/// exact `dx.viewIdState` / `PSV0` input-to-output dependency masks are enabled
/// (`XIAOHU_EARLY_DEPTH_RECOVER=1` / `VICTORY_EARLY_DEPTH_RECOVER=1`, default
/// off). Read once at startup; folded into the shader cache key.
pub fn early_depth_recover() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_EARLY_DEPTH_RECOVER.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_EARLY_DEPTH_RECOVER").ok();
        let alias = std::env::var("VICTORY_EARLY_DEPTH_RECOVER").ok();
        parse_early_depth_recover(primary.as_deref(), alias.as_deref())
    })
}

/// Pure parser for `XIAOHU_SUN_TILE_PACK` / `VICTORY_SUN_TILE_PACK`
/// (default off). Accepts `1`/`on`/`true`/`yes` (case-insensitive, trimmed).
pub fn parse_sun_tile_pack(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_SUN_TILE_PACK: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Whether the opt-in sunlit-tile material-flag pack fix for title shader
/// `2f03a2df10503cef` (`XIAOHU_SUN_TILE_PACK=1` / `VICTORY_SUN_TILE_PACK=1`,
/// default off) is enabled. Read once at startup; folded into the shader cache key.
pub fn sun_tile_pack() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_SUN_TILE_PACK.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = env_var_os("XIAOHU_SUN_TILE_PACK", "VICTORY_SUN_TILE_PACK");
        parse_sun_tile_pack(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    })
}

/// Parser for translator switches that are on by default: only an explicit
/// `0`/`off`/`false`/`no` (case-insensitive, trimmed; primary wins when
/// non-blank) turns one off.
pub fn parse_default_on_flag(primary: Option<&str>, alias: Option<&str>) -> bool {
    let raw = primary
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| alias.map(str::trim).filter(|v| !v.is_empty()));
    !raw.is_some_and(|v| {
        v == "0"
            || v.eq_ignore_ascii_case("off")
            || v.eq_ignore_ascii_case("false")
            || v.eq_ignore_ascii_case("no")
    })
}

/// Pure parser for opt-in boolean translator switches (`1`/`on`/`true`/`yes`,
/// case-insensitive, trimmed; primary wins when non-blank; default off).
pub fn parse_opt_in_flag(primary: Option<&str>, alias: Option<&str>) -> bool {
    let raw = primary
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| alias.map(str::trim).filter(|v| !v.is_empty()));
    raw.is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_T252_ONCE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_SHIFT_MAX: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_NATIVE_BFE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_SPARSE_TARGETS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_PAIRED_CHANNELS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_EVEN_BARRIERS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Whether `t252` view-table descriptor reads, handles, shifts, and table
/// constant bases are hoisted once at the descriptor load's dominating block
/// instead of emitted per use block (on by default since 3.3.6;
/// `XIAOHU_T252_ONCE=0` / `VICTORY_T252_ONCE=0` turns it off). Folded into the
/// shader cache key.
pub fn t252_once() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_T252_ONCE.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_T252_ONCE").ok();
        let alias = std::env::var("VICTORY_T252_ONCE").ok();
        parse_default_on_flag(primary.as_deref(), alias.as_deref())
    })
}

/// Whether shifted raw-view wrap guards (`off + shift` clamped back to `off`
/// on 32-bit unsigned overflow) lower to a single DXIL `UMax(off + shift, off)`
/// instead of `icmp ult` + `select` (on by default since 3.3.6;
/// `XIAOHU_SHIFT_MAX=0` / `VICTORY_SHIFT_MAX=0` turns it off). Folded into the
/// shader cache key.
pub fn shift_max() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_SHIFT_MAX.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SHIFT_MAX").ok();
        let alias = std::env::var("VICTORY_SHIFT_MAX").ok();
        parse_default_on_flag(primary.as_deref(), alias.as_deref())
    })
}

/// Whether console bitfield-extract instructions (`s_bfe_u32`/`s_bfe_i32` and
/// `v_bfe_u32`/`v_bfe_i32`) lower using native DXIL `Ubfe`/`Ibfe` intrinsics
/// (on by default since 3.3.6; `XIAOHU_NATIVE_BFE=0` / `VICTORY_NATIVE_BFE=0`
/// turns it off). Folded into the shader cache key.
pub fn native_bfe() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_NATIVE_BFE.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_NATIVE_BFE").ok();
        let alias = std::env::var("VICTORY_NATIVE_BFE").ok();
        parse_default_on_flag(primary.as_deref(), alias.as_deref())
    })
}

/// Whether the color exports of a pixel program whose signature leaves targets out go to
/// the targets it has, in order (`lower::color_output`; on by default,
/// `XIAOHU_SPARSE_TARGETS=0` / `VICTORY_SPARSE_TARGETS=0` turns it off: by the target's own
/// number, as before). Folded into the shader cache key.
pub fn sparse_targets() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_SPARSE_TARGETS.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SPARSE_TARGETS").ok();
        let alias = std::env::var("VICTORY_SPARSE_TARGETS").ok();
        parse_default_on_flag(primary.as_deref(), alias.as_deref())
    })
}

/// Whether the console waves of a thread group of several, each run as two host waves of 32
/// lanes, pass the same number of added group barriers whichever side of a branch a wave takes
/// (`bitcode::Module::even_barriers`; on by default, `XIAOHU_EVEN_BARRIERS=0` /
/// `VICTORY_EVEN_BARRIERS=0` turns it off). Folded into the shader cache key.
pub fn even_barriers() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_EVEN_BARRIERS.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_EVEN_BARRIERS").ok();
        let alias = std::env::var("VICTORY_EVEN_BARRIERS").ok();
        parse_default_on_flag(primary.as_deref(), alias.as_deref())
    })
}

#[cfg(test)]
pub(super) fn with_even_barriers<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let prev = TEST_EVEN_BARRIERS.replace(Some(on));
    let out = f();
    TEST_EVEN_BARRIERS.set(prev);
    out
}

#[cfg(test)]
pub(super) fn with_sparse_targets<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let prev = TEST_SPARSE_TARGETS.replace(Some(on));
    let out = f();
    TEST_SPARSE_TARGETS.set(prev);
    out
}

/// Whether a color channel that a pixel program declares and does not give a value takes the
/// value of the other channel of its pair, as the title's own 16-bit export code has it
/// (`lower::color_channel`; on by default, `XIAOHU_PAIRED_CHANNELS=0` /
/// `VICTORY_PAIRED_CHANNELS=0` turns it off: the channel is then not written, which the host
/// leaves undefined). Folded into the shader cache key.
pub fn paired_channels() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_PAIRED_CHANNELS.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_PAIRED_CHANNELS").ok();
        let alias = std::env::var("VICTORY_PAIRED_CHANNELS").ok();
        parse_default_on_flag(primary.as_deref(), alias.as_deref())
    })
}

#[cfg(test)]
pub(super) fn with_paired_channels<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let prev = TEST_PAIRED_CHANNELS.replace(Some(on));
    let out = f();
    TEST_PAIRED_CHANNELS.set(prev);
    out
}

#[cfg(test)]
pub(super) fn with_t252_once<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let prev = TEST_T252_ONCE.replace(Some(on));
    let out = f();
    TEST_T252_ONCE.set(prev);
    out
}

#[cfg(test)]
pub(super) fn with_shift_max<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let prev = TEST_SHIFT_MAX.replace(Some(on));
    let out = f();
    TEST_SHIFT_MAX.set(prev);
    out
}

#[cfg(test)]
pub(super) fn with_native_bfe<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let prev = TEST_NATIVE_BFE.replace(Some(on));
    let out = f();
    TEST_NATIVE_BFE.set(prev);
    out
}

/// Pure parser for `XIAOHU_DXIL_OPT` / `VICTORY_DXIL_OPT` (default off).
/// Primary wins when non-blank. Accepts a case-insensitive comma-separated list
/// of pass names (`barriers`, `mul`, `quad`, `wave`, `regs`) or `all`;
/// `0`/`off`/`none`/`false` or empty disables all passes.
pub fn parse_dxil_opt(primary: Option<&str>, alias: Option<&str>) -> u32 {
    let Some(raw) = primary
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| alias.map(str::trim).filter(|v| !v.is_empty()))
    else {
        return 0;
    };
    let mut mask = 0u32;
    for tok in raw.split(',') {
        let t = tok.trim().to_ascii_lowercase();
        match t.as_str() {
            "" | "0" | "off" | "none" | "false" => {}
            "all" => mask |= bitcode::opt::DXIL_ALL,
            "barriers" => mask |= bitcode::opt::DXIL_BARRIERS,
            "mul" => mask |= bitcode::opt::DXIL_MUL,
            "quad" => mask |= bitcode::opt::DXIL_QUAD,
            "wave" => mask |= bitcode::opt::DXIL_WAVE,
            "regs" => mask |= bitcode::opt::DXIL_REGS,
            _ => {}
        }
    }
    mask
}

/// Applies host-vendor gating to a parsed `XIAOHU_DXIL_OPT` bitmask.
/// `wave` inserts new `waveAnyTrue`-gated CFG diamonds and is restricted to
/// NVIDIA hosts inside the switch to avoid non-NVIDIA driver CFG traps.
pub fn dxil_opt_effective_for(requested: u32, is_nvidia: bool) -> u32 {
    let mut mask = requested & bitcode::opt::DXIL_ALL;
    if !is_nvidia {
        mask &= !bitcode::opt::DXIL_WAVE;
    }
    mask
}

/// Canonical sorted comma-separated cache/log key for an effective
/// `XIAOHU_DXIL_OPT` bitmask, or `None` when no passes are active.
pub fn dxil_opt_canonical(mask: u32) -> Option<String> {
    let mut names = Vec::new();
    if mask & bitcode::opt::DXIL_BARRIERS != 0 {
        names.push("barriers");
    }
    if mask & bitcode::opt::DXIL_MUL != 0 {
        names.push("mul");
    }
    if mask & bitcode::opt::DXIL_QUAD != 0 {
        names.push("quad");
    }
    if mask & bitcode::opt::DXIL_WAVE != 0 {
        names.push("wave");
    }
    if mask & bitcode::opt::DXIL_REGS != 0 {
        names.push("regs");
    }
    if names.is_empty() {
        None
    } else {
        Some(names.join(","))
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_DXIL_OPT: std::cell::Cell<Option<u32>> =
        const { std::cell::Cell::new(None) };
}

/// Requested `XIAOHU_DXIL_OPT` / `VICTORY_DXIL_OPT` bitmask (default `0`, off).
/// Read once at startup; folded into the shader cache and preload readiness keys.
pub fn dxil_opt_requested() -> u32 {
    #[cfg(test)]
    if let Some(v) = TEST_DXIL_OPT.get() {
        return v;
    }
    static MASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MASK.get_or_init(|| {
        let primary = std::env::var("XIAOHU_DXIL_OPT").ok();
        let alias = std::env::var("VICTORY_DXIL_OPT").ok();
        parse_dxil_opt(primary.as_deref(), alias.as_deref())
    })
}

/// Effective `XIAOHU_DXIL_OPT` bitmask for the active host GPU.
pub fn dxil_opt_effective() -> u32 {
    #[cfg(test)]
    let is_nvidia = lower::TEST_HOST_NVIDIA.get().unwrap_or_else(host_nvidia);
    #[cfg(not(test))]
    let is_nvidia = host_nvidia();
    dxil_opt_effective_for(dxil_opt_requested(), is_nvidia)
}

/// Canonical cache/log key for the active `XIAOHU_DXIL_OPT` passes (`None` when off).
pub fn dxil_opt_key() -> Option<String> {
    dxil_opt_canonical(dxil_opt_effective())
}

/// `XIAOHU_SHADER_HOIST`: `1` / `on` / `true` / `yes` adds handle hoisting
/// (`bitcode::opt::HOIST`) to [`shader_opt`]; anything else, or unset, adds nothing.
fn shader_hoist_asked(value: Option<&std::ffi::OsStr>) -> bool {
    value.and_then(|v| v.to_str()).map(str::trim).is_some_and(|v| {
        v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
    })
}

/// The digits of a `XIAOHU_SHADER_OPT` / `XIAOHU_SHADER_LOOP_LIMIT` value and
/// their radix: the `0x` prefix is case-insensitive, and a leading `+`
/// may precede it (decimal parsing already accepts a leading `+`).
fn shader_number_digits(value: Option<&str>) -> Option<(&str, u32)> {
    let v = value?.trim();
    let unsigned = v.strip_prefix('+').unwrap_or(v);
    if let Some(hex) = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
    {
        Some((hex, 16))
    } else {
        Some((unsigned, 10))
    }
}

/// A `XIAOHU_SHADER_OPT` / `XIAOHU_SHADER_LOOP_LIMIT` number, saturating at
/// `u128::MAX` so a value past `u32::MAX` (or past `u128::MAX`) reaches
/// the caller's clamp instead of failing to parse and reading as the
/// fallback. Malformed values (empty, negative, non-digit) are `None`.
fn parse_shader_number(value: Option<&str>) -> Option<u128> {
    let (digits, radix) = shader_number_digits(value)?;
    if digits.is_empty() {
        return None;
    }
    let radix128 = u128::from(radix);
    let mut acc: u128 = 0;
    for c in digits.chars() {
        let d = c.to_digit(radix)?;
        acc = acc.saturating_mul(radix128).saturating_add(u128::from(d));
    }
    Some(acc)
}

/// `XIAOHU_SHADER_OPT`'s value; the established passes when it is unset or
/// unreadable. Handle hoisting remains opt-in pending isolated runtime A/B.
/// The bitmask is folded in `u32` (wrapping), so a bitmask past `u32::MAX`
/// keeps its low pass bits -- the documented contract in
/// `docs/environment-variables.md` -- instead of falling back to the
/// established passes, at any width (a past-`u128::MAX` value truncates
/// the same way, rather than saturating to all-ones).
fn parse_shader_opt(value: Option<&str>) -> u32 {
    let Some((digits, radix)) = shader_number_digits(value) else {
        return bitcode::opt::DEFAULT;
    };
    if digits.is_empty() {
        return bitcode::opt::DEFAULT;
    }
    let mut low: u32 = 0;
    for c in digits.chars() {
        let Some(d) = c.to_digit(radix) else {
            return bitcode::opt::DEFAULT;
        };
        low = low.wrapping_mul(radix).wrapping_add(d);
    }
    low & bitcode::opt::ALL
}

/// `XIAOHU_SHADER_LOOP_LIMIT`'s value; the default when it is unset,
/// unreadable or 0. A value past `u32::MAX` clamps to `u32::MAX`, like
/// that valid huge value, instead of reading as the default; the
/// saturating parse above makes that hold past `u128::MAX` too.
fn parse_loop_limit(value: Option<&str>) -> u32 {
    match parse_shader_number(value) {
        Some(n) if n > 0 => n.min(u128::from(u32::MAX)) as u32,
        _ => lower::LOOP_LIMIT,
    }
}

/// Reads an environment variable, checking the `XIAOHU_*` name first and
/// falling back to the `VICTORY_*` alias if unset.
pub(crate) fn env_var_os(xiaohu: &str, victory: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(xiaohu).or_else(|| std::env::var_os(victory))
}

/// Whether the host GPU adapter is an AMD Radeon GPU (`VendorId == 0x1002`),
/// reported by the GPU host once the D3D12 device is created.
static HOST_IS_AMD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether the host GPU adapter is a GFX12-class (RDNA 4) AMD GPU, reported
/// by the GPU host once the D3D12 device is created.
static HOST_IS_AMD_GFX12: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether the host GPU adapter is an Intel GPU (`VendorId == 0x8086`),
/// reported by the GPU host once the D3D12 device is created.
static HOST_IS_INTEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether the process is running under Wine/Proton, reported by the GPU host.
static HOST_ON_WINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Records whether the active host GPU is AMD (called once by `xiaohu-gpu`
/// during device creation, before shader translation or cache keying).
pub fn set_host_is_amd(is_amd: bool) {
    HOST_IS_AMD.store(is_amd, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether the active host GPU is AMD.
pub fn host_is_amd() -> bool {
    HOST_IS_AMD.load(std::sync::atomic::Ordering::Relaxed)
}

/// Records whether the active host GPU is a GFX12-class (RDNA 4) AMD GPU
/// (called once by `xiaohu-gpu` during device creation, before shader
/// translation or cache keying).
pub fn set_host_is_amd_gfx12(is_gfx12: bool) {
    HOST_IS_AMD_GFX12.store(is_gfx12, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether the active host GPU is a GFX12-class (RDNA 4) AMD GPU.
pub fn host_is_amd_gfx12() -> bool {
    HOST_IS_AMD_GFX12.load(std::sync::atomic::Ordering::Relaxed)
}

/// Records whether the active host GPU is Intel (called once by `xiaohu-gpu`
/// during device creation, before shader translation or cache keying).
pub fn set_host_intel(is_intel: bool) {
    HOST_IS_INTEL.store(is_intel, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
thread_local! {
    /// For tests on this thread: override [`host_is_intel`].
    pub(crate) static TEST_HOST_INTEL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Returns whether the active host GPU is Intel.
pub fn host_is_intel() -> bool {
    #[cfg(test)]
    if let Some(intel) = TEST_HOST_INTEL.get() {
        return intel;
    }
    HOST_IS_INTEL.load(std::sync::atomic::Ordering::Relaxed)
}

/// Records whether the active host is running under Wine/Proton.
pub fn set_host_on_wine(on_wine: bool) {
    HOST_ON_WINE.store(on_wine, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether the active host is running under Wine/Proton.
pub fn host_on_wine() -> bool {
    HOST_ON_WINE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Parses an AMD-only boolean switch (`XIAOHU_AMD_*` / `VICTORY_AMD_*`).
/// Explicit `1`/`true`/`on`/`yes` forces the workaround on even on non-AMD
/// cards (for testing); explicit `0`/`false`/`off`/`no` disables it even on
/// AMD; unset follows `host_is_amd()` (and `!host_on_wine()` when
/// `windows_only` is true).
/// Parses an optional explicit boolean override (`Some(true/false)`), or `None`
/// when unset/unrecognised so the caller can fall back to live host flags.
fn parse_bool_override(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "true" | "on" | "yes") => Some(true),
        Some("0" | "false" | "off" | "no") => Some(false),
        _ => None,
    }
}

/// Resolves a cached env-var override against live `host_is_amd()` / `host_on_wine()`.
#[inline]
fn resolve_amd_bool(override_val: Option<bool>, windows_only: bool) -> bool {
    override_val.unwrap_or_else(|| host_is_amd() && (!windows_only || !host_on_wine()))
}

#[cfg(test)]
pub(crate) fn parse_amd_bool(value: Option<&str>, windows_only: bool) -> bool {
    resolve_amd_bool(parse_bool_override(value), windows_only)
}

/// Keeps the SSA index of a non-uniform `createHandleFromHeap` call (such as
/// `size_view_handle` for `getDimensions`) apart from an equal uniform heap
/// handle index during bitcode optimisation (`opt::Module::merge`).
///
/// On Windows AMD RDNA 3/4 (`amdxc64.dll`), merging the two index values so
/// that a uniform handle and a non-uniform size-query handle share the same
/// index SSA value triggers an access violation (`0xC0000005`, read `0x8` at
/// `amdxc64.dll+0x861b9f`) during pipeline compilation.
///
/// Default: ON on AMD hosts, OFF on NVIDIA/Intel. Override with
/// `XIAOHU_AMD_HEAP_INDEX_SPLIT=0|1` (or `VICTORY_AMD_HEAP_INDEX_SPLIT`).
pub fn amd_heap_index_split() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_HEAP_INDEX_SPLIT.get() {
        return v;
    }
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ovr = *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_HEAP_INDEX_SPLIT", "VICTORY_AMD_HEAP_INDEX_SPLIT");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    });
    resolve_amd_bool(ovr, false)
}

/// Default pixel shaders translated without live-quad helper continuation on
/// Windows AMD: the three pixel programs named in AMD RDNA 2/3/4 device-removed
/// (`0x887A0006`) reports. Using this targeted set by default avoids multi-hour
/// first-start compilation while keeping `XIAOHU_AMD_NO_LIVE_QUADS=all` or a
/// custom hash list available.
pub const DEFAULT_AMD_NO_LIVE_QUADS_HASHES: &[u64] = &[
    0x43fc_2af1_f709_20f1,
    0x59b1_ba49_4f18_c894,
    0xc10e_7d95_d826_6d2a,
];

/// Default pixel shaders excluded from `XIAOHU_NO_LIVE_QUADS=all` on Windows
/// Intel (kept empty until live bisecting confirms the exact culprit hashes).
/// Pixel shaders kept OUT of `NO_LIVE_QUADS=all` on Intel: a B580 tester's bisect (10 Dec 2026) found the
/// starburst at bright indoor lights in this set (glass + the 8-texture forward/resolve group); with it
/// excepted there is neither the starburst nor the 8x8 blocks.
pub const DEFAULT_INTEL_NO_LIVE_QUADS_EXCEPT_HASHES: &[u64] = &[
    0x054f52d0479cb276,
    0x109fe1c46d634912,
    0x1af4a50c7fb40c97,
    0x260233f43749fc02,
    0x2f50256b5f10d8c7,
    0x35dff73759428365,
    0x49a4bf4278c74b5f,
    0x4c1d7c40575add7a,
    0x4cde906781d9b043,
    0x4e99640f6a215df3,
    0x4fb658bc796985d3,
    0x5277115a95efdb8d,
    0x5482212e91c4288c,
    0x5630e9f88a7bf24d,
    0x663d1c4f50206212,
    0x737a5586bc79fabb,
    0x740f46cb1c3f1a3e,
    0x7d90de4b7c1b3cf3,
    0x803a16fca6541b3f,
    0x913193ef9fec8415,
    0x9a3acc60433be38a,
    0xa5d8f39892a63276,
    0xb37565055f2f7d3b,
    0xb609416c6f42eefc,
    0xc4a269f4eeba3cac,
    0xc5d4ff74b695d1f2,
    0xc6fbfbbb4a67de7b,
    0xcc6def9058a4bc0a,
    0xd36148c34da53e8c,
    0xde9dbcece5957319,
    0xf3e2c6ac3a07042c,
    0xf4b0c80a64b68fdf,
    0xf6e7139e15a906d8,
    0xffe13f2a3c685f40,
];

/// Selection for `XIAOHU_NO_LIVE_QUADS` / `XIAOHU_AMD_NO_LIVE_QUADS` (pixel shaders
/// whose killed lanes leave at the kill instead of continuing with their quad).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoLiveQuads {
    /// Follow host: `all` on Windows Intel (works around `igc-default64.dll` null-read
    /// crashes in `CreatePipelineState`), default 3-shader list on Windows AMD, none
    /// elsewhere (NVIDIA and Wine/Proton).
    ByHost,
    /// Disabled on every host.
    None,
    /// The default 3-shader list on every host (e.g. `=1` / `=on` / `=default`).
    DefaultList,
    /// Every pixel shader with live-quad sources (`=all` / `=true` / `=yes`).
    All,
    /// Sorted, deduplicated list of 64-bit shader hashes.
    Named(Vec<u64>),
}

impl NoLiveQuads {
    pub fn takes(&self, is_windows_amd: bool, hash: u64) -> bool {
        self.takes_for(is_windows_amd, false, hash)
    }

    pub fn takes_for(&self, is_windows_amd: bool, is_windows_intel: bool, hash: u64) -> bool {
        match self {
            NoLiveQuads::ByHost => {
                is_windows_intel || (is_windows_amd && DEFAULT_AMD_NO_LIVE_QUADS_HASHES.contains(&hash))
            }
            NoLiveQuads::None => false,
            NoLiveQuads::DefaultList => DEFAULT_AMD_NO_LIVE_QUADS_HASHES.contains(&hash),
            NoLiveQuads::All => true,
            NoLiveQuads::Named(list) => list.binary_search(&hash).is_ok(),
        }
    }

    /// Like [`Self::takes_for`], excluding any hash present in the sorted
    /// `except` slice (`XIAOHU_NO_LIVE_QUADS_EXCEPT`).
    pub fn takes_for_with_except(
        &self,
        is_windows_amd: bool,
        is_windows_intel: bool,
        hash: u64,
        except: &[u64],
    ) -> bool {
        self.takes_for(is_windows_amd, is_windows_intel, hash)
            && except.binary_search(&hash).is_err()
    }

    /// Canonical cache key string, or `None` when no program is affected on
    /// this host (so NVIDIA and Wine hosts keep identical keys).
    pub fn cache_key(&self, is_windows_amd: bool) -> Option<String> {
        self.cache_key_for(is_windows_amd, false)
    }

    pub fn cache_key_for(&self, is_windows_amd: bool, is_windows_intel: bool) -> Option<String> {
        let format_list = |hashes: &[u64]| -> String {
            let mut sorted = hashes.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            sorted
                .into_iter()
                .map(|h| format!("{h:016x}"))
                .collect::<Vec<_>>()
                .join(",")
        };
        match self {
            NoLiveQuads::ByHost if is_windows_intel => Some("all".to_string()),
            NoLiveQuads::ByHost if is_windows_amd => Some(format_list(DEFAULT_AMD_NO_LIVE_QUADS_HASHES)),
            NoLiveQuads::ByHost | NoLiveQuads::None => None,
            NoLiveQuads::DefaultList => Some(format_list(DEFAULT_AMD_NO_LIVE_QUADS_HASHES)),
            NoLiveQuads::All => Some("all".to_string()),
            NoLiveQuads::Named(list) if !list.is_empty() => Some(format_list(list)),
            NoLiveQuads::Named(_) => None,
        }
    }
}

/// Parses `XIAOHU_AMD_NO_LIVE_QUADS` (or `VICTORY_AMD_NO_LIVE_QUADS`).
pub fn parse_no_live_quads(value: Option<&str>) -> NoLiveQuads {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return NoLiveQuads::ByHost;
    };
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "0" | "off" | "none" | "false" | "no" => return NoLiveQuads::None,
        "1" | "on" | "default" => return NoLiveQuads::DefaultList,
        "all" | "true" | "yes" => return NoLiveQuads::All,
        _ => {}
    }
    let mut hashes = Vec::new();
    let mut saw_any = false;
    for part in raw.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        saw_any = true;
        let t_low = token.to_ascii_lowercase();
        if matches!(t_low.as_str(), "all" | "true" | "yes") {
            return NoLiveQuads::All;
        }
        if t_low == "default" {
            hashes.extend_from_slice(DEFAULT_AMD_NO_LIVE_QUADS_HASHES);
            continue;
        }
        let hex = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        if hex.len() != 16 {
            return NoLiveQuads::ByHost;
        }
        let Ok(h) = u64::from_str_radix(hex, 16) else {
            return NoLiveQuads::ByHost;
        };
        hashes.push(h);
    }
    if !saw_any || hashes.is_empty() {
        return NoLiveQuads::ByHost;
    }
    hashes.sort_unstable();
    hashes.dedup();
    NoLiveQuads::Named(hashes)
}

/// Cached `XIAOHU_NO_LIVE_QUADS` / `XIAOHU_AMD_NO_LIVE_QUADS` selection.
fn amd_no_live_quads_cached() -> &'static NoLiveQuads {
    static SEL: std::sync::OnceLock<NoLiveQuads> = std::sync::OnceLock::new();
    SEL.get_or_init(|| {
        let raw = env_var_os("XIAOHU_NO_LIVE_QUADS", "VICTORY_NO_LIVE_QUADS")
            .or_else(|| env_var_os("XIAOHU_AMD_NO_LIVE_QUADS", "VICTORY_AMD_NO_LIVE_QUADS"));
        parse_no_live_quads(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    })
}

/// Active `XIAOHU_NO_LIVE_QUADS` / `XIAOHU_AMD_NO_LIVE_QUADS` selection.
pub fn amd_no_live_quads() -> NoLiveQuads {
    amd_no_live_quads_cached().clone()
}

/// Canonical cache key for `XIAOHU_NO_LIVE_QUADS` / `XIAOHU_AMD_NO_LIVE_QUADS` on the active host.
pub fn amd_no_live_quads_key() -> Option<String> {
    let wine = host_on_wine();
    amd_no_live_quads_cached().cache_key_for(host_is_amd() && !wine, host_is_intel() && !wine)
}

/// Exclusion selection for `XIAOHU_NO_LIVE_QUADS_EXCEPT` / `VICTORY_NO_LIVE_QUADS_EXCEPT`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NoLiveQuadsExcept {
    /// Follow host: [`DEFAULT_INTEL_NO_LIVE_QUADS_EXCEPT_HASHES`] on Windows Intel, empty elsewhere.
    ByHost,
    /// Explicit sorted, deduplicated list of 64-bit hashes (empty for `0`/`off`/`none`).
    Explicit(Vec<u64>),
}

/// Parses `XIAOHU_NO_LIVE_QUADS_EXCEPT` (or `VICTORY_NO_LIVE_QUADS_EXCEPT`) into
/// a sorted, deduplicated list of 64-bit shader hashes. Empty, `0`/`off`/`none`/
/// `false`/`no`, or malformed entries yield an empty list.
pub fn parse_no_live_quads_except(value: Option<&str>) -> Vec<u64> {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let lower = raw.to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "none" | "false" | "no") {
        return Vec::new();
    }
    let mut hashes = Vec::new();
    for part in raw.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        let hex = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        if hex.len() != 16 {
            return Vec::new();
        }
        let Ok(h) = u64::from_str_radix(hex, 16) else {
            return Vec::new();
        };
        hashes.push(h);
    }
    hashes.sort_unstable();
    hashes.dedup();
    hashes
}

/// Resolves `XIAOHU_NO_LIVE_QUADS_EXCEPT` for a given host (`is_windows_intel`).
/// Explicit values (including `0`/`none`) override the Intel default; unset/empty
/// falls back to [`DEFAULT_INTEL_NO_LIVE_QUADS_EXCEPT_HASHES`] on Windows Intel
/// and empty elsewhere.
pub fn resolve_no_live_quads_except(value: Option<&str>, is_windows_intel: bool) -> Vec<u64> {
    if value.map(str::trim).is_some_and(|s| !s.is_empty()) {
        return parse_no_live_quads_except(value);
    }
    if is_windows_intel {
        let mut hashes = DEFAULT_INTEL_NO_LIVE_QUADS_EXCEPT_HASHES.to_vec();
        hashes.sort_unstable();
        hashes.dedup();
        hashes
    } else {
        Vec::new()
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_NO_LIVE_QUADS_OVERRIDE: std::cell::RefCell<Option<(NoLiveQuads, Vec<u64>, bool, bool)>> =
        const { std::cell::RefCell::new(None) };
}

fn no_live_quads_except_cached() -> &'static NoLiveQuadsExcept {
    static SEL: std::sync::OnceLock<NoLiveQuadsExcept> = std::sync::OnceLock::new();
    SEL.get_or_init(|| {
        let raw = env_var_os("XIAOHU_NO_LIVE_QUADS_EXCEPT", "VICTORY_NO_LIVE_QUADS_EXCEPT");
        let text = raw.as_deref().and_then(std::ffi::OsStr::to_str);
        if text.map(str::trim).is_some_and(|s| !s.is_empty()) {
            NoLiveQuadsExcept::Explicit(parse_no_live_quads_except(text))
        } else {
            NoLiveQuadsExcept::ByHost
        }
    })
}

fn no_live_quads_except_for(is_windows_intel: bool) -> Vec<u64> {
    match no_live_quads_except_cached() {
        NoLiveQuadsExcept::ByHost => resolve_no_live_quads_except(None, is_windows_intel),
        NoLiveQuadsExcept::Explicit(list) => list.clone(),
    }
}

/// Active `XIAOHU_NO_LIVE_QUADS_EXCEPT` sorted hash list for the current host.
pub fn no_live_quads_except() -> Vec<u64> {
    #[cfg(test)]
    if let Some((_, list, _, _)) = TEST_NO_LIVE_QUADS_OVERRIDE.with(|o| o.borrow().clone()) {
        return list;
    }
    let wine = host_on_wine();
    no_live_quads_except_for(host_is_intel() && !wine)
}

/// Canonical cache-key / log string for `XIAOHU_NO_LIVE_QUADS_EXCEPT` when
/// non-empty and `XIAOHU_NO_LIVE_QUADS` is active on this host, or `None` when
/// empty or inactive.
pub fn no_live_quads_except_key_for(
    sel: &NoLiveQuads,
    is_windows_amd: bool,
    is_windows_intel: bool,
    except: &[u64],
) -> Option<String> {
    if except.is_empty() || sel.cache_key_for(is_windows_amd, is_windows_intel).is_none() {
        return None;
    }
    let mut sorted = except.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    Some(
        sorted
            .into_iter()
            .map(|h| format!("{h:016x}"))
            .collect::<Vec<_>>()
            .join(","),
    )
}

/// Canonical cache-key / log string for `XIAOHU_NO_LIVE_QUADS_EXCEPT` on the
/// active host, or `None` when empty or inactive.
pub fn no_live_quads_except_key() -> Option<String> {
    #[cfg(test)]
    if let Some((sel, except, amd, intel)) = TEST_NO_LIVE_QUADS_OVERRIDE.with(|o| o.borrow().clone()) {
        return no_live_quads_except_key_for(&sel, amd, intel, &except);
    }
    let wine = host_on_wine();
    let is_amd = host_is_amd() && !wine;
    let is_intel = host_is_intel() && !wine;
    let except = no_live_quads_except_for(is_intel);
    no_live_quads_except_key_for(amd_no_live_quads_cached(), is_amd, is_intel, &except)
}

/// Whether `hash` is actively excluded from `XIAOHU_NO_LIVE_QUADS` by
/// `XIAOHU_NO_LIVE_QUADS_EXCEPT` on the current host (used by `by_hash::rules_for`
/// to invalidate only the excluded shaders' cache keys when non-empty).
pub(crate) fn no_live_quads_excepted(hash: u64) -> bool {
    #[cfg(test)]
    if let Some((sel, except, amd, intel)) = TEST_NO_LIVE_QUADS_OVERRIDE.with(|o| o.borrow().clone()) {
        return sel.takes_for(amd, intel, hash) && except.binary_search(&hash).is_ok();
    }
    let wine = host_on_wine();
    let is_amd = host_is_amd() && !wine;
    let is_intel = host_is_intel() && !wine;
    let except = no_live_quads_except_for(is_intel);
    !except.is_empty()
        && amd_no_live_quads_cached().takes_for(is_amd, is_intel, hash)
        && except.binary_search(&hash).is_ok()
}

/// Whether `container`'s pixel program should translate with killed lanes
/// leaving at the kill (`structure::without_live_quads`) under the active
/// `XIAOHU_NO_LIVE_QUADS` and `XIAOHU_NO_LIVE_QUADS_EXCEPT` settings.
pub fn no_live_quads_takes(container: &Container) -> bool {
    let hash = by_hash::hash(container);
    #[cfg(test)]
    if let Some((sel, except, amd, intel)) = TEST_NO_LIVE_QUADS_OVERRIDE.with(|o| o.borrow().clone()) {
        return sel.takes_for_with_except(amd, intel, hash, &except);
    }
    let wine = host_on_wine();
    let is_amd = host_is_amd() && !wine;
    let is_intel = host_is_intel() && !wine;
    let except = no_live_quads_except_for(is_intel);
    amd_no_live_quads_cached().takes_for_with_except(is_amd, is_intel, hash, &except)
}

/// Whether pixel-shader `heap_handle` calls without `NonUniformResourceIndex`
/// scalarize non-constant indices with `dx.op.waveReadLaneFirst.i32` before
/// the heap clamp. Default: ON on Windows AMD, OFF on NVIDIA/Intel/Wine.
/// Override: `XIAOHU_AMD_HEAP_FIRST_LANE=0|1`.
pub fn amd_heap_first_lane() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_HEAP_FIRST_LANE.get() {
        return v;
    }
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ovr = *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_HEAP_FIRST_LANE", "VICTORY_AMD_HEAP_FIRST_LANE");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    });
    resolve_amd_bool(ovr, true)
}

/// Whether compute shaders that write UAVs, read views, and execute `s_barrier`
/// mark UAV handles globally coherent on AMD WGP architectures (fixes facial
/// animation tearing across CUs). Default: ON on AMD, OFF on NVIDIA/Intel.
/// Override: `XIAOHU_AMD_COHERENT_VIEWS=0|1`.
pub fn amd_coherent_views() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_COHERENT_VIEWS.get() {
        return v;
    }
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ovr = *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_COHERENT_VIEWS", "VICTORY_AMD_COHERENT_VIEWS");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    });
    resolve_amd_bool(ovr, false)
}

/// Whether BVH builder (`is_spilled`) atomic instructions emit a UAV device
/// memory fence (`dx.op.barrier(2)`) on AMD GPUs. Default: ON on AMD, OFF on
/// NVIDIA/Intel. Override: `XIAOHU_AMD_BVH_FENCES=0|1`.
pub fn amd_bvh_fences() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_BVH_FENCES.get() {
        return v;
    }
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ovr = *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_BVH_FENCES", "VICTORY_AMD_BVH_FENCES");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    });
    resolve_amd_bool(ovr, false)
}

/// Whether wave64 compute shaders that fail to translate for 64-lane hosts on
/// AMD retry without early-outs/skips and then with 32-lane lowering forms.
/// Default: ON on AMD, OFF on NVIDIA/Intel. Override: `XIAOHU_AMD_WAVE32_FALLBACK=0|1`.
pub fn amd_wave32_fallback() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_WAVE32_FALLBACK.get() {
        return v;
    }
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ovr = *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_WAVE32_FALLBACK", "VICTORY_AMD_WAVE32_FALLBACK");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    });
    resolve_amd_bool(ovr, false)
}

/// Whether wave32 pixel/vertex shaders mask `v_mbcnt_*` all-lanes lane indices
/// to `0..31` on 64-lane hosts. Default: ON everywhere (a mathematical no-op on
/// 32-lane hosts, required on 64-lane hosts such as AMD/RADV).
/// Override: `XIAOHU_AMD_WAVE32_LANE_MASK=0|1`.
pub fn amd_wave32_lane_mask() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_WAVE32_LANE_MASK.get() {
        return v;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_WAVE32_LANE_MASK", "VICTORY_AMD_WAVE32_LANE_MASK");
        !matches!(
            raw.as_deref()
                .and_then(std::ffi::OsStr::to_str)
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("0" | "false" | "off" | "no")
        )
    })
}

/// Whether a counted loop whose back edge is a latch block of its own folds
/// its iteration-limit check into the preceding branch and leaves via the
/// loop's normal exit instead of an abort return (reduces AMD VGPR pressure).
/// Default: ON on Windows AMD, OFF on NVIDIA/Intel/Wine.
/// Override: `XIAOHU_AMD_LOOP_EXIT=0|1`.
pub fn amd_loop_exit() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_LOOP_EXIT.get() {
        return v;
    }
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ovr = *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_LOOP_EXIT", "VICTORY_AMD_LOOP_EXIT");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    });
    resolve_amd_bool(ovr, true)
}

/// Whether a walk over the words of a light cell ends after the 32 words its mask can name
/// (`counted::Counted::walks_masked_words`), not at the stage's iteration limit: with a last word
/// read before its bytes arrived, 512 or 4,096 words of up to 32 lights each keep the card for
/// seconds. Off by default; `XIAOHU_LIGHT_WALK_CAP=1` / `VICTORY_LIGHT_WALK_CAP=1` turns it on.
/// Folded into the shader cache key.
pub fn light_walk_cap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_LIGHT_WALK_CAP", "VICTORY_LIGHT_WALK_CAP").unwrap_or(false)
    })
}

/// Whether empty forward edge blocks are removed before `single_latches` so
/// loops whose exits all reach one join share a single exit block (reduces AMD
/// VGPR pressure). Default: ON on Windows AMD, OFF on NVIDIA/Intel/Wine.
/// Override: `XIAOHU_AMD_JOIN_EDGES=0|1`.
pub fn amd_join_edges() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_JOIN_EDGES.get() {
        return v;
    }
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ovr = *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_JOIN_EDGES", "VICTORY_AMD_JOIN_EDGES");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    });
    resolve_amd_bool(ovr, true)
}

fn shader_plain_branch_override() -> Option<bool> {
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_SHADER_PLAIN_BRANCH", "VICTORY_SHADER_PLAIN_BRANCH");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    })
}

/// Pure resolver for `XIAOHU_SHADER_PLAIN_BRANCH` / `VICTORY_SHADER_PLAIN_BRANCH`:
/// explicit `=0`/`=1` override wins, otherwise ON on native Windows AMD hardware
/// GPUs and OFF on NVIDIA, Intel, software/WARP, and Wine.
pub fn parse_shader_plain_branch_for(value: Option<&str>, is_amd: bool, on_wine: bool) -> bool {
    parse_bool_override(value).unwrap_or(is_amd && !on_wine)
}

/// Whether the AMD branch-condition canonicalization pass
/// (`bitcode::opt::PLAIN_BRANCH`: `CondBr(xor(c, true), t, f)` -> `CondBr(c, f, t)`)
/// is enabled. Avoids `amdxc64.dll` RDNA miscompilations causing black terrain and
/// stretched geometry while keeping NVIDIA output and cache keys byte-identical.
/// Default: ON on Windows AMD, OFF on NVIDIA/Intel/WARP/Wine.
/// Override: `XIAOHU_SHADER_PLAIN_BRANCH=0|1` (alias `VICTORY_SHADER_PLAIN_BRANCH`).
pub fn shader_plain_branch() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_SHADER_PLAIN_BRANCH.get() {
        return v;
    }
    resolve_amd_bool(shader_plain_branch_override(), true)
}

/// Reason why `XIAOHU_SHADER_PLAIN_BRANCH` is enabled or disabled on the current host,
/// for startup INFO logging.
pub fn shader_plain_branch_reason() -> &'static str {
    match shader_plain_branch_override() {
        Some(true) => "env_on",
        Some(false) => "env_off",
        None => {
            if host_on_wine() {
                "wine_off"
            } else if host_is_amd() {
                "amd_default"
            } else {
                "default_off"
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn with_shader_plain_branch<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_SHADER_PLAIN_BRANCH.set(self.0);
        }
    }
    let _guard = Guard(TEST_SHADER_PLAIN_BRANCH.replace(Some(on)));
    f()
}

/// Whether translated scalar (uniform) buffer and memory addresses are clamped
/// to valid bounds on GFX12-class (RDNA 4) AMD GPUs (`[64 KiB, 128 GiB)` for
/// 64-bit scalar memory VAs, non-wrapping offsets for scalar buffer loads, and
/// hard bounds on unbounded root CBVs/SRVs).
///
/// Default: ON on GFX12-class AMD GPUs, OFF on NVIDIA, Intel, and pre-RDNA 4
/// AMD GPUs. Override: `XIAOHU_AMD_SCALAR_CLAMP=0|1` (alias
/// `VICTORY_AMD_SCALAR_CLAMP`).
pub fn amd_scalar_clamp() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_SCALAR_CLAMP.get() {
        return v;
    }
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ovr = *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_SCALAR_CLAMP", "VICTORY_AMD_SCALAR_CLAMP");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    });
    ovr.unwrap_or_else(host_is_amd_gfx12)
}

static AMD_SCALAR_CLAMP_MEM_SITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static AMD_SCALAR_CLAMP_BUF_SITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline]
pub(crate) fn note_amd_scalar_clamp_mem() {
    AMD_SCALAR_CLAMP_MEM_SITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_amd_scalar_clamp_buf() {
    AMD_SCALAR_CLAMP_BUF_SITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Counts of scalar memory VA sites and scalar buffer load sites clamped by
/// `XIAOHU_AMD_SCALAR_CLAMP` during shader translation in this process.
pub fn amd_scalar_clamp_counts() -> (u64, u64) {
    (
        AMD_SCALAR_CLAMP_MEM_SITES.load(std::sync::atomic::Ordering::Relaxed),
        AMD_SCALAR_CLAMP_BUF_SITES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// Whether lifted `RayQuery` attribute loads enforce an active/traced-lane
/// guard (so inactive or untraced lanes never query uninitialized handles,
/// including across `Merged` query joins) and unsplit compute shaders with
/// unbarriered cross-lane LDS reads/writes emit a group-shared memory fence
/// (`dx.op.barrier(8)`).
///
/// Default: ON on AMD GPUs, OFF on NVIDIA/Intel. Override:
/// `XIAOHU_AMD_RQ_LANE_GUARD=0|1` (alias `VICTORY_AMD_RQ_LANE_GUARD`).
pub fn amd_rq_lane_guard() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_AMD_RQ_LANE_GUARD.get() {
        return v;
    }
    static OVR: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ovr = *OVR.get_or_init(|| {
        let raw = env_var_os("XIAOHU_AMD_RQ_LANE_GUARD", "VICTORY_AMD_RQ_LANE_GUARD");
        parse_bool_override(raw.as_deref().and_then(std::ffi::OsStr::to_str))
    });
    resolve_amd_bool(ovr, false)
}

static AMD_RQ_LANE_GUARD_ATTRS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static AMD_RQ_LANE_GUARD_LDS_FENCES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline]
pub(crate) fn note_amd_rq_lane_guard_attr() {
    AMD_RQ_LANE_GUARD_ATTRS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_amd_rq_lane_guard_lds() {
    AMD_RQ_LANE_GUARD_LDS_FENCES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Counts of guarded `RayQuery` attribute loads and Wave32 cross-lane LDS
/// group-shared fences emitted by `XIAOHU_AMD_RQ_LANE_GUARD` in this process.
pub fn amd_rq_lane_guard_counts() -> (u64, u64) {
    (
        AMD_RQ_LANE_GUARD_ATTRS.load(std::sync::atomic::Ordering::Relaxed),
        AMD_RQ_LANE_GUARD_LDS_FENCES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

#[cfg(test)]
pub(crate) fn with_amd_scalar_clamp<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_AMD_SCALAR_CLAMP.set(self.0);
        }
    }
    let _guard = Guard(TEST_AMD_SCALAR_CLAMP.replace(Some(on)));
    f()
}

#[cfg(test)]
pub(crate) fn with_amd_rq_lane_guard<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_AMD_RQ_LANE_GUARD.set(self.0);
        }
    }
    let _guard = Guard(TEST_AMD_RQ_LANE_GUARD.replace(Some(on)));
    f()
}

#[cfg(test)]
pub(crate) fn with_amd_heap_index_split<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_AMD_HEAP_INDEX_SPLIT.set(self.0);
        }
    }
    let _guard = Guard(TEST_AMD_HEAP_INDEX_SPLIT.replace(Some(on)));
    f()
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`hw_rt`], for its thread only.
    pub(crate) static TEST_HW_RT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`hw_rt_lift`], for its thread only.
    pub(crate) static TEST_HW_RT_LIFT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`nan_scrub`], for its thread only.
    pub(crate) static TEST_NAN_SCRUB: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_heap_index_split`], for its thread only.
    pub(crate) static TEST_AMD_HEAP_INDEX_SPLIT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_heap_first_lane`], for its thread only.
    pub(crate) static TEST_AMD_HEAP_FIRST_LANE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_coherent_views`], for its thread only.
    pub(crate) static TEST_AMD_COHERENT_VIEWS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_bvh_fences`], for its thread only.
    pub(crate) static TEST_AMD_BVH_FENCES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_wave32_fallback`], for its thread only.
    pub(crate) static TEST_AMD_WAVE32_FALLBACK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_wave32_lane_mask`], for its thread only.
    pub(crate) static TEST_AMD_WAVE32_LANE_MASK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_loop_exit`], for its thread only.
    pub(crate) static TEST_AMD_LOOP_EXIT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_join_edges`], for its thread only.
    pub(crate) static TEST_AMD_JOIN_EDGES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`shader_plain_branch`], for its thread only.
    pub(crate) static TEST_SHADER_PLAIN_BRANCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_scalar_clamp`], for its thread only.
    pub(crate) static TEST_AMD_SCALAR_CLAMP: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`amd_rq_lane_guard`], for its thread only.
    pub(crate) static TEST_AMD_RQ_LANE_GUARD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    /// Scoped per-thread override for [`hw_rt_lift`] (set by [`with_hw_rt_lift`]).
    static HW_RT_LIFT_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`hw_rt_lift`] forced to `on` on the current thread, restoring
/// the previous override even on panic.
pub fn with_hw_rt_lift<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            HW_RT_LIFT_OVERRIDE.set(self.0);
        }
    }
    let _guard = Guard(HW_RT_LIFT_OVERRIDE.replace(Some(on)));
    f()
}

/// Resolved hardware ray tracing state pushed by `xiaohu-gpu::hwrt_policy::init`
/// (`0` = unconfigured, `1` = off, `2` = on).
static HW_RT_CONFIGURED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Records the resolved hardware ray tracing state for this run (called once at
/// startup before shader translation, replacement loading, or cache keying).
pub fn configure_hw_rt(on: bool) {
    HW_RT_CONFIGURED.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Release);
}

/// Hardware ray tracing (DXR 1.1): explicit `XIAOHU_HW_RT` / `VICTORY_HW_RT`
/// or `settings.ini` choice, or on by default on eligible NVIDIA RTX 50 cards
/// (resolved once via [`configure_hw_rt`]). Structural GFX10 BVH traversal loops
/// (`image_bvh64_intersect_ray` and paired `image_bvh_intersect_ray` loops) are
/// lifted to SM 6.6 DXIL `RayQuery` where every live-out value and attribute
/// load is verified; unlifted node tests short-circuit to a miss ([`bvh_miss`]).
/// Part of the translation: the shader cache keys on it.
pub fn hw_rt() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_HW_RT.get() {
        return on;
    }
    match HW_RT_CONFIGURED.load(std::sync::atomic::Ordering::Acquire) {
        2 => true,
        1 => false,
        _ => {
            static ENV_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ENV_ON.get_or_init(|| {
                env_var_os("XIAOHU_HW_RT", "VICTORY_HW_RT").is_some_and(|v| v == "1")
            })
        }
    }
}

/// `XIAOHU_HW_RT_LIFT=0` / `VICTORY_HW_RT_LIFT=0` (diagnostic; on by default):
/// with [`hw_rt`], disables `RayQuery` lifting while keeping [`bvh_miss`] so
/// every ray short-circuits to a miss.
pub fn hw_rt_lift() -> bool {
    if let Some(on) = HW_RT_LIFT_OVERRIDE.get() {
        return on;
    }
    #[cfg(test)]
    if let Some(on) = TEST_HW_RT_LIFT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !env_var_os("XIAOHU_HW_RT_LIFT", "VICTORY_HW_RT_LIFT").is_some_and(|v| v == "0"))
}

/// Pure decision for [`hwrt_min_t`], for unit testing.
pub(crate) fn hwrt_min_t_for(
    xiaohu: Option<&std::ffi::OsStr>,
    victory: Option<&std::ffi::OsStr>,
) -> bool {
    let val = xiaohu.or(victory);
    !val.and_then(|s| s.to_str()).is_some_and(|s| s.trim() == "0")
}

/// Whether `RayQuery` running-minimum candidate distance accumulators are
/// clamped to `CommittedRayT` (`XIAOHU_HWRT_MIN_T` / `VICTORY_HWRT_MIN_T`,
/// on by default unless `"0"`). Part of the translation under [`hw_rt`]: the
/// shader cache keys on it.
pub fn hwrt_min_t() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        hwrt_min_t_for(
            std::env::var_os("XIAOHU_HWRT_MIN_T").as_deref(),
            std::env::var_os("VICTORY_HWRT_MIN_T").as_deref(),
        )
    })
}

/// Pure decision for [`nan_scrub`], for unit testing.
pub(crate) fn nan_scrub_for(
    xiaohu: Option<&std::ffi::OsStr>,
    victory: Option<&std::ffi::OsStr>,
) -> bool {
    let val = xiaohu.or(victory);
    !val.and_then(|s| s.to_str()).is_some_and(|s| s.trim() == "0")
}

/// Whether 3/4-channel float pixel colour MRT exports apply a strictly
/// finite-only bitwise scrub (`NaN -> +0.0`, `±Inf -> ±65504.0`, leaving all
/// finite HDR values untouched): default ON unless `XIAOHU_NAN_SCRUB=0` or
/// `VICTORY_NAN_SCRUB=0`.
pub fn nan_scrub() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_NAN_SCRUB.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        nan_scrub_for(
            std::env::var_os("XIAOHU_NAN_SCRUB").as_deref(),
            std::env::var_os("VICTORY_NAN_SCRUB").as_deref(),
        )
    })
}

/// Whether an unlifted `image_bvh*_intersect_ray` short-circuits to a miss
/// without reading console BVH memory (`XIAOHU_BVH_MISS` / `VICTORY_BVH_MISS`,
/// on by default unless `"0"`, and always on when [`hw_rt`] is enabled).
pub fn bvh_miss() -> bool {
    lower::intersect::bvh_miss()
}

/// Whether shadow ray programs (`CS_RaytraceShadows*`) answer unlifted BVH node
/// tests as occluding geometry while [`bvh_miss`] is active and [`hw_rt`] is off
/// (`XIAOHU_BVH_MISS_SHADE` / `VICTORY_BVH_MISS_SHADE`: strictly opt-in via `"1"`
/// when `!hw_rt()`, default OFF; always OFF when `hw_rt()` is true).
pub fn bvh_miss_shade() -> bool {
    lower::intersect::bvh_miss_shade()
}

/// Summary of ray-query lifting for a compute shader under [`hw_rt`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RayQueries {
    /// Root `RaytracingAccelerationStructure` SRVs of the lifted queries:
    /// `(tlas_root_slot, table_root_slot, table_dword)`, with `tlas_root_slot`
    /// in `sites::SLOT_RTAS..sites::SLOT_RTAS + sites::RTAS_VIEWS`.
    pub tlas_srvs: Vec<(u8, u8, u32)>,
    /// Traversal loops found: per-lane (`image_bvh64_intersect_ray`), and
    /// wave-shared pairs (`image_bvh_intersect_ray`).
    pub found: [u16; 2],
    /// Of those, lifted to `RayQuery` (the others keep the fallback node test).
    pub lifted: [u16; 2],
    /// Short reason the first unlifted loop was skipped, if any.
    pub why: Option<String>,
}

impl RayQueries {
    /// Traversal loops found.
    pub fn found(&self) -> u32 {
        u32::from(self.found[0]) + u32::from(self.found[1])
    }

    /// Of those, lifted.
    pub fn lifted(&self) -> u32 {
        u32::from(self.lifted[0]) + u32::from(self.lifted[1])
    }
}

#[cfg(test)]
mod shader_env_tests {
    use super::bitcode::opt::{ALL, DEFAULT};
    use super::{DEFAULT_LOOP_LIMIT, parse_loop_limit, parse_shader_opt};

    #[test]
    fn shader_opt_accepts_uppercase_hex_and_a_leading_plus() {
        for value in ["16", "+16", "0x10", "0X10", "+0x10", "+0X10"] {
            assert_eq!(parse_shader_opt(Some(value)), 16, "{value:?}");
        }
        assert_eq!(parse_shader_opt(Some("0X1F")), 0x1F);
    }

    #[test]
    fn shader_opt_overflow_masks_instead_of_the_fallback() {
        // `2^32`: the low pass bits are clear, so the mask is 0 -- not the
        // fallback a failed `u32` parse used to read as.
        assert_eq!(parse_shader_opt(Some("4294967296")), 0);
        assert_eq!(parse_shader_opt(Some("4294967312")), 16);
        assert_eq!(parse_shader_opt(Some("0x100000010")), 16);
        assert_eq!(parse_shader_opt(Some("4294967295")), ALL);
        assert_eq!(parse_shader_opt(None), DEFAULT);
        assert_eq!(parse_shader_opt(Some("junk")), DEFAULT);
        // Past `u128::MAX` (`2^128`): the low 32 bits are still the low
        // pass bits, so truncation is the same at this width -- not the
        // fallback, and not a saturating all-ones mask.
        assert_eq!(
            parse_shader_opt(Some("340282366920938463463374607431768211456")),
            0
        );
        assert_eq!(
            parse_shader_opt(Some("340282366920938463463374607431768211472")),
            16
        );
        let hex_over_u128 = format!("0x1{}", "0".repeat(32));
        assert_eq!(parse_shader_opt(Some(&hex_over_u128)), 0);
    }

    #[test]
    fn loop_limit_accepts_uppercase_hex_and_clamps_overflow_to_u32_max() {
        for value in ["16", "+16", "0x10", "0X10", "+0x10", "+0X10"] {
            assert_eq!(parse_loop_limit(Some(value)), 16, "{value:?}");
        }
        assert_eq!(parse_loop_limit(Some("+0X1F")), 0x1F);
        assert_eq!(parse_loop_limit(Some("4294967295")), u32::MAX);
        assert_eq!(parse_loop_limit(Some("4294967296")), u32::MAX);
        assert_eq!(parse_loop_limit(Some("0x100000000")), u32::MAX);
        // Past `u128::MAX` (`2^128`): saturates, then clamps like any
        // other too-large value, instead of reading as the default.
        assert_eq!(
            parse_loop_limit(Some("340282366920938463463374607431768211456")),
            u32::MAX
        );
        let hex_over_u128 = format!("0x1{}", "0".repeat(32));
        assert_eq!(parse_loop_limit(Some(&hex_over_u128)), u32::MAX);
        assert_eq!(parse_loop_limit(Some("0")), DEFAULT_LOOP_LIMIT);
        assert_eq!(parse_loop_limit(None), DEFAULT_LOOP_LIMIT);
        assert_eq!(parse_loop_limit(Some("junk")), DEFAULT_LOOP_LIMIT);
    }
}
/// The digest D3D12 checks in a DXBC container's header (bytes 4..20): the
/// hash of the container's bytes from 20 on, as translations carry it
/// (`container::hash`). For containers made elsewhere (shader replacement).
pub fn container_digest(container: &[u8]) -> [u8; 16] {
    container::hash(container.get(20..).unwrap_or_default())
}

/// A translated shader and what the host binds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: HwStage,
    /// The DXIL container, hashed as D3D12 expects.
    pub dxil: Vec<u8>,
    /// The user-data dwords the shader reads.
    pub user_data: Vec<UserData>,
    /// Immediate samplers: the four sampler words of `s<n>`.
    pub samplers: Vec<[u32; 4]>,
    /// The same samplers decoded, `s<n>` at position n: the static sampler
    /// descriptions the host's root signature declares.
    pub static_samplers: Vec<StaticSampler>,
    /// Root CBVs the shader reads: root parameter indices, each bound as
    /// `b<index>` in [`ROOT_CBV_SPACE`].
    pub root_cbvs: Vec<u8>,
    /// Root SRVs (raw buffers) the shader reads: `t<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_srvs: Vec<u8>,
    /// Root UAVs (raw buffers) the shader reads or writes: `u<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_uavs: Vec<u8>,
    /// Heap descriptors that can be selected from root state at bind time.
    pub root_indexed_views: Vec<crate::resource::RootIndexedView>,
    /// Table descriptors (root parameter, dword in the table), in order,
    /// whose buffer the shader moves sixteen bits a channel through as
    /// unsigned integers, through an unsigned handle: every access through
    /// the place is a d16
    /// typed access (`buffer_load_format_d16_*`, `buffer_store_format_d16_*`)
    /// or a format load whose result the code reads only as halves, and the
    /// program picks nothing from that table at run time. On the console
    /// those 16 bits move as they are through a 16-bit integer view (the
    /// title's `R16G16B16A16_UINT` and `R16_UINT` buffers) and a 16-bit
    /// float one alike; an unsigned view carries them unchanged, and the
    /// host shows a 16-bit float or signed buffer view at these places as
    /// the unsigned format of the same layout.
    pub half_views: Vec<(u8, u32)>,
    /// The accesses lowered so, for the log.
    pub half_accesses: u32,
    /// A console wave64 compute program run as two host waves of 32 that meet at a group
    /// barrier around its LDS accesses (`lower::Lower::split_lds`): the meetings made, and
    /// those left out where no LDS write can lie since the halves last met
    /// (`lower::lds_left_out`). Zero for every other program.
    pub lds_meetings: [u32; 2],
    /// The tables' constant views the program reads, each one it loads from
    /// a fixed place in a table ([`SLOT_TABLES`]): root parameter, dword of
    /// the view in its table, the end of the bytes it reads there at
    /// offsets fixed in its code, and the number of its reads at offsets
    /// the code computes. For the host's diagnostics: the reads past a
    /// view's size.
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    /// The table entries (root parameter, entry) whose dword the program
    /// takes as a view's heap slot alone: it reads the view's descriptor as
    /// numbers (its size), or reads or writes the view through a handle that
    /// is no raw shader view's. With
    /// [`EVERY_ENTRY`] for the entry: any entry of the table (it reaches
    /// the table for such a use at a place its code does not fix). At
    /// every other entry the host may name a buffer view's bytes where they
    /// lie in place of a view ([`BYTES_IN_HEAP`]): the program makes only
    /// raw handles of it, which take the dword either way, or none.
    pub slot_views: Vec<(u8, u32)>,
    /// Whether `t<SLOT_TABLES>` table words carry 2-bit packed raw-view shifts
    /// in bits `28..29` (`XIAOHU_DIRECT_BINDINGS` Phase A).
    pub packed_shifts: bool,
    /// Table-bound constant buffers promoted to native root CBVs in
    /// [`PROMOTED_SPACE`] (`b<reg>, space 2`).
    pub promoted_cbvs: Vec<PromotedCbv>,
    /// Table-bound SRVs (textures and raw buffers) promoted to 1-descriptor
    /// root descriptor tables in [`PROMOTED_SPACE`] (`t<reg>, space 2`).
    pub promoted_srvs: Vec<PromotedSrv>,
}

/// The entry of [`HostShader::slot_views`] that stands for every entry of
/// its table.
pub const EVERY_ENTRY: u32 = u32::MAX;

impl HostShader {
    /// Size of the user-data buffer the shader declares, in dwords (a
    /// multiple of 4; 0 when it reads none). Root constants must cover it.
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .map(|u| u.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }
}

/// One dword of user data and the root parameter that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    /// Dword in the user-data buffer: the console's user-data index, or under
    /// `XIAOHU_USER_DATA_DENSE` its place in the order the program first reads them.
    pub index: u32,
    /// Root parameter index in the title's root signature.
    pub slot: u8,
    /// `Constants` or `Table` (see the module notes for the value).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
}

/// Translates the vertex, pixel, compute or mesh program of a console
/// shader container.
pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    let first = translate_for_host(container);
    // On AMD hosts whose widest waves are 64 lanes, RDNA also runs 32-lane waves:
    // a compute program that does not translate for 64 lanes is tried once more
    // with the 32-lane forms when `amd_wave32_fallback` is enabled.
    if matches!(first, Err(ShaderError::Unsupported { .. }))
        && amd_wave32_fallback()
        && lower::host_runs_wave64()
        && !host_uses_wave32()
        && let Ok(shader) = lower::with_forced_wave32(|| translate_for_host(container))
    {
        return Ok(shader);
    }
    first
}

/// [`translate`] using the active host's wave size (or forced 32-lane forms).
fn translate_for_host(container: &[u8]) -> Result<HostShader, ShaderError> {
    let _zone = xiaohu_tracy::zone!("shader: translate");
    let c = Container::parse(container)?;
    let native = translated_program(&c)?;
    let p = crate::spill::build(&native)?;
    // Host ray queries in place of listed structure walks ([`sites`]); as before if that
    // form does not translate.
    if let Some(q) = sites::substituted(&c, &native, &p) {
        match translate_built(&c, &native, &q) {
            Ok(shader) => return Ok(shader),
            Err(e) => sites::note(by_hash::hash(&c), &format!("translated with its walks: {e}")),
        }
    }
    translate_built(&c, &native, &p)
}

/// [`translate`] of a pixel program's container, as the variant that takes the
/// quad sample mask: the program begins by killing every pixel whose bit of the
/// [`USER_QUAD_MASK`] dword is clear, and is depth-tested after it runs
/// (`lower::with_quad_mask`). Programs of other stages translate as by [`translate`].
pub fn translate_quad_masked(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_quad_mask(|| translate(container))
}

/// [`translate`] of a compute program's container with the given
/// `(root_slot, dword, value)` root constants folded as compile-time immediates
/// so constant branches, dead arms, and folded user-data reads disappear.
///
/// Empty `assumptions` or non-compute containers translate identically to
/// [`translate`].
pub fn translate_assuming(
    container: &[u8],
    assumptions: &[(u8, u32, u32)],
) -> Result<HostShader, ShaderError> {
    if assumptions.is_empty() {
        return translate(container);
    }
    lower::with_assumed_root_constants(assumptions, || translate(container))
}

/// Translates `container` (normal or `quad`-masked) with direct-binding
/// promotion disabled (`DirectBindings::Off`), used as the unpromoted ("lean")
/// fallback when a combined multi-stage pipeline would exceed D3D12's 64-DWORD
/// root-signature limit.
pub fn translate_lean(container: &[u8], quad: bool) -> Result<HostShader, ShaderError> {
    with_direct_bindings(DirectBindings::Off, || {
        if quad {
            translate_quad_masked(container)
        } else {
            translate(container)
        }
    })
}

#[cfg(test)]
thread_local! {
    static TEST_QUAD_MASK_ZERO: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

static QUAD_MASK_ZERO_BUILT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Opt-in (`XIAOHU_QUAD_MASK_ZERO=1`, alias `VICTORY_QUAD_MASK_ZERO`, default OFF):
/// adds the host `USER_ZERO` dword to the generated quad-mask pixel shader's CBV
/// row load on NVIDIA so the driver cannot fold row 0 at compile time.
pub fn quad_mask_zero() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_QUAD_MASK_ZERO.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_QUAD_MASK_ZERO", "VICTORY_QUAD_MASK_ZERO")
            .unwrap_or(false)
    })
}

/// Number of generated quad-mask pixel shaders built with dynamic `USER_ZERO` row indirection.
pub fn quad_mask_zero_count() -> u64 {
    QUAD_MASK_ZERO_BUILT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The pixel stage of the quad mask variant of a pipeline that has none (depth or
/// stencil only): it reads the position the first stage writes (`first`, its
/// translation's container, at the same row of its signature), kills the pixels
/// whose bit of the [`USER_QUAD_MASK`] dword is clear and writes no target.
pub fn quad_mask_ps(first: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(first)?;
    let outputs = match c.part(FourCC::OSG1) {
        Some(part) => signature(part.data)?,
        None => Vec::new(),
    };
    let mut position = outputs
        .into_iter()
        .find(|e| e.kind == 3)
        .ok_or(ShaderError::Malformed("a first stage that writes no position"))?;
    position.interp = 4;
    position.usage = 0;
    let mut s = shader::Shader::new(true);
    s.inputs = vec![position];
    let b = s.entry;
    let h = s.user_data_handle();
    let zeroed = quad_mask_zero() && lower::user_zero_wanted(HwStage::Ps);
    s.user_data = 1 + u32::from(zeroed);
    let row = s.m.i32(0);
    let mut r = s.op(b, "cbufferLoadLegacy.i32", bitcode::Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
    if zeroed {
        QUAD_MASK_ZERO_BUILT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let zero = s.m.extract(b, r, 1);
        let dyn_row = s.m.bin(b, bitcode::Bin::Add, row, zero);
        r = s.op(b, "cbufferLoadLegacy.i32", bitcode::Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, dyn_row]);
    }
    let mask = s.m.extract(b, r, 0);
    s.kill_by_quad_mask(b, 0, mask);
    s.m.terminate(b, bitcode::Term::Ret);
    let mut user_data = vec![UserData { index: 0, slot: 0, root: RootType::Other(USER_QUAD_MASK), dword: 0 }];
    if zeroed {
        user_data.push(UserData { index: 1, slot: 0, root: RootType::Other(USER_ZERO), dword: 0 });
    }
    Ok(HostShader {
        stage: HwStage::Ps,
        dxil: s.finish(),
        user_data,
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        lds_meetings: [0; 2],
        packed_shifts: false,
        promoted_cbvs: Vec::new(),
        promoted_srvs: Vec::new(),
    })
}

/// The program of `c` that [`translate`] translates: its vertex, pixel, compute or mesh
/// program.
fn translated_program(c: &Container) -> Result<NativeProgram, ShaderError> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    crate::native_programs(dxil.data)?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "a container without a vertex, pixel, compute or mesh program",
        })
}

/// Whether [`translate`] of `container` can differ between builds with and without the
/// `diagnostics` feature: in a diagnostics build, for a program with a site with a candidate body
/// in [`sites`]' table, which such a build counts ([`sites::counted`], for no other program).
/// The translation reads the feature nowhere else but in [`loop_limit`], whose value is a setting
/// of its own. The shader cache keys on it.
pub fn differs_by_diagnostics(container: &[u8]) -> bool {
    sites::counted() && Container::parse(container).is_ok_and(|c| sites::has_bodies(by_hash::hash(&c)))
}

/// [`translate`] of the program built. A pixel program whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]) and does not translate so is translated with them
/// leaving at the kill ([`structure::without_live_quads`]), as before they went on.
fn translate_built(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    FELL_BACK.with(|f| f.set(None));
    if native.stage != HwStage::Ps {
        // Whole-quad mode is a pixel program's: no other stage has a kill that goes on.
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    if no_live_quads_takes(c) && !structure::live_quad_sources(p).is_empty() {
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    match translate_structured(c, native, p) {
        Err(e) if !structure::live_quad_sources(p).is_empty() => {
            FELL_BACK.with(|f| f.set(Some(e)));
            structure::without_live_quads(|| translate_structured(c, native, p))
        }
        r => r,
    }
}

thread_local! {
    /// Why the last [`translate_built`] on this thread left its killed lanes leaving at the
    /// kill, if it did ([`live_quads_fell_back`]).
    static FELL_BACK: std::cell::Cell<Option<ShaderError>> = const { std::cell::Cell::new(None) };
}

/// Whether the last translation on this thread fell back to killed lanes leaving at the kill,
/// with the error of the attempt that had them go on; taken once.
pub fn live_quads_fell_back() -> Option<ShaderError> {
    FELL_BACK.take()
}

/// The kills of the last emission on this thread ([`emit`]) whose branch a lane takes by its
/// quad ([`structure::live_quad_sources`]): those where a quad with no live lane leaves, and
/// those where every lane goes on (the kill sits where a quad's lanes may be apart).
pub fn live_quads_lowered() -> [u32; 2] {
    lower::take_live_quads()
}

/// The kills of `container`'s pixel program whose killed lanes go on with their quad
/// ([`structure::live_quad_sources`]): mask operations whose result an `s_wqm` reads and whose
/// SCC a branch reads. Zero for any other program, and for one that does not build.
pub fn live_quad_kills(container: &[u8]) -> usize {
    let Ok(c) = Container::parse(container) else { return 0 };
    let Ok(native) = translated_program(&c) else { return 0 };
    if native.stage != HwStage::Ps {
        return 0;
    }
    let Ok(p) = crate::spill::build(&native) else { return 0 };
    let sources = structure::live_quad_sources(&p);
    let read: std::collections::HashSet<_> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.name().starts_with("s_cbranch_scc"))
        .filter_map(|i| i.read(ir::Reg::Scc))
        .collect();
    p.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.write(ir::Reg::Scc).is_some_and(|s| read.contains(&s)))
        .filter(|i| i.writes.iter().any(|&(r, v)| matches!(r, ir::Reg::S(_)) && sources.contains(&v)))
        .count()
}

/// The instructions of `container`'s program that read other lanes as the console's lanes:
/// [pixel reads within a quad, compute samples with implicit derivatives, `ds_bpermute_b32` in a
/// compute wave of 64] ([`lower::lane_reads`]). Zeros for a program that does not build.
pub fn lane_reads(container: &[u8]) -> [usize; 3] {
    let Ok(c) = Container::parse(container) else { return [0; 3] };
    let Ok(native) = translated_program(&c) else { return [0; 3] };
    let Ok(p) = crate::spill::build(&native) else { return [0; 3] };
    lower::lane_reads(&p, native.stage, native.wave64)
}

/// [`translate_built`] of one structurisation.
fn translate_structured(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    // Structurisation first: tracing per-lane descriptors needs it (its
    // failure is reported after the earlier stages').
    let st = structure::structure(p);
    let res = resource::track(p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(p, native)?;
    let st = st?;
    emit(c, native, p, &st, &io, &res)
}

/// Emits a program whose earlier stages already ran.
pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let _zone = xiaohu_tracy::zone!("shader: emit");
    let _occlusion = lower::intersect::with_program(c.raw);
    let run = || {
        let rewritten = (native.stage == HwStage::Cs)
            .then(|| ir::reconverge_entry_barrier(p))
            .flatten()
            .and_then(|program| {
                // Splitting a scalar assignment and its use at the barrier hides
                // the original join. Test the same EXEC wave-wide on both sides
                // of the meeting, which every thread reaches unconditionally.
                let structured = if lower::escaping_execz_branches(p, st).contains(&0) {
                    let ir::Exit::Branch { taken: meeting, .. } = program.blocks[0].exit else { return None };
                    structure::structure_wide(&program, &[0, meeting].into_iter().collect()).ok()?
                } else {
                    structure::structure(&program).ok()?
                };
                let tracked = resource::track(&program, &native.layout, native.stage, Some(&structured)).ok()?;
                let raised = io::raise(&program, native).ok()?;
                Some((program, structured, raised, tracked))
            });
        let (p, st, io, res) = match rewritten.as_ref() {
            Some((program, structured, raised, tracked)) => (program, structured, raised, tracked),
            None => (p, st, io, res),
        };
        let try_mask = || match emit_forms(c, native, p, st, io, res) {
            // A scalar bit operation on a joined mask/number read as data: once more
            // evaluating the bit operation on the numbers ([`lower::with_mask_ops_on_numbers`]).
            Err(ShaderError::Unsupported { what, .. }) if what == lower::MASK_ELSEWHERE => {
                lower::with_mask_ops_on_numbers(|| emit_forms(c, native, p, st, io, res))
            }
            r => r,
        };
        match try_mask() {
            // A descriptor only measured (or an RT-off heap structure view): once more with
            // measured descriptors enabled ([`lower::with_measured_descriptors`]), chaining
            // `with_mask_ops_on_numbers` if the retried pass then hits `MASK_ELSEWHERE`.
            Err(ShaderError::Unsupported { what, .. }) if what == lower::ONLY_DATA => {
                lower::with_measured_descriptors(try_mask)
            }
            r => r,
        }
    };
    // Programs named in `by_hash::STRIPPED_GONE` run directly with `with_gone(true)`
    // so stripped early-outs / skips keep their marks and never walk scalar code or
    // loops with an empty EXEC mask. Other programs try `with_gone(false)` first and
    // fall back to `with_gone(true)` on error.
    let run_all = || {
        if by_hash::stripped_gone(c) {
            ir::with_gone(true, run)
        } else {
            match ir::with_gone(false, run) {
                Ok(res) => Ok(res),
                Err(_) => ir::with_gone(true, run),
            }
        }
    };
    let first = run_all();
    // On a 32-lane host, if a console wave64 compute program STILL remains at
    // `WaveSize(64)` (or failed because cross-lane code sits where not every lane
    // runs), retry once disabling ONLY the cautious `reads_lanes && any_cycle`
    // stall guard in `ir::without_skips` (keeping the strict `decided_cycle` guard
    // and all `split_lds` barriers intact), and accept the retried result ONLY if
    // it came down to 32 lanes. Any shader that already compiled at Wave32 takes
    // the exact unchanged path above.
    let still_wave64 = match &first {
        Ok((_, Some(64))) => true,
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        _ => false,
    };
    if still_wave64 && native.stage == HwStage::Cs && native.wave64 && host_uses_wave32() {
        let retry = ir::with_stall_guard_off(run_all);
        if let Ok((shader, wave)) = retry
            && wave != Some(64)
        {
            return Ok(shader);
        }
    }
    first.map(|(shader, _)| shader)
}

/// [`emit`]: the forms tried, returning the emitted shader and its required host wave size.
fn emit_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    // (what an earlier program's lowering on this thread left behind)
    lower::take_needs();
    lower::take_live_quads();
    lower::take_loop_barriers();
    // the rules of this one program, for every form of it tried below
    let hash = by_hash::hash(c);
    let _rules = by_hash::enter(by_hash::rules(c));
    let _hash = by_hash::enter_hash(hash);
    // and its lowering details by its own hash ([`by_hash::Lowering`])
    let _lowering = by_hash::enter_lowering(by_hash::lowering(c));
    let mark = LOOP_BARRIER_FORMS.with_borrow(Vec::len);
    let atomic_mark = SPLIT_LDS_ATOMIC_FORMS.with_borrow(Vec::len);
    let chosen = forms(c, native, p, st, io, res);
    // A group of one console wave runs as the console runs it, with two console lanes to a host
    // thread ([`lane_pairs`]), when the form chosen kept group barriers in a loop each lane
    // leaves on its own ([`LOOP_BARRIER_FORMS`]), or multiple returning LDS counter atomics across
    // split host waves ([`SPLIT_LDS_ATOMIC_FORMS`]). A form that was tried and dropped does not
    // count.
    // CS_Tiling_Generate_Opaque (2cc4c197ee29e291) has such a form, and the form it keeps has
    // no such loop.
    let kept_loop = matches!(&chosen, Ok((shader, _))
        if LOOP_BARRIER_FORMS.with_borrow(|forms| forms[mark..].contains(&shader.dxil)));
    let kept_atomics = matches!(&chosen, Ok((shader, _))
        if SPLIT_LDS_ATOMIC_FORMS.with_borrow(|forms| forms[atomic_mark..].contains(&shader.dxil)));
    let one_wave = one_console_wave(native);
    let paired = ((kept_loop || kept_atomics) && one_wave).then(|| {
        lane_pairs(c, native, p, st.wide.is_empty().then_some(st), Some(io))
            .map(|(shader, wave, _)| (shader, wave))
    });
    LOOP_BARRIER_FORMS.with_borrow_mut(|forms| forms.truncate(mark));
    SPLIT_LDS_ATOMIC_FORMS.with_borrow_mut(|forms| forms.truncate(atomic_mark));
    if !one_wave {
        return chosen;
    }
    if kept_loop {
        paired_or_refused(chosen, paired, hash, lower::host_max_wave_is_32())
    } else if kept_atomics {
        paired_or_fallback(chosen, paired, hash, lower::host_max_wave_is_32())
    } else {
        chosen
    }
}

/// What [`emit_forms`] returns for `chosen` when `split_lds_atomics` triggered `lane_pairs`.
/// A split-LDS form with multiple returning counters is unsafe on a 32-lane host if pairing is
/// refused, so refuse that shader instead of silently emitting the known-racy form. Preserve
/// [`lower::ONLY_DATA`] so [`emit_hashed`] can retry once with measured descriptors.
fn paired_or_fallback(
    chosen: Result<(HostShader, Option<u32>), ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    hash: u64,
    host_wave32: bool,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let data_refusal = paired.as_ref().and_then(lane_pair_data_refusal);
    let why = match paired {
        None if !host_wave32 => return chosen,
        None => "lane-pair translation was not attempted".to_owned(),
        Some(Ok((shader, wave))) if wave != Some(64) => return Ok((shader, wave)),
        Some(_) if !host_wave32 => return chosen,
        Some(Ok(_)) => "the paired form asks for 64-lane waves".to_owned(),
        Some(Err(error)) => error.to_string(),
    };
    settled(
        Err(ShaderError::Unsupported {
            offset: 0,
            what: kept_text(format!(
                "program {hash:016x}: a group of one console wave with multiple returning LDS counter atomics across split host waves; lane pairs refused: {why}"
            )),
        }),
        data_refusal,
    )
}

/// What [`emit_forms`] returns for the form it chose (`chosen`), given `paired`: the program as lane
/// pairs ([`lane_pairs`]), tried only when the chosen form runs a group of one console wave as
/// two host waves of 32 lanes with group barriers in a loop each lane leaves on its own. Without
/// it, the chosen form. With it, the paired form, or, where the pairing is refused, an
/// [`ShaderError::Unsupported`] naming the program (`hash`, [`by_hash::hash`]) and both
/// causes: the chosen form's two host waves pass those barriers a different number of times,
/// and can wait for each other for good. A paired form that asks for 64-lane waves counts as a
/// refusal: it is no single 32-lane host wave. Where the host itself runs waves of 32
/// (`host_wave32`, [`lower::host_max_wave_is_32`]) that is the whole rule. On a host of 64-lane
/// waves, which retries a program that fails at 64 lanes with the forms for 32, a pairing that
/// succeeds still gives the paired form, and a refusal falls back to the chosen form rather
/// than failing the retry.
fn paired_or_refused(
    chosen: Result<(HostShader, Option<u32>), ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    hash: u64,
    host_wave32: bool,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    // `emit` retries ONLY_DATA with measured descriptors. Preserve the lane-pair
    // refusal and its original offset instead of wrapping it in the generic barrier refusal.
    let data_refusal = paired.as_ref().and_then(lane_pair_data_refusal);
    let why = match paired {
        None => return chosen,
        Some(Ok((shader, wave))) if wave != Some(64) => return Ok((shader, wave)),
        // A 64-lane host falls back to the original 32-lane form when pairing is refused.
        Some(_) if !host_wave32 => return chosen,
        Some(Ok(_)) => "the paired form asks for 64-lane waves".to_owned(),
        Some(Err(ShaderError::Unsupported { what, .. })) => what.to_owned(),
        Some(Err(e)) => e.to_string(),
    };
    settled(
        Err(ShaderError::Unsupported {
            offset: 0,
            what: kept_text(format!(
                "program {hash:016x}: a group barrier in a loop each lane leaves on its own, in a group of one \
                 console wave run as two 32-lane host waves; lane pairs refused: {why}"
            )),
        }),
        data_refusal,
    )
}

/// `text` as the `&'static str` a [`ShaderError`] holds: each distinct text is allocated once
/// and kept for the life of the process (one per program [`paired_or_refused`] refuses).
fn kept_text(text: String) -> &'static str {
    static KEPT: std::sync::Mutex<std::collections::BTreeSet<&'static str>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&known) = kept.get(text.as_str()) {
        return known;
    }
    let new: &'static str = Box::leak(text.into_boxed_str());
    kept.insert(new);
    new
}

/// Whether `native` is a compute program whose thread group is one console wave of 64 lanes:
/// what [`emit_forms`] may take as lane pairs once it has lowered the program. Its translation
/// then depends on `bitcode/pairs.rs` too, which [`by_hash::rules_for`] keys for such a program
/// with a loop.
pub(super) fn one_console_wave(native: &NativeProgram) -> bool {
    native.wave64
        && matches!(native.io,
            crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64)
}

thread_local! {
    /// The DXIL of each form that [`emit_program`] lowered on this thread with group barriers
    /// kept in a loop each lane leaves on its own ([`lower::take_loop_barriers`]). [`emit_forms`]
    /// looks for the form it chose here.
    static LOOP_BARRIER_FORMS: std::cell::RefCell<Vec<Vec<u8>>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The DXIL of each form that [`emit_program`] lowered on this thread with multiple
    /// returning LDS counter atomics across split host waves.
    static SPLIT_LDS_ATOMIC_FORMS: std::cell::RefCell<Vec<Vec<u8>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// [`emit_forms`] under the program's rules: each form in its turn.
fn forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    if let crate::native::StageIo::Cs(compute) = native.io {
        let mut wide = lower::escaping_execz_branches(p, st);
        wide.extend(st.wide.iter().copied());
        if !wide.is_empty() {
            if compute.threads.iter().product::<u32>() > (if native.wave64 { 64 } else { 32 })
                && lower::unsafe_scalar_widening(p, &wide)
            {
                return Err(ShaderError::Unsupported { offset: 0, what: "a wave-wide EXECZ branch can bypass a group barrier" });
            }
            if native.wave64 && host_uses_wave32() && compute.threads.iter().product::<u32>() > 64
                && wide.iter().any(|&block| block != 0)
                && lower::branch_regions(st, true).is_none_or(|regions| regions.iter().any(|(_, region)| wide.iter().any(|&block| region[block]))) {
                return Err(ShaderError::Unsupported { offset: 0, what: "a split-wave scalar vote without group convergence" });
            }
            let exact = structure::structure_wide(p, &wide)?;
            let tracked = resource::track(p, &native.layout, native.stage, Some(&exact))?;
            #[cfg(test)]
            WIDENED.set(wide.len());
            return emit_program(c, native, p, &exact, io, &tracked).map(|(shader, wave, _)| (shader, wave));
        }
    }
    // A program named in [`by_hash`]: each host wave as a wave of its own, where its wave-wide
    // values are the allocation idiom's ([`lower::wave_local`]), before the form that has the
    // two host waves exchange them.
    if by_hash::rule(c) == Some(by_hash::Rule::LocalWaves)
        && native.stage == HwStage::Cs
        && native.wave64
        && host_uses_wave32()
        && lower::wave_local(p, st).is_ok()
    {
        let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
        if matches!(&local, Ok((_, wave, _)) if *wave != Some(64)) {
            return local.map(|(shader, wave, _)| (shader, wave));
        }
    }
    lower::take_needs();
    let original = emit_program(c, native, p, st, io, res);
    let original_needs = lower::take_needs();
    if native.stage == HwStage::Cs
        && matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::IEEE_WAVE)
    {
        // A host lane cannot have its own MODE bit. Start from the original program and
        // widen all its lane branches, including those choosing an SGPR written to MODE.
        let wide: Vec<_> = lower::ieee_lane_branches(st).collect();
        if !wide.is_empty() && wide.iter().all(|&b| st.wave_any[b].is_some()) {
            let (shader, wave, _) = widen_with_seed(c, native, p, Some((st, io, res)), false, false, wide)?;
            if !(native.wave64 && host_uses_wave32() && wave == Some(64)) {
                return Ok((shader, wave));
            }
        }
        return original.map(|(shader, wave, _)| (shader, wave));
    }
    // On AMD 64-lane hosts, a console wave64 compute program refused where not
    // every lane runs tries once more without its early-outs and skips before
    // falling back to 32-lane forms.
    if amd_wave32_fallback()
        && !host_uses_wave32()
        && native.stage == HwStage::Cs
        && native.wave64
        && matches!(&original, Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what))
    {
        for form in [
            ir::without_early_outs(p),
            ir::without_skips(p, false),
            ir::without_skips(p, true),
        ] {
            let Some(p) = form else { continue };
            let Ok(st) = structure::structure(&p) else { continue };
            let Ok(io) = io::raise(&p, native) else { continue };
            let Ok(res) = resource::track(&p, &native.layout, native.stage, Some(&st)) else {
                continue;
            };
            let again = emit_program(c, native, &p, &st, &io, &res);
            if let Ok((shader, wave, _)) = again {
                return Ok((shader, wave));
            }
        }
    }
    // A console wave64 compute program on a host of 32-lane waves that
    // still needs 64 lanes, or whose cross-lane code sits where not every
    // lane runs: once more with its early-outs left out
    // ([`ir::without_early_outs`]), which is what usually keeps the whole
    // body from being a block every lane runs.
    let stuck = match &original {
        Ok((_, wave, _)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    // (a mask with lanes elsewhere is only helped by the exact forms: not by each half-wave
    // on its own)
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    // A lane-pair refusal that names a descriptor only measured (`lower::ONLY_DATA`): [`emit`]
    // retries on that refusal alone, so it must reach the program's final result rather than be
    // dropped here when the paired form does not take the program at 32 lanes.
    let mut paired_err: Option<(usize, &'static str)> = None;
    if stuck && native.stage == HwStage::Cs && native.wave64 && host_uses_wave32() {
        let done = |r: &Result<(HostShader, Option<u32>, Vec<usize>), ShaderError>| {
            matches!(r, Ok((_, wave, _)) if *wave != Some(64))
        };
        // A program named in [`by_hash`]: as the console runs it, two console lanes to a
        // host thread ([`lane_pairs`]).
        if by_hash::rule(c) == Some(by_hash::Rule::LanePairs) {
            let paired = lane_pairs(c, native, p, st.wide.is_empty().then_some(st), Some(io));
            if done(&paired) {
                return paired.map(|(shader, wave, _)| (shader, wave));
            }
            paired_err = lane_pair_data_refusal(&paired);
        }
        // Each host wave as a wave of its own (`lower::with_local_waves`),
        // for programs still stopped where not every lane runs. Where the
        // wave operations are the allocation idiom ([`lower::wave_local`])
        // that is exact. Other programs are taken the same way last of all,
        // each half-wave giving its own results (approximate: a tile-wide
        // result becomes two half-tile ones).
        let idiom = |p: &ir::Program, st: &structure::Structured| lower::wave_local(p, st).is_ok();
        // The program in two other forms: without its early-outs, and
        // without any branch that only skips code no lane is left for.
        // Built lazily so `forms[1]` is skipped when `forms[0]` succeeds,
        // and `deep` is reused between the exact pass and the final fallback.
        type Form = (ir::Program, structure::Structured, io::Io, resource::Resources);
        let form = |p: Option<ir::Program>| -> Option<Form> {
            p.and_then(|p| {
                let st = structure::structure(&p).ok()?;
                let io = io::raise(&p, native).ok()?;
                let res = resource::track(&p, &native.layout, native.stage, Some(&st)).ok()?;
                Some((p, st, io, res))
            })
        };
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen_with`]), and the two host
        // waves exchange there.
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWide) {
            let pre = st.wide.is_empty().then_some((st, io, res));
            let again = widen_with(c, native, p, pre, false, false);
            if done(&again) {
                return again.map(|(shader, wave, _)| (shader, wave));
            }
        }
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen_with`]), the two host
        // waves exchange there, and first-lane reads of values made of scalars need no exchange
        // ([`lower::with_made`]).
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWideMade) {
            let pre = st.wide.is_empty().then_some((st, io, res));
            let again = lower::with_made(|| widen_with(c, native, p, pre, false, false));
            if done(&again) {
                return again.map(|(shader, wave, _)| (shader, wave));
            }
        }
        let form0: std::cell::OnceCell<Option<Form>> = std::cell::OnceCell::new();
        let form1: std::cell::OnceCell<Option<Form>> = std::cell::OnceCell::new();
        let deep_cell: std::cell::OnceCell<Option<Form>> = std::cell::OnceCell::new();
        let get_form = |idx: usize| -> Option<&Form> {
            match idx {
                0 => form0.get_or_init(|| form(ir::without_early_outs(p))).as_ref(),
                _ => form1.get_or_init(|| form(ir::without_skips(p, false))).as_ref(),
            }
        };
        let get_deep = || -> Option<&Form> {
            deep_cell.get_or_init(|| form(ir::without_skips(p, true))).as_ref()
        };
        for idx in 0..2 {
            if let Some((p, st, io, res)) = get_form(idx) {
                let again = emit_program(c, native, p, st, io, res);
                if done(&again) {
                    return again.map(|(shader, wave, _)| (shader, wave));
                }
            }
        }
        // exact first: each host wave on its own where that is exact (the idiom, every
        // form; no barriers), then the other exact forms; then approximate
        for exact in [true, false] {
            if !exact {
                // Before anything approximate, the exact forms:
                // 1. Deep stripped form (`ir::without_skips(p, true)`) with cross-wave exchange.
                if let Some((p, st, io, res)) = get_deep() {
                    let again = emit_program(c, native, p, st, io, res);
                    if done(&again) {
                        return again.map(|(shader, wave, _)| (shader, wave));
                    }
                }
                // A program named in [`by_hash`]: as the console runs it. The branches around
                // its wave-wide values are taken by the whole console wave ([`widen_with`], on the
                // program as it is: no skip is left out, so a wave with no lane left for a
                // region stays out of it as on the console), and the two host waves exchange
                // those values there.
                if by_hash::rule(c) == Some(by_hash::Rule::ConsoleBranches) {
                    let pre = st.wide.is_empty().then_some((st, io, res));
                    let again = lower::with_console_branches(|| widen_with(c, native, p, pre, true, false));
                    if done(&again) {
                        return again.map(|(shader, wave, _)| (shader, wave));
                    }
                }
                // 2. Exact lane pairs (two console lanes per host thread, zero body barriers)
                //    for zero-LDS compute groups of whole 64-lane console waves.
                if matches!(
                    native.io,
                    crate::native::StageIo::Cs(cs)
                        if cs.lds_bytes() == 0 && cs.threads.iter().product::<u32>().is_multiple_of(64)
                ) {
                    let paired = lane_pairs(c, native, p, st.wide.is_empty().then_some(st), Some(io));
                    if done(&paired) {
                        return paired.map(|(shader, wave, _)| (shader, wave));
                    }
                }
                // 3. Single-wave groups (`group == 64`): unstripped wave-wide widening with
                //    `with_console_branches` + `with_made`, rejecting any shader whose
                //    barriers sit inside an unbounded widened or divergent loop.
                if matches!(
                    native.io,
                    crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64
                ) {
                    let pre = st.wide.is_empty().then_some((st, io, res));
                    let made = lower::with_console_branches(|| {
                        lower::with_made(|| widen_with(c, native, p, pre, true, true))
                    });
                    if done(&made) {
                        return made.map(|(shader, wave, _)| (shader, wave));
                    }
                    let widened =
                        lower::with_console_branches(|| widen_with(c, native, p, pre, true, true));
                    if done(&widened) {
                        return widened.map(|(shader, wave, _)| (shader, wave));
                    }
                }
            }
            if exact_only {
                continue;
            }
            // The program as it is before its other forms: a host wave on
            // its own may leave at an early-out as the console's wave does,
            // so nothing is gained by leaving the early-outs out, and
            // without them the lanes and groups the console drops after a
            // few loads walk every loop on whatever their records hold
            // (CS_Prop_BatchCull and CS_Tree_BatchCull: counts and offsets
            // read from the heap, in loops nested three deep).
            if idiom(p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                if done(&local) {
                    return local.map(|(shader, wave, _)| (shader, wave));
                }
            }
            for idx in 0..2 {
                if let Some((p, st, io, res)) = get_form(idx)
                    && idiom(p, st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        return local.map(|(shader, wave, _)| (shader, wave));
                    }
                }
            }
        }
        if !exact_only {
            // Last: every mask and lane read per host wave.
            for idx in 0..2 {
                if let Some((p, st, io, res)) = get_form(idx) {
                    let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        return local.map(|(shader, wave, _)| (shader, wave));
                    }
                }
            }
            let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
            if done(&local) {
                return local.map(|(shader, wave, _)| (shader, wave));
            }
        }
        // Last of all: the per-lane branches around the places still stopped taken as the
        // console takes them, by the whole wave at once ([`widen`]), at two group barriers per
        // such branch, for a program every other form left at 64 lanes.
        let deep = get_deep();
        let bases = [
            deep.map(|f| (&f.0, Some((&f.1, &f.2, &f.3)))),
            get_form(1).map(|f| (&f.0, Some((&f.1, &f.2, &f.3)))),
            get_form(0).map(|f| (&f.0, Some((&f.1, &f.2, &f.3)))),
            Some((p, st.wide.is_empty().then_some((st, io, res)))),
        ];
        if let Some((base, pre)) = bases.into_iter().flatten().next() {
            let again = widen_with(c, native, base, pre, false, false);
            if done(&again) {
                return again.map(|(shader, wave, _)| (shader, wave));
            }
        }
        // Do NOT force Wave64-only LDS shaders onto Wave32 by dropping intra-wave
        // `split_lds` barriers (`OWN_BARRIERS`): doing so lets host warps race on
        // shared memory and corrupts screen-space shadow & volumetric tile masks
        // (creating rectangular shadow blocks and white sky/ground squares).
    }
    // SCC of a mask operation joined with a scalar test behind a per-lane skip (the 32-lane
    // trace programs), or a scalar descriptor joined there (`lower::Lower::split_join`): right
    // once the wave takes that skip together ([`widen_seeded`]; the lowering has named the
    // skipped blocks).
    let mut deferred_split_joins = false;
    let original = match original {
        Err(ShaderError::Unsupported { offset, what })
            if native.stage == HwStage::Cs && what == lower::LANE_MASK =>
        {
            let again = widen_seeded(
                c,
                native,
                p,
                st,
                io,
                res,
                Err(ShaderError::Unsupported { offset, what }),
                &original_needs,
            );
            match again {
                Ok(_) => again,
                Err(ShaderError::Unsupported { what: w, .. })
                    if w != lower::LANE_MASK && !threading::constant_edges(p, st).is_empty() =>
                {
                    deferred_split_joins = true;
                    again
                }
                // (a descriptor joined after a per-lane skip: each lane's own, non-uniform,
                // rather than no translation)
                Err(_) => lower::with_split_joins(|| emit_program(c, native, p, st, io, res)),
            }
        }
        other => other,
    };
    let original = original.map(|(shader, wave, _)| (shader, wave));
    // Retry unsupported programs only. Threading can separate an unknown
    // register value from its apparent use on a mutually exclusive path.
    if !matches!(original, Err(ShaderError::Unsupported { .. })) {
        return settled(original, paired_err);
    }
    let edges = threading::constant_edges(p, st);
    if edges.is_empty() {
        return settled(original, paired_err);
    }
    let threaded = (|| -> Result<(HostShader, Option<u32>), ShaderError> {
        let tp = ir::thread_edges(p, &edges)?;
        let tst = structure::structure(&tp)?;
        let tio = io::raise(&tp, native)?;
        let tres = resource::track(&tp, &native.layout, native.stage, Some(&tst))?;
        lower::take_needs();
        let attempt = emit_program(c, native, &tp, &tst, &tio, &tres);
        let tneeds = lower::take_needs();
        let out = match attempt {
            // (a descriptor joined after a per-lane skip, as above: widened where possible in a
            // compute program, else each lane's own rather than no translation)
            Err(ShaderError::Unsupported { offset, what }) if what == lower::LANE_MASK => {
                if native.stage == HwStage::Cs {
                    widen_seeded(
                        c,
                        native,
                        &tp,
                        &tst,
                        &tio,
                        &tres,
                        Err(ShaderError::Unsupported { offset, what }),
                        &tneeds,
                    )
                    .or_else(|_| {
                        lower::with_split_joins(|| emit_program(c, native, &tp, &tst, &tio, &tres))
                    })
                } else {
                    lower::with_split_joins(|| emit_program(c, native, &tp, &tst, &tio, &tres))
                }
            }
            r => r,
        };
        out.map(|(shader, wave, _)| (shader, wave))
    })();
    if threaded.is_err() && deferred_split_joins {
        return settled(
            lower::with_split_joins(|| emit_program(c, native, p, st, io, res))
                .map(|(shader, wave, _)| (shader, wave)),
            paired_err,
        );
    }
    settled(threaded, paired_err)
}

#[cfg(test)]
thread_local! {
    /// How many branches the last [`widen`] on this thread took wave-wide, for tests.
    pub(super) static WIDENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many widened `emit_program` iterations the last [`widen`] on this thread ran, for tests.
    pub(super) static WIDEN_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Checks that no group barrier in `meets` (or widened branch in `more`) lies inside an
/// unsafe or unbounded widened loop: rejects irreducible loops, early exits inside a loop
/// holding barriers, non-together loop exits/back-edges, and widened back-edges/exits on
/// loops not proven bounded by [`counted::Counted`].
fn safe_single_wave_loops(
    p: &ir::Program,
    st: &structure::Structured,
    res: &resource::Resources,
    wide: &std::collections::HashSet<usize>,
    targets: &[usize],
    more: &[usize],
) -> bool {
    let n = p.blocks.len();
    let order = ir::reverse_postorder(&p.blocks);
    let mut rpo = vec![usize::MAX; n];
    for (i, &b) in order.iter().enumerate() {
        rpo[b] = i;
    }
    let mut succ = vec![Vec::new(); n];
    let mut pred = vec![Vec::new(); n];
    let mut back_edges = Vec::new();
    for (b, blk) in p.blocks.iter().enumerate() {
        if rpo[b] == usize::MAX {
            continue;
        }
        match blk.exit {
            ir::Exit::Jump(t) => {
                succ[b].push(t);
                pred[t].push(b);
                if rpo[t] <= rpo[b] {
                    back_edges.push((b, t));
                }
            }
            ir::Exit::Branch { taken, not_taken } => {
                succ[b].push(taken);
                succ[b].push(not_taken);
                pred[taken].push(b);
                pred[not_taken].push(b);
                if rpo[taken] <= rpo[b] {
                    back_edges.push((b, taken));
                }
                if rpo[not_taken] <= rpo[b] {
                    back_edges.push((b, not_taken));
                }
            }
            ir::Exit::End | ir::Exit::Indirect => {}
        }
    }
    if back_edges.is_empty() {
        return true;
    }
    let counted = counted::Counted::new(p);
    // Keep `alike` disabled by default (see `lower::branches_around_of`).
    let alike: Option<alike::Alike> = None;
    let _ = &res.waterfall.reads;
    let is_uniform_without_widen = |u: usize| -> bool {
        if wide.contains(&u) || more.contains(&u) {
            return false;
        }
        if let Some(al) = &alike {
            return al.together.get(u).copied().unwrap_or(false);
        }
        match st.exits[u] {
            structure::LaneExit::Jump(_) => true,
            structure::LaneExit::Branch { when, .. } => {
                st.wave_any[u].is_none()
                    && st
                        .bools
                        .support(when)
                        .iter()
                        .all(|a| matches!(a, structure::Atom::Uniform(_)))
            }
            structure::LaneExit::End | structure::LaneExit::Indirect => false,
        }
    };
    let mut in_loop = vec![false; n];
    let mut stack = Vec::new();
    for &(latch, header) in &back_edges {
        in_loop.fill(false);
        in_loop[header] = true;
        stack.clear();
        if !in_loop[latch] {
            in_loop[latch] = true;
            stack.push(latch);
        }
        while let Some(v) = stack.pop() {
            for &pr in &pred[v] {
                if !in_loop[pr] {
                    in_loop[pr] = true;
                    stack.push(pr);
                }
            }
        }
        // Reject widening any back-edge of an unbounded loop.
        let bounded = counted
            .passes(header, |q| rpo[q] != usize::MAX && rpo[header] <= rpo[q])
            .is_some();
        if !bounded
            && more.iter().any(|&b| {
                b == latch
                    || (in_loop[b]
                        && succ[b].iter().any(|&t| !in_loop[t] || rpo[t] <= rpo[b]))
            })
        {
            return false;
        }
        let touches = targets
            .iter()
            .chain(more.iter())
            .any(|&b| in_loop.get(b).copied().unwrap_or(false));
        if !touches {
            continue;
        }
        for u in 0..n {
            if !in_loop[u] {
                continue;
            }
            // No irreducible entry into a non-header block of a loop holding barriers.
            if u != header && pred[u].iter().any(|&pr| !in_loop[pr]) {
                return false;
            }
            // No early program end / indirect exit inside a loop holding barriers.
            if matches!(
                st.exits[u],
                structure::LaneExit::End | structure::LaneExit::Indirect
            ) {
                return false;
            }
            let exits_or_back = succ[u].iter().any(|&t| !in_loop[t] || rpo[t] <= rpo[u]);
            if exits_or_back {
                if is_uniform_without_widen(u) {
                    continue;
                }
                // Widened loop exits/back-edges are only permitted on proven-bounded loops.
                let is_widened = wide.contains(&u) || more.contains(&u);
                if !(is_widened && bounded) {
                    return false;
                }
            }
        }
    }
    true
}

/// The refusal text of [`BARRIER_IN_WIDE`].
const BARRIER_IN_WIDE_WHAT: &str =
    "a group barrier in a wave-wide branch in a thread group of several console waves";

/// What [`widen`] stops with for a group barrier in a widened branch's region in a thread group
/// of several console waves.
const BARRIER_IN_WIDE: ShaderError = ShaderError::Unsupported {
    offset: 0,
    what: BARRIER_IN_WIDE_WHAT,
};

/// Whether a group barrier (`s_barrier`) is in a widened branch's region or its loop header
/// reached again from that region. With an indirect exit, any group barrier is considered guarded.
fn barrier_in_wide(
    p: &ir::Program,
    st: &structure::Structured,
    wide: &std::collections::HashSet<usize>,
) -> bool {
    let barrier = |blk: &ir::Block| blk.insts.iter().any(|i| i.name() == "s_barrier");
    if wide.is_empty() || !p.blocks.iter().any(barrier) {
        return false;
    }
    let Some(regions) = lower::branch_regions(st, true) else {
        return true;
    };
    let can_reach = |starts: &[usize], target: usize| -> bool {
        let mut seen = vec![false; st.exits.len()];
        let mut stack = Vec::new();
        for &from in starts {
            match st.exits.get(from) {
                Some(&structure::LaneExit::Jump(t)) => stack.push(t),
                Some(&structure::LaneExit::Branch { taken, not_taken, .. }) => {
                    stack.push(taken);
                    stack.push(not_taken);
                }
                Some(&structure::LaneExit::Indirect) => return true,
                _ => {}
            }
        }
        while let Some(u) = stack.pop() {
            if u == target {
                return true;
            }
            if u >= seen.len() {
                return true;
            }
            if seen[u] {
                continue;
            }
            seen[u] = true;
            match st.exits[u] {
                structure::LaneExit::Jump(t) => stack.push(t),
                structure::LaneExit::Branch { taken, not_taken, .. } => {
                    stack.push(taken);
                    stack.push(not_taken);
                }
                structure::LaneExit::Indirect => return true,
                _ => {}
            }
        }
        false
    };
    regions.into_iter().filter(|(b, _)| wide.contains(b)).any(|(d, region)| {
        region
            .iter()
            .enumerate()
            .any(|(blk, &inside)| inside && p.blocks.get(blk).is_some_and(barrier))
            || (p.blocks.get(d).is_some_and(barrier)
                && (region.get(d).copied().unwrap_or(true) || {
                    let starts: Vec<usize> = (0..st.exits.len())
                        .filter(|&b| b == d || region.get(b).copied().unwrap_or(true))
                        .collect();
                    can_reach(&starts, d)
                }))
    })
}

/// `p` (a console wave64 compute program on a host of 32-lane waves) with the per-lane
/// branches around its cross-lane code taken wave-wide ([`structure::structure_wide`]): the
/// lowering names the blocks where the two host waves must meet and could not
/// (`lower::take_needs`), the branches whose regions hold them are widened, and so on until
/// it translates or a branch cannot be widened. Only where a thread group is one console
/// wave: with several, the waves of a group would decide differently and a barrier inside
/// such a branch would wait for threads that never come.
///
/// A program whose console waves are the host's (the first arm of [`widen_with`]) is taken
/// wave-wide in a group of several waves too: each wave then takes a widened branch on its
/// own, as the console's waves do, and nothing has the waves meet. That holds only while no
/// group barrier (`s_barrier`) stands in a widened branch's region or a loop header it can
/// reach again. A wave that skips the region or exits the loop could leave the others waiting.
/// Widening then stops with [`BARRIER_IN_WIDE`] and `emit_forms` tries the program's other forms.
///
/// `per_lane_resources`: the resources are tracked on the per-lane form of the program
/// instead of the widened one. A waterfall loop is proven on what a lane knows where it
/// enters the loop ([`resource::track`]); inside a widened branch a lane knows nothing of
/// its own EXEC bit, the proof fails, and the loop's first-lane read would be exchanged
/// between the host waves inside a loop each lane leaves on its own. The loop is the same
/// console code either way: a lane in EXEC is served on the pass that reads its own value,
/// and a lane outside EXEC (which the per-lane form does not bring there) has every
/// instruction of the loop masked off and leaves after one pass.
fn widen_can_run(native: &NativeProgram) -> Result<(), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        // (a program whose waves are the host's meets no one: no barrier, any group)
        crate::native::StageIo::Cs(_) if !(native.wave64 && host_uses_wave32()) => Ok(()),
        crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => Ok(()),
        _ => Err(NOT),
    }
}

/// [`widen`] seeded from an already-run per-lane attempt `(st, io, res)` that left `initial_needs`:
/// skips re-running the un-widened `wide = {}` iteration and reuses `io`.
#[allow(clippy::too_many_arguments)]
fn widen_seeded(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
    initial: Result<(HostShader, Option<u32>, Vec<usize>), ShaderError>,
    initial_needs: &[usize],
) -> Result<(HostShader, Option<u32>, Vec<usize>), ShaderError> {
    widen_can_run(native)?;
    if initial_needs.is_empty() {
        #[cfg(test)]
        {
            WIDENED.set(0);
            WIDEN_PASSES.set(0);
        }
        return initial;
    }
    let wide: std::collections::HashSet<usize> = lower::branches_around_of(p, st, res, initial_needs)
        .unwrap_or_default()
        .into_iter()
        .collect();
    if wide.is_empty() {
        #[cfg(test)]
        {
            WIDENED.set(0);
            WIDEN_PASSES.set(0);
        }
        return initial;
    }
    widen_loop(c, native, p, io, None, None, false, wide)
}

#[cfg(test)]
fn widen(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
    reject_unbounded_barriers: bool,
) -> Result<(HostShader, Option<u32>, Vec<usize>), ShaderError> {
    widen_with_seed(c, native, p, None, per_lane_resources, reject_unbounded_barriers, Vec::new())
}

/// [`widen`], with the branches of `initial_wide` wide from the first round on (stopping with
/// [`BARRIER_IN_WIDE`] on the first round too when one holds a group barrier in a group of
/// several console waves). `pre`: the caller's structure, IO and resources of `p`
/// (`structure(p)`, no branch wide), taken for the first round when it has none wide rather
/// than made again.
fn widen_with(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    pre: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
    per_lane_resources: bool,
    reject_unbounded_barriers: bool,
) -> Result<(HostShader, Option<u32>, Vec<usize>), ShaderError> {
    widen_with_seed(c, native, p, pre, per_lane_resources, reject_unbounded_barriers, Vec::new())
}

fn widen_with_seed(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    pre: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
    per_lane_resources: bool,
    reject_unbounded_barriers: bool,
    initial_wide: Vec<usize>,
) -> Result<(HostShader, Option<u32>, Vec<usize>), ShaderError> {
    widen_can_run(native)?;
    let io_owned;
    let io = match pre {
        Some((_, io, _)) => io,
        None => {
            io_owned = io::raise(p, native)?;
            &io_owned
        }
    };
    let per_lane_owned;
    let per_lane: Option<&resource::Resources> = if per_lane_resources {
        match pre {
            Some((_, _, res)) => Some(res),
            None => {
                let st = structure::structure(p)?;
                per_lane_owned = resource::track(p, &native.layout, native.stage, Some(&st))?;
                Some(&per_lane_owned)
            }
        }
    } else {
        None
    };
    let first = pre
        .filter(|_| !per_lane_resources && initial_wide.is_empty())
        .map(|(st, _, res)| (st, res));
    widen_loop(
        c,
        native,
        p,
        io,
        per_lane,
        first,
        reject_unbounded_barriers,
        initial_wide.into_iter().collect(),
    )
}

#[allow(clippy::too_many_arguments)]
fn widen_loop(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    io: &io::Io,
    per_lane: Option<&resource::Resources>,
    mut first: Option<(&structure::Structured, &resource::Resources)>,
    reject_unbounded_barriers: bool,
    mut wide: std::collections::HashSet<usize>,
) -> Result<(HostShader, Option<u32>, Vec<usize>), ShaderError> {
    const UNBOUNDED_LOOP_BARRIER: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "a group barrier inside an unbounded or divergent loop",
    };
    let several_waves = match native.io {
        crate::native::StageIo::Cs(cs) => {
            cs.threads.iter().product::<u32>() > if native.wave64 { 64 } else { 32 }
        }
        _ => false,
    };
    #[cfg(test)]
    let mut passes = 0usize;
    loop {
        #[cfg(test)]
        {
            passes += 1;
        }
        let (made_st, tracked);
        let (st, res) = match first.take() {
            Some(f) => f,
            None => {
                made_st = structure::structure_wide(p, &wide)?;
                let res = match per_lane {
                    Some(res) => res,
                    None => {
                        tracked = resource::track(p, &native.layout, native.stage, Some(&made_st))?;
                        &tracked
                    }
                };
                (&made_st, res)
            }
        };
        if several_waves && barrier_in_wide(p, st, &wide) {
            #[cfg(test)]
            {
                WIDENED.set(0);
                WIDEN_PASSES.set(passes);
            }
            return Err(BARRIER_IN_WIDE);
        }
        lower::take_needs();
        let r = emit_program(c, native, p, st, io, res);
        let needs = lower::take_needs();
        // (or translated for 64-lane waves still: shared memory read and written where not
        // every lane runs, whose blocks the lowering names too)
        let stuck = !needs.is_empty()
            && (matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK)
                || matches!(&r, Ok((_, Some(64), _))));
        if !stuck {
            if reject_unbounded_barriers
                && let Ok((_, wave, ref meets)) = r
                && wave != Some(64)
                && !safe_single_wave_loops(p, st, res, &wide, meets, &[])
            {
                return Err(UNBOUNDED_LOOP_BARRIER);
            }
            // The console-wave form ([`lower::with_made`]) gives every thread the console
            // wave's scalars only if none written where some lanes run is read where the
            // others run too (a thread that skipped the writer would hold another value):
            // refused otherwise.
            if lower::made_on() && r.is_ok() {
                let escapes = lower::scalar_escapes(p, st);
                if escapes.is_none_or(|e| !e.is_empty()) {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a scalar written where some lanes run, read where the others run",
                    });
                }
            }
            #[cfg(test)]
            {
                WIDENED.set(wide.len());
                WIDEN_PASSES.set(passes);
            }
            return r;
        }
        let more: Vec<usize> = lower::branches_around_of(p, st, res, &needs)
            .unwrap_or_default()
            .into_iter()
            .filter(|b| !wide.contains(b))
            .collect();
        if more.is_empty() {
            #[cfg(test)]
            {
                WIDENED.set(wide.len());
                WIDEN_PASSES.set(passes);
            }
            return r;
        }
        if reject_unbounded_barriers
            && !safe_single_wave_loops(p, st, res, &wide, &needs, &more)
        {
            return Err(UNBOUNDED_LOOP_BARRIER);
        }
        wide.extend(more);
    }
}

/// The bits of a corner's vertex index in a mesh primitive export. The hardware's export
/// gives each corner ten bits: a 9-bit index and above it the corner's edge flag (bits 9,
/// 19 and 29), which is no part of the index. `XIAOHU_MESH_EDGE_FLAGS=1` reads it so;
/// without it all ten bits are taken as the index, and a primitive with an edge flag set
/// names a vertex past the declared count and is culled.
fn corner_index_mask() -> u32 {
    if mesh_edge_flags() {
        0x1FF
    } else {
        0x3FF
    }
}

/// A console wave64 compute program for a host of 32-lane waves, exact and without a group
/// barrier in its body: the program as the console runs it, each host thread running two
/// console lanes.
///
/// Every branch on a lane mask is taken by the whole wave ([`structure::structure_wide`]
/// with all of them), so the lanes of a wave stay together from the first instruction to the
/// last as on the console, EXEC is a guard on each vector instruction, and a scalar register
/// holds the wave's one value. Lowered as for a host of 64-lane waves, that is the console's
/// program lane for lane. [`lower::with_lane_pairs`] then gives each host thread lanes `n` and
/// `n + 32` of a console wave: a host wave of 32 holds all 64, and a ballot, a reduction, a
/// first-lane read is the console wave's without anything crossing between host waves.
///
/// For a thread group of whole console waves that uses no group memory (the console waves of
/// a group then share nothing; each is a host wave of the group's `threads / 2` host
/// threads), or a group of one console wave that does: it is the one host wave, so each
/// lane of a pair reads and writes its own addresses of the group memory in the console's
/// order, and a group barrier, which all its threads reach together, is kept.
fn lane_pairs(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_in: Option<&structure::Structured>,
    io_in: Option<&io::Io>,
) -> Result<(HostShader, Option<u32>, Vec<usize>), ShaderError> {
    let per_lane_owned;
    let per_lane = match per_lane_in {
        Some(st) => st,
        None => {
            per_lane_owned = structure::structure(p)?;
            &per_lane_owned
        }
    };
    let wide: std::collections::HashSet<usize> =
        (0..p.blocks.len()).filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some()).collect();
    let st = structure::structure_wide(p, &wide)?;
    let io_owned;
    let io = match io_in {
        Some(io) => io,
        None => {
            io_owned = io::raise(p, native)?;
            &io_owned
        }
    };
    let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
    lower::take_needs();
    let r = lower::with_lane_pairs(|| emit_program(c, native, p, &st, io, &res));
    lower::take_needs();
    r
}

/// The refusal [`lane_pairs`] gives when it is the one [`emit`] retries: a descriptor read
/// only as data ([`lower::ONLY_DATA`]), with the place it was refused at. Every other refusal names
/// nothing the retry acts on, and a success refuses nothing, so both give none and the later forms
/// keep their own refusals.
fn lane_pair_data_refusal<T>(paired: &Result<T, ShaderError>) -> Option<(usize, &'static str)> {
    match paired {
        Err(ShaderError::Unsupported { offset, what }) if *what == lower::ONLY_DATA => {
            Some((*offset, *what))
        }
        _ => None,
    }
}

/// The program's final result with a lane-pair [`lower::ONLY_DATA`] refusal preferred over any
/// other refusal, at the place that refusal was given: [`emit`] retries that refusal alone
/// with [`lower::with_measured_descriptors`], and `MEASURED` is set only there, so dropping it here
/// would leave the retry never taken. A success and a refusal with no such lane-pair refusal pass
/// through as they are.
fn settled<T>(
    r: Result<T, ShaderError>,
    paired_err: Option<(usize, &'static str)>,
) -> Result<T, ShaderError> {
    match (r, paired_err) {
        (Err(ShaderError::Unsupported { .. }), Some((offset, what))) => {
            Err(ShaderError::Unsupported { offset, what })
        }
        (r, _) => r,
    }
}

/// The translated program, the wave size it requires of the host, and the IR blocks
/// where a group barrier was emitted.
fn emit_program(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>, Vec<usize>), ShaderError> {
    let sig = |fourcc| -> Result<Vec<container::SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    let mut inputs = sig(FourCC::ISG1)?;
    let mut outputs = sig(FourCC::OSG1)?;
    // Interpolation as the console container's PSV0 declares it, falling back
    // to DXC's defaults when no PSV0 is present; pixel inputs that are read
    // also get the mode their barycentrics say.
    let psv_modes = c
        .part(FourCC::PSV0)
        .and_then(|p| psv_interps(p.data, pixel));
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for e in interpolated {
        let from_psv = psv_modes.as_ref().and_then(|m| {
            let key = match e.row {
                Some(r) => (true, r, e.col, 0),
                None => (false, 0, 0, e.kind),
            };
            m.get(&key).copied().filter(|&mode| mode != 0)
        });
        e.interp = from_psv.unwrap_or(match (e.kind, e.comp) {
            (3, _) => 4,
            // Constant, as DXC declares it (the AMD compiler crashed on a
            // front face without a mode).
            (13, _) => 1,
            // Until a read says which mode (`lower`).
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        });
    }
    // With a conservative depth output (SV_DepthLessEqual, GreaterEqual) DXIL
    // wants the position centroid (or per sample), as DXC declares it then.
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            if !matches!(e.interp, 5 | 7) {
                e.interp = 5;
            }
        }
    }
    // Per-primitive outputs are constant. The console never exports a
    // primitive id or cull flag a mesh shader writes (it culls with the
    // primitive export), so those rows are left out.
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for e in &mut prims {
        e.interp = 1;
    }
    // A mesh group's id arrives multiplied by max(threads, vertices,
    // primitives) (the code divides by that); the thread count is in PSV0
    // from runtime info version 2 on.
    // shortcut: older containers fall back to the group's lane count, right
    // when the HLSL group fills its waves (the title's do).
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => {
            let psv = c.part(FourCC::PSV0).map(|p| p.data);
            let threads = psv
                .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
                .and_then(|d| crate::dxbc::u32_at(d, 4 + 36).ok());
            threads.map_or(ms.threads, |t| {
                t.max(ms.max_vertices).max(ms.max_primitives)
            })
        }
        _ => 0,
    };
    let parts = lower::Parts {
        native,
        p,
        st,
        io,
        res,
        inputs,
        outputs,
        prims,
        mesh_stride,
    };
    let lowered = lower::lower(&parts);
    // Taken before the `?`, so a lowering that fails does not leave it set for the next one.
    let loop_barriers = lower::take_loop_barriers();
    let l = lowered?;
    // Track each hazard only for the form ultimately selected by emit_forms.
    if loop_barriers {
        LOOP_BARRIER_FORMS.with_borrow_mut(|forms| forms.push(l.dxil.clone()));
    }
    if l.split_lds_atomics {
        SPLIT_LDS_ATOMIC_FORMS.with_borrow_mut(|forms| forms.push(l.dxil.clone()));
    }
    let wave_size = l.wave_size;
    let meets = l.meets;
    let shader = HostShader {
        stage: native.stage,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers: l
            .samplers
            .iter()
            .enumerate()
            .map(|(n, &w)| {
                let mut s = StaticSampler::from_words(w);
                if l.cmp_samplers >> n & 1 != 0 {
                    s.filter |= 0x80;
                }
                s
            })
            .collect(),
        samplers: l.samplers,
        root_cbvs: l.root_cbvs,
        root_srvs: l.root_srvs,
        root_uavs: l.root_uavs,
        root_indexed_views: res.root_indexed_views.clone(),
        half_views: l.half_views,
        half_accesses: l.half_accesses,
        lds_meetings: l.lds_meetings,
        constant_reads: l.constant_reads,
        slot_views: l.slot_views,
        packed_shifts: l.packed_shifts,
        promoted_cbvs: l.promoted_cbvs,
        promoted_srvs: l.promoted_srvs,
    };
    Ok((shader, wave_size, meets))
}

/// Per-element interpolation modes from a console container's `PSV0` part,
/// keyed by `(allocated, row, col, unallocated_kind)`.
fn psv_interps(
    d: &[u8],
    inputs: bool,
) -> Option<std::collections::HashMap<(bool, u32, u8, u8), u8>> {
    use crate::dxbc::u32_at;
    let info_sz = u32_at(d, 0).ok()? as usize;
    if info_sz < 36 || 4 + info_sz > d.len() {
        return None;
    }
    let in_el = usize::from(*d.get(4 + 28)?);
    let out_el = usize::from(*d.get(4 + 29)?);
    let mut pos = 4 + info_sz;
    let res_cnt = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if res_cnt > 0 {
        let res_sz = u32_at(d, pos).ok()? as usize;
        pos = pos.checked_add(4)?.checked_add(res_cnt.checked_mul(res_sz)?)?;
    }
    let str_len = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(str_len)?;
    let idx_cnt = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(idx_cnt.checked_mul(4)?)?;
    if pos >= d.len() {
        return Some(std::collections::HashMap::new());
    }
    let el_sz = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if el_sz < 14 {
        return None;
    }
    let (start, count) = if inputs { (0, in_el) } else { (in_el, out_el) };
    let end = start.checked_add(count)?;
    if pos.checked_add(end.checked_mul(el_sz)?)? > d.len() {
        return None;
    }
    let mut out = std::collections::HashMap::with_capacity(count);
    for k in start..end {
        let e = &d[pos + k * el_sz..pos + (k + 1) * el_sz];
        let alloc = e[10] >> 6 & 1 != 0;
        let key = if alloc {
            (true, u32::from(e[9]), (e[10] >> 4) & 3, 0)
        } else {
            (false, 0, 0, e[11])
        };
        out.insert(key, e[13]);
    }
    Some(out)
}

/// The rows of an `ISG1`/`OSG1` part.
fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    let base = u32_at(part, 4)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base + 32 * i;
        let name_at = u32_at(part, at + 4)? as usize;
        let name = part
            .get(name_at..)
            .and_then(|s| s.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let mask = *part
            .get(at + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(part, at + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(part, at)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let kind = match u32_at(part, at + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28, // barycentrics
            25 => 30, // cull primitive
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        // 16-bit elements are declared 32-bit; reading or writing one
        // converts (16-bit values travel packed on the console).
        let raw = u32_at(part, at + 16)?;
        let comp = match (kind, raw) {
            // DXIL declares the front face a uint (the validator insists).
            (13, _) => 5,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(part, at + 20)?;
        out.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(part, at + 8)?,
            kind,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: mask.trailing_zeros().min(3) as u8,
            cols: mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=6).contains(&raw),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_hw_rt_lift_overrides_nests_and_restores_on_panic() {
        let baseline = hw_rt_lift();
        assert_eq!(HW_RT_LIFT_OVERRIDE.get(), None);

        with_hw_rt_lift(false, || {
            assert!(!hw_rt_lift());
            with_hw_rt_lift(true, || {
                assert!(hw_rt_lift());
            });
            assert!(!hw_rt_lift(), "nested override restores outer false");
        });
        assert_eq!(hw_rt_lift(), baseline);
        assert_eq!(HW_RT_LIFT_OVERRIDE.get(), None);

        // Precedence over TEST_HW_RT_LIFT and RAII restoration across panic unwind.
        let prev_test = TEST_HW_RT_LIFT.replace(Some(true));
        let panicked = std::panic::catch_unwind(|| {
            with_hw_rt_lift(false, || {
                assert!(!hw_rt_lift(), "with_hw_rt_lift overrides TEST_HW_RT_LIFT");
                panic!("unwind check");
            });
        });
        assert!(panicked.is_err());
        assert_eq!(HW_RT_LIFT_OVERRIDE.get(), None, "guard restores override on panic");
        assert!(hw_rt_lift(), "TEST_HW_RT_LIFT restored after panic");
        TEST_HW_RT_LIFT.set(prev_test);
    }

    #[test]
    fn amd_no_live_quads_parsing_and_cache_key() {
        let known = DEFAULT_AMD_NO_LIVE_QUADS_HASHES[0];
        let other = 0x1111_2222_3333_4444u64;

        let by_host = parse_no_live_quads(None);
        assert_eq!(by_host, NoLiveQuads::ByHost);
        assert!(by_host.takes(true, known));
        assert!(!by_host.takes(true, other));
        assert!(!by_host.takes(false, known));
        assert_eq!(by_host.cache_key(false), None);
        assert!(by_host.cache_key(true).is_some());

        let forced_default = parse_no_live_quads(Some("1"));
        assert_eq!(forced_default, NoLiveQuads::DefaultList);
        assert!(forced_default.takes(false, known));
        assert!(!forced_default.takes(false, other));
        assert_eq!(forced_default.cache_key(false), by_host.cache_key(true));

        let off = parse_no_live_quads(Some("0"));
        assert_eq!(off, NoLiveQuads::None);
        assert!(!off.takes(true, known));
        assert_eq!(off.cache_key(true), None);

        let all = parse_no_live_quads(Some("all"));
        assert_eq!(all, NoLiveQuads::All);
        assert!(all.takes(false, other));
        assert_eq!(all.cache_key(false).as_deref(), Some("all"));

        let list = parse_no_live_quads(Some("0xC10E7D95D8266D2A, 43fc2af1f70920f1"));
        assert!(list.takes(false, 0xc10e_7d95_d826_6d2a));
        assert!(list.takes(false, 0x43fc_2af1_f709_20f1));
        assert!(!list.takes(false, other));
        assert_eq!(
            list.cache_key(false).as_deref(),
            Some("43fc2af1f70920f1,c10e7d95d8266d2a")
        );
    }

    #[test]
    fn non_amd_host_disables_every_amd_shader_switch_by_default() {
        // Without explicit XIAOHU_AMD_* overrides, a non-AMD host must have every
        // AMD shader workaround off so NVIDIA/Intel translated DXIL is identical.
        assert!(!parse_amd_bool(None, false) || host_is_amd());
        assert!(!parse_amd_bool(None, true) || (host_is_amd() && !host_on_wine()));
        assert!(parse_amd_bool(Some("1"), false));
        assert!(parse_amd_bool(Some("1"), true));
        assert!(!parse_amd_bool(Some("0"), false));
        assert!(!parse_amd_bool(Some("0"), true));
        assert_eq!(parse_no_live_quads(None).cache_key(false), None);
    }

    #[test]
    fn no_live_quads_defaults_to_all_on_intel_under_windows_only() {
        let known = DEFAULT_AMD_NO_LIVE_QUADS_HASHES[0];
        let other = 0x1111_2222_3333_4444u64;
        let by_host = parse_no_live_quads(None);

        // Intel Windows: all pixel shaders with live quads, cache key "all".
        assert!(by_host.takes_for(false, true, known));
        assert!(by_host.takes_for(false, true, other));
        assert_eq!(by_host.cache_key_for(false, true).as_deref(), Some("all"));

        // NVIDIA / Wine: none, cache key None.
        assert!(!by_host.takes_for(false, false, known));
        assert!(!by_host.takes_for(false, false, other));
        assert_eq!(by_host.cache_key_for(false, false), None);

        // AMD Windows: unchanged 3-shader default list.
        assert!(by_host.takes_for(true, false, known));
        assert!(!by_host.takes_for(true, false, other));
        assert_eq!(by_host.cache_key_for(true, false), by_host.cache_key(true));

        // Explicit overrides win on Intel Windows.
        for off in ["0", "off", "none", "false", "no"] {
            let asked = parse_no_live_quads(Some(off));
            assert!(!asked.takes_for(false, true, other), "{off}");
            assert_eq!(asked.cache_key_for(false, true), None, "{off}");
        }
        let named = parse_no_live_quads(Some("c10e7d95d8266d2a"));
        assert!(named.takes_for(false, true, 0xc10e_7d95_d826_6d2a));
        assert!(!named.takes_for(false, true, other));
        assert_eq!(
            named.cache_key_for(false, true).as_deref(),
            Some("c10e7d95d8266d2a")
        );
    }

    #[test]
    fn no_live_quads_except_parsing_and_filtering() {
        let a = 0x5630_e9f8_8a7b_f24du64;
        let b = 0x109f_e1c4_6d63_4912u64;
        let c = 0x55e5_2a40_b5d7_9b20u64;

        // Empty and off keywords produce an empty list.
        for empty in [None, Some(""), Some("   "), Some("0"), Some("off"), Some("NONE"), Some("false"), Some("no")] {
            assert!(parse_no_live_quads_except(empty).is_empty(), "{empty:?}");
        }
        // Malformed entries fail safe to empty.
        assert!(parse_no_live_quads_except(Some("not-a-hash")).is_empty());
        assert!(parse_no_live_quads_except(Some("5630e9f88a7bf24d,deadbeef")).is_empty());

        // Sorting, deduplication, whitespace, and 0x/uppercase handling.
        let parsed = parse_no_live_quads_except(Some("0x5630E9F88A7BF24D, 109fe1c46d634912, 5630e9f88a7bf24d, "));
        assert_eq!(parsed, vec![b, a]);

        // Intel Windows default (`ByHost` -> `all`) keeps 'all' for every shader except listed ones.
        let by_host = parse_no_live_quads(None);
        assert!(!by_host.takes_for_with_except(false, true, a, &parsed));
        assert!(!by_host.takes_for_with_except(false, true, b, &parsed));
        assert!(by_host.takes_for_with_except(false, true, c, &parsed));
        // Empty exception list preserves Intel 'all' for every shader.
        assert!(by_host.takes_for_with_except(false, true, a, &[]));
        assert!(by_host.takes_for_with_except(false, true, c, &[]));
        // Explicit `=all` with exclusions behaves identically on any host.
        let all = parse_no_live_quads(Some("all"));
        assert!(!all.takes_for_with_except(false, false, a, &parsed));
        assert!(all.takes_for_with_except(false, false, c, &parsed));

        // Cache key is None when empty OR when NO_LIVE_QUADS is inactive on the host (NVIDIA/Wine).
        assert_eq!(no_live_quads_except_key_for(&by_host, false, true, &[]), None);
        assert_eq!(no_live_quads_except_key_for(&by_host, false, false, &parsed), None);
        assert_eq!(
            no_live_quads_except_key_for(&parse_no_live_quads(Some("0")), false, true, &parsed),
            None
        );
        // Cache key is canonical sorted hex when non-empty and NO_LIVE_QUADS is active.
        assert_eq!(
            no_live_quads_except_key_for(&by_host, false, true, &parsed).as_deref(),
            Some("109fe1c46d634912,5630e9f88a7bf24d")
        );
        assert_eq!(
            no_live_quads_except_key_for(&all, false, false, &parsed).as_deref(),
            Some("109fe1c46d634912,5630e9f88a7bf24d")
        );

        // Intel default matches DEFAULT_INTEL_NO_LIVE_QUADS_EXCEPT_HASHES; explicit 0 clears it.
        assert_eq!(
            resolve_no_live_quads_except(None, true),
            DEFAULT_INTEL_NO_LIVE_QUADS_EXCEPT_HASHES.to_vec()
        );
        assert!(resolve_no_live_quads_except(None, false).is_empty());
        assert!(resolve_no_live_quads_except(Some("0"), true).is_empty());
    }
}

#[cfg(test)]
mod loop_report_tests {
    use super::*;
    use crate::native::{ComputeIo, ResourceType, RootParam, RootType, StageIo, UsedResource};

    /// Stale thread-local `NEEDS` left by an earlier lowering on the same worker thread must be
    /// cleared before the un-seeded `emit_program` call in `emit_forms`, so they cannot
    /// contaminate `original_needs` or trigger spurious widening on the next shader.
    #[test]
    fn stale_thread_local_needs_do_not_contaminate_next_shader() {
        const S_ENDPGM: u32 = 0xBF81_0000;
        const VCC_LO: u32 = 106;
        const EXEC_LO: u32 = 126;
        let s_mov_b32 = |sdst: u32, ssrc: u32| 0xBE80_0000 | sdst << 16 | 0x03 << 8 | ssrc;
        let s_load_dwordx4 =
            |sdst: u32, sbase: u32| [0x3D << 26 | 0x02 << 18 | sdst << 6 | (sbase >> 1), 125 << 25];
        let v_cmp_eq_v0 = |k: u32| 0x7C00_0000 | 0xC2 << 17 | (128 + k);
        let s_and_saveexec_vcc = |sdst: u32| 0xBE80_0000 | sdst << 16 | 0x3C << 8 | VCC_LO;
        let s_or_exec = |s: u32| 0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO;
        let s_cbranch_execz = |skip: u32| 0xBF80_0000 | 8 << 16 | skip;
        let buffer_store_dword = |vdata: u32, srsrc: u32, byte_off: u32| {
            [
                0x38 << 26 | 0x1C << 18 | (byte_off & 0xFFF),
                0x80 << 24 | ((srsrc >> 2) & 0x1F) << 16 | vdata << 8,
            ]
        };

        let make_cs = |words: &[u32]| {
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 8,
                layout: vec![
                    RootParam {
                        root: RootType::Constants,
                        table_offset_dwords: 0,
                        sgprs: 4,
                        base_register: 0,
                        user_data: 0,
                        slot: 0,
                    },
                    RootParam {
                        root: RootType::Table,
                        table_offset_dwords: 0,
                        sgprs: 1,
                        base_register: 0,
                        user_data: 4,
                        slot: 1,
                    },
                ],
                used: vec![UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                }],
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 5 << 1,
                    threads: [32, 1, 1],
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            let st = structure::structure(&p).expect("structure");
            let res = resource::track(&p, &native.layout, native.stage, Some(&st))
                .expect("resource::track");
            let io = io::raise(&p, &native).expect("io::raise");
            (native, p, st, io, res)
        };

        let c = crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };

        // 1. A 1-wave compute shader with TWO per-lane skips:
        //    - Skip 1 (block `unrelated_skip`): does NOT touch the descriptor (only `v2 = 1`).
        //    - Skip 2: loads the descriptor `s[8:11]`, so ONLY Skip 2 needs widening (`WIDENED == 1`).
        //    Seeding stale thread-local `NEEDS` with `unrelated_skip` before `emit(...)` must NOT
        //    contaminate `original_needs` (which would widen both skips and yield `WIDENED == 2`).
        let mut two_skip_words = vec![s_mov_b32(5, 0x80)];
        two_skip_words.extend_from_slice(&s_load_dwordx4(8, 4));
        two_skip_words.extend([
            // Skip 1 (unrelated to descriptor): if (v0 == 1) v2 = 1
            v_cmp_eq_v0(1),
            s_and_saveexec_vcc(21),
            s_cbranch_execz(1),
            0x7E00_0000 | 2 << 17 | 0x01 << 9 | 129, // v_mov_b32 v2, 1
            s_or_exec(21),
            // Skip 2 (descriptor join): if (v0 == 0) reload s[8:11]
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(2),
        ]);
        two_skip_words.extend_from_slice(&s_load_dwordx4(8, 4));
        two_skip_words.push(s_or_exec(20));
        two_skip_words.extend_from_slice(&buffer_store_dword(0, 8, 4));
        two_skip_words.push(S_ENDPGM);

        let (native, p, st, io, res) = make_cs(&two_skip_words);
        let unrelated_skip = (0..p.blocks.len())
            .find(|&b| p.blocks[b].insts.iter().any(|i| i.name() == "v_mov_b32"))
            .expect("unrelated skip block");
        let desc_skip = (0..p.blocks.len())
            .find(|&b| b != 0 && p.blocks[b].insts.iter().any(|i| i.name() == "s_load_dwordx4"))
            .expect("descriptor skip block");
        assert_ne!(unrelated_skip, desc_skip);

        // Control: if stale `unrelated_skip` WERE present in `initial_needs`, `widen_seeded`
        // widens BOTH branches (`WIDENED == 2`).
        WIDENED.set(0);
        let _ = widen_seeded(
            &c,
            &native,
            &p,
            &st,
            &io,
            &res,
            Err(ShaderError::Unsupported { offset: 0, what: lower::LANE_MASK }),
            &[unrelated_skip, desc_skip],
        )
        .expect("widen_seeded control");
        assert_eq!(
            WIDENED.get(),
            2,
            "control: contaminated needs should widen both skips"
        );

        // With `emit(...)`, stale thread-local `NEEDS` (`unrelated_skip` + out-of-bounds `9999`)
        // are cleared before `emit_program`, so only `desc_skip` is widened (`WIDENED == 1`).
        WIDENED.set(0);
        WIDEN_PASSES.set(0);
        lower::push_need_for_test(unrelated_skip);
        lower::push_need_for_test(9999);
        let _ = emit(&c, &native, &p, &st, &io, &res).expect("emit with stale NEEDS");
        assert_eq!(
            WIDENED.get(),
            1,
            "stale thread-local NEEDS must not contaminate original_needs and widen unrelated skip"
        );
        assert_eq!(WIDEN_PASSES.get(), 1);
        assert!(lower::take_needs().is_empty(), "NEEDS must be drained");

        // 2. Clean uniform-join shader after seeding stale NEEDS succeeds with zero widening.
        let mut ok_words = vec![s_mov_b32(5, 0x80)];
        ok_words.extend_from_slice(&s_load_dwordx4(8, 4));
        ok_words.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(6),
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        ok_words.extend_from_slice(&s_load_dwordx4(8, 4));
        ok_words.extend_from_slice(&buffer_store_dword(0, 8, 4));
        ok_words.push(s_or_exec(20));
        ok_words.push(S_ENDPGM);
        let (native, p, st, io, res) = make_cs(&ok_words);
        WIDENED.set(0);
        WIDEN_PASSES.set(0);
        lower::push_need_for_test(unrelated_skip);
        lower::push_need_for_test(9999);
        let _ = emit(&c, &native, &p, &st, &io, &res).expect("clean shader must emit");
        assert_eq!(WIDENED.get(), 0);
        assert_eq!(WIDEN_PASSES.get(), 0);
        assert!(lower::take_needs().is_empty());
    }

    /// A minimal translated program: what these decisions weigh is which result the program
    /// carries, not what it holds.
    fn host_shader() -> HostShader {
        HostShader {
            stage: HwStage::Cs,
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
        }
    }

    /// What the lane-pair capture keeps: a refusal naming a descriptor read only as data
    /// ([`lower::ONLY_DATA`]) -- the one refusal [`emit`] retries with
    /// [`lower::with_measured_descriptors`] -- at the place it was refused at. Every other
    /// refusal names nothing that retry acts on, and a success refuses nothing, so neither
    /// is kept.
    #[test]
    fn lane_pair_capture_keeps_only_data_at_its_place() {
        let data_refused: Result<(HostShader, Option<u32>), ShaderError> =
            Err(ShaderError::Unsupported {
                offset: 0x2F,
                what: lower::ONLY_DATA,
            });
        assert_eq!(
            lane_pair_data_refusal(&data_refused),
            Some((0x2F, lower::ONLY_DATA)),
            "the data refusal is kept, at the place it was refused at",
        );
        // Another refusal names nothing the retry acts on.
        let other_refused: Result<(HostShader, Option<u32>), ShaderError> =
            Err(ShaderError::Unsupported {
                offset: 0x18,
                what: lower::MASK_ELSEWHERE,
            });
        assert_eq!(
            lane_pair_data_refusal(&other_refused),
            None,
            "a refusal naming anything else is not kept",
        );
        // A success refuses nothing.
        let done: Result<(HostShader, Option<u32>), ShaderError> = Ok((host_shader(), Some(32)));
        assert_eq!(lane_pair_data_refusal(&done), None, "a success refuses nothing");
    }

    /// The final form's own refusal, for the [`settled`] tests.
    fn own_refusal() -> Result<(HostShader, Option<u32>), ShaderError> {
        Err(ShaderError::Unsupported {
            offset: 0x18,
            what: lower::MASK_ELSEWHERE,
        })
    }

    /// The final result with the lane-pair refusal preferred: the [`lower::ONLY_DATA`]
    /// refusal stands in for the final form's own refusal -- [`emit`] retries it
    /// alone, and `MEASURED` is set only there -- at the place the lane-pair form was
    /// refused at. Everything else stands as it is.
    #[test]
    fn settled_prefers_the_lane_pair_data_refusal() {
        let paired = Some((0x2F, lower::ONLY_DATA));
        // The retry acts on the lane-pair refusal, so it is the one that stands.
        assert_eq!(
            settled(own_refusal(), paired),
            Err(ShaderError::Unsupported {
                offset: 0x2F,
                what: lower::ONLY_DATA,
            }),
            "the lane-pair data refusal stands, at its own place",
        );
        // With no lane-pair refusal, the final form's own refusal stands as it is.
        assert_eq!(
            settled(own_refusal(), None),
            own_refusal(),
            "with nothing to prefer, the final form's refusal stands",
        );
        // A success is never stood in for.
        assert_eq!(
            settled(Ok((host_shader(), None::<u32>)), paired),
            Ok((host_shader(), None)),
            "a success stands",
        );
        // The retry acts on an `Unsupported` refusal alone: any other result stands as it is.
        assert_eq!(
            settled::<(HostShader, Option<u32>)>(
                Err(ShaderError::Isa {
                    offset: 0x4,
                    reason: "bad isa",
                }),
                paired,
            ),
            Err(ShaderError::Isa {
                offset: 0x4,
                reason: "bad isa",
            }),
        );
    }

    #[test]
    fn paired_or_fallback_refuses_unsafe_split_lds_on_wave32() {
        let mut paired_shader = host_shader();
        paired_shader.dxil = vec![1, 2, 3];
        let mut chosen_shader = host_shader();
        chosen_shader.dxil = vec![4, 5, 6];
        let hash = 0x1234;

        assert_eq!(
            paired_or_fallback(
                Ok((chosen_shader.clone(), Some(32))),
                Some(Ok((paired_shader.clone(), Some(32)))),
                hash,
                true,
            ),
            Ok((paired_shader, Some(32))),
        );
        assert_eq!(
            paired_or_fallback(
                Ok((chosen_shader.clone(), Some(32))),
                Some(Err(ShaderError::Unsupported {
                    offset: 0x2F,
                    what: lower::ONLY_DATA,
                })),
                hash,
                true,
            ),
            Err(ShaderError::Unsupported {
                offset: 0x2F,
                what: lower::ONLY_DATA,
            }),
        );
        let refused = paired_or_fallback(
            Ok((chosen_shader.clone(), Some(32))),
            Some(Err(ShaderError::Unsupported {
                offset: 0x10,
                what: "quad op",
            })),
            hash,
            true,
        );
        assert!(matches!(
            refused,
            Err(ShaderError::Unsupported { offset: 0, what })
                if what.contains("multiple returning LDS counter atomics")
                    && what.contains("quad op is not supported")
        ), "unexpected refusal: {refused:?}");
        let wrong_wave = paired_or_fallback(
            Ok((chosen_shader.clone(), Some(32))),
            Some(Ok((host_shader(), Some(64)))),
            hash,
            true,
        );
        assert!(matches!(
            wrong_wave,
            Err(ShaderError::Unsupported { offset: 0, what })
                if what.contains("paired form asks for 64-lane waves")
        ));
        let not_attempted = paired_or_fallback(Ok((chosen_shader.clone(), Some(32))), None, hash, true);
        assert!(matches!(
            not_attempted,
            Err(ShaderError::Unsupported { offset: 0, what })
                if what.contains("lane-pair translation was not attempted")
        ));
        assert_eq!(
            paired_or_fallback(Ok((chosen_shader.clone(), Some(32))), None, hash, false),
            Ok((chosen_shader.clone(), Some(32))),
        );
        assert_eq!(
            paired_or_fallback(
                Ok((chosen_shader.clone(), Some(32))),
                Some(Err(ShaderError::Unsupported {
                    offset: 0x10,
                    what: "quad op",
                })),
                hash,
                false,
            ),
            Ok((chosen_shader.clone(), Some(32))),
        );
        assert_eq!(
            paired_or_fallback(
                Ok((chosen_shader.clone(), Some(32))),
                Some(Ok((host_shader(), Some(64)))),
                hash,
                false,
            ),
            Ok((chosen_shader, Some(32))),
        );
    }

    #[test]
    fn emit_forms_preserves_only_data_refusal_for_measured_retry() {
        let paired = Some(Err(ShaderError::Unsupported {
            offset: 0x2F,
            what: lower::ONLY_DATA,
        }));
        assert_eq!(
            paired_or_refused(Ok((host_shader(), None)), paired, 0x1234, true),
            Err(ShaderError::Unsupported {
                offset: 0x2F,
                what: lower::ONLY_DATA,
            }),
            "emit_forms must preserve the paired form data-only refusal for emit measured retry",
        );
    }

    #[test]
    fn emit_forms_keeps_wave64_fallback_when_lane_pair_data_is_refused() {
        let paired = Some(Err(ShaderError::Unsupported {
            offset: 0x2F,
            what: lower::ONLY_DATA,
        }));
        let result = paired_or_refused(Ok((host_shader(), None)), paired, 0x1234, false);
        assert!(matches!(result, Ok((shader, None)) if shader.stage == HwStage::Cs));
    }
}

#[cfg(test)]
mod widen_tests {
    use super::{HostShader, ShaderError};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo,
        UsedResource,
    };
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_BARRIER: u32 = 0xBF8A_0000;
    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;

    /// SOP1 `s_mov_b32 sdst, src0`.
    const fn s_mov_b32(sdst: u32, src0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x03 << 8 | src0
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0`.
    const fn s_load_dwordx4(dst: u32, base: u32) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | dst << 6 | (base >> 1), 125 << 25]
    }

    /// The per-lane skip around a mask operation whose SCC ("some lane is left") is read after
    /// the join, as the compiler writes it: `v_cmp_eq_u32 vcc, 0, v0` (lane 0), `s_and_saveexec`
    /// into `s[20..]` (its SCC, no lane, is what the skip brings), `s_cbranch_execz` over the
    /// region, in the region `s_and` of VCC and EXEC into `s[22..]` (its SCC: some lane), then
    /// `s_cselect_b32 s23, 1, 0` after the join, EXEC restored, and `v0 = s23`. `barrier`: an
    /// `s_barrier` in the region after the `s_and`.
    fn scc_after_skip(wave64: bool, barrier: bool) -> Vec<u32> {
        let (saveexec, and, or) = if wave64 {
            (0x24, 0x0F, 0x11)
        } else {
            (0x3C, 0x0E, 0x10)
        };
        let mut body = vec![
            // v_cmp_eq_u32 vcc, 0, v0
            0x7C00_0000 | 0xC2 << 17 | 128,
            // s_and_saveexec s20, vcc
            0xBE80_0000 | 20 << 16 | saveexec << 8 | VCC_LO,
            // s_cbranch_execz over the region
            0xBF80_0000 | 8 << 16 | (1 + u32::from(barrier)),
            // s_and s22, vcc, exec
            0x8000_0000 | and << 23 | 22 << 16 | EXEC_LO << 8 | VCC_LO,
        ];
        if barrier {
            body.push(S_BARRIER);
        }
        body.extend([
            // s_cselect_b32 s23, 1, 0
            0x8000_0000 | 0x0A << 23 | 23 << 16 | 128 << 8 | 129,
            // s_or exec, exec, s20
            0x8000_0000 | or << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            // v_mov_b32 v0, s23
            0x7E00_0000 | 0x001 << 9 | 23,
        ]);
        body
    }

    /// A loop that shrinks EXEC on each backedge, with a barrier in its header or at its exit.
    fn scc_in_loop(wave64: bool, barrier_in_header: bool) -> Vec<u32> {
        let mov = if wave64 { 0x04 } else { 0x03 };
        let and = if wave64 { 0x0F } else { 0x0E };
        let inner = scc_after_skip(wave64, false);
        let mut body = vec![
            // Save the original EXEC in s[24..].
            0xBE80_0000 | 24 << 16 | mov << 8 | EXEC_LO,
        ];
        let header = body.len();
        if barrier_in_header {
            body.push(S_BARRIER);
        }
        // s_cbranch_execz to the exit, past the inner skip, the EXEC update and the backedge.
        body.push(0xBF88_0000 | (inner.len() as u32 + 3));
        body.extend(inner);
        body.extend([
            // v_cmp_eq_u32 vcc, 1, v0; s_and exec, vcc, exec
            0x7C00_0000 | 0xC2 << 17 | 129,
            0x8000_0000 | and << 23 | EXEC_LO << 16 | EXEC_LO << 8 | VCC_LO,
        ]);
        // s_branch back to the header.
        let backedge = header as i32 - (body.len() as i32 + 1);
        body.push(0xBF82_0000 | u32::from(backedge as u16));
        // Restore the original EXEC at reconvergence.
        body.push(0xBE80_0000 | EXEC_LO << 16 | mov << 8 | 24);
        if !barrier_in_header {
            body.push(S_BARRIER);
        }
        body
    }

    struct Built {
        native: NativeProgram,
        p: ir::Program,
        st: structure::Structured,
        res: resource::Resources,
        io: io::Io,
    }

    fn empty_container() -> crate::dxbc::Container<'static> {
        crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        }
    }

    fn build_fixture(body: &[u32], threads: u32, wave64: bool) -> Built {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(body);
        // buffer_store_dword v0, off, s[8:11], 0
        words.extend([0x38 << 26 | 0x1C << 18, 0x80 << 24 | (8 >> 2) << 16]);
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1,
                threads: [threads, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        Built { native, p, st, res, io }
    }

    fn validate_dxil(dxil: &[u8]) {
        static LOGGED: std::sync::Once = std::sync::Once::new();
        static VALIDATED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let default = super::validator::Validator::default_path();
        match super::validator::Validator::load(default.as_deref()) {
            Ok(mut v) => {
                let mut copy = dxil.to_vec();
                v.validate(&mut copy).expect("DXIL validation failed");
                let count = VALIDATED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                LOGGED.call_once(|| {
                    eprintln!("widen_tests: dxil.dll validator loaded and active (check #{count})");
                });
            }
            Err(err) => {
                assert!(
                    !(cfg!(windows) && default.is_some()),
                    "dxil.dll exists at {default:?} but Validator::load failed: {err}",
                );
            }
        }
    }

    fn with_host_wave32<T>(host_wave32: bool, f: impl FnOnce() -> T) -> T {
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                super::lower::TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _restore = Restore(super::lower::TEST_HOST_WAVE32.replace(Some(host_wave32)));
        f()
    }

    /// Translates `body` in a group of `threads` as [`super::emit`] does, its retries included.
    fn emitted(body: &[u32], threads: u32, wave64: bool) -> Result<HostShader, ShaderError> {
        let b = build_fixture(body, threads, wave64);
        let c = empty_container();
        super::WIDENED.set(0);
        let shader = super::emit(&c, &b.native, &b.p, &b.st, &b.io, &b.res)?;
        validate_dxil(&shader.dxil);
        Ok(shader)
    }

    /// Calls [`super::widen_with`] directly (no branch wide at the start).
    fn widened(body: &[u32], threads: u32, wave64: bool) -> Result<HostShader, ShaderError> {
        let b = build_fixture(body, threads, wave64);
        let c = empty_container();
        super::WIDENED.set(0);
        let (shader, _, _) =
            super::widen_with(&c, &b.native, &b.p, Some((&b.st, &b.io, &b.res)), false, false)?;
        validate_dxil(&shader.dxil);
        Ok(shader)
    }

    /// Derives the initial widening set the same way as `emit_forms`.
    fn initial_wide(c: &crate::dxbc::Container<'_>, b: &Built) -> Vec<usize> {
        super::lower::take_needs();
        let initial = super::emit_program(c, &b.native, &b.p, &b.st, &b.io, &b.res);
        assert!(
            matches!(
                &initial,
                Err(ShaderError::Unsupported { what, .. }) if *what == super::lower::LANE_MASK
            ),
            "expected LANE_MASK before seeded widen, got {:?}",
            initial.map(|_| "translated"),
        );
        let initial_needs = super::lower::take_needs();
        assert!(!initial_needs.is_empty(), "LANE_MASK produced no initial_needs");
        let initial_wide =
            super::lower::branches_around_of(&b.p, &b.st, &b.res, &initial_needs)
                .unwrap_or_default();
        assert!(!initial_wide.is_empty(), "no branches around initial_needs");
        initial_wide
    }

    /// Calls [`super::widen_with_seed`] directly with a seeded branch set.
    fn widened_seeded(body: &[u32], threads: u32, wave64: bool) -> Result<HostShader, ShaderError> {
        let b = build_fixture(body, threads, wave64);
        let c = empty_container();
        let initial_wide = initial_wide(&c, &b);
        super::WIDENED.set(0);
        let seed: std::collections::HashSet<usize> = initial_wide.into_iter().collect();
        let (shader, _, _) =
            super::widen_loop(&c, &b.native, &b.p, &b.io, None, None, false, seed)?;
        validate_dxil(&shader.dxil);
        Ok(shader)
    }

    type Translate = fn(&[u32], u32, bool) -> Result<HostShader, ShaderError>;

    const ENTRY_POINTS: [(&str, Translate); 3] =
        [("emit", emitted), ("widen", widened), ("widen_with", widened_seeded)];

    /// The test program is the case the retry is for: SCC of a mask operation
    /// ([`structure::Structured::scc_some`]) joined behind the per-lane skip.
    #[test]
    fn the_test_program_joins_an_scc_of_a_mask_operation() {
        let body = scc_after_skip(false, false);
        let p = {
            let mut words = vec![s_mov_b32(5, 0x80)];
            words.extend_from_slice(&s_load_dwordx4(8, 4));
            words.extend_from_slice(&body);
            words.push(S_ENDPGM);
            words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()
        };
        let p = ir::build(&p, false, 8).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        assert!(!st.scc_some.is_empty(), "no SCC of a mask operation in the test program");
    }

    /// In a group of one console wave the retry takes the skip wave-wide and the program
    /// translates, a barrier in the region or not (the whole group is the wave, which enters or
    /// does not).
    #[test]
    fn an_scc_join_in_a_group_of_one_wave_is_taken_wave_wide() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (threads, wave64) in [(32, false), (64, true)] {
                    for barrier in [false, true] {
                        let body = scc_after_skip(wave64, barrier);
                        for (entry, translate) in ENTRY_POINTS {
                            let result = translate(&body, threads, wave64);
                            assert_eq!(
                                super::WIDENED.get(),
                                1,
                                "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}, barrier {barrier}",
                            );
                            assert!(
                                result.is_ok(),
                                "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}, barrier {barrier}: {:?}",
                                result.err(),
                            );
                        }
                    }
                }
            });
        }
    }

    /// In a group of several console waves without a barrier in the region each wave takes the
    /// skip on its own, as on the console: still taken wave-wide, as before.
    #[test]
    fn an_scc_join_in_a_group_of_several_waves_without_a_barrier_is_taken_wave_wide() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (threads, wave64) in [(64, false), (128, false), (128, true)] {
                    if super::host_uses_wave32() && wave64 {
                        continue;
                    }
                    let body = scc_after_skip(wave64, false);
                    for (entry, translate) in ENTRY_POINTS {
                        let result = translate(&body, threads, wave64);
                        assert_eq!(
                            super::WIDENED.get(),
                            1,
                            "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}",
                        );
                        assert!(
                            result.is_ok(),
                            "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}: {:?}",
                            result.err(),
                        );
                    }
                }
            });
        }
    }

    /// A barrier after the join, outside the region, in a group of several console waves: every
    /// wave reaches it whichever way it went, so the skip is still taken wave-wide.
    #[test]
    fn an_scc_join_before_a_group_barrier_in_several_waves_is_taken_wave_wide() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (threads, wave64) in [(64, false), (128, false), (128, true)] {
                    if super::host_uses_wave32() && wave64 {
                        continue;
                    }
                    let mut body = scc_after_skip(wave64, false);
                    body.push(S_BARRIER);
                    for (entry, translate) in ENTRY_POINTS {
                        let result = translate(&body, threads, wave64);
                        assert_eq!(
                            super::WIDENED.get(),
                            1,
                            "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}",
                        );
                        assert!(
                            result.is_ok(),
                            "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}: {:?}",
                            result.err(),
                        );
                    }
                }
            });
        }
    }

    /// With an `s_barrier` in the region, in a group of several console waves: a wave with no
    /// lane in the region would not reach the barrier the others wait at. Not taken wave-wide
    /// (both [`super::widen`] and seeded [`super::widen_with`] stop with
    /// [`super::BARRIER_IN_WIDE`]); the per-lane form cannot read the SCC either, so the program
    /// is refused, not translated into a group barrier only some waves reach.
    #[test]
    fn an_scc_join_around_a_group_barrier_in_several_waves_is_refused_not_widened() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (threads, wave64) in [(64, false), (128, false), (128, true)] {
                    let body = scc_after_skip(wave64, true);
                    let r = emitted(&body, threads, wave64);
                    match r {
                        Err(ShaderError::Unsupported { .. }) => {}
                        other => panic!(
                            "host_wave32 {host_wave32}, emit, {threads} threads, wave64 {wave64}: {:?}",
                            other.map(|_| "translated"),
                        ),
                    }
                    assert_eq!(
                        super::WIDENED.get(),
                        0,
                        "host_wave32 {host_wave32}, emit widened {threads} threads, wave64 {wave64}",
                    );

                    if !super::host_uses_wave32() || !wave64 {
                        for (entry, translate) in ENTRY_POINTS.into_iter().skip(1) {
                            let result = translate(&body, threads, wave64);
                            assert_eq!(
                                super::WIDENED.get(),
                                0,
                                "host_wave32 {host_wave32}, {entry} widened {threads} threads, wave64 {wave64}",
                            );
                            match result {
                                Err(ShaderError::Unsupported { offset: 0, what })
                                    if what == super::BARRIER_IN_WIDE_WHAT => {}
                                other => panic!(
                                    "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}: expected BARRIER_IN_WIDE, got {:?}",
                                    other.map(|_| "translated"),
                                ),
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn a_group_barrier_in_a_widened_loop_header_is_refused_in_several_waves() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (wave_threads, wave64) in [(32, false), (64, true)] {
                    if host_wave32 && wave64 {
                        continue;
                    }
                    let body = scc_in_loop(wave64, true);
                    let threads = wave_threads * 2;
                    let b = build_fixture(&body, threads, wave64);
                    let header = b
                        .p
                        .blocks
                        .iter()
                        .position(|block| block.insts.iter().any(|inst| inst.name() == "s_barrier"))
                        .expect("loop header barrier");
                    let wide: std::collections::HashSet<_> =
                        initial_wide(&empty_container(), &b).into_iter().collect();
                    assert!(wide.contains(&header), "the loop header must be widened");
                    assert!(
                        super::barrier_in_wide(&b.p, &b.st, &wide),
                        "the backedge makes the header barrier conditional",
                    );

                    for (entry, translate) in ENTRY_POINTS {
                        let result = translate(&body, threads, wave64);
                        assert_eq!(super::WIDENED.get(), 0, "{entry} widened a loop header barrier");
                        assert!(
                            matches!(
                                &result,
                                Err(ShaderError::Unsupported { offset, what })
                                    if entry == "emit"
                                        || (*offset == 0 && *what == super::BARRIER_IN_WIDE_WHAT)
                            ),
                            "{entry}: expected barrier refusal, got {:?}",
                            result.map(|_| "translated"),
                        );
                    }

                    let after_loop = scc_in_loop(wave64, false);
                    for (body, threads) in [(&body, wave_threads), (&after_loop, threads)] {
                        for (entry, translate) in ENTRY_POINTS {
                            let result = translate(body, threads, wave64);
                            assert!(super::WIDENED.get() >= 1, "{entry} never widened the loop");
                            assert!(
                                result.is_ok(),
                                "{entry}, host_wave32 {host_wave32}, {threads} threads, wave64 {wave64}: {:?}",
                                result.err(),
                            );
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn barrier_in_wide_fails_closed_on_indirect_exit_and_out_of_range_wide_index() {
        let body = scc_in_loop(false, true);
        let mut b = build_fixture(&body, 64, false);
        let mut wide = std::collections::HashSet::new();
        // Out-of-range block id in `wide` must not panic.
        wide.insert(b.p.blocks.len() + 99);
        assert!(!super::barrier_in_wide(&b.p, &b.st, &wide));

        // Indirect exit in structured metadata must fail closed (true) when a barrier exists.
        if let Some(exit) = b.st.exits.first_mut() {
            *exit = structure::LaneExit::Indirect;
        }
        wide.clear();
        wide.insert(0);
        assert!(super::barrier_in_wide(&b.p, &b.st, &wide));
    }

    #[test]
    fn barrier_in_wide_catches_backedge_through_post_dominator() {
        // CFG shape from review: d (barrier) -> body/q, body -> q, q -> d or exit.
        // q post-dominates d so branch_regions excludes q from d's region, yet q can
        // branch back to d on the next iteration.
        let body = scc_in_loop(false, true);
        let base = build_fixture(&body, 64, false);
        let barrier_block = base
            .p
            .blocks
            .iter()
            .find(|blk| blk.insts.iter().any(|i| i.name() == "s_barrier"))
            .expect("barrier block")
            .clone();
        let plain_block = base
            .p
            .blocks
            .iter()
            .find(|blk| !blk.insts.iter().any(|i| i.name() == "s_barrier"))
            .expect("plain block")
            .clone();

        let p = ir::Program {
            blocks: vec![barrier_block, plain_block.clone(), plain_block.clone(), plain_block],
            wave64: false,
            vgprs: base.p.vgprs,
            inputs: base.p.inputs.clone(),
        };
        let when = base
            .st
            .exits
            .iter()
            .find_map(|e| match e {
                structure::LaneExit::Branch { when, .. } => Some(when.clone()),
                _ => None,
            })
            .expect("branch condition");
        let mut st = base.st.clone();
        st.exits = vec![
            structure::LaneExit::Branch { when: when.clone(), taken: 1, not_taken: 2 },
            structure::LaneExit::Jump(2),
            structure::LaneExit::Branch { when, taken: 0, not_taken: 3 },
            structure::LaneExit::End,
        ];
        // Verify q=2 is indeed excluded from d=0's branch region.
        let regions = super::lower::branch_regions(&st, true).expect("structured regions");
        let (_, region0) = regions.iter().find(|(b, _)| *b == 0).expect("region for d=0");
        assert!(!region0[2], "post-dominator q=2 must be outside d=0's region");

        let wide: std::collections::HashSet<usize> = [0].into_iter().collect();
        assert!(
            super::barrier_in_wide(&p, &st, &wide),
            "backedge through post-dominator q=2 back to barrier header d=0 must be refused",
        );

        // Negative control: without the backedge from q=2 to d=0, d=0 runs once unconditionally.
        st.exits[2] = structure::LaneExit::Jump(3);
        assert!(
            !super::barrier_in_wide(&p, &st, &wide),
            "acyclic post-dominator q=2 -> exit must not refuse widening",
        );
    }

    #[test]
    fn translate_assuming_folds_synthetic_compute_mode_branch() {
        use crate::native::{ComputeIo, NativeProgram, ResourceType, RootParam, StageIo, UsedResource};

        // Compute shader reading a table pointer in s4 (slot 1) and mode flag in s0 (slot 0, dword 0).
        // If s0 == 0, stores 11 to UAV[0]; else stores 22 to UAV[0].
        const S_ENDPGM: u32 = 0xBF81_0000;
        let s_mov_b32 = |sdst: u32, ssrc: u32| 0xBE80_0000 | (sdst << 16) | (0x03 << 8) | ssrc;
        let s_load_dwordx4 =
            |sdst: u32, sbase: u32| [0x3D << 26 | 0x02 << 18 | sdst << 6 | (sbase >> 1), 125 << 25];
        let s_cmp_eq_u32 = |s: u32, k: u32| 0xBF00_0000 | (0x06 << 16) | ((128 + k) << 8) | s;
        let s_cbranch_scc0 = |rel: u32| 0xBF80_0000 | (0x04 << 16) | (rel & 0xFFFF);
        let s_branch = |rel: u32| 0xBF80_0000 | (0x02 << 16) | (rel & 0xFFFF);
        let v_mov_imm = |vdst: u32, k: u32| 0x7E00_0000 | (vdst << 17) | (0x01 << 9) | (128 + k);
        let buffer_store_dword = |vdata: u32, srsrc: u32, byte_off: u32| {
            [
                0x38 << 26 | 0x1C << 18 | (byte_off & 0xFFF),
                0x80 << 24 | ((srsrc >> 2) & 0x1F) << 16 | vdata << 8,
            ]
        };

        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        // if (s0 != 0) goto else_arm (skip 2 dwords: v_mov + s_branch)
        words.push(s_cmp_eq_u32(0, 0));
        words.push(s_cbranch_scc0(2));
        // then arm: v1 = 11; goto join (skip 1 dword: v_mov)
        words.push(v_mov_imm(1, 11));
        words.push(s_branch(1));
        // else arm: v1 = 22
        words.push(v_mov_imm(1, 22));
        // join: store v1 to buffer s[8:11]
        words.extend_from_slice(&buffer_store_dword(1, 8, 0));
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1,
                threads: [32, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let c = crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");

        let generic = super::emit(&c, &native, &p, &st, &io, &res).expect("generic emit");
        let generic_listing = super::shader::LISTING.with(|l| l.borrow().clone());

        let spec = super::lower::with_assumed_root_constants(&[(0, 0, 1)], || {
            super::emit(&c, &native, &p, &st, &io, &res)
        })
        .expect("specialized emit");
        let spec_listing = super::shader::LISTING.with(|l| l.borrow().clone());

        // Generic shader reads the root constant (slot 0, dword 0); specialized omits it.
        assert!(
            generic
                .user_data
                .iter()
                .any(|u| u.root == RootType::Constants && u.slot == 0 && u.dword == 0),
            "generic shader must read root constant (0, 0)"
        );
        assert!(
            !spec
                .user_data
                .iter()
                .any(|u| u.root == RootType::Constants && u.slot == 0 && u.dword == 0),
            "specialized shader must fold away root constant (0, 0)"
        );
        // Every remaining user_data entry in specialized matches generic at the exact same index.
        for u in &spec.user_data {
            assert!(
                generic.user_data.contains(u),
                "specialized user_data {u:?} must match generic {:?}",
                generic.user_data
            );
        }
        assert!(spec.user_data_dwords() <= generic.user_data_dwords());
        assert_eq!(spec.samplers, generic.samplers);
        assert_eq!(spec.root_cbvs, generic.root_cbvs);
        assert_eq!(spec.root_srvs, generic.root_srvs);
        assert_eq!(spec.root_uavs, generic.root_uavs);
        assert_eq!(spec.packed_shifts, generic.packed_shifts);
        assert_eq!(spec.promoted_cbvs, generic.promoted_cbvs);
        assert_eq!(spec.promoted_srvs, generic.promoted_srvs);

        // The conditional branch on s0 == 0 must disappear in the specialized listing.
        let count_cond_br = |txt: &str| txt.lines().filter(|l| l.contains("CondBr(")).count();
        let count_blocks = |txt: &str| txt.lines().filter(|l| l.starts_with("block ")).count();
        assert!(
            count_cond_br(&spec_listing) < count_cond_br(&generic_listing),
            "expected fewer CondBr after folding (generic={}, spec={})\n--- generic ---\n{generic_listing}\n--- spec ---\n{spec_listing}",
            count_cond_br(&generic_listing),
            count_cond_br(&spec_listing),
        );
        assert!(
            count_blocks(&spec_listing) < count_blocks(&generic_listing),
            "expected fewer reachable blocks after folding (generic={}, spec={})",
            count_blocks(&generic_listing),
            count_blocks(&spec_listing),
        );
        assert!(
            spec.dxil.len() < generic.dxil.len(),
            "expected smaller DXIL after folding: generic={} spec={}",
            generic.dxil.len(),
            spec.dxil.len()
        );
    }

    #[test]
    fn translate_assuming_folds_real_corpus_lighting_compute_shader() {
        // Real corpus shader: rank #2 compute program `8d7bf99583310094` (0.289 ms/frame,
        // phase 1: lighting), which switches across 4 mode arms on root constant (slot=2, dword=1).
        let path = std::path::Path::new(r"E:\vt\tmp\night-compute\in\8d7bf99583310094");
        let Ok(container) = std::fs::read(path) else {
            // Skip cleanly on environments without the local corpus checkout.
            return;
        };

        let generic = super::translate(&container).expect("generic translate of 8d7bf99583310094");
        let generic_listing = super::shader::LISTING.with(|l| l.borrow().clone());

        let spec = super::translate_assuming(&container, &[(2, 1, 1)])
            .expect("specialized translate of 8d7bf99583310094 with mode=1");
        let spec_listing = super::shader::LISTING.with(|l| l.borrow().clone());

        // Generic reads (slot=2, dword=1); specialized folds it away completely.
        assert!(
            generic
                .user_data
                .iter()
                .any(|u| u.root == crate::RootType::Constants && u.slot == 2 && u.dword == 1),
            "expected generic 8d7bf99583310094 to read root constant (slot=2, dword=1)"
        );
        assert!(
            !spec
                .user_data
                .iter()
                .any(|u| u.root == crate::RootType::Constants && u.slot == 2 && u.dword == 1),
            "expected specialized 8d7bf99583310094 to fold away root constant (slot=2, dword=1)"
        );
        // Binding interface compatibility with generic pipeline.
        assert_eq!(spec.stage, generic.stage);
        assert!(spec.user_data_dwords() <= generic.user_data_dwords());
        for u in &spec.user_data {
            assert!(
                generic.user_data.contains(u),
                "specialized user_data {u:?} missing from generic"
            );
        }
        assert_eq!(spec.samplers, generic.samplers);
        assert_eq!(spec.static_samplers, generic.static_samplers);
        assert_eq!(spec.root_cbvs, generic.root_cbvs);
        assert_eq!(spec.root_srvs, generic.root_srvs);
        assert_eq!(spec.root_uavs, generic.root_uavs);
        assert_eq!(spec.half_views, generic.half_views);
        assert_eq!(spec.root_indexed_views, generic.root_indexed_views);
        assert_eq!(spec.packed_shifts, generic.packed_shifts);
        assert_eq!(spec.promoted_cbvs, generic.promoted_cbvs);
        assert_eq!(spec.promoted_srvs, generic.promoted_srvs);

        // Folding mode=1 eliminates dead mode arms and conditional branches.
        let count_cond_br = |txt: &str| txt.lines().filter(|l| l.contains("CondBr(")).count();
        let count_blocks = |txt: &str| txt.lines().filter(|l| l.starts_with("block ")).count();
        assert!(
            count_cond_br(&spec_listing) < count_cond_br(&generic_listing),
            "expected fewer CondBr in folded 8d7bf99583310094 (generic={}, spec={})",
            count_cond_br(&generic_listing),
            count_cond_br(&spec_listing),
        );
        assert!(
            count_blocks(&spec_listing) < count_blocks(&generic_listing),
            "expected fewer reachable blocks in folded 8d7bf99583310094 (generic={}, spec={})",
            count_blocks(&generic_listing),
            count_blocks(&spec_listing),
        );
        assert!(
            spec.dxil.len() < generic.dxil.len(),
            "expected smaller DXIL for folded 8d7bf99583310094 (generic={} B, spec={} B)",
            generic.dxil.len(),
            spec.dxil.len(),
        );

        // Validate the folded DXIL container with dxil.dll if installed on this host.
        let validator_path = super::validator::Validator::default_path();
        if let Ok(mut validator) = super::validator::Validator::load(validator_path.as_deref()) {
            let mut copy = spec.dxil.clone();
            validator
                .validate(&mut copy)
                .expect("folded 8d7bf99583310094 DXIL must pass dxil.dll validation");
        }
    }

    #[test]
    fn translate_assuming_preserves_binding_form_under_direct_bindings_a() {
        const CHILD: &str = "XIAOHU_TEST_COMPUTE_SPEC_DIRECT_A";
        if std::env::var(CHILD).as_deref() != Ok("1") {
            let test = std::thread::current().name().unwrap().to_owned();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env("XIAOHU_DIRECT_BINDINGS", "a")
                .env_remove("VICTORY_DIRECT_BINDINGS")
                .status()
                .expect("spawn direct-bindings=a child test");
            assert!(status.success(), "direct-bindings=a child test failed");
            return;
        }

        assert_eq!(
            super::direct_bindings(),
            super::DirectBindings::PhaseA,
            "child test must run with XIAOHU_DIRECT_BINDINGS=a active"
        );

        // 1. Always-running synthetic compute shader: promotes table CBV (entry 0) to
        //    root CBV `b0, space 2`, packs shifts for table UAV (entry 1), and branches
        //    on root constant `s0` (slot 0, dword 0).
        use crate::native::{ComputeIo, NativeProgram, ResourceType, RootParam, StageIo, UsedResource};
        const S_ENDPGM: u32 = 0xBF81_0000;
        let s_mov_b32 = |sdst: u32, ssrc: u32| 0xBE80_0000 | (sdst << 16) | (0x03 << 8) | ssrc;
        let s_load_dwordx4_off = |sdst: u32, sbase: u32, byte_off: u32| {
            [
                (0x3D << 26) | (0x02 << 18) | (sdst << 6) | (sbase >> 1),
                (125 << 25) | (byte_off & 0x1F_FFFF),
            ]
        };
        let s_buffer_load_dword_off = |sdst: u32, sbase: u32, byte_off: u32| {
            [
                (0x3D << 26) | (0x08 << 18) | (sdst << 6) | (sbase >> 1),
                (125 << 25) | (byte_off & 0x1F_FFFF),
            ]
        };
        let s_cmp_eq_u32 = |s: u32, k: u32| 0xBF00_0000 | (0x06 << 16) | ((128 + k) << 8) | s;
        let s_cbranch_scc0 = |rel: u32| 0xBF80_0000 | (0x04 << 16) | (rel & 0xFFFF);
        let s_branch = |rel: u32| 0xBF80_0000 | (0x02 << 16) | (rel & 0xFFFF);
        let v_mov_b32 = |vdst: u32, ssrc: u32| 0x7E00_0000 | (vdst << 17) | (0x01 << 9) | ssrc;
        let buffer_store_dword = |vdata: u32, srsrc: u32, byte_off: u32| {
            [
                (0x38 << 26) | (0x1C << 18) | (byte_off & 0xFFF),
                (0x80 << 24) | (((srsrc >> 2) & 0x1F) << 16) | (vdata << 8),
            ]
        };

        let mut words = vec![s_mov_b32(5, 128)];
        words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0)); // table entry 0: CBV
        words.extend_from_slice(&s_load_dwordx4_off(12, 4, 32)); // table entry 1: UAV
        // if (s0 != 0) goto else_arm (skip 3 dwords: s_buffer_load_dword (2) + s_branch (1))
        words.push(s_cmp_eq_u32(0, 0));
        words.push(s_cbranch_scc0(3));
        // then arm: read CBV offset 16 into s16; jump past else arm (2 dwords)
        words.extend_from_slice(&s_buffer_load_dword_off(16, 8, 16));
        words.push(s_branch(2));
        // else arm: read CBV offset 32 into s16
        words.extend_from_slice(&s_buffer_load_dword_off(16, 8, 32));
        // join: store s16 to UAV
        words.push(v_mov_b32(1, 16));
        words.extend_from_slice(&buffer_store_dword(1, 12, 0));
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![
                UsedResource {
                    kind: ResourceType::Cbv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 8,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
            ],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1,
                threads: [32, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let c = crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");

        let generic = super::emit(&c, &native, &p, &st, &io, &res).expect("generic emit (Phase A)");
        let generic_listing = super::shader::LISTING.with(|l| l.borrow().clone());
        let spec = super::lower::with_assumed_root_constants(&[(0, 0, 1)], || {
            super::emit(&c, &native, &p, &st, &io, &res)
        })
        .expect("specialized emit (Phase A)");
        let spec_listing = super::shader::LISTING.with(|l| l.borrow().clone());

        assert!(generic.packed_shifts, "Phase A generic must enable packed_shifts");
        assert!(
            !generic.promoted_cbvs.is_empty(),
            "Phase A generic must promote table CBV"
        );
        assert_eq!(spec.packed_shifts, generic.packed_shifts);
        assert_eq!(spec.promoted_cbvs, generic.promoted_cbvs);
        assert_eq!(spec.promoted_srvs, generic.promoted_srvs);
        assert_eq!(spec.root_cbvs, generic.root_cbvs);
        assert_eq!(spec.root_srvs, generic.root_srvs);
        assert_eq!(spec.root_uavs, generic.root_uavs);
        assert_eq!(spec.samplers, generic.samplers);
        assert!(spec.user_data_dwords() <= generic.user_data_dwords());
        assert!(spec.user_data.iter().all(|u| generic.user_data.contains(u)));
        assert!(!spec.user_data.iter().any(|u| u.root == RootType::Constants && u.slot == 0 && u.dword == 0));

        let count_cond_br = |txt: &str| txt.lines().filter(|l| l.contains("CondBr(")).count();
        assert!(
            count_cond_br(&spec_listing) < count_cond_br(&generic_listing),
            "Phase A specialized shader must fold away mode CondBr"
        );
        assert!(spec.dxil.len() < generic.dxil.len());

        let validator_path = super::validator::Validator::default_path();
        if let Ok(mut validator) = super::validator::Validator::load(validator_path.as_deref()) {
            let mut copy = spec.dxil.clone();
            validator
                .validate(&mut copy)
                .expect("Phase A specialized synthetic CS must pass dxil.dll validation");
        }

        // 2. Real corpus rank #2 lighting compute shader under XIAOHU_DIRECT_BINDINGS=a.
        let path = std::path::Path::new(r"E:\vt\tmp\night-compute\in\8d7bf99583310094");
        if let Ok(container) = std::fs::read(path) {
            let gen_real = super::translate(&container).expect("Phase A generic 8d7bf99583310094");
            let gen_real_listing = super::shader::LISTING.with(|l| l.borrow().clone());
            let spec_real = super::translate_assuming(&container, &[(2, 1, 1)])
                .expect("Phase A specialized 8d7bf99583310094");
            let spec_real_listing = super::shader::LISTING.with(|l| l.borrow().clone());

            assert!(gen_real.packed_shifts, "Phase A corpus shader must pack shifts");
            assert_eq!(spec_real.packed_shifts, gen_real.packed_shifts);
            assert_eq!(spec_real.promoted_cbvs, gen_real.promoted_cbvs);
            assert_eq!(spec_real.promoted_srvs, gen_real.promoted_srvs);
            assert_eq!(spec_real.samplers, gen_real.samplers);
            assert_eq!(spec_real.static_samplers, gen_real.static_samplers);
            assert_eq!(spec_real.root_cbvs, gen_real.root_cbvs);
            assert_eq!(spec_real.root_srvs, gen_real.root_srvs);
            assert_eq!(spec_real.root_uavs, gen_real.root_uavs);
            assert_eq!(spec_real.half_views, gen_real.half_views);
            assert_eq!(spec_real.root_indexed_views, gen_real.root_indexed_views);
            assert!(spec_real.user_data_dwords() <= gen_real.user_data_dwords());
            assert!(spec_real.user_data.iter().all(|u| gen_real.user_data.contains(u)));
            assert!(count_cond_br(&spec_real_listing) < count_cond_br(&gen_real_listing));
            assert!(spec_real.dxil.len() < gen_real.dxil.len());

            if let Ok(mut validator) = super::validator::Validator::load(validator_path.as_deref()) {
                let mut copy = spec_real.dxil.clone();
                validator
                    .validate(&mut copy)
                    .expect("Phase A folded 8d7bf99583310094 DXIL must pass dxil.dll validation");
            }
        }
    }

    #[test]
    fn parse_dxil_opt_handles_aliases_case_and_canonical_key() {
        use super::{
            bitcode::opt::{DXIL_ALL, DXIL_BARRIERS, DXIL_MUL, DXIL_QUAD, DXIL_REGS, DXIL_WAVE},
            dxil_opt_canonical, dxil_opt_effective_for, parse_dxil_opt,
        };
        assert_eq!(parse_dxil_opt(None, None), 0);
        assert_eq!(parse_dxil_opt(Some(""), None), 0);
        assert_eq!(parse_dxil_opt(Some("0"), None), 0);
        assert_eq!(parse_dxil_opt(Some("off"), None), 0);
        assert_eq!(parse_dxil_opt(Some("none"), Some("barriers")), 0);
        assert_eq!(parse_dxil_opt(Some("  "), Some("BARRIERS")), DXIL_BARRIERS);
        assert_eq!(parse_dxil_opt(Some("barriers"), None), DXIL_BARRIERS);
        assert_eq!(parse_dxil_opt(Some("mul"), None), DXIL_MUL);
        assert_eq!(parse_dxil_opt(Some("quad"), None), DXIL_QUAD);
        assert_eq!(parse_dxil_opt(Some("wave"), None), DXIL_WAVE);
        assert_eq!(parse_dxil_opt(Some("regs"), None), DXIL_REGS);
        assert_eq!(
            parse_dxil_opt(Some("regs, wave, quad, mul, barriers"), None),
            DXIL_ALL
        );
        assert_eq!(parse_dxil_opt(Some("all"), None), DXIL_ALL);
        assert_eq!(parse_dxil_opt(Some("unknown,barriers"), None), DXIL_BARRIERS);
        assert_eq!(dxil_opt_canonical(0), None);
        assert_eq!(dxil_opt_canonical(DXIL_BARRIERS), Some("barriers".into()));
        assert_eq!(
            dxil_opt_canonical(DXIL_ALL),
            Some("barriers,mul,quad,wave,regs".into())
        );
        // `wave` is NVIDIA-only inside the switch; `regs` is generic across vendors.
        assert_eq!(dxil_opt_effective_for(DXIL_WAVE, false), 0);
        assert_eq!(dxil_opt_effective_for(DXIL_WAVE, true), DXIL_WAVE);
        assert_eq!(dxil_opt_effective_for(DXIL_REGS, false), DXIL_REGS);
        assert_eq!(
            dxil_opt_effective_for(DXIL_ALL, false),
            DXIL_ALL & !DXIL_WAVE
        );
        assert_eq!(dxil_opt_effective_for(DXIL_ALL, true), DXIL_ALL);
    }

    #[test]
    fn quad_mask_ps_user_zero_opt_in_and_default_off_byte_identical() {
        use super::container::SigElement;
        use super::lower::TEST_HOST_NVIDIA;
        use super::{TEST_QUAD_MASK_ZERO, quad_mask_ps, quad_mask_zero_count};

        // Build a minimal VS DXIL container exporting SV_Position.
        let mut vs = super::shader::Shader::new(false);
        vs.outputs.push(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xF,
            half: false,
        });
        let b = vs.entry;
        let zero_f = vs.m.f32(0.0f32.to_bits());
        let id = vs.m.i32(0);
        let row = vs.m.i32(0);
        for c in 0..4u8 {
            let col = vs.m.i8(c);
            vs.op(
                b,
                "storeOutput.f32",
                super::bitcode::Attr::NoUnwind,
                vs.t.void,
                5,
                &[id, row, col, zero_f],
            );
        }
        vs.m.terminate(b, super::bitcode::Term::Ret);
        let first = vs.finish();

        struct Reset(Option<bool>, Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_HOST_NVIDIA.set(self.0);
                TEST_QUAD_MASK_ZERO.set(self.1);
            }
        }
        let run = |nvidia: bool, qm_zero: bool| {
            let _r = Reset(
                TEST_HOST_NVIDIA.replace(Some(nvidia)),
                TEST_QUAD_MASK_ZERO.replace(Some(qm_zero)),
            );
            let out = quad_mask_ps(&first).expect("quad_mask_ps");
            let listing = super::shader::LISTING.with(|l| l.borrow().clone());
            (out, listing)
        };

        let (off, _) = run(true, false);
        let (off2, _) = run(true, false);
        assert_eq!(off.dxil, off2.dxil, "default-off quad_mask_ps must be deterministic");
        assert_eq!(off.user_data.len(), 1);
        assert_eq!(off.user_data[0].root, RootType::Other(super::USER_QUAD_MASK));

        let before = quad_mask_zero_count();
        let (on_nv, listing_nv) = run(true, true);
        let after = quad_mask_zero_count();
        assert!(after > before, "expected quad_mask_zero counter to increment");
        assert_ne!(on_nv.dxil, off.dxil);
        assert_eq!(on_nv.user_data.len(), 2);
        assert_eq!(on_nv.user_data[1].root, RootType::Other(super::USER_ZERO));
        assert!(
            listing_nv.matches("[Int(59),").count() >= 2,
            "expected dynamic second cbufferLoadLegacy (opcode 59) in quad_mask_ps:\n{listing_nv}"
        );
        assert!(
            listing_nv.contains("Extract(%2, 1)") && listing_nv.contains("[Int(59), %1, %3]"),
            "second cbufferLoadLegacy must index by extracted USER_ZERO:\n{listing_nv}"
        );

        let validator_path = super::validator::Validator::default_path();
        if let Ok(mut validator) = super::validator::Validator::load(validator_path.as_deref()) {
            let mut copy = on_nv.dxil.clone();
            validator
                .validate(&mut copy)
                .expect("USER_ZERO quad_mask_ps must pass dxil.dll validation");
        }

        // Non-NVIDIA host: switch ON must match OFF byte-for-byte.
        let (on_non_nv, _) = run(false, true);
        assert_eq!(on_non_nv.dxil, off.dxil);
    }
}

/// `XIAOHU_LOOP_REPORT`'s words, in a build with the `diagnostics` feature
/// (without it the report is always off): `cargo test -p xiaohu-shader
/// --features diagnostics`.
#[cfg(all(test, feature = "diagnostics"))]
mod loop_report_word_tests {
    const EXPECT: &str = "TEST_LOOP_REPORT_EXPECT";

    fn child(value: &str, expect: &str) -> Result<(), String> {
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "emit::loop_report_word_tests::loop_report_reads_its_words",
                "--test-threads=1",
            ])
            .env(EXPECT, expect)
            .env("XIAOHU_LOOP_REPORT", value)
            .output()
            .expect("the test binary started again");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if out.status.success() && said.contains("1 passed;") {
            Ok(())
        } else {
            Err(said)
        }
    }

    #[test]
    fn loop_report_reads_its_words() {
        match std::env::var(EXPECT).as_deref() {
            Ok("on") => assert!(super::loop_report()),
            Ok("off") => assert!(!super::loop_report()),
            Ok(other) => panic!("{EXPECT} is {other:?}"),
            Err(_) => {
                for value in ["0", " 0 ", "off", "false", "no", ""] {
                    child(value, "off")
                        .unwrap_or_else(|said| panic!("{value:?} did not read as off:\n{said}"));
                }
                for value in ["1", "on"] {
                    child(value, "on")
                        .unwrap_or_else(|said| panic!("{value:?} did not read as on:\n{said}"));
                }
            }
        }
    }
}
