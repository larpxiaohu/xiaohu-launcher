//! Indirect execution's arguments, bounded before the GPU reads them. The
//! title's own compute passes write most of them; a pass we drop or
//! translate wrongly leaves whatever the memory held, and a draw of four
//! billion vertices or a dispatch past the host's limits runs until the
//! host resets the display driver. So active records are copied and clamped
//! on the GPU into a device-local scratch buffer, just before execution, by a
//! compute shader of ours (HLSL compiled by the system's compiler; a 5.1
//! shader with its root signature inside), leaving the title's argument and
//! count buffers untouched.
//!
//! Each clamp of a recording writes a place of the list's scratch buffer
//! of its own (`HostList::indirect_slot`), which stays in the common state
//! as the host copies do: what orders the record's write before the
//! clamp's read is the title's barrier to execute-indirect, widened to the
//! clamp's compute read (`crate::barriers` `Read::widen`), and the clamp's
//! write before the fetch one global barrier after it
//! (`crate::barriers::Wait::ClampAfter`). The budget's words are touched
//! by atomics only (in the source below), between clamps unordered. The
//! executions that read the scratch record no barrier of their own.
//!
//! When a count buffer is given, threads at or past `min(max, count)` return
//! immediately without charging the list's budget or reading uninitialized
//! tail slots. Each list has a budget (2^27 vertex instances or threads,
//! groups counted as 64 threads, mesh groups as 128): active records past it
//! run empty, saturating without 32-bit wraparound so a list of thousands of
//! garbage records cannot run for seconds either.
//!
//! A draw record of 2^23 or more vertices or indices an instance, and a
//! mesh record over 65,535 groups, is a slot the title has not filled (it
//! leaves all ones there): such a record runs empty and charges nothing.
//!
//! shortcut: the bounds (below 2^23 vertices an instance, 2^26 vertex
//! instances, 65,535 groups per dimension and 2^20 per dispatch,
//! one-dimensional mesh dispatches, the budget) cut legitimate work beyond them; raise them if
//! the title needs more.

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

// Written for both compilers `D3DCompile` may be: Microsoft's and, under
// Wine, vkd3d-shader's, which lacks `ByteAddressBuffer`/`RWByteAddressBuffer`
// methods, `[allow_uav_condition]`, and embedded `[RootSignature(...)]`.
// Root SRVs/UAVs take structured word buffers identically.
#[cfg(test)]
pub(crate) const SOURCE_FOR_TESTS: &str = SOURCE;

const SOURCE: &str = r#"
cbuffer Record : register(b0) {
    uint kind;
    uint stride;
    uint records;
    uint args_offset;
    // Bit 0: a count buffer bounds the records. Bit 2: one dispatch,
    // written as SPLIT records of at most 65,535 groups in x each. Bit 3:
    // the check below.
    uint has_count;
    // (In the check: the program's tag.)
    uint count_offset;
};
StructuredBuffer<uint> src_args : register(t0);
StructuredBuffer<uint> count_buf : register(t1);
RWStructuredBuffer<uint> dst_args : register(u0);
// The list's work so far (vertex instances, threads): past the budget,
// records run empty.
RWStructuredBuffer<uint> budget : register(u1);
static const uint BUDGET = 1u << 27;
// The vertices or indices an instance from which a draw record runs empty.
static const uint MOST_DRAW = 1u << 23;
// Groups of one dispatch; more run empty.
static const uint GROUPS = 1u << 20;
#ifdef SINGLE_RECORD
[numthreads(1, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
#else
// Each group charges the budget once: the costs of its records go here,
// one thread charges their sum, saturating as each record would in lane
// order, and every thread then reads whether its own record fitted. A
// compare and swap per record, 64 threads racing for one word, cost a
// round for each record, and in memory the CPU maps (where the
// budget was) every atomic crosses the bus on a card of its own.
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint group_all_fit;
groupshared uint largest_asked;
groupshared uint all_asked;
groupshared uint changed_count;
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
#endif
    uint eff_count = records;
    // Bit 3: the check of one dispatch record executed as made (one group,
    // diagnostics): budget word 7 counts a record that asks more than
    // 65,535 groups in a dimension, word 8 takes the largest x, word 9 the
    // tag of a program whose record did. No record is active then: nothing
    // else is charged or written.
    if ((has_count & 8u) != 0) {
        if (id.x == 0) {
            uint at = args_offset / 4u;
            uint3 given = uint3(src_args[at], src_args[at + 1u], src_args[at + 2u]);
            uint was;
            if (max(given.x, max(given.y, given.z)) > 65535u) {
                InterlockedAdd(budget[7], 1u, was);
                InterlockedMax(budget[9], count_offset, was);
            }
            InterlockedMax(budget[8], given.x, was);
        }
        eff_count = 0;
    }
    bool split = (has_count & 4u) != 0;
    if ((has_count & 1u) != 0) {
        eff_count = min(eff_count, count_buf[count_offset / 4u]);
    }
    // Threads past the records take part in the group's charge (cost 0)
    // and store nothing.
    bool active = id.x < eff_count;
    uint stride_words = stride / 4u;
    uint src_at = (args_offset / 4u) + id.x * stride_words;
    uint dst_at = id.x * stride_words;
    uint rkind = kind;
    uint cost = 0;
    uint asked = 0;
    uint2 draw_counts = uint2(0, 0);
    uint3 groups = uint3(0, 0, 0);
    uint3 orig = uint3(0, 0, 0);
#ifndef SINGLE_RECORD
    if (gi == 0) {
        largest_asked = 0;
        all_asked = 0;
        changed_count = 0;
        group_all_fit = 0;
    }
#endif
    if (active && rkind <= 1) {
        // Draws: vertex or index count, then instances. Reject unfilled
        // 0xFFFFFFFF / garbage counts instead of clamping to 16M OOB vertices.
        uint2 want = uint2(src_args[src_at], src_args[src_at + 1u]);
        orig = uint3(want.x, want.y, 0u);
        // A record of MOST_DRAW vertices or indices an instance, or more, is
        // no draw of the title's (a slot it has not filled): it runs empty
        // and charges nothing (a window checker found 90 records of 2^24
        // vertices in one list).
        if (want.x >= MOST_DRAW) {
            want = uint2(0, 0);
        }
        uint count = want.x;
        uint instances = min(want.y, (1u << 26) / max(count, 1u));
        cost = count * instances;
        draw_counts = uint2(count, instances);
    } else if (active && rkind == 2) {
        uint3 given = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        orig = given;
        uint3 g = min(given, uint3(65535u, 65535u, 65535u));
        // In parts: one dimension, and not the garbage of an argument
        // nothing wrote.
        if (split && g.y <= 1u && g.z <= 1u && given.x <= SPLIT * 65535u) {
            g.x = given.x;
        }
        // x * y fits 32 bits; the whole count may not.
        if (g.z != 0 && g.x * g.y > GROUPS / g.z) {
            g = uint3(0, 0, 0);
        }
        // A dispatch in parts is not charged to the list's budget: it is
        // bounded above (GROUPS, and SPLIT times 65,535 in x), and a list
        // with several of them at native 4K must not drop later ones.
        cost = split ? 0u : g.x * g.y * g.z * 64u;
        groups = g;
    } else if (active) {
        // Mesh dispatches: the console's are one-dimensional. Reject empty or
        // unfilled (> 65535, e.g. 0xFFFFFFFF) counts; promote valid 1D args
        // (g.x, 0, 0) to (g.x, 1, 1) for D3D12 DispatchMesh.
        uint3 g = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        orig = g;
        // A record over the most a dispatch runs is a slot the title has
        // not filled (all ones): empty, and not counted as asked either.
        // As 65,535 groups, its meshlets would read through the garbage
        // beside it, past every buffer.
        if (g.x > 65535u) {
            g = uint3(0, 0, 0);
        }
        asked = g.x;
        if (g.x == 0u) {
            g = uint3(0, 0, 0);
        } else {
            g = uint3(g.x, 1u, 1u);
        }
        cost = g.x * g.y * g.z * 128u;
        groups = g;
    }
#ifdef SINGLE_RECORD
    // A count buffer can suppress even the only record.
    if (!active) return;
    bool over = false;
    if (cost != 0) {
        uint before;
        InterlockedOr(budget[0], 0, before);
        while (before < BUDGET) {
            uint next = before + min(cost, BUDGET - before);
            uint prev;
            InterlockedCompareExchange(budget[0], before, next, prev);
            if (prev == before) break;
            before = prev;
        }
        // Charge the remaining budget even when the record cannot run.
        over = before >= BUDGET || cost > BUDGET - before;
    }
    uint largest_asked = asked;
    uint all_asked = asked;
    uint n = 1u;
    uint changed_count = 0u;
#else
    costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && rkind > 2 && asked != 0) {
        // Diagnostics, in the budget buffer's next words (below): the
        // largest group count a mesh record asked for, and the groups
        // asked in all.
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    // The group's own records: none for a group past a count buffer's
    // count (an execution may ask for thousands and count a few), which
    // touches the budget not at all, as its threads did not before.
    uint first = id.x - gi;
    uint n = eff_count > first ? min(64u, eff_count - first) : 0u;
    if (gi == 0 && n > 0) {
        // Pre-sum the group's cost once, breaking immediately with sticky
        // `BUDGET + 1u` on overflow so `BUDGET - total_cost` can never
        // underflow or wrap 32-bit unsigned arithmetic. When the whole group
        // fits, the CAS retries in O(1) and skips the per-record `fits[]`
        // pass; otherwise we fall back to the exact lane-order saturating walk.
        uint total_cost = 0;
        for (uint j = 0; j < n; j++) {
            uint c = costs[j];
            if (c > BUDGET - total_cost) {
                total_cost = BUDGET + 1u;
                break;
            }
            total_cost += c;
        }
        if (total_cost == 0) {
            group_all_fit = 1u;
        } else {
            uint before;
            InterlockedOr(budget[0], 0, before);
            bool all_fit = false;
            while (before < BUDGET) {
                uint next;
                if (total_cost <= BUDGET - before) {
                    next = before + total_cost;
                    all_fit = true;
                } else {
                    all_fit = false;
                    next = before;
                    for (uint j = 0; j < n; j++) {
                        uint c = costs[j];
                        if (c > 0 && next < BUDGET) {
                            next = (BUDGET - next <= c) ? BUDGET : (next + c);
                        }
                    }
                }
                if (next == before) break;
                uint prev;
                InterlockedCompareExchange(budget[0], before, next, prev);
                if (prev == before) break;
                before = prev;
            }
            if (all_fit && before < BUDGET) {
                group_all_fit = 1u;
            } else {
                uint at = before;
                for (uint k = 0; k < n; k++) {
                    uint c = costs[k];
                    uint fit = 1;
                    if (c > 0) {
                        fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                        at = (at >= BUDGET || BUDGET - at <= c) ? BUDGET : (at + c);
                    }
                    fits[k] = fit;
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    bool over = active && group_all_fit == 0u && fits[gi] == 0u;
#endif
    if (active) {
        // Diagnostics, budget words 5 and 6: aggregate changed records in
        // group-shared memory instead of issuing per-thread global atomics,
        // reusing the cached original words instead of re-reading src_args.
        bool changed;
        if (rkind <= 1) {
            uint2 out2 = over ? uint2(0, 0) : draw_counts;
            changed = out2.x != orig.x || out2.y != orig.y;
        } else {
            uint3 out3 = over ? uint3(0, 0, 0) : groups;
            changed = out3.x != orig.x || out3.y != orig.y || out3.z != orig.z;
        }
        if (changed) {
#ifdef SINGLE_RECORD
            changed_count = 1u;
#else
            uint was;
            InterlockedAdd(changed_count, 1u, was);
#endif
        }
    }
#ifndef SINGLE_RECORD
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0)
#endif
    {
        uint was;
        if (rkind > 2 && all_asked != 0) {
            InterlockedMax(budget[1], largest_asked, was);
            InterlockedAdd(budget[2], all_asked, was);
        }
        InterlockedAdd(budget[6], n, was);
        if (changed_count != 0) {
            InterlockedAdd(budget[5], changed_count, was);
        }
    }
    if (!active) {
        return;
    }
    if (rkind <= 1) {
        if (over) {
            draw_counts = uint2(0, 0);
        }
        dst_args[dst_at] = draw_counts.x;
        dst_args[dst_at + 1u] = draw_counts.y;
        for (uint off = 2u; off < stride_words; off += 1u) {
            dst_args[dst_at + off] = src_args[src_at + off];
        }
    } else {
        if (over) {
            groups = uint3(0, 0, 0);
        }
        if (split) {
            for (uint part = 0; part < SPLIT; part++) {
                uint before = part * 65535u;
                uint x = groups.x > before ? min(groups.x - before, 65535u) : 0u;
                dst_args[dst_at + part * 3u] = x;
                dst_args[dst_at + part * 3u + 1u] = groups.y;
                dst_args[dst_at + part * 3u + 2u] = groups.z;
            }
            return;
        }
        dst_args[dst_at] = groups.x;
        dst_args[dst_at + 1u] = groups.y;
        dst_args[dst_at + 2u] = groups.z;
        for (uint off = 3u; off < stride_words; off += 1u) {
            dst_args[dst_at + off] = src_args[src_at + off];
        }
    }
}
"#;

pub(crate) struct Clamp {
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso: ID3D12PipelineState,
    single: Option<ID3D12PipelineState>,
}

fn select_pipeline<T>(records: u32, general: T, single: Option<T>) -> T {
    if records == 1 { single.unwrap_or(general) } else { general }
}

fn parse_default_off_switch(primary: Option<&str>, alias: Option<&str>) -> bool {
    let raw = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    matches!(
        raw.map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

/// Opt-in specialized `[numthreads(1, 1, 1)]` clamp PSO for single-record
/// indirect passes (`XIAOHU_INDIRECT_SINGLE_CLAMP`, alias
/// `VICTORY_INDIRECT_SINGLE_CLAMP`, default OFF).
fn single_clamp_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        let primary = std::env::var("XIAOHU_INDIRECT_SINGLE_CLAMP").ok();
        let alias = std::env::var("VICTORY_INDIRECT_SINGLE_CLAMP").ok();
        parse_default_off_switch(primary.as_deref(), alias.as_deref())
    })
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Clamp {}
// SAFETY: as above.
unsafe impl Sync for Clamp {}

static CLAMP: std::sync::OnceLock<Option<Clamp>> = std::sync::OnceLock::new();

/// An unknown future program may use OVER or the diagnostics check. Only
/// a permanent pipeline failure rules both out across command lists.
pub(crate) fn may_read_arguments() -> bool {
    !matches!(CLAMP.get(), Some(None))
}

fn clamp() -> Option<&'static Clamp> {
    CLAMP
        .get_or_init(|| match make() {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "no argument clamp: indirect execution dropped");
                None
            }
        })
        .as_ref()
}

/// The clamp's pipeline: one of our own that any run can make, for what
/// the host says of itself in a pipeline's cached blob
/// (`crate::pipeline::blobs`).
pub(crate) fn own_pipeline() -> Option<&'static ID3D12PipelineState> {
    clamp().map(|c| &c.pso)
}

/// Pre-compiles the indirect-argument clamp compute pipeline off-frame on
/// `alloc_bg` (`XIAOHU_HELPER_PREWARM`) so recording threads do not stall on
/// `D3DCompile` + `CreateComputePipelineState` during the first 3D frame.
pub(crate) fn prewarm_clamp() -> bool {
    clamp().is_some()
}

fn make() -> windows::core::Result<Clamp> {
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    make_with_single(device, single_clamp_enabled())
}

fn make_with_single(device: &ID3D12Device, with_single: bool) -> windows::core::Result<Clamp> {
    let mode = split_mode();
    let mut clamp = make_from(device, &mode.source())?;
    if with_single {
        match compile_pipeline(device, &clamp.root, &mode.single_source()) {
            Ok(pso) => clamp.single = Some(pso),
            Err(e) => tracing::warn!(
                error = %e,
                "argument clamp: using general pipeline for single records (said once)"
            ),
        }
    }
    Ok(clamp)
}

#[cfg(test)]
fn make_for(device: &ID3D12Device) -> windows::core::Result<Clamp> {
    make_with_single(device, true)
}

/// Returns the clamp HLSL source matching `parts` (`SPLIT_FOUR` default, or
/// `SPLIT_TWO` when `XIAOHU_INDIRECT_SPLIT4=0` restores the previous two-part
/// split and budget-charging behaviour).
fn shader_source(parts: u32) -> String {
    if parts == SPLIT_TWO {
        format!(
            "static const uint SPLIT = 2;\n{}",
            SOURCE.replacen(
                "cost = split ? 0u : g.x * g.y * g.z * 64u;",
                "cost = g.x * g.y * g.z * 64u;",
                1,
            )
        )
    } else {
        format!("static const uint SPLIT = {parts};\n{SOURCE}")
    }
}

/// The clamp compiled from `source` (also `crate::indirect_batch`'s
/// pipeline: the same root signature).
pub(crate) fn make_from(device: &ID3D12Device, source: &str) -> windows::core::Result<Clamp> {
    let root = root_signature(device)?;
    let pso = compile_pipeline(device, &root, source)?;
    Ok(Clamp { root, pso, single: None })
}

fn compile_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    source: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("clamp"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("argument clamp: its shader did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes.
    unsafe {
        let bytes =
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let _igc = crate::intelgen::igc_lock();
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        crate::host::name(&pso, || "layer: indirect guard".to_owned());
        Ok(pso)
    }
}

/// Constants b0 (six words), SRVs t0..t1, and UAVs u0..u1.
fn root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    crate::host::root_signature_from_params(
        device,
        &[
            crate::host::root_param_constants(0, 6),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        ],
    )
}

/// Minimum record byte stride for a supported PC indirect argument `kind`.
pub(crate) fn min_stride(kind: u32) -> Option<u32> {
    match kind {
        0 => Some(16),
        1 => Some(20),
        2 | 10 => Some(12),
        _ => None,
    }
}

/// Validates record alignment and returns the scratch byte size `stride * records`.
fn validate_layout(
    (kind, stride, records): (u32, u32, u32),
    src_offset: u64,
    count_offset: Option<u64>,
) -> Option<u64> {
    let min = min_stride(kind)?;
    if stride < min || !stride.is_multiple_of(4) || !src_offset.is_multiple_of(4) {
        return None;
    }
    if count_offset.is_some_and(|off| !off.is_multiple_of(4)) {
        return None;
    }
    if records.div_ceil(64) > PART {
        return None;
    }
    let bytes = u64::from(stride).checked_mul(u64::from(records))?;
    (bytes <= u64::from(u32::MAX)).then_some(bytes)
}

pub(crate) const SPLIT_TWO: u32 = 2;
pub(crate) const SPLIT_FOUR: u32 = 4;
/// The most groups in one dispatch dimension.
pub(crate) const PART: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
/// The stride of the clamped dispatch records.
pub(crate) const PART_BYTES: u64 = size_of::<D3D12_DISPATCH_ARGUMENTS>() as u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SplitMode {
    Two,
    Wine,
    Native,
    Extended,
}

// Four records cover the offered grids. Six are opt-in for testing
// larger workloads until a supported grid actually needs them.
const PARTS_SETTING: &str = "XIAOHU_INDIRECT_PARTS";

// The clamp is compiled once. Its limit, the scratch range and the
// ExecuteIndirect loop must use the same choice for the entire process.
fn split_mode() -> SplitMode {
    static MODE: std::sync::OnceLock<SplitMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = SplitMode::select(crate::host::on_wine(), std::env::var_os(PARTS_SETTING).as_deref());
        if mode == SplitMode::Native && split_parts() == SPLIT_TWO {
            SplitMode::Two
        } else {
            mode
        }
    })
}

impl SplitMode {
    fn select(on_wine: bool, value: Option<&std::ffi::OsStr>) -> Self {
        if on_wine {
            Self::Wine
        } else if xiaohu_core::switch::word_in(PARTS_SETTING, value, &["4", "6"]) == Some("6") {
            Self::Extended
        } else {
            Self::Native
        }
    }

    fn capacity(self) -> u32 {
        match self {
            Self::Two => 2,
            Self::Wine | Self::Native => 4,
            Self::Extended => 6,
        }
    }

    fn bytes(self) -> u64 {
        u64::from(self.capacity()) * PART_BYTES
    }

    fn source(self) -> String {
        shader_source(self.capacity())
    }

    fn single_source(self) -> String {
        format!("#define SINGLE_RECORD 1\n{}", self.source())
    }
}

/// Parses `XIAOHU_INDIRECT_SPLIT4` (alias `VICTORY_INDIRECT_SPLIT4`;
/// `XIAOHU_` takes precedence), default ON (`SPLIT_FOUR`). Returns `(parts, invalid)`.
fn parse_split_parts(primary: Option<&str>, alias: Option<&str>) -> (u32, Option<String>) {
    let raw = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    let Some(val) = raw else {
        return (SPLIT_FOUR, None);
    };
    let lower = val.to_ascii_lowercase();
    match lower.as_str() {
        "0" | "off" | "false" | "no" => (SPLIT_TWO, None),
        "1" | "on" | "true" | "yes" => (SPLIT_FOUR, None),
        _ => (SPLIT_FOUR, Some(val.to_owned())),
    }
}

/// Active part count for split indirect dispatches (`4` by default; `2` when
/// `XIAOHU_INDIRECT_SPLIT4=0`). Read once and logged once.
pub(crate) fn split_parts() -> u32 {
    static PARTS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PARTS.get_or_init(|| {
        let primary = std::env::var("XIAOHU_INDIRECT_SPLIT4").ok();
        let alias = std::env::var("VICTORY_INDIRECT_SPLIT4").ok();
        let (parts, invalid) = parse_split_parts(primary.as_deref(), alias.as_deref());
        if let Some(bad) = invalid {
            tracing::warn!(
                value = %bad,
                "XIAOHU_INDIRECT_SPLIT4: unrecognized value (expected 0/off or 1/on), keeping default 4 parts"
            );
        } else {
            tracing::info!(
                parts,
                max_groups = parts * PART,
                "indirect: split compute dispatches (XIAOHU_INDIRECT_SPLIT4): {} parts",
                parts
            );
        }
        parts
    })
}

/// Records, in `list`, the non-destructive clamp of the record at `src` of
/// one dispatch that a program with a group base runs
/// (`xiaohu_shader::emit::USER_GROUP_BASE`), one of [`OVER`], into a
/// device-local scratch buffer ([`record_clamp_at`]). The records follow each
/// other in the scratch buffer, of which the first has the first [`PART`]
/// groups in x and the next the ones after (empty if there are none). The
/// console runs 115,200 groups in one dispatch at 1440p and up to 259,200 at
/// native 4K (the title's final gather of indirect light: 8 for each 16x16
/// tile); clamped to what the host runs, the tiles past the limit kept what
/// they showed before. The scratch buffer, and where in it the records are.
pub(crate) fn bound_split(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    plan: SplitPlan,
) -> Option<(ID3D12Resource, u64)> {
    let spec = (2, PART_BYTES as u32, 1);
    validate_layout(spec, src.1, None)?;
    let (c, budget) = (clamp()?, list.budget()?);
    let (dst, at) = list.indirect_slot(plan.mode.bytes())?;
    clamp_into_at(list, c, (&dst, at), budget, src, None, spec, IN_PARTS).then_some((dst, at))
}

/// Bits of the clamp's `has_count`.
const IN_PARTS: u32 = 4;
/// The check of a record executed as made ([`record_check`]).
#[cfg(feature = "diagnostics")]
const CHECK: u32 = 8;

/// Why an indirect dispatch of a program with a group base is executed as
/// the title made it, not in parts ([`bounded`]): what keeps its record at
/// or below [`PART`] groups in x, or that nothing read
/// says it can pass them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Bound {
    /// The CPU writes the count and caps it: the batch cull's blocks
    /// (at most 17 and 1,024).
    Cpu = 0,
    /// The writer adds a fixed amount once per group of a dispatch of its
    /// own (the classified gathers, at most 9,180 at 2160p; the
    /// reconstruction, 1,170 at 1080p; the water simulation, 1,024).
    Writer = 1,
    /// The writer adds once per 16x16 tile of the screen.
    Screen = 2,
    /// No bound is read for it, and nothing read says its record can pass
    /// the limit (it is not one of [`OVER`]); a diagnostics build checks
    /// every such record ([`record_check`]).
    Unread = 3,
}

#[derive(Clone, Copy)]
enum Grid {
    Tile8,
    FinalGather,
    Content,
}

impl Grid {
    /// The most groups in x a record of this grid asks at a screen of this size; `None` where the size does not say.
    fn groups(self, (width, height): (u32, u32)) -> Option<u32> {
        let tiles = |side: u32| width.div_ceil(side).saturating_mul(height.div_ceil(side));
        match self {
            Grid::Tile8 => Some(tiles(8)),
            Grid::FinalGather => Some(tiles(16).saturating_mul(8)),
            Grid::Content => None,
        }
    }

    /// Whether a record of this grid fits one dispatch at the largest scene seen (`None`: not known).
    fn fits_one(self, scene: Option<(u32, u32)>) -> bool {
        scene.and_then(|size| self.groups(size)).is_some_and(|groups| groups <= PART)
    }
}

/// `XIAOHU_SPLIT_AS_MADE=1` (or `VICTORY_SPLIT_AS_MADE=1`, default OFF): a program of [`OVER`] whose record counts
/// tiles of the screen runs as the title made it while the scene is small enough for one dispatch: no clamp, no wait
/// behind it, no empty parts. A part with a count of its own takes the card 5.4 us even when it is empty.
fn split_as_made() -> bool {
    SPLIT_AS_MADE.init(
        "XIAOHU_SPLIT_AS_MADE",
        "VICTORY_SPLIT_AS_MADE",
        "indirect: screen tile dispatches run as made where they fit one dispatch",
    );
    SPLIT_AS_MADE.on()
}

/// [`split_as_made`]; `split_made` of `XIAOHU_AT` (`crate::twin_late::ask_live`). Read once for a dispatch.
pub(crate) static SPLIT_AS_MADE: crate::twin_late::Live = crate::twin_late::Live::new();

/// The largest scene the title was given sizes for, each side by itself.
struct LargestScene {
    width: std::sync::atomic::AtomicU32,
    height: std::sync::atomic::AtomicU32,
}

impl LargestScene {
    const fn new() -> Self {
        Self { width: std::sync::atomic::AtomicU32::new(0), height: std::sync::atomic::AtomicU32::new(0) }
    }

    /// (Nothing is rendered at a size that is none.)
    fn note(&self, (width, height): (i32, i32)) {
        use std::sync::atomic::Ordering::Relaxed;
        if let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) {
            self.width.fetch_max(width, Relaxed);
            self.height.fetch_max(height, Relaxed);
        }
    }

    fn get(&self) -> Option<(u32, u32)> {
        use std::sync::atomic::Ordering::Relaxed;
        let size = (self.width.load(Relaxed), self.height.load(Relaxed));
        (size.0 != 0 && size.1 != 0).then_some(size)
    }
}

static SCENE: LargestScene = LargestScene::new();

/// The title asks what to render at for an output of `output`, and is told `render`, before it makes anything of that
/// size (`crate::dlss::render_size`). Only ever grows: work recorded for a larger scene may still be ahead of the card.
pub(crate) fn note_scene(output: (i32, i32), render: (i32, i32)) {
    SCENE.note(output);
    SCENE.note(render);
}

/// Programs that can exceed [`PART`] groups in x, sorted by hash.
const OVER: &[(&str, Grid)] = &[
    ("0ea6fac38d096770", Grid::Content),     // DenoiseShadowMaskLDSPacked
    ("1f1fbd86759b3da2", Grid::Tile8),       // ProjDecalReduceClassification_Scalarized
    ("2dc364df5d3278b8", Grid::FinalGather), // FinalGather_0_1_1_0
    ("34992f2b65a789a5", Grid::Tile8),       // TemporalResolve1_Alpha
    ("559d9f0184e15fe3", Grid::Content),     // TraceShadowRays_Checkerboard
    ("71883e40620a567a", Grid::Tile8),       // TemporalResolve2_Opaque_FrameStatistics
    ("940c2635dc1312f4", Grid::FinalGather), // FinalGather_1_1_1_0
    ("b96880482a17f632", Grid::Tile8),       // ProjDecalReduceClassification_Vectorized
    ("c4183d3cbee28e8e", Grid::Tile8),       // ProjDecalResolve_Vectorized
    ("cad2edef5ecea3ba", Grid::Tile8),       // Transmission
    ("e4a9f58e3acfcf7b", Grid::Tile8),       // ProjDecalResolve_Scalarized
];

/// Additional indirect compute shaders whose group X count can exceed D3D12's
/// 65,535-group limit (sorted by hash), gated by `XIAOHU_INDIRECT_OVER_EXTRA`
/// (alias `VICTORY_INDIRECT_OVER_EXTRA`, default ON for all vendors).
const OVER_EXTRA: &[(&str, Grid)] = &[
    ("0f303afc7d91c03a", Grid::Content), // TrailMapBlitBlurCombineFade_indirect (65,536 groups)
    ("1a90e86251be0059", Grid::Content), // IndirectApplyDiffusionInScattering
    ("731a39171b568298", Grid::Content), // IndirectApplyDiffusionInScattering_HeatHaze
];

/// Programs of the water's reflections whose records pass [`PART`] groups in x
/// only once those are traced on the full render-resolution grid
/// (`XIAOHU_REFL_FULL_GRID`), sorted by hash. On the title's half grid a tile
/// of 16 x 16 pixels asks for one or two groups, on the full one for four or
/// eight, and there are up to four times the rays: with water all over the
/// screen that passes the limit from about 2.1 million pixels on (2560 x 1440;
/// 1920 x 1080 just fits). `FinalGather` is eight groups a tile, and as many as
/// a ray for every pixel makes, 32 to a group. The opaque surfaces and the
/// glass run most of them too, on their half grid.
const OVER_WATER: &[(&str, Grid)] = &[
    ("03e3e26783a5799b", Grid::Tile8),       // RayBudgeting_Cull_RayBinning
    ("049459e0c78e0d50", Grid::Tile8),       // RayPrePass_Water
    ("06bb6e728c7c99bf", Grid::FinalGather), // RayMiss
    ("08e50a381bf0a55d", Grid::FinalGather), // RaytraceVBuffer_RayBinning_ShaderBinning_Shared
    ("09a73f5bcb3ee2e8", Grid::Tile8),       // RayBudgeting_Fill
    ("0fa0a1fcb90a8d21", Grid::FinalGather), // RaytraceVBuffer_ShaderBinning
    ("11276d0c8bbe180a", Grid::Tile8),       // RayPrePass_Water_SSR
    ("130d3d04172e5456", Grid::FinalGather), // ResolveScreenSpace
    ("3257f01e42c55983", Grid::FinalGather), // ResolveVBuffer_Voxels
    ("381b0f5373ee35d4", Grid::FinalGather), // ResolveVBuffer
    ("381ef16494cc782d", Grid::FinalGather), // RaytraceVBuffer_ShaderBinning_WithFar
    ("3b91b8b7fbd36f87", Grid::FinalGather), // ResolveGBuffer_Water
    ("41d9434155880e8a", Grid::FinalGather), // RaytraceVBuffer_RayBinning_ShaderBinning_Mixed
    ("441c0b3940ddfa2d", Grid::Tile8),       // TemporalResolveWater
    ("47ab71a31354a7c6", Grid::FinalGather), // RayMiss_Volumetrics
    ("4be59685cba35bdf", Grid::FinalGather), // ResolveScreenSpace_GBufferSSR
    ("526c84818961beb6", Grid::FinalGather), // RaytraceVBuffer_Voxels
    ("697f2629f7dc5be0", Grid::FinalGather), // RaytraceVBuffer_Voxels_RayBinning
    ("6d7fe7745ab9c6d8", Grid::FinalGather), // RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar
    ("780546beec578f2c", Grid::Tile8),       // TemporalResolveWater
    ("8673201660135e58", Grid::Tile8),       // DeferredFallbacksWater_SkyProbe
    ("88def822f75bd744", Grid::Tile8),       // RayBudgeting_Cull
    ("8e5d070d8d4793ea", Grid::FinalGather), // RaytraceVBuffer_RayBinning_ShaderBinning_Shared_WithFar
    ("dd411d22d78b3625", Grid::Tile8),       // GenerateRayBins
];

static WATER_ON_FULL_GRID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The title traces its water's reflections on the full grid from now on: the
/// programs of [`OVER_WATER`] run in parts where their records may need it.
pub(crate) fn water_on_the_full_grid() {
    WATER_ON_FULL_GRID.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn water_grid(hash: &str) -> Option<Grid> {
    OVER_WATER.binary_search_by_key(&hash, |&(h, _)| h).ok().map(|i| OVER_WATER[i].1)
}

/// Why a program of [`OVER_WATER`] runs as the title made it, if it does:
/// always on the half grid (`full` false), as every program no bound is read
/// for; on the full one where the largest scene fits one dispatch.
fn water_as_made(grid: Grid, full: bool, screens: bool, scene: Option<(u32, u32)>) -> Option<Bound> {
    if !full {
        return Some(Bound::Unread);
    }
    (screens && grid.fits_one(scene)).then_some(Bound::Screen)
}

fn parse_default_on_switch(primary: Option<&str>, alias: Option<&str>) -> bool {
    let raw = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    !matches!(
        raw.map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

fn over_extra_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        let primary = std::env::var("XIAOHU_INDIRECT_OVER_EXTRA").ok();
        let alias = std::env::var("VICTORY_INDIRECT_OVER_EXTRA").ok();
        parse_default_on_switch(primary.as_deref(), alias.as_deref())
    })
}

fn clamp_flush_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        let primary = std::env::var("XIAOHU_INDIRECT_CLAMP_FLUSH").ok();
        let alias = std::env::var("VICTORY_INDIRECT_CLAMP_FLUSH").ok();
        parse_default_on_switch(primary.as_deref(), alias.as_deref())
    })
}

static OVER_EXTRA_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CLAMP_FLUSH_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn over_grid(hash: &str, include_extra: bool) -> Option<Grid> {
    if let Ok(i) = OVER.binary_search_by_key(&hash, |&(h, _)| h) {
        return Some(OVER[i].1);
    }
    if include_extra
        && let Ok(i) = OVER_EXTRA.binary_search_by_key(&hash, |&(h, _)| h)
    {
        return Some(OVER_EXTRA[i].1);
    }
    None
}

fn note_over_extra_hit(hash: &str) {
    let hits = OVER_EXTRA_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!(
            first_hash = hash,
            hits,
            count = OVER_EXTRA.len(),
            "indirect: splitting oversized trail/scattering compute dispatches within D3D12 65535-group limit (XIAOHU_INDIRECT_OVER_EXTRA)"
        );
    }
}

fn note_clamp_flush_once() {
    let calls = CLAMP_FLUSH_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!(
            calls,
            "indirect: flushing pending barriers before indirect clamp dispatch (XIAOHU_INDIRECT_CLAMP_FLUSH)"
        );
    }
}

/// The clamp's capacity and the prefix executed without a count buffer.
#[derive(Clone, Copy)]
pub(crate) struct SplitPlan {
    mode: SplitMode,
    unconditional: u32,
}

static SEPARATE_COUNT_DISPATCHES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static SEPARATE_COUNT_TAILS_UNCONDITIONAL: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static SEPARATE_COUNT_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Logs once per run (with counts) when `XIAOHU_INDIRECT_SEPARATE_COUNT` has
/// actively kept split indirect tails unconditional instead of passing an
/// aliased `pCountBuffer == pArgumentBuffer`.
pub(crate) fn report_separate_count_once() {
    use std::sync::atomic::Ordering;
    if !crate::perf_flags::indirect_separate_count()
        || SEPARATE_COUNT_LOGGED.load(Ordering::Relaxed)
    {
        return;
    }
    let dispatches = SEPARATE_COUNT_DISPATCHES.load(Ordering::Relaxed);
    if dispatches == 0 {
        return;
    }
    if !SEPARATE_COUNT_LOGGED.swap(true, Ordering::AcqRel) {
        let tails = SEPARATE_COUNT_TAILS_UNCONDITIONAL.load(Ordering::Relaxed);
        tracing::info!(
            dispatches,
            tails_unconditional = tails,
            "indirect: split compute tails kept unconditional without aliased count buffer (XIAOHU_INDIRECT_SEPARATE_COUNT)"
        );
    }
}

/// None for a program executed as made. Even a one-record prefix keeps
/// the clamp. Output can be smaller than the scene (see `output_mode::resolve`),
/// so the GPU decides the tail.
#[cfg(test)]
pub(crate) fn split_plan(hash: &str, output: (u32, u32)) -> Option<SplitPlan> {
    let no_aliased_count = crate::perf_flags::indirect_separate_count();
    let include_extra = over_extra_enabled();
    let (plan, avoided) =
        split_mode().plan_with_flags(hash, output, no_aliased_count, include_extra)?;
    if include_extra && OVER_EXTRA.binary_search_by_key(&hash, |&(h, _)| h).is_ok() {
        note_over_extra_hit(hash);
    }
    if avoided > 0 {
        SEPARATE_COUNT_DISPATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        SEPARATE_COUNT_TAILS_UNCONDITIONAL
            .fetch_add(u64::from(avoided), std::sync::atomic::Ordering::Relaxed);
    }
    Some(plan)
}

/// Immutable facts of the first *final* host stage.
/// Neither the current output dimensions nor any dispatch/resource lifetime
/// decision is cached here: those are still evaluated on every use.
pub(crate) struct FirstStageFacts {
    grid: Option<Grid>,
    /// Its grid if it is one of [`OVER_WATER`].
    water: Option<Grid>,
    extra_hash: Option<&'static str>,
    pub(crate) stores: bool,
    pub(crate) after_compute: Option<crate::barriers::Wait>,
    pub(crate) bound: Option<Bound>,
    #[cfg(feature = "diagnostics")]
    pub(crate) check_tag: u32,
}

impl FirstStageFacts {
    pub(crate) fn new(stage: &crate::pipeline::host::Stage) -> Self {
        let meta = stage.meta();
        Self::from_parts(&stage.shader.hash, meta.stores || meta.stores_images)
    }

    fn from_parts(hash: &str, stores: bool) -> Self {
        let include_extra = over_extra_enabled();
        let (grid, extra_hash) = if let Ok(i) = OVER.binary_search_by_key(&hash, |&(h, _)| h) {
            (Some(OVER[i].1), None)
        } else if include_extra
            && let Ok(i) = OVER_EXTRA.binary_search_by_key(&hash, |&(h, _)| h)
        {
            (Some(OVER_EXTRA[i].1), Some(OVER_EXTRA[i].0))
        } else {
            (None, None)
        };
        Self {
            grid,
            water: water_grid(hash),
            extra_hash,
            stores,
            after_compute: crate::barriers::Wait::after_compute(hash),
            bound: if grid.is_some() {
                None
            } else {
                Some(BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).map_or(Bound::Unread, |i| BOUNDED[i].1))
            },
            #[cfg(feature = "diagnostics")]
            check_tag: hash.get(..8).and_then(|s| u32::from_str_radix(s, 16).ok()).unwrap_or(u32::MAX),
        }
    }

    /// Why this program's dispatch runs as the title made it ([`Bound`]), if it does: its own bound, or, with
    /// [`split_as_made`], a scene too small for its tiles to pass one dispatch. Only while the title's upscaler answer
    /// is ours: only then is every scene size told ([`note_scene`]).
    pub(crate) fn as_made(&self) -> Option<Bound> {
        if let Some(grid) = self.water {
            let full = WATER_ON_FULL_GRID.load(std::sync::atomic::Ordering::Relaxed);
            return water_as_made(grid, full, full && crate::dlss::answers(), SCENE.get());
        }
        if self.bound.is_some() {
            return self.bound;
        }
        if !split_as_made() {
            return None;
        }
        let made = self.as_made_at(crate::dlss::answers(), SCENE.get());
        if made.is_some() {
            crate::live_words::small_did();
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(
                    largest_scene = ?SCENE.get(),
                    "indirect: a screen tile dispatch runs as made (XIAOHU_SPLIT_AS_MADE; said once)"
                );
            });
        }
        made
    }

    /// [`Self::as_made`] with the switch and the largest scene given.
    fn as_made_at(&self, screens: bool, scene: Option<(u32, u32)>) -> Option<Bound> {
        self.bound.or_else(|| self.grid.filter(|grid| screens && grid.fits_one(scene)).map(|_| Bound::Screen))
    }

    pub(crate) fn split_plan(&self, output: (u32, u32)) -> Option<SplitPlan> {
        let grid = self.grid.or(self.water)?;
        let no_aliased_count = crate::perf_flags::indirect_separate_count();
        let (plan, avoided) = split_mode().plan_grid_with_flags(grid, output, no_aliased_count);
        if let Some(hash) = self.extra_hash {
            note_over_extra_hit(hash);
        }
        if avoided > 0 {
            SEPARATE_COUNT_DISPATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            SEPARATE_COUNT_TAILS_UNCONDITIONAL
                .fetch_add(u64::from(avoided), std::sync::atomic::Ordering::Relaxed);
        }
        Some(plan)
    }

    #[cfg(test)]
    fn plan(&self, mode: SplitMode, output: (u32, u32), no_aliased_count: bool) -> Option<(SplitPlan, u32)> {
        Some(mode.plan_grid_with_flags(self.grid?, output, no_aliased_count))
    }
}

impl SplitMode {
    fn plan_grid_with_flags(
        self,
        grid: Grid,
        (width, height): (u32, u32),
        no_aliased_count: bool,
    ) -> (SplitPlan, u32) {
        let capacity = self.capacity();
        let mut plan = SplitPlan { mode: self, unconditional: capacity };
        // vkd3d-proton has to emulate count-buffered dispatches. Keep the
        // plain dispatches there and for grids we cannot estimate.
        if self == Self::Wine || !(1..=5120).contains(&width) || !(1..=2160).contains(&height) {
            return (plan, 0);
        }
        let Some(groups) = grid.groups((width, height)) else { return (plan, 0) };
        let expected_unconditional = groups.div_ceil(PART).min(capacity);
        // With `XIAOHU_INDIRECT_SEPARATE_COUNT` (default on off NVIDIA), never
        // pass the same buffer+offset as both `pArgumentBuffer` and `pCountBuffer`
        // (nor a raw group count > MaxCommandCount=1): run all split parts
        // unconditionally with `pCountBuffer = None`, where empty tails have X=0.
        if no_aliased_count {
            return (plan, capacity.saturating_sub(expected_unconditional));
        }
        plan.unconditional = expected_unconditional;
        (plan, 0)
    }

    #[cfg(test)]
    fn plan_with_flags(
        self,
        hash: &str,
        output: (u32, u32),
        no_aliased_count: bool,
        include_extra: bool,
    ) -> Option<(SplitPlan, u32)> {
        let grid = over_grid(hash, include_extra)?;
        Some(self.plan_grid_with_flags(grid, output, no_aliased_count))
    }

    #[cfg(test)]
    fn plan_with_avoided(
        self,
        hash: &str,
        output: (u32, u32),
        no_aliased_count: bool,
    ) -> Option<(SplitPlan, u32)> {
        self.plan_with_flags(hash, output, no_aliased_count, true)
    }

    #[cfg(test)]
    fn plan(self, hash: &str, output: (u32, u32)) -> Option<SplitPlan> {
        self.plan_with_flags(hash, output, false, true).map(|(plan, _)| plan)
    }
}

/// One dispatch in the scratch buffer and its first group in the original grid.
struct SplitRecord {
    base: u32,
    at: u64,
    count_at: Option<u64>,
}

/// Beyond the expected grid, use the clamped X word itself as the command
/// count. ExecuteIndirect runs min(1, X) commands, so even a resize between
/// recording and execution can never suppress a nonempty part.
fn split_records(at: u64, plan: SplitPlan) -> impl Iterator<Item = SplitRecord> {
    (0..plan.mode.capacity()).map(move |part| {
        let at = at + u64::from(part) * PART_BYTES;
        SplitRecord { base: part * PART, at, count_at: (part >= plan.unconditional).then_some(at) }
    })
}

/// Dispatches the clamped parts and restores the group base to zero.
///
/// # Safety
/// The list must be open with a compute pipeline whose group base is at
/// `(param, dword)`. The dispatch signature and the records from `bound_split`
/// with the same plan must outlive execution.
pub(crate) unsafe fn execute_split(
    list: &HostList,
    signature: &ID3D12CommandSignature,
    (buffer, at): (&ID3D12Resource, u64),
    (param, dword): (u32, u32),
    plan: SplitPlan,
) {
    // SAFETY: the caller supplies the live pipeline and scratch range. Each
    // count, when present, is the first word of the same dispatch record.
    unsafe {
        for part in split_records(at, plan) {
            list.list.SetComputeRoot32BitConstant(param, part.base, dword);
            let count = part.count_at.map(|_| buffer);
            crate::bind_watch::time(crate::bind_watch::Call::Indirect, || {
                list.list.ExecuteIndirect(signature, 1, buffer, part.at, count, part.count_at.unwrap_or(0));
            });
        }
        list.list.SetComputeRoot32BitConstant(param, 0, dword);
    }
}

/// The programs whose record's bound is read ([`Bound`]), by hash, in
/// order.
const BOUNDED: &[(&str, Bound)] = &[
    ("0184869d6e47e5fa", Bound::Writer), // Gather_Classified_8
    ("037ba4fa5aecbf89", Bound::Writer), // Gather_Classified_15
    ("06796b9a23b4a7b1", Bound::Writer), // GatherRaymarchedLocalLightsClassified13
    ("0a4eca09cad151c0", Bound::Writer), // Gather_Classified_31
    ("0d6e8ac93ccea91b", Bound::Writer), // GatherRaymarchedLocalLightsClassified6
    ("13f18b271bfdaca6", Bound::Writer), // GatherRaymarchedLocalLightsClassified28
    ("1ac5f63486c4698b", Bound::Writer), // GatherRaymarchedLocalLightsClassified30
    ("20ab5ea44cad8dca", Bound::Writer), // GatherRaymarchedLocalLightsClassified3
    ("26cf79a814c4a7c8", Bound::Writer), // Gather_Classified_25
    ("2854b7f2e22168ed", Bound::Screen), // NearPlaneTileClassificationSingleRender_UseEarlyOut
    ("2862e80ae0bfbd1f", Bound::Writer), // Gather_Classified_5
    ("2d1a812e23c2b70f", Bound::Writer), // GatherRaymarchedLocalLightsClassified11
    ("2dc1a06791036e46", Bound::Writer), // GatherRaymarchedLocalLightsClassified8
    ("374e035a642e7955", Bound::Screen), // NearPlaneTileClassificationSingleRender_BoundsCheck_UseEarlyOut
    ("38c735dff962d023", Bound::Writer), // Sweep
    ("3b471c122be79b3e", Bound::Cpu), // BatchCullMeshlets
    ("481d8caa494c661c", Bound::Writer), // Gather_Classified_22
    ("4a88a9732b2f30c4", Bound::Writer), // GatherRaymarchedLocalLightsClassified10
    ("4c97c2ac777ebc3c", Bound::Writer), // GatherRaymarchedLocalLightsClassified5
    ("4c9cd93d98b9347f", Bound::Writer), // GatherRaymarchedLocalLightsClassified15
    ("4fed4bf6248dbea2", Bound::Writer), // GatherRaymarchedLocalLightsClassified29
    ("542917a7b1af4dcd", Bound::Writer), // GatherRaymarchedLocalLightsClassified21
    ("5b919f378a79b1a1", Bound::Writer), // GatherRaymarchedLocalLightsClassified19
    ("5d31643ffcd84085", Bound::Writer), // Gather_Classified_27
    ("5d6ccbb896943e8f", Bound::Screen), // NearPlaneTileClassificationSingleRender
    ("5e197ce95da2d6ad", Bound::Writer), // GatherRaymarchedLocalLightsClassified22
    ("63381c3250b287fa", Bound::Screen), // SpatialFilter_Std
    ("6697dff15287e544", Bound::Writer), // GatherRaymarchedLocalLightsClassified16
    ("6f47c21364591991", Bound::Screen), // NearPlaneTileClassificationSingleRender_BoundsCheck
    ("7398df71d31fc190", Bound::Writer), // GatherRaymarchedLocalLightsClassified4
    ("756fa3f4e4b4e935", Bound::Writer), // Gather_Classified_29
    ("764ca63daec9c616", Bound::Cpu), // BatchCullMeshlets_ParaboloidShadows
    ("776d835da5ffa646", Bound::Writer), // Gather_Classified_18
    ("782e8e19cfa21ce1", Bound::Writer), // GatherRaymarchedLocalLightsClassified12
    ("7a071f906f98311b", Bound::Writer), // GatherRaymarchedLocalLightsClassified20
    ("7c1419b5888b6d38", Bound::Writer), // Gather_Classified_4
    ("7cd148448c6f5f5e", Bound::Screen), // ClearTileSingleRender
    ("84eafa50504bc9ef", Bound::Writer), // Gather_Classified_16
    ("85f8e9aba7fde2a6", Bound::Writer), // Gather_Classified_20
    ("87df99711607dd60", Bound::Writer), // Gather_Classified_19
    ("8a7b68076089f7a8", Bound::Writer), // Gather_Classified_17
    ("8bbcbda6008eaa37", Bound::Writer), // Gather_Classified_2
    ("8d0899ce5fcf72a7", Bound::Writer), // GatherRaymarchedLocalLightsClassified9
    ("90f66a7ce8cd6085", Bound::Writer), // Gather_Classified_7
    ("9146291b38ea9ce1", Bound::Cpu), // BatchCullInitArgs
    ("915ed81ea580a276", Bound::Writer), // Gather_Classified_3
    ("919bafe017d59512", Bound::Writer), // Gather_Classified_11
    ("95233550c259a69e", Bound::Writer), // GatherRaymarchedLocalLightsClassified31
    ("962a7cfc5520cf4f", Bound::Writer), // GatherRaymarchedLocalLightsClassified7
    ("982f3cccd5c04294", Bound::Writer), // ReconstructRaymarchClassifiedNoAlpha
    ("9c15f00bc28065f6", Bound::Writer), // GatherRaymarchedLocalLightsClassified0
    ("9c6637ef8c1f1d96", Bound::Writer), // Gather_Classified_13
    ("a76402b7158613cf", Bound::Writer), // Gather_Classified_23
    ("a9983f75e1e974a1", Bound::Writer), // GatherRaymarchedLocalLightsClassified14
    ("aa1b3f9d32f16240", Bound::Screen), // FillTileSingleRender
    ("ab8bd5a9904baf76", Bound::Writer), // GatherRaymarchedLocalLightsClassified2
    ("b3077d23eaff71b8", Bound::Writer), // Gather_Classified_14
    ("b461734931c923ed", Bound::Writer), // GatherRaymarchedLocalLightsClassified18
    ("b4939788e50c1ed7", Bound::Writer), // Gather_Classified_12
    ("b90ad53ea8b086b0", Bound::Writer), // GatherRaymarchedLocalLightsClassified26
    ("bba90b2f0ff2eada", Bound::Writer), // Gather_Classified_9
    ("bc6ca78d5425c179", Bound::Writer), // Gather_Classified_1
    ("c33149466b5352ed", Bound::Writer), // Gather_Classified_28
    ("c5c4a7e31b5aa399", Bound::Writer), // GatherRaymarchedLocalLightsClassified27
    ("c7feccae4e01e454", Bound::Writer), // Gather_Classified_0
    ("ce30cb330ef34306", Bound::Writer), // Gather_Classified_10
    ("d1934235b4c1a802", Bound::Writer), // GatherRaymarchedLocalLightsClassified17
    ("d6328cc01ebc6026", Bound::Screen), // FillTileSingleRender_BoundsCheck
    ("d650520811a54b13", Bound::Screen), // ClearTileSingleRender_BoundsCheck
    ("d9978c76c746d809", Bound::Writer), // ReconstructRaymarchClassifiedFull
    ("dafaedf3b3cf3c09", Bound::Writer), // GatherRaymarchedLocalLightsClassified1
    ("db18772fff8e2c62", Bound::Writer), // Gather_Classified_21
    ("dd1a1a8167ae636e", Bound::Writer), // Gather_Classified_24
    ("df3aef23e6df0b24", Bound::Writer), // Gather_Classified_6
    ("e1efefa86dc88889", Bound::Writer), // ComputeTimestep
    ("e5008781a83e9e6d", Bound::Writer), // Gather_Classified_26
    ("e510f34f4e2abadb", Bound::Writer), // GatherRaymarchedLocalLightsClassified23
    ("e71c92f2a86c8760", Bound::Writer), // GatherRaymarchedLocalLightsClassified24
    ("e8dae012dd07a9ba", Bound::Cpu), // BatchCullMeshlets_ParaboloidShadows_Prev
    ("ede59e0c382bd4d9", Bound::Writer), // Gather_Classified_30
    ("fb251bdc3c450bd3", Bound::Writer), // GatherRaymarchedLocalLightsClassified25
    ("fc5e66f8f873d3bb", Bound::Cpu), // BatchCullMeshlets_Prev
    ("ff6fdf23ce0b9048", Bound::Screen), // SpatialFilter
];

/// Why a program outside [`OVER`] (and [`OVER_EXTRA`] when enabled) is executed
/// as made (`None` if split, or if [`FirstStageFacts::as_made`] says it at each
/// record: [`OVER_WATER`]).
pub(crate) fn bounded(hash: &str) -> Option<Bound> {
    if over_grid(hash, over_extra_enabled()).is_some() || water_grid(hash).is_some() {
        return None;
    }
    Some(BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).map_or(Bound::Unread, |i| BOUNDED[i].1))
}

/// Diagnostics: in `list`, before the execution of the record at `src` of a
/// program [`bounded`] exempts, one group of the clamp's pipeline that reads
/// the record and notes in the list's budget words whether a dimension
/// passes [`PART`] (word 7) and the largest x (word 8). It writes no record
/// and charges no budget: no barrier after it. The title's barrier that
/// orders the clamp's read of a record (`crate::barriers` `Read::widen`)
/// orders it. Replaces the list's compute root signature and pipeline
/// (callers bind theirs after). False, with nothing recorded, if the
/// record or the clamp is not there.
#[cfg(feature = "diagnostics")]
pub(crate) fn record_check(list: &HostList, (src, src_offset): (&ID3D12Resource, u64), tag: u32) -> bool {
    let Some(bytes) = validate_layout((2, 12, 1), src_offset, None) else { return false };
    let (Some(c), Some(budget)) = (clamp(), list.budget()) else { return false };
    // SAFETY: a live D3D12 buffer resource.
    let base = unsafe { src.GetGPUVirtualAddress() };
    let (src_gpu, args_offset) = match src_offset.checked_add(bytes).filter(|&end| end <= u64::from(u32::MAX)) {
        Some(_) => (base, src_offset as u32),
        None => (base + src_offset, 0),
    };
    if !src_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return false;
    }
    list.note_op(|| "check (ours, the group counts of a record executed as made by its count's bound)".to_owned());
    let constants = [2u32, 12, 1, args_offset, CHECK, tag];
    list.leave_mesh();
    // SAFETY: an open list; our root signature and pipeline; the record's
    // buffer and the list's budget words, live. Nothing is written but the
    // budget's words 7 and 8, by atomics.
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&c.root);
        crate::bind_watch::time(crate::bind_watch::Call::OwnBind, || {
            l.SetPipelineState(select_pipeline(1, &c.pso, c.single.as_ref()));
        });
        l.SetComputeRootUnorderedAccessView(4, budget);
        l.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, src_gpu);
        l.SetComputeRootShaderResourceView(2, src_gpu);
        // Not written in the check mode.
        l.SetComputeRootUnorderedAccessView(3, budget);
        l.Dispatch(1, 1, 1);
    }
    true
}

/// Diagnostics, from the budget words of a list's last run (word 7: exempt
/// records that asked more than [`PART`] groups in a dimension; word 8: the
/// largest x one asked; word 9: the tag of a program one of them was of,
/// its hash's first eight digits), since the last report.
#[cfg(feature = "diagnostics")]
pub(crate) static EXEMPT_ASKED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The clamp into `list`'s scratch buffer `dst` from `at` bytes on, a place
/// no earlier clamp of the recording wrote (`HostList::indirect_slot`):
/// the scratch stays common, nothing orders the clamp's write after earlier
/// work (the title's barrier, widened, orders the record it reads), and one
/// global barrier orders it before the fetch.
#[allow(clippy::too_many_arguments)]
fn clamp_into_at(
    list: &HostList,
    c: &Clamp,
    (dst, at): (&ID3D12Resource, u64),
    budget: u64,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    spec: (u32, u32, u32),
    how: u32,
) -> bool {
    list.leave_mesh();
    // Flush any pending barriers (e.g. deferred RT post-barriers) and coalesced
    // indirect work before the clamp compute shader reads GPU-written arg/count
    // buffers directly via `&list.list`.
    if clamp_flush_enabled() {
        crate::indirect_coalesce::flush(list);
        crate::barriers::flush(list);
        note_clamp_flush_once();
    }
    // (Before the clamp's one dispatch: nothing is recorded if it is not.)
    list.note_own("layer: indirect record clamp (compute)");
    let recorded = record_clamp_at(c, &list.list, (dst, at), budget, src, count, spec, how);
    if recorded {
        crate::barriers::drop_covered::work(list);
        crate::barriers::dirty_stages::mark_compute(list);
        crate::barriers::clamp_after_scoped(list, dst);
    }
    recorded
}

/// Records the clamp, the records written from `dst_at` bytes into `dst`,
/// with no barrier and no transition ([`record_passes`]). `how`:
/// [`IN_PARTS`], one dispatch in parts ([`bound_split`]); 0, not. False,
/// with nothing recorded, if the layout or the addresses do not fit the
/// clamp.
#[allow(clippy::too_many_arguments)]
fn record_clamp_at(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    (dst, dst_at): (&ID3D12Resource, u64),
    budget: u64,
    (src, src_offset): (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    (kind, stride, records): (u32, u32, u32),
    how: u32,
) -> bool {
    let Some(bytes) = validate_layout(
        (kind, stride, records),
        src_offset,
        count.map(|(_, off)| off),
    ) else {
        return false;
    };
    // SAFETY: live D3D12 buffer resources.
    let (src_base, dst_gpu) = unsafe { (src.GetGPUVirtualAddress(), dst.GetGPUVirtualAddress() + dst_at) };
    if !src_base.is_multiple_of(4) || !dst_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return false;
    }
    let (src_gpu, args_offset) = match src_offset
        .checked_add(bytes)
        .filter(|&end| end <= u64::from(u32::MAX))
    {
        Some(_) => (src_base, src_offset as u32),
        None => {
            let Some(rebased) = src_base.checked_add(src_offset) else {
                return false;
            };
            (rebased, 0)
        }
    };
    let (count_gpu, has_count, count_offset) = match count {
        Some((buf, off)) => {
            // SAFETY: a live D3D12 buffer resource.
            let base = unsafe { buf.GetGPUVirtualAddress() };
            if !base.is_multiple_of(4) {
                return false;
            }
            match off.checked_add(4).filter(|&end| end <= u64::from(u32::MAX)) {
                Some(_) => (base, 1u32, off as u32),
                None => {
                    let Some(rebased) = base.checked_add(off) else {
                        return false;
                    };
                    (rebased, 1u32, 0u32)
                }
            }
        }
        None => (src_gpu, 0u32, 0u32),
    };
    let constants = [kind, stride, records, args_offset, has_count | how, count_offset];
    record_passes(c, l, budget, &[(src_gpu, count_gpu, dst_gpu, constants, records)]);
    true
}

/// One pass of the clamp: the source, count (or table) and destination
/// GPU addresses, its constants, and its records.
type Pass = (u64, u64, u64, [u32; 6], u32);

/// Records `passes` into `l`, the passes alone (the caller orders them,
/// [`clamp_into_at`]).
fn record_passes(c: &Clamp, l: &ID3D12GraphicsCommandList, budget: u64, passes: &[Pass]) {
    // Diagnostics: counted.
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::IndirectBounded, 1);
    // SAFETY: an open list; our root signature and pipeline; live source,
    // count, scratch destination, and budget buffers. `src` and `count` stay
    // in `COMMON` / `GENERIC_READ` via implicit buffer promotion, and the
    // scratch destination stays `COMMON`, as the host copies do.
    unsafe {
        let mut bound = false;
        let mut bound_single: Option<bool> = None;
        for &(src_gpu, count_gpu, dst_gpu, constants, records) in passes {
            if records == 0 {
                continue;
            }
            if !bound {
                l.SetComputeRootSignature(&c.root);
                l.SetComputeRootUnorderedAccessView(4, budget);
                bound = true;
            }
            let want_single = records == 1 && c.single.is_some();
            if bound_single != Some(want_single) {
                crate::bind_watch::time(crate::bind_watch::Call::OwnBind, || {
                    l.SetPipelineState(select_pipeline(records, &c.pso, c.single.as_ref()));
                });
                bound_single = Some(want_single);
            }
            l.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, src_gpu);
            l.SetComputeRootShaderResourceView(2, count_gpu);
            l.SetComputeRootUnorderedAccessView(3, dst_gpu);
            l.Dispatch(records.div_ceil(64), 1, 1);
        }
    }
}

#[cfg(test)]
mod clamp_shader_tests {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    use windows::core::{Interface, PCSTR, s};

    use super::{
        IN_PARTS, PART, SOURCE, SPLIT_FOUR, SPLIT_TWO, SplitMode, make_for, parse_split_parts,
        record_clamp_at, shader_source,
    };

    #[test]
    fn split_parts_switch_defaults_to_four_and_respects_override() {
        assert_eq!(parse_split_parts(None, None), (SPLIT_FOUR, None));
        for off in ["0", " off ", "FALSE", "no"] {
            assert_eq!(parse_split_parts(Some(off), None), (SPLIT_TWO, None), "{off:?}");
        }
        for on in ["1", " on ", "TRUE", "yes"] {
            assert_eq!(parse_split_parts(Some(on), None), (SPLIT_FOUR, None), "{on:?}");
        }
        // XIAOHU_ wins over VICTORY_; blank primary falls back to VICTORY_.
        assert_eq!(parse_split_parts(Some("0"), Some("1")), (SPLIT_TWO, None));
        assert_eq!(parse_split_parts(Some("1"), Some("0")), (SPLIT_FOUR, None));
        assert_eq!(parse_split_parts(Some("  "), Some("0")), (SPLIT_TWO, None));
        // Invalid value keeps default 4 parts and reports the invalid token.
        assert_eq!(
            parse_split_parts(Some("eight"), None),
            (SPLIT_FOUR, Some("eight".to_owned()))
        );
    }

    #[test]
    fn four_parts_cover_full_rate_final_gather_at_native_4k() {
        let src4 = shader_source(SPLIT_FOUR);
        let src2 = shader_source(SPLIT_TWO);
        assert!(src4.contains("static const uint SPLIT = 4;"));
        assert!(src4.contains("cost = split ? 0u : g.x * g.y * g.z * 64u;"));
        assert!(src2.contains("static const uint SPLIT = 2;"));
        assert!(src2.contains("cost = g.x * g.y * g.z * 64u;"));
        // Eight groups per 16x16 tile: 259,200 at 3840x2160, 261,120 padded to 2176 lines.
        assert!((3840 / 16) * (2176 / 16) * 8 <= SPLIT_FOUR * PART);
        assert!((3840 / 16) * (2160 / 16) * 8 > SPLIT_TWO * PART);

        // Both the default 4-part and fallback 2-part shaders must compile with FXC.
        for (label, src) in [("split4", src4.as_str()), ("split2", src2.as_str())] {
            let mut code: Option<ID3DBlob> = None;
            let mut errors: Option<ID3DBlob> = None;
            // SAFETY: valid HLSL source slice and static entry/target literals.
            let res = unsafe {
                D3DCompile(
                    src.as_ptr().cast(),
                    src.len(),
                    PCSTR::null(),
                    None,
                    None,
                    s!("main"),
                    s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    Some(&mut errors),
                )
            };
            assert!(res.is_ok(), "{label} clamp shader failed to compile: {res:?}");
            let blob = code.expect("compiled DXBC blob");
            // SAFETY: valid COM blob returned by D3DCompile.
            assert!(unsafe { blob.GetBufferSize() } > 0);
        }
    }

    #[test]
    fn only_one_input_record_uses_the_optional_pipeline() {
        for records in [0, 1, 2, 64, 65, u32::MAX] {
            assert_eq!(super::select_pipeline(records, 0, Some(1)), u32::from(records == 1));
            assert_eq!(super::select_pipeline(records, 0, None), 0);
        }
        assert!(!super::parse_default_off_switch(None, None));
        assert!(!super::parse_default_off_switch(Some(""), None));
        assert!(!super::parse_default_off_switch(Some("0"), Some("1")));
        assert!(super::parse_default_off_switch(Some("1"), None));
        assert!(super::parse_default_off_switch(None, Some("on")));
    }

    #[test]
    fn clamp_shader_compiles_and_uses_group_aggregated_atomics() {
        assert!(SOURCE.contains("InterlockedAdd(budget[6], n, was)"));
        assert!(SOURCE.contains("InterlockedAdd(budget[5], changed_count, was)"));
        assert!(!SOURCE.contains("InterlockedAdd(budget[6], 1u"));
        assert!(!SOURCE.contains("InterlockedAdd(budget[5], 1u"));
        assert!(SOURCE.contains("if (c > BUDGET - total_cost) {\n                total_cost = BUDGET + 1u;\n                break;\n            }"));

        for mode in [SplitMode::Two, SplitMode::Native, SplitMode::Extended] {
            compile_clamp(&mode.source());
            compile_clamp(&mode.single_source());
        }
    }

    fn compile_clamp(source: &str) {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source and entry/target literals live for the call.
        let res = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "indirect clamp shader failed to compile: {res:?}");
        let blob = code.expect("compiled DXBC blob");
        // SAFETY: valid COM blob returned by D3DCompile.
        assert!(unsafe { blob.GetBufferSize() } > 0);
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn clamp_shader_executes_bit_exact_on_hardware() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice failed");
        let device = device.expect("D3D12 device");
        let clamp = make_for(&device).expect("compile clamp pipeline");
        assert!(clamp.single.is_some(), "single-record pipeline creation failed");

        // Helper for a mapped shared UAV buffer (CPU write-back + GPU read/write).
        let make_shared = |bytes: u64| -> (ID3D12Resource, *mut u32) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            let mut ptr = std::ptr::null_mut();
            // SAFETY: plain creation and mapping of a CPU-accessible UAV buffer.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut buf,
                    )
                    .expect("CreateCommittedResource failed");
                let b = buf.unwrap();
                b.Map(0, None, Some(&mut ptr)).expect("Map failed");
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, bytes as usize);
                (b, ptr.cast::<u32>())
            }
        };

        // 1. Multi-group draw clamping fast path (70 records across 2 groups: 69 valid + 1 sentinel).
        let (src, src_p) = make_shared(4096);
        let (dst, dst_p) = make_shared(4096);
        let (budget, budget_p) = make_shared(256);
        // SAFETY: writing within the 4096-byte mapped src buffer (70 * 16 = 1120 bytes).
        unsafe {
            for i in 0..70u32 {
                let base = (i * 4) as usize;
                if i == 5 {
                    // Unfilled sentinel slot (>= 2^23) -> clamped to (0, 0), changed = true.
                    *src_p.add(base) = 1 << 24;
                    *src_p.add(base + 1) = 1;
                } else {
                    *src_p.add(base) = 100;
                    *src_p.add(base + 1) = 3;
                }
                *src_p.add(base + 2) = 7;
                *src_p.add(base + 3) = 11;
            }
        }

        // 1b. Single-group budget saturation slow path (deterministic lane order).
        let (ov_src, ov_src_p) = make_shared(256);
        let (ov_dst, ov_dst_p) = make_shared(256);
        let (ov_budget, ov_budget_p) = make_shared(256);
        // SAFETY: writing 4 draw records (64 bytes) and pre-seeding budget[0].
        unsafe {
            for i in 0..4u32 {
                let base = (i * 4) as usize;
                *ov_src_p.add(base) = if i == 3 { 0 } else { 500 };
                *ov_src_p.add(base + 1) = if i == 3 { 0 } else { 2 }; // cost = 1000 each
                *ov_src_p.add(base + 2) = i;
                *ov_src_p.add(base + 3) = i + 10;
            }
            // Room for 2,500 -> records 0 & 1 fit (2,000), record 2 overflows (1,000 > 500),
            // record 3 has cost 0 so still passes unchanged.
            *ov_budget_p.add(0) = (1u32 << 27) - 2_500;
        }

        // 2. Test compute split (IN_PARTS) for 115,200 groups in x (1440p).
        let (split_src, split_src_p) = make_shared(256);
        let (split_dst, split_dst_p) = make_shared(256);
        let (split_budget, split_budget_p) = make_shared(256);
        // SAFETY: writing 3 dwords into 256-byte buffer.
        unsafe {
            *split_src_p.add(0) = 115_200;
            *split_src_p.add(1) = 1;
            *split_src_p.add(2) = 1;
        }

        // 2b. Test native 4K compute split (IN_PARTS) for 259,200 groups in x.
        let (split4k_src, split4k_src_p) = make_shared(256);
        let (split4k_dst, split4k_dst_p) = make_shared(256);
        let (split4k_budget, split4k_budget_p) = make_shared(256);
        // SAFETY: writing 3 dwords into 256-byte buffer.
        unsafe {
            *split4k_src_p.add(0) = 259_200;
            *split4k_src_p.add(1) = 1;
            *split4k_src_p.add(2) = 1;
        }

        // 3. Test mesh indirect (rkind = 10) with 3 records: 2 valid (10, 50) + 1 invalid (0xFFFF_FFFF).
        let (mesh_src, mesh_src_p) = make_shared(256);
        let (mesh_dst, mesh_dst_p) = make_shared(256);
        let (mesh_budget, mesh_budget_p) = make_shared(256);
        // SAFETY: writing 9 dwords into 256-byte buffer.
        unsafe {
            *mesh_src_p.add(0) = 10;
            *mesh_src_p.add(1) = 1;
            *mesh_src_p.add(2) = 1;
            *mesh_src_p.add(3) = 50;
            *mesh_src_p.add(4) = 1;
            *mesh_src_p.add(5) = 1;
            *mesh_src_p.add(6) = u32::MAX;
            *mesh_src_p.add(7) = 1;
            *mesh_src_p.add(8) = 1;
        }

        // 4. Upper-bound saturation stress test: 64 active draw records each at the
        // max per-record draw cost (vertex_count = 1, instance_count = 1 << 26 -> cost = 2^26).
        // Combined with the source invariant check above, verifies that only the first 2
        // records (2 * 2^26 == BUDGET == 2^27) pass and records 2..64 are clamped to 0.
        let (wrap_src, wrap_src_p) = make_shared(4096);
        let (wrap_dst, wrap_dst_p) = make_shared(4096);
        let (wrap_budget, wrap_budget_p) = make_shared(256);
        // SAFETY: writing 64 * 16 = 1024 bytes into 4096-byte buffer.
        unsafe {
            for i in 0..64u32 {
                let base = (i * 4) as usize;
                *wrap_src_p.add(base) = 1;
                *wrap_src_p.add(base + 1) = 1u32 << 26;
                *wrap_src_p.add(base + 2) = i;
                *wrap_src_p.add(base + 3) = i + 1;
            }
        }

        // The first mesh record costs 1280. Exercise exact fit, saturation
        // and a zero count with independent budgets on the same list.
        let singles = [1280, 1279, 0].map(|room| {
            let (dst, out) = make_shared(256);
            let (budget, words) = make_shared(256);
            // SAFETY: both mapped buffers hold 64 words and are idle.
            unsafe {
                *words = (1 << 27) - room;
                *out = 99;
            }
            (dst, out, budget, words)
        });

        // SAFETY: plain D3D12 command queue/list execution and fence sync.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .expect("CreateCommandList");

            assert!(record_clamp_at(
                &clamp,
                &list,
                (&dst, 0),
                budget.GetGPUVirtualAddress(),
                (&src, 0),
                None,
                (0, 16, 70),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&ov_dst, 0),
                ov_budget.GetGPUVirtualAddress(),
                (&ov_src, 0),
                None,
                (0, 16, 4),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&split_dst, 0),
                split_budget.GetGPUVirtualAddress(),
                (&split_src, 0),
                None,
                (2, 12, 1),
                IN_PARTS,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&split4k_dst, 0),
                split4k_budget.GetGPUVirtualAddress(),
                (&split4k_src, 0),
                None,
                (2, 12, 1),
                IN_PARTS,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&mesh_dst, 0),
                mesh_budget.GetGPUVirtualAddress(),
                (&mesh_src, 0),
                None,
                (10, 12, 3),
                0,
            ));
            assert!(record_clamp_at(
                &clamp,
                &list,
                (&wrap_dst, 0),
                wrap_budget.GetGPUVirtualAddress(),
                (&wrap_src, 0),
                None,
                (0, 16, 64),
                0,
            ));

            for (i, (dst, _, budget, _)) in singles.iter().enumerate() {
                assert!(record_clamp_at(
                    &clamp,
                    &list,
                    (dst, 0),
                    budget.GetGPUVirtualAddress(),
                    (&mesh_src, 0),
                    (i == 2).then_some((&mesh_src, 36)), // zero after the three records
                    (10, 12, 1),
                    0,
                ));
            }

            list.Close().expect("Close");
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            queue.Signal(&fence, 1).expect("Signal");
            fence.SetEventOnCompletion(1, event).expect("SetEventOnCompletion");
            WaitForSingleObject(event, INFINITE);
            let _ = CloseHandle(event);

            for ((_, out, _, words), (x, asked, changed, counted)) in
                singles.iter().zip([(10, 10, 0, 1), (0, 10, 1, 1), (99, 0, 0, 0)])
            {
                assert_eq!(**out, x);
                assert_eq!(**words, 1 << 27);
                assert_eq!((*words.add(1), *words.add(2)), (asked, asked));
                assert_eq!((*words.add(5), *words.add(6)), (changed, counted));
            }

            // Verify Case 1 (70 draws across 2 groups: record 5 sentinel -> 0, all 69 valid preserved).
            assert_eq!((*dst_p.add(0), *dst_p.add(1), *dst_p.add(2), *dst_p.add(3)), (100, 3, 7, 11));
            assert_eq!((*dst_p.add(5 * 4), *dst_p.add(5 * 4 + 1)), (0, 0));
            assert_eq!((*dst_p.add(69 * 4), *dst_p.add(69 * 4 + 1)), (100, 3));
            assert_eq!(*budget_p.add(0), 69 * 300);
            assert_eq!(*budget_p.add(1), 0, "non-mesh dispatch must not touch largest_asked");
            assert_eq!(*budget_p.add(2), 0, "non-mesh dispatch must not touch all_asked");
            assert_eq!(*budget_p.add(5), 1, "only sentinel draw changed");
            assert_eq!(*budget_p.add(6), 70, "all 70 draw records counted");

            // Verify Case 1b (budget saturation slow path).
            assert_eq!((*ov_dst_p.add(0), *ov_dst_p.add(1)), (500, 2));
            assert_eq!((*ov_dst_p.add(4), *ov_dst_p.add(5)), (500, 2));
            assert_eq!((*ov_dst_p.add(8), *ov_dst_p.add(9)), (0, 0));
            assert_eq!((*ov_dst_p.add(12), *ov_dst_p.add(13)), (0, 0));
            assert_eq!(*ov_budget_p.add(0), 1u32 << 27, "budget should saturate cleanly");
            assert_eq!(*ov_budget_p.add(5), 1, "only record 2 overflowed");
            assert_eq!(*ov_budget_p.add(6), 4, "all 4 records counted");

            // Verify Case 2 (compute split: 65535 + 49665 = 115200, unused parts empty, uncharged).
            assert_eq!((*split_dst_p.add(0), *split_dst_p.add(1), *split_dst_p.add(2)), (65_535, 1, 1));
            assert_eq!((*split_dst_p.add(3), *split_dst_p.add(4), *split_dst_p.add(5)), (49_665, 1, 1));
            assert_eq!((*split_dst_p.add(6), *split_dst_p.add(9)), (0, 0), "parts past the groups run empty");
            assert_eq!(*split_budget_p.add(0), 0, "split dispatches are not charged to the list budget");
            assert_eq!(*split_budget_p.add(5), 0);
            assert_eq!(*split_budget_p.add(6), 1);

            // Verify Case 2b (native 4K final gather: 3 * 65535 + 62595 = 259200).
            assert_eq!((*split4k_dst_p.add(0), *split4k_dst_p.add(1), *split4k_dst_p.add(2)), (65_535, 1, 1));
            assert_eq!((*split4k_dst_p.add(3), *split4k_dst_p.add(4), *split4k_dst_p.add(5)), (65_535, 1, 1));
            assert_eq!((*split4k_dst_p.add(6), *split4k_dst_p.add(7), *split4k_dst_p.add(8)), (65_535, 1, 1));
            assert_eq!((*split4k_dst_p.add(9), *split4k_dst_p.add(10), *split4k_dst_p.add(11)), (62_595, 1, 1));
            assert_eq!(*split4k_budget_p.add(0), 0);
            assert_eq!(*split4k_budget_p.add(5), 0);
            assert_eq!(*split4k_budget_p.add(6), 1);

            // Verify Case 3 (mesh: 10 + 50 valid, u32::MAX clamped to 0).
            assert_eq!((*mesh_dst_p.add(0), *mesh_dst_p.add(1), *mesh_dst_p.add(2)), (10, 1, 1));
            assert_eq!((*mesh_dst_p.add(3), *mesh_dst_p.add(4), *mesh_dst_p.add(5)), (50, 1, 1));
            assert_eq!((*mesh_dst_p.add(6), *mesh_dst_p.add(7), *mesh_dst_p.add(8)), (0, 0, 0));
            assert_eq!(*mesh_budget_p.add(0), 60 * 128);
            assert_eq!(*mesh_budget_p.add(1), 50, "largest_asked = 50");
            assert_eq!(*mesh_budget_p.add(2), 60, "all_asked = 10 + 50");
            assert_eq!(*mesh_budget_p.add(5), 1, "1 mesh sentinel record changed");
            assert_eq!(*mesh_budget_p.add(6), 3, "all 3 mesh records counted");

            // Verify Case 4 (64 * 2^26 upper-bound saturation stress test: only records 0 and 1 fit).
            for i in 0..64usize {
                let expected = if i < 2 { (1, 1u32 << 26) } else { (0, 0) };
                assert_eq!(
                    (*wrap_dst_p.add(i * 4), *wrap_dst_p.add(i * 4 + 1)),
                    expected,
                    "record {i} mismatch in 64x2^26 upper-bound saturation test"
                );
            }
            assert_eq!(*wrap_budget_p.add(0), 1u32 << 27, "budget must saturate at BUDGET");
            assert_eq!(*wrap_budget_p.add(5), 62, "records 2..64 (62 records) must be clamped");
            assert_eq!(*wrap_budget_p.add(6), 64, "all 64 records counted");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_dispatch_runs_as_made_only_where_the_largest_scene_fits() {
        let made = |hash: &str, on: bool, scene| FirstStageFacts::from_parts(hash, true).as_made_at(on, scene);
        let tiles = [
            "1f1fbd86759b3da2", "34992f2b65a789a5", "71883e40620a567a", "b96880482a17f632", "c4183d3cbee28e8e",
            "cad2edef5ecea3ba", "e4a9f58e3acfcf7b",
        ];
        let gathers = ["2dc364df5d3278b8", "940c2635dc1312f4"];
        for hash in tiles.into_iter().chain(gathers) {
            assert_eq!(made(hash, true, Some((1920, 1080))), Some(Bound::Screen), "{hash}");
            assert_eq!(made(hash, false, Some((1920, 1080))), None, "{hash}: the switch is off");
            assert_eq!(made(hash, true, None), None, "{hash}: no size was told");
            assert_eq!(made(hash, true, Some((3840, 2160))), None, "{hash}: 4K passes one dispatch");
            assert_eq!(made(hash, true, Some((u32::MAX, u32::MAX))), None, "{hash}");
        }
        // 57,600 tiles of 8, and 115,200 groups of the gather.
        assert_eq!(made(tiles[0], true, Some((2560, 1440))), Some(Bound::Screen));
        assert_eq!(made(gathers[0], true, Some((2560, 1440))), None);
        // The partial last column brings each to 65,536 groups: one more than a dispatch holds.
        assert_eq!(made("34992f2b65a789a5", true, Some((2041, 2048))), None);
        assert_eq!(made("2dc364df5d3278b8", true, Some((2033, 1024))), None);
        // What the screen does not bound stays in parts; what was exempt stays exempt.
        for hash in ["0ea6fac38d096770", "559d9f0184e15fe3"] {
            assert_eq!(made(hash, true, Some((640, 360))), None, "{hash}");
        }
        assert_eq!(made("3b471c122be79b3e", false, None), Some(Bound::Cpu));
    }

    #[test]
    fn the_waters_programs_run_in_parts_only_on_the_full_grid_of_a_large_scene() {
        assert!(OVER_WATER.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for &(hash, grid) in OVER_WATER {
            assert!(over_grid(hash, true).is_none(), "{hash} is split already");
            assert!(BOUNDED.iter().all(|&(h, _)| h != hash), "{hash} has a bound");
            // Asked at each record, not kept with the pipeline.
            assert_eq!(bounded(hash), None, "{hash}");
            // The half grid: as every program without a bound.
            for scene in [None, Some((1920, 1080)), Some((3840, 2160))] {
                assert_eq!(water_as_made(grid, false, false, scene), Some(Bound::Unread), "{hash}");
            }
            assert_eq!(water_as_made(grid, true, true, Some((1920, 1080))), Some(Bound::Screen), "{hash}");
            assert_eq!(water_as_made(grid, true, true, Some((3840, 2160))), None, "{hash}");
            // A scene nobody told the size of.
            assert_eq!(water_as_made(grid, true, true, None), None, "{hash}");
            assert_eq!(water_as_made(grid, true, false, Some((1920, 1080))), None, "{hash}");
            assert!(FirstStageFacts::from_parts(hash, true).split_plan((3840, 2160)).is_some(), "{hash}");
        }
        // 115,200 groups at 2560 x 1440: the surfaces the water's rays hit.
        assert_eq!(water_as_made(Grid::FinalGather, true, true, Some((2560, 1440))), None);
    }

    #[test]
    fn the_largest_scene_only_grows_and_starts_unknown() {
        let scene = LargestScene::new();
        assert_eq!(scene.get(), None);
        scene.note((0, 0));
        scene.note((-1, 1080));
        assert_eq!(scene.get(), None);
        scene.note((1920, 1080));
        scene.note((1120, 624));
        assert_eq!(scene.get(), Some((1920, 1080)));
        // Each side by itself: a portrait scene behind a landscape one.
        scene.note((1080, 1920));
        assert_eq!(scene.get(), Some((1920, 1920)));
    }

    #[test]
    fn default_dispatches_record_four_calls() {
        for on_wine in [false, true] {
            let mode = SplitMode::select(on_wine, None);
            assert_eq!(mode.bytes(), 48);
            for &(hash, _) in OVER {
                for size in [(1920, 1080), (3840, 2160), (4096, 2160), (5120, 1440), (5120, 2160), (0, 0)] {
                    let plan = mode.plan(hash, size).unwrap();
                    assert_eq!(split_records(48, plan).count(), 4, "{hash} {size:?} wine={on_wine}");
                }
            }
        }
    }

    #[test]
    fn four_parts_hold_the_final_gather_at_supported_sizes() {
        let mode = SplitMode::select(false, None);
        for (width, height) in [(2560u32, 1440u32), (2960, 1664), (3840, 2160), (3440, 1440), (5120, 1440)] {
            let groups = width.div_ceil(16) * height.div_ceil(16) * 8;
            assert!(groups <= mode.capacity() * PART, "{width}x{height}: {groups} groups");
        }
        assert_eq!(mode.capacity() * PART, 262_140);
        assert_eq!(parts(mode, 262_141), [65_535, 0, 0, 0]);
    }

    #[test]
    fn only_a_native_opt_in_records_six_calls() {
        for value in ["", "4", "1", "on", "5", "6x"] {
            assert_eq!(SplitMode::select(false, Some(value.as_ref())), SplitMode::Native);
        }
        let mode = SplitMode::select(false, Some(" 6 ".as_ref()));
        let plan = mode.plan("940c2635dc1312f4", (1920, 1080)).unwrap();
        assert_eq!(mode.bytes(), 72);
        assert_eq!(split_records(0, plan).count(), 6);
        assert_eq!(plan.unconditional, 1);
        assert_eq!(mode.capacity() * PART, 393_210);
        assert_eq!(parts(mode, 345_600), [65_535, 65_535, 65_535, 65_535, 65_535, 17_925]);
    }

    #[test]
    fn screen_dispatches_count_only_the_tail() {
        let mode = SplitMode::Native;
        for (size, tiles, gather) in [
            ((1920, 1080), 1, 1),
            ((2560, 1440), 1, 2),
            ((3840, 2160), 2, 4),
            ((5120, 1440), 2, 4),
            ((4096, 2160), 3, 4),
            ((7680, 4320), 4, 4),
            ((5121, 1080), 4, 4),
            ((1920, 2161), 4, 4),
            ((0, 0), 4, 4),
            ((0, 1080), 4, 4),
            ((1920, 0), 4, 4),
            ((u32::MAX, u32::MAX), 4, 4),
            ((u32::MAX, 1), 4, 4),
            ((1, u32::MAX), 4, 4),
        ] {
            for hash in ["2dc364df5d3278b8", "940c2635dc1312f4"] {
                assert_eq!(mode.plan(hash, size).unwrap().unconditional, gather, "{hash} {size:?}");
            }
            for hash in [
                "1f1fbd86759b3da2", "34992f2b65a789a5", "71883e40620a567a", "b96880482a17f632",
                "c4183d3cbee28e8e", "cad2edef5ecea3ba", "e4a9f58e3acfcf7b",
            ] {
                assert_eq!(mode.plan(hash, size).unwrap().unconditional, tiles, "{hash} {size:?}");
            }
        }
        // The partial last column brings each grid up to 65,536 groups.
        assert_eq!(mode.plan("34992f2b65a789a5", (2041, 2048)).unwrap().unconditional, 2);
        assert_eq!(mode.plan("2dc364df5d3278b8", (2033, 1024)).unwrap().unconditional, 2);
    }

    #[test]
    fn content_keeps_the_full_clamp_and_exempt_programs_stay_exempt() {
        assert!(OVER.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for mode in [SplitMode::Native, SplitMode::Extended, SplitMode::Wine] {
            for hash in ["0ea6fac38d096770", "559d9f0184e15fe3"] {
                let plan = mode.plan(hash, (1920, 1080)).unwrap();
                assert!(split_records(0, plan).all(|r| r.count_at.is_none()));
            }
            assert!(mode.plan("3b471c122be79b3e", (1920, 1080)).is_none());
            assert!(mode.plan("unknown", (1920, 1080)).is_none());
        }
    }

    #[test]
    fn wine_runs_four_parts_without_a_count_buffer_even_with_opt_in() {
        for value in [None, Some("6".as_ref())] {
            let mode = SplitMode::select(true, value);
            let plan = mode.plan("940c2635dc1312f4", (1920, 1080)).unwrap();
            let mut records = split_records(48, plan);
            for _ in 0..4 {
                assert_eq!(records.next().unwrap().count_at, None);
            }
            assert!(records.next().is_none());
        }
    }

    #[test]
    fn a_smaller_output_never_suppresses_nonempty_parts() {
        for (mode, given, expected_commands) in [
            (SplitMode::Native, 65_280, 1),
            (SplitMode::Native, 65_536, 2),
            (SplitMode::Native, 259_200, 4),
            (SplitMode::Native, 262_140, 4),
            (SplitMode::Extended, 262_140, 4),
            (SplitMode::Extended, 262_141, 5),
            (SplitMode::Extended, 345_600, 6),
        ] {
            let plan = mode.plan("940c2635dc1312f4", (1920, 1080)).unwrap();
            let mut commands = 0;
            let mut groups = 0;
            for (record, x) in split_records(72, plan).zip(parts(mode, given)) {
                assert_eq!(record.at, 72 + u64::from(record.base / 65_535) * 12);
                assert_eq!(record.count_at, (record.base != 0).then_some(record.at));
                let count = if record.count_at.is_some() { x.min(1) } else { 1 };
                if count != 0 {
                    assert_eq!(record.base, groups);
                    commands += count;
                    groups += x;
                }
            }
            assert_eq!((commands, groups), (expected_commands, given));
        }
    }

    #[test]
    fn separate_count_keeps_all_split_parts_unconditional_without_aliasing() {
        for mode in [SplitMode::Two, SplitMode::Wine, SplitMode::Native, SplitMode::Extended] {
            for &(hash, grid) in OVER {
                for size in [(1712, 960), (1920, 1080), (2560, 1440), (3840, 2160), (5120, 1440)] {
                    let (hardened, avoided) = mode.plan_with_avoided(hash, size, true).unwrap();
                    let (legacy, legacy_avoided) = mode.plan_with_avoided(hash, size, false).unwrap();
                    assert_eq!(legacy_avoided, 0);
                    assert_eq!(
                        hardened.unconditional,
                        mode.capacity(),
                        "{mode:?} {hash} {size:?}"
                    );
                    assert_eq!(
                        avoided,
                        mode.capacity() - legacy.unconditional,
                        "{mode:?} {hash} {size:?}"
                    );
                    let recs: Vec<_> = split_records(48, hardened).collect();
                    assert_eq!(recs.len(), mode.capacity() as usize);
                    assert!(
                        recs.iter().all(|r| r.count_at.is_none()),
                        "hardened plan must never alias pCountBuffer with pArgumentBuffer: {mode:?} {hash} {size:?}"
                    );
                    if mode == SplitMode::Native && size == (1712, 960) && !matches!(grid, Grid::Content) {
                        // At 1712x960 (RX 9060 XT report), Native had 3 aliased count-buffered tails.
                        assert_eq!(legacy.unconditional, 1, "{hash}");
                        assert_eq!(avoided, 3, "{hash}");
                    }
                }
            }
            // Exempt and unknown programs remain un-split regardless of the switch.
            assert!(mode.plan_with_avoided("3b471c122be79b3e", (1920, 1080), true).is_none());
            assert!(mode.plan_with_avoided("unknown", (1920, 1080), true).is_none());
        }

        // Unconditional parts still execute every requested group exactly once (empty tails have x == 0).
        for (mode, given) in [
            (SplitMode::Native, 0),
            (SplitMode::Native, 51_360),
            (SplitMode::Native, 65_536),
            (SplitMode::Native, 259_200),
            (SplitMode::Extended, 345_600),
        ] {
            let (plan, _) = mode.plan_with_avoided("940c2635dc1312f4", (1712, 960), true).unwrap();
            let mut groups = 0u32;
            for (record, x) in split_records(72, plan).zip(parts(mode, given)) {
                assert!(record.count_at.is_none());
                if x != 0 {
                    assert_eq!(record.base, groups);
                    groups += x;
                }
            }
            assert_eq!(groups, given);
        }
    }

    /// The groups in x of the records the clamp writes in parts for a
    /// dispatch of `given` groups (one in y and z), as `SOURCE` makes
    /// them: the request whole while the parts hold it, its first
    /// [`PART`] groups over that.
    fn parts(mode: SplitMode, given: u32) -> Vec<u32> {
        let x = if given <= mode.capacity() * PART { given } else { PART };
        (0..mode.capacity()).map(|part| x.saturating_sub(part * PART).min(PART)).collect()
    }

    #[test]
    fn shader_splits_as_the_host_executes() {
        for (mode, capacity) in [(SplitMode::Wine, 4), (SplitMode::Native, 4), (SplitMode::Extended, 6)] {
            let source = mode.source();
            assert!(source.contains(&format!("static const uint SPLIT = {capacity};")));
            assert!(source.contains(&format!("given.x <= SPLIT * {PART}u")));
            assert!(source.contains(&format!("min(groups.x - before, {PART}u)")));
            assert_eq!(validate_layout((2, PART_BYTES as u32, capacity), 0, None), Some(mode.bytes()));
        }
        let max_records = PART * 64;
        assert_eq!(validate_layout((2, 12, max_records), 0, None), Some(u64::from(max_records) * 12));
        assert_eq!(validate_layout((2, 12, max_records + 1), 0, None), None);
    }

    #[test]
    fn every_group_runs_once_while_the_parts_hold_the_dispatch() {
        for mode in [SplitMode::Native, SplitMode::Extended] {
            let limit = mode.capacity() * PART;
            for given in [0, 1, PART, PART + 1, 131_070, 131_071, 153_920, 259_200, limit] {
                let parts = parts(mode, given);
                assert_eq!(parts.iter().sum::<u32>(), given);
                assert!(parts.iter().all(|&x| x <= PART));
                assert!(parts.windows(2).all(|pair| pair[1] == 0 || pair[0] == PART), "{given}: {parts:?}");
            }
            // Over what the parts hold, the first runs alone.
            let parts = parts(mode, limit + 1);
            assert_eq!((parts[0], parts[1..].iter().sum::<u32>()), (PART, 0));
        }
    }

    // One thread per group. Each part reports groups, nonempty dispatches
    // and the actual root constant seen by its first group.
    const COUNT_GROUPS: &str = r#"
cbuffer Grid : register(b0) { uint base; uint slots; };
RWStructuredBuffer<uint> counts : register(u0);
[numthreads(1, 1, 1)]
void main(uint3 group : SV_GroupID) {
    uint part = base / 65535u;
    if (part >= slots) return;
    uint was;
    InterlockedAdd(counts[3 * part], 1u, was);
    if (group.x == 0) {
        InterlockedAdd(counts[3 * part + 1], 1u, was);
        InterlockedOr(counts[3 * part + 2], base, was);
    }
}
"#;

    /// Run the clamp and its consumer on one list, then read back both
    /// the records and what the dispatches actually executed.
    fn check_split<const N: usize>(host: &crate::host::Host, counter: &Clamp, given: u32, plan: SplitPlan) {
        use crate::hostmem::Pool;

        let bytes = plan.mode.bytes();
        assert_eq!(size_of::<[[u32; 3]; N]>() as u64, bytes);
        let (src, data) = host.upload_buffer(Pool::Upload, PART_BYTES).expect("upload buffer");
        // SAFETY: the upload buffer is mapped and holds one record.
        unsafe { data.cast::<[u32; 3]>().write_unaligned([given, 1, 1]) };
        let clamp = host.new_list().unwrap();
        // Exercise nonzero offsets for both the argument and the count.
        clamp.indirect_slot(bytes).expect("reserve the first slot");
        let (dst, at) = bound_split(&clamp, (&src, 0), plan).expect("the clamp was recorded");
        assert_ne!(at, 0);
        let signature = crate::draw::split_signature().expect("dispatch signature");
        // A fresh committed UAV starts zeroed, with three words per part.
        let counts = host.uav_buffer(Pool::Bind, bytes).expect("group counters");
        // SAFETY: the counter uses the clamp's root layout (b0 and u0).
        // The list is open and all resources live through synchronous execution.
        unsafe {
            clamp.list.SetComputeRootSignature(&counter.root);
            clamp.list.SetPipelineState(&counter.pso);
            clamp.list.SetComputeRoot32BitConstant(0, plan.mode.capacity(), 1);
            clamp.list.SetComputeRootUnorderedAccessView(3, counts.GetGPUVirtualAddress());
            execute_split(&clamp, &signature, (&dst, at), (0, 0), plan);
        }
        clamp.close();
        host.execute(&[&clamp]);

        let back = host.read_back_buffer(Pool::ReadBack, 2 * bytes).expect("split readback");
        let copy = host.new_list().unwrap();
        // SAFETY: both sources are back in COMMON after execution. Each
        // live range fits its half of the readback buffer.
        unsafe {
            copy.list.CopyBufferRegion(&back, 0, &dst, at, bytes);
            copy.list.CopyBufferRegion(&back, bytes, &counts, 0, bytes);
        }
        copy.close();
        host.execute(&[&copy]);
        // SAFETY: both copies completed and each half holds N records as checked above.
        let [records, observed] = unsafe {
            let mut mapped = std::ptr::null_mut();
            back.Map(0, None, Some(&mut mapped)).unwrap();
            let result = mapped.cast::<[[[u32; 3]; N]; 2]>().read_unaligned();
            back.Unmap(0, None);
            result
        };
        clamp.release();
        copy.release();

        let expected = parts(plan.mode, given);
        assert_eq!(expected, records.map(|r| r[0]), "{given} groups: {records:?}");
        assert!(records.iter().all(|r| r[1..] == [1, 1]), "{given} groups: {records:?}");
        for (part, groups) in expected.into_iter().enumerate() {
            let want = if groups == 0 { [0; 3] } else { [groups, 1, part as u32 * 65_535] };
            assert_eq!(observed[part], want, "{given} groups, part {part}");
        }
        let total = observed.iter().map(|r| r[0]).sum::<u32>();
        assert_eq!(total, if given > plan.mode.capacity() * PART { PART } else { given });
        eprintln!("ExecuteIndirect: {given} requested, {total} groups, [groups, dispatches, base] {observed:?}");
    }

    /// Host::execute drains the info queue, so capture validation messages
    /// as they arrive, in this test's own process.
    fn check_on_card() {
        use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
        use windows::core::{Interface, PCSTR};

        static FIRST: AtomicI32 = AtomicI32::new(-1);
        // SAFETY: the callback only touches a static atomic and cannot unwind.
        unsafe extern "system" fn message(
            _: D3D12_MESSAGE_CATEGORY,
            severity: D3D12_MESSAGE_SEVERITY,
            id: D3D12_MESSAGE_ID,
            _: PCSTR,
            _: *mut std::ffi::c_void,
        ) {
            if severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                let _ = FIRST.compare_exchange(-1, id.0, Relaxed, Relaxed);
            }
        }

        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no host GPU here");
            return;
        };
        eprintln!("D3D12 adapter: {}", crate::host::wait_test_support::adapter_name(host));
        let queue = host.device.cast::<ID3D12InfoQueue1>().ok();
        let mut cookie = 0;
        if let Some(q) = &queue {
            // SAFETY: no context is dereferenced and the callback has static lifetime.
            unsafe {
                q.RegisterMessageCallback(
                    Some(message), D3D12_MESSAGE_CALLBACK_FLAG_NONE, std::ptr::null_mut(), &mut cookie,
                )
            }.expect("register D3D12 validation callback");
        } else {
            eprintln!("D3D12 Debug Layer callback unavailable");
        }
        let counter = make_from(&host.device, COUNT_GROUPS).expect("group counting pipeline");
        let plan = split_plan("940c2635dc1312f4", (1920, 1080)).unwrap();
        if !crate::host::on_wine() && !crate::perf_flags::indirect_separate_count() {
            assert_eq!(plan.unconditional, 1);
        }
        let limit = plan.mode.capacity() * PART;
        for given in [100, 65_535 + 17, 131_070, 131_071, 153_920, 259_200, 262_141, 345_600, limit, limit + 1] {
            match plan.mode {
                SplitMode::Two => check_split::<2>(host, &counter, given, plan),
                SplitMode::Wine | SplitMode::Native => check_split::<4>(host, &counter, given, plan),
                SplitMode::Extended => check_split::<6>(host, &counter, given, plan),
            }
        }
        if let Some(q) = queue {
            // SAFETY: the cookie was registered on this live info queue above.
            unsafe { q.UnregisterMessageCallback(cookie) }.unwrap();
            assert_eq!(FIRST.load(Relaxed), -1, "first D3D12 warning or error ID");
            eprintln!("D3D12 Debug Layer: 0 warnings/errors");
        }
    }

    #[test]
    fn over_extra_and_clamp_flush_switches_and_hashes() {
        assert!(OVER_EXTRA.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for &(hash, _) in OVER_EXTRA {
            assert!(
                OVER.binary_search_by_key(&hash, |&(h, _)| h).is_err(),
                "{hash} must not duplicate OVER"
            );
            assert!(
                BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).is_err(),
                "{hash} must not be in BOUNDED"
            );
            for mode in [SplitMode::Two, SplitMode::Native, SplitMode::Extended, SplitMode::Wine] {
                let (plan, avoided) = mode.plan_with_flags(hash, (1920, 1080), false, true).unwrap();
                assert_eq!(avoided, 0);
                assert_eq!(plan.unconditional, mode.capacity());
                assert!(split_records(0, plan).all(|r| r.count_at.is_none()));
                assert!(
                    mode.plan_with_flags(hash, (1920, 1080), false, false).is_none(),
                    "{hash} must not split when XIAOHU_INDIRECT_OVER_EXTRA=0"
                );
            }
        }
        assert!(parse_default_on_switch(None, None));
        assert!(parse_default_on_switch(Some(""), None));
        assert!(parse_default_on_switch(Some("1"), None));
        assert!(parse_default_on_switch(Some("on"), None));
        assert!(parse_default_on_switch(None, Some("on")));
        assert!(parse_default_on_switch(Some("1"), Some("0")));
        assert!(!parse_default_on_switch(Some("0"), None));
        assert!(!parse_default_on_switch(Some("off"), Some("1")));
        assert!(!parse_default_on_switch(None, Some("false")));
        assert!(!parse_default_on_switch(None, Some("no")));
    }

    #[test]
    fn precomputed_first_stage_facts_match_dynamic_classifier_and_resize() {
        let include_extra = over_extra_enabled();
        for hash in OVER
            .iter()
            .chain(OVER_EXTRA.iter())
            .map(|&(h, _)| h)
            .chain(["", "unknown", "bad", "00000000", "FFFFFFFF", "a1f6cdf8874960a9"])
        {
            for stores in [false, true] {
                let facts = FirstStageFacts::from_parts(hash, stores);
                assert_eq!(facts.stores, stores);
                assert!(facts.after_compute == crate::barriers::Wait::after_compute(hash));
                assert_eq!(facts.bound, bounded(hash));
                #[cfg(feature = "diagnostics")]
                assert_eq!(
                    facts.check_tag,
                    hash.get(..8).and_then(|s| u32::from_str_radix(s, 16).ok()).unwrap_or(u32::MAX)
                );
                for mode in [SplitMode::Wine, SplitMode::Native, SplitMode::Extended] {
                    for no_aliased in [false, true] {
                        for size in [
                            (0, 0),
                            (1, 1),
                            (1280, 720),
                            (1920, 1080),
                            (2041, 2048),
                            (3840, 2160),
                            (5120, 2160),
                            (5121, 2160),
                            (5120, 2161),
                            (u32::MAX, u32::MAX),
                        ] {
                            let actual = facts
                                .plan(mode, size, no_aliased)
                                .map(|(p, a)| (p.mode.capacity(), p.unconditional, a));
                            let expected = mode
                                .plan_with_flags(hash, size, no_aliased, include_extra)
                                .map(|(p, a)| (p.mode.capacity(), p.unconditional, a));
                            assert_eq!(actual, expected, "{hash} {size:?} no_aliased={no_aliased}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "requires D3D12: the card runs the clamp and split ExecuteIndirect"]
    fn the_card_writes_and_executes_every_group_in_one_part() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "the_card_writes_and_executes_every_group_in_one_part",
            &[("XIAOHU_D3D12_DEBUG", "1")],
            check_on_card,
        );
    }
}
