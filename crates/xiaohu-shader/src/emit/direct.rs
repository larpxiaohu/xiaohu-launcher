//! Unified resource-binding promotion planner and 64-DWORD root-signature
//! budget guard (`XIAOHU_DIRECT_BINDINGS` / `VICTORY_DIRECT_BINDINGS`).
//!
//! Phase A promotes statically known table-bound constant buffers into native
//! D3D12 root CBVs (`b<reg>, space 2`) and packs 2-bit raw-view shifts into
//! bits `28..29` of `t<SLOT_TABLES>` table words so shaders avoid `t<SLOT_SHIFTS>`
//! indirections. Combined multi-stage root signatures stay within D3D12's hard
//! 64-DWORD limit via per-stage caps (`stage_root_cap`) and a pipeline-level
//! lean fallback.

use crate::fx::{FxMap, FxSet};
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{self, Exit, Program, Reg, Value};
use crate::native::{HwStage, NativeProgram, ResourceType, RootType};
use crate::resource::{self, Address, Resources, Role, Site, Source};

use super::shader::{SLOT_FAULTS, SLOT_TABLES};
use super::{HostShader, sites};

/// Dedicated DXIL register space for promoted table bindings (`b<reg>, space 2`),
/// kept disjoint from user data (`space 0`) and title/system root views (`space 1`).
pub const PROMOTED_SPACE: u32 = 2;

/// Maximum promoted root CBVs per shader stage (`b0..b15` in [`PROMOTED_SPACE`]).
pub const MAX_PROMOTED_CBVS: usize = 16;

/// Maximum promoted table SRVs per shader stage (`t0..t31` in [`PROMOTED_SPACE`]).
pub const MAX_PROMOTED_SRVS: usize = 32;

/// Maximum promoted raw-buffer table SRVs per stage whose 2-bit shifts fit in
/// a single [`super::USER_PROMOTED_SHIFTS`] user-data dword (`16 * 2 == 32` bits).
pub const MAX_PROMOTED_RAW_SRVS: usize = 16;

/// D3D12 hard maximum size of a root signature in 32-bit DWORDs across all stages.
pub const MAX_ROOT_SIGNATURE_DWORDS: u32 = 64;

/// Low 28 bits of a `t<SLOT_TABLES>` word when bit 31 (`CONSTANTS_IN_HEAP` /
/// `BYTES_IN_HEAP`) is clear: host view heap slot index.
pub const PACKED_SLOT_MASK: u32 = 0x0FFF_FFFF;

/// Bits `28..29` of a `t<SLOT_TABLES>` word when bit 31 is clear: 2-bit
/// raw-view dword shift (`shift >> 2` for byte shifts `0, 4, 8, 12`).
pub const PACKED_SHIFT_MASK: u32 = 0x3000_0000;

/// Bit position of the 2-bit packed shift in a `t<SLOT_TABLES>` word.
pub const PACKED_SHIFT_BIT: u32 = 28;

/// Maximum byte size addressable by a D3D12 root CBV (`4096 * 16 = 65536` bytes).
const MAX_CBV_BYTES: u32 = 65_536;

/// Active direct-binding promotion phase (`XIAOHU_DIRECT_BINDINGS` /
/// `VICTORY_DIRECT_BINDINGS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
#[repr(u8)]
pub enum DirectBindings {
    /// Disabled (default): exact legacy emission and root signatures.
    #[default]
    Off = 0,
    /// Phase A: packed shifts + promoted root CBVs + 64-DWORD budget guard.
    PhaseA = 1,
    /// Phase B: adds promoted 1-descriptor table SRVs (textures + raw buffers).
    PhaseB = 2,
    /// Phase C: adds samplers and UAVs (reserved; clamped to highest finished phase).
    PhaseC = 3,
}

/// Highest completed phase selected by `XIAOHU_DIRECT_BINDINGS=1`.
pub const HIGHEST_DIRECT_BINDINGS: DirectBindings = DirectBindings::PhaseB;

impl DirectBindings {
    /// Canonical cache/log key when active, or `None` when off so existing
    /// cache keys stay byte-identical when the switch is unset or `0`.
    pub const fn cache_key(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::PhaseA => Some("a"),
            Self::PhaseB => Some("b"),
            Self::PhaseC => Some("c"),
        }
    }

    /// Short human-readable label for startup logging.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::PhaseA => "phase-a",
            Self::PhaseB => "phase-b",
            Self::PhaseC => "phase-c",
        }
    }

    /// Whether Phase A (packed shifts + root CBV promotion) is enabled.
    #[inline]
    pub const fn phase_a(self) -> bool {
        (self as u8) >= (Self::PhaseA as u8)
    }

    /// Whether Phase B (table SRV promotion for textures and raw buffers) is enabled.
    #[inline]
    pub const fn phase_b(self) -> bool {
        (self as u8) >= (Self::PhaseB as u8)
    }

    /// Numeric encoding for `shader_cache::SettingsKeyInputs`.
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Pure parser for `XIAOHU_DIRECT_BINDINGS` / `VICTORY_DIRECT_BINDINGS`
/// (default off). Primary wins when non-blank; accepts `0`/`off`/`false`/`no`/
/// `none`, `a`/`phase-a`, `b`/`phase-b`, `c`/`phase-c`, or `1`/`on`/`true`/`yes`
/// (= highest finished phase). Phases beyond [`HIGHEST_DIRECT_BINDINGS`] clamp
/// cleanly to [`HIGHEST_DIRECT_BINDINGS`].
pub fn parse_direct_bindings(primary: Option<&str>, alias: Option<&str>) -> DirectBindings {
    let raw = primary
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| alias.map(str::trim).filter(|v| !v.is_empty()));
    let Some(v) = raw else {
        return DirectBindings::Off;
    };
    let lower = v.to_ascii_lowercase();
    let requested = match lower.as_str() {
        "0" | "off" | "false" | "no" | "none" => return DirectBindings::Off,
        "a" | "phase-a" | "phase_a" => DirectBindings::PhaseA,
        "b" | "phase-b" | "phase_b" => DirectBindings::PhaseB,
        "c" | "phase-c" | "phase_c" => DirectBindings::PhaseC,
        "1" | "on" | "true" | "yes" => HIGHEST_DIRECT_BINDINGS,
        _ => return DirectBindings::Off,
    };
    if requested > HIGHEST_DIRECT_BINDINGS {
        HIGHEST_DIRECT_BINDINGS
    } else {
        requested
    }
}

thread_local! {
    /// Scoped per-thread override for [`direct_bindings`], used both by
    /// pipeline lean-fallback translation (`DirectBindings::Off`) and unit tests.
    static DIRECT_BINDINGS_OVERRIDE: std::cell::Cell<Option<DirectBindings>> =
        const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`direct_bindings`] forced to `mode` on the current thread,
/// restoring the previous override even on panic.
pub fn with_direct_bindings<R>(mode: DirectBindings, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<DirectBindings>);
    impl Drop for Guard {
        fn drop(&mut self) {
            DIRECT_BINDINGS_OVERRIDE.set(self.0);
        }
    }
    let _guard = Guard(DIRECT_BINDINGS_OVERRIDE.replace(Some(mode)));
    f()
}

/// Process-wide startup setting of `XIAOHU_DIRECT_BINDINGS` /
/// `VICTORY_DIRECT_BINDINGS` (ignoring any thread-local [`with_direct_bindings`]
/// override). Used by cache-key construction so lean/replacement overrides can
/// never poison the global shader cache digest.
pub fn startup_direct_bindings() -> DirectBindings {
    static MODE: std::sync::OnceLock<DirectBindings> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let primary = std::env::var("XIAOHU_DIRECT_BINDINGS").ok();
        let alias = std::env::var("VICTORY_DIRECT_BINDINGS").ok();
        parse_direct_bindings(primary.as_deref(), alias.as_deref())
    })
}

/// Active direct-binding promotion phase (`XIAOHU_DIRECT_BINDINGS` /
/// `VICTORY_DIRECT_BINDINGS`, default off). Read once at startup; folded into
/// the shader cache, pipeline blob, and preload readiness keys.
pub fn direct_bindings() -> DirectBindings {
    if let Some(mode) = DIRECT_BINDINGS_OVERRIDE.get() {
        return mode;
    }
    startup_direct_bindings()
}

/// One table-bound constant buffer promoted to a native D3D12 root CBV
/// (`b<reg>` in [`PROMOTED_SPACE`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromotedCbv {
    /// Shader register `b<reg>` in [`PROMOTED_SPACE`].
    pub reg: u8,
    /// Title root parameter index of the descriptor table (`RootType::Table`).
    pub table_slot: u8,
    /// Dword offset of the CBV descriptor in that table (multiple of 8; entry
    /// index in the table is `table_dword / 8`).
    pub table_dword: u32,
}

/// One table-bound SRV promoted to a native 1-descriptor D3D12 root descriptor
/// table (`t<reg>` in [`PROMOTED_SPACE`], costing 1 root-signature DWORD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromotedSrv {
    /// Shader register `t<reg>` in [`PROMOTED_SPACE`].
    pub reg: u8,
    /// Title root parameter index of the descriptor table (`RootType::Table`).
    pub table_slot: u8,
    /// Dword offset of the SRV descriptor in that table (multiple of 8; entry
    /// index in the table is `table_dword / 8`).
    pub table_dword: u32,
    /// DXIL resource kind (`1` Texture1D, `2` Texture2D, `4` Texture3D,
    /// `6` Texture1DArray, `7` Texture2DArray, `9` TextureCubeArray,
    /// `11` RawBuffer).
    pub dxil_kind: u8,
    /// DXIL element type for textures (`9` = F32, `5` = U32); `0` for RawBuffer (`11`).
    pub elem_type: u8,
    /// Bit-pair index (`0..16`) inside [`super::USER_PROMOTED_SHIFTS`] for raw
    /// buffer shifts (`dxil_kind == 11`); `u8::MAX` for textures.
    pub shift_slot: u8,
}

/// Per-stage root-signature DWORD cap used at translation time so that any
/// two-stage graphics or mesh pipeline (`VS/MS + PS`) stays within D3D12's
/// 64-DWORD limit (`32 + 32 == 64`), while single-stage compute pipelines may
/// use the full 64-DWORD budget.
#[inline]
pub const fn stage_root_cap(stage: HwStage) -> u32 {
    match stage {
        HwStage::Cs => MAX_ROOT_SIGNATURE_DWORDS,
        _ => MAX_ROOT_SIGNATURE_DWORDS / 2,
    }
}

/// Exact D3D12 root-signature DWORD cost contributed by one translated stage:
/// - user-data 32-bit root constants: `user_data_dwords()` DWORDs;
/// - title `root_cbvs` and `promoted_cbvs`: 2 DWORDs each;
/// - `promoted_srvs`: 1 DWORD each (1-descriptor table);
/// - `root_srvs`: 1 DWORD for `SLOT_TABLES` (1-descriptor table), 2 DWORDs each otherwise;
/// - `root_uavs`: 2 DWORDs for root descriptors (`SLOT_FAULTS`, `SLOT_RT_COUNTS`,
///   RT position/instance pools), 1 DWORD for 1-descriptor tables.
pub fn root_dwords_of(shader: &HostShader) -> u32 {
    let mut dwords = shader.user_data_dwords();
    dwords = dwords.saturating_add((shader.root_cbvs.len() as u32).saturating_mul(2));
    dwords = dwords.saturating_add((shader.promoted_cbvs.len() as u32).saturating_mul(2));
    dwords = dwords.saturating_add(shader.promoted_srvs.len() as u32);
    for &slot in &shader.root_srvs {
        dwords = dwords.saturating_add(if slot == SLOT_TABLES { 1 } else { 2 });
    }
    for &slot in &shader.root_uavs {
        let root_desc = slot == SLOT_FAULTS
            || slot == sites::SLOT_RT_COUNTS
            || sites::is_rtas_slot(slot)
            || slot == 254;
        dwords = dwords.saturating_add(if root_desc { 2 } else { 1 });
    }
    dwords
}

/// Translation-time binding-promotion plan computed once before lowering.
#[derive(Debug, Default)]
pub(crate) struct DirectPlan {
    pub(crate) packed_shifts: bool,
    /// The program takes a table's raw views' shifts from its list words, and
    /// other views' from the joined table ([`super::shift_words`]).
    pub(crate) shift_words: bool,
    pub(crate) cbvs: Vec<PromotedCbv>,
    cbv_map: FxMap<(u8, u32), u8>,
    pub(crate) srvs: Vec<PromotedSrv>,
    srv_map: FxMap<(u8, u32), PromotedSrv>,
}

impl DirectPlan {
    pub(crate) fn off() -> Self {
        Self::default()
    }

    /// Returns the promoted root CBV register (`b<reg>, space 2`) for
    /// `(table_slot, table_dword)`, if selected by this plan.
    #[inline]
    pub(crate) fn promoted_cbv(&self, table_slot: u8, table_dword: u32) -> Option<u8> {
        self.cbv_map.get(&(table_slot, table_dword)).copied()
    }

    /// Returns the promoted table SRV descriptor (`t<reg>, space 2`) for
    /// `(table_slot, table_dword)`, if selected by this plan.
    #[inline]
    pub(crate) fn promoted_srv(&self, table_slot: u8, table_dword: u32) -> Option<PromotedSrv> {
        self.srv_map.get(&(table_slot, table_dword)).copied()
    }
}

/// Computes natural loop nesting depth for every reachable basic block in `p`
/// (clamped to `6` so `8^depth` stays well within `u64`).
fn block_loop_depths(p: &Program) -> Vec<u32> {
    let n = p.blocks.len();
    let mut depths = vec![0u32; n];
    if n == 0 {
        return depths;
    }
    let order = ir::reverse_postorder(&p.blocks);
    let mut rpo = vec![usize::MAX; n];
    for (idx, &b) in order.iter().enumerate() {
        rpo[b] = idx;
    }
    let mut back_edges = Vec::new();
    for (b, blk) in p.blocks.iter().enumerate() {
        if rpo[b] == usize::MAX {
            continue;
        }
        match blk.exit {
            Exit::Jump(t) => {
                if rpo[t] <= rpo[b] {
                    back_edges.push((b, t));
                }
            }
            Exit::Branch { taken, not_taken } => {
                if rpo[taken] <= rpo[b] {
                    back_edges.push((b, taken));
                }
                if rpo[not_taken] <= rpo[b] {
                    back_edges.push((b, not_taken));
                }
            }
            Exit::End | Exit::Indirect => {}
        }
    }
    if back_edges.is_empty() {
        return depths;
    }
    // Group back-edges by loop header so multi-latch loops count once.
    let mut by_header: FxMap<usize, Vec<usize>> = FxMap::default();
    for (latch, header) in back_edges {
        by_header.entry(header).or_default().push(latch);
    }
    let mut in_loop = vec![false; n];
    let mut stack = Vec::new();
    for (header, latches) in by_header {
        in_loop.fill(false);
        in_loop[header] = true;
        stack.clear();
        for latch in latches {
            if !in_loop[latch] {
                in_loop[latch] = true;
                stack.push(latch);
            }
        }
        while let Some(v) = stack.pop() {
            for &pred in &p.blocks[v].preds {
                if rpo[pred] != usize::MAX && !in_loop[pred] {
                    in_loop[pred] = true;
                    stack.push(pred);
                }
            }
        }
        for (u, &inside) in in_loop.iter().enumerate() {
            if inside {
                depths[u] = depths[u].saturating_add(1).min(6);
            }
        }
    }
    depths
}

/// Returns the set of descriptor-load sites whose written registers (or phis
/// merging them) are read as numeric data by any instruction that does not take
/// them purely as a descriptor operand.
fn loads_read_as_numbers(
    p: &Program,
    scalar: &FxMap<Site, Address>,
    res: &Resources,
    native: &NativeProgram,
) -> FxSet<Site> {
    let mut taken: FxMap<Site, FxSet<Site>> = FxMap::default();
    for d in &res.descriptors {
        for leaf in d.source.leaves() {
            if let Source::Loaded { load, .. } = leaf {
                taken.entry(*load).or_default().insert(d.site);
            }
        }
    }
    let mut phi_uses: FxMap<Value, Vec<Value>> = FxMap::default();
    let mut inst_uses: FxMap<Value, Vec<Site>> = FxMap::default();
    for (b, blk) in p.blocks.iter().enumerate() {
        for phi in &blk.phis {
            for &v in &phi.args {
                phi_uses.entry(v).or_default().push(phi.value);
            }
        }
        for (i, inst) in blk.insts.iter().enumerate() {
            for &(_, v) in &inst.reads {
                inst_uses.entry(v).or_default().push((b, i));
            }
        }
    }
    let mut out = FxSet::default();
    for (&site, a) in scalar {
        let Some(rp) = native.layout.get(a.param) else {
            continue;
        };
        if rp.root != RootType::Table || a.dynamic.is_some() {
            continue;
        }
        let inst = &p.blocks[site.0].insts[site.1];
        if !inst.name().starts_with("s_load_dword") {
            continue;
        }
        let mut values: FxSet<Value> = inst.writes.iter().map(|w| w.1).collect();
        let mut work: Vec<Value> = values.iter().copied().collect();
        while let Some(v) = work.pop() {
            if let Some(phis) = phi_uses.get(&v) {
                for &phi in phis {
                    if values.insert(phi) {
                        work.push(phi);
                    }
                }
            }
        }
        let desc_sites = taken.get(&site);
        let numeric = values.iter().any(|v| {
            inst_uses.get(v).is_some_and(|sites| {
                sites.iter().any(|&(b, i)| {
                    if desc_sites.is_some_and(|t| t.contains(&(b, i))) {
                        return false;
                    }
                    let at = &p.blocks[b].insts[i];
                    let mut operands: Option<Vec<Reg>> = None;
                    at.reads.iter().any(|&(reg, rv)| {
                        values.contains(&rv)
                            && (!matches!(reg, Reg::V(_))
                                || at.write(reg).is_none()
                                || operands
                                    .get_or_insert_with(|| ir::operand_reads(p, at))
                                    .contains(&reg))
                    })
                })
            })
        });
        if numeric {
            out.insert(site);
        }
    }
    out
}

/// Conservative upper bound on the stage's unpromoted root-signature DWORDs
/// (used to reserve headroom inside `stage_root_cap(native.stage)` before
/// choosing promoted bindings).
fn estimate_base_root_dwords(
    native: &NativeProgram,
    res: &Resources,
    table_still_needed: bool,
) -> u32 {
    let mut max_ud = 0u32;
    let mut root_descs = 0u32;
    let mut has_res_heap = false;
    for rp in &native.layout {
        // `Lower::host_word` places synthesized host words (such as
        // `USER_PROMOTED_SHIFTS`, `USER_VIEW_BIAS`, `USER_QUAD_MASK`) after
        // the highest `user_data + sgprs` across the entire native layout.
        max_ud = max_ud.max(u32::from(rp.user_data).saturating_add(rp.sgprs));
        match rp.root {
            RootType::Descriptor => {
                root_descs = root_descs.saturating_add(1);
            }
            RootType::ResourceHeap => {
                has_res_heap = true;
            }
            _ => {}
        }
    }
    // Account for potential host-synthesized user-data words (quad mask on PS,
    // view bias per root descriptor, group base on CS, memory base, user zero).
    let mut extra_ud = 1u32 + root_descs;
    if native.stage == HwStage::Ps {
        extra_ud += 1;
    }
    if native.stage == HwStage::Cs {
        extra_ud += 1;
    }
    let uses_memory = res.scalar.iter().any(|(_, a)| a.param == resource::MEMORY);
    if uses_memory {
        extra_ud += 1;
    }
    let ud_dwords = max_ud.saturating_add(extra_ud).next_multiple_of(4);
    let mut total = ud_dwords.saturating_add(root_descs.saturating_mul(2));
    if table_still_needed {
        total = total.saturating_add(1); // SLOT_TABLES (1-descriptor table)
    }
    if has_res_heap {
        total = total.saturating_add(2); // SLOT_STRIDES
        total = total.saturating_add(2); // SLOT_SHIFTS
    } else if table_still_needed {
        total = total.saturating_add(2); // SLOT_SHIFTS
    }
    if uses_memory {
        total = total.saturating_add(4); // SLOT_MEMORY + SLOT_FAULTS
    }
    if !res.bvh.is_empty() && super::hw_rt() {
        total = total.saturating_add(u32::from(sites::RTAS_VIEWS) * 2);
    }
    total
}

/// Classifies a single instruction's read-only SRV use for Phase B promotion.
/// Returns `Some((dxil_kind, elem_type_opt))` where `elem_type_opt` is:
/// - `Some(0)` for untyped raw buffer SRV (`dxil_kind == 11`),
/// - `Some(9)` (F32) or `Some(5)` (U32) for texture SRVs (`dxil_kind` in `{1,2,4,6,7,9}`),
/// - `None` for `image_get_resinfo` (compatible with either F32 or U32).
fn classify_srv_use(
    p: &Program,
    readers: &super::lower::Readers,
    native: &NativeProgram,
    inst: &ir::Inst,
    used: &crate::native::UsedResource,
) -> Option<(u8, Option<u8>)> {
    if used.kind != ResourceType::Srv {
        return None;
    }
    let name = inst.name();
    match &inst.fields {
        Fields::Image {
            dim, d16, tfe, lwe, ..
        } => {
            if *tfe || *lwe {
                return None;
            }
            let (is_resinfo, is_sample, is_load) = match name {
                "image_sample"
                | "image_sample_o"
                | "image_sample_cl"
                | "image_sample_lz"
                | "image_sample_l"
                | "image_sample_lz_o"
                | "image_sample_b"
                | "image_sample_b_cl"
                | "image_sample_c_lz"
                | "image_sample_d"
                | "image_sample_d_cl"
                | "image_gather4"
                | "image_gather4_lz"
                | "image_gather4_lz_o"
                | "image_gather4_l"
                | "image_gather4_l_o" => (false, true, false),
                "image_get_lod" | "image_sample_c" | "image_sample_c_cl"
                    if native.stage == HwStage::Ps =>
                {
                    (false, true, false)
                }
                "image_load" | "image_load_mip" => (false, false, true),
                "image_get_resinfo" => (true, false, false),
                _ => return None,
            };
            let dxil_kind = match dim {
                0 => 1u8,
                1 => 2,
                2 => 4,
                3 if name.starts_with("image_sample")
                    || name.starts_with("image_gather")
                    || is_resinfo =>
                {
                    9
                }
                4 => 6,
                5 => 7,
                _ => return None,
            };
            if is_resinfo {
                Some((dxil_kind, None))
            } else if is_sample {
                Some((dxil_kind, Some(9)))
            } else if is_load {
                let int_load = !*d16 && super::lower::image_load_read_as_int_in(p, readers, inst);
                Some((dxil_kind, Some(if int_load { 5 } else { 9 })))
            } else {
                None
            }
        }
        Fields::Smem { .. } => {
            if name.starts_with("s_buffer_load_dword") {
                Some((11, Some(0)))
            } else {
                None
            }
        }
        Fields::Buffer {
            format,
            lds,
            tfe,
            idxen,
            ..
        } => {
            if *lds || *tfe || format.is_some() {
                return None;
            }
            let ok = matches!(
                name,
                "buffer_load_dword"
                    | "buffer_load_dwordx2"
                    | "buffer_load_dwordx3"
                    | "buffer_load_dwordx4"
                    | "buffer_load_ubyte"
                    | "buffer_load_sbyte"
                    | "buffer_load_ushort"
                    | "buffer_load_sshort"
            );
            if !ok {
                return None;
            }
            if *idxen && !(used.stride == 1 || (used.stride >= 4 && used.stride.is_multiple_of(4))) {
                return None;
            }
            Some((11, Some(0)))
        }
        _ => None,
    }
}

/// Computes the Phase A / Phase B direct-binding plan for a program before
/// lowering. Returns [`DirectPlan::off`] immediately when
/// `mode == DirectBindings::Off`.
pub(crate) fn plan(
    p: &Program,
    native: &NativeProgram,
    res: &Resources,
    readers: &super::lower::Readers,
    mode: DirectBindings,
) -> DirectPlan {
    if !mode.phase_a() {
        let shift_words = super::shift_words();
        return DirectPlan { packed_shifts: shift_words, shift_words, ..DirectPlan::off() };
    }
    let packed_shifts = true;
    let promote_srvs = mode.phase_b();
    let scalar: FxMap<Site, Address> = res.scalar.iter().copied().collect();
    let numeric_loads = loads_read_as_numbers(p, &scalar, res, native);
    let depths = block_loop_depths(p);
    let bvh_sites: FxSet<Site> = res.bvh.iter().map(|&(s, _)| s).collect();

    let mut cbv_scores: FxMap<(u8, u32), u64> = FxMap::default();
    // (dxil_kind, resolved_elem_type_opt, score)
    let mut srv_candidates: FxMap<(u8, u32), (u8, Option<u8>, u64)> = FxMap::default();
    let mut disqualified: FxSet<(u8, u32)> = FxSet::default();
    let mut dynamic_table_slots: FxSet<u8> = FxSet::default();
    let mut table_has_other_use = false;

    for desc in &res.descriptors {
        let mut handled_as_cbv: Option<(u8, u32, u64)> = None;
        let mut handled_as_srv: Option<(u8, u32, u8, Option<u8>, u64)> = None;

        if desc.role == Role::Resource
            && !bvh_sites.contains(&desc.site)
            && let Source::Loaded { load, first } = desc.source
            && let Some(&a) = scalar.get(&load)
            && let Some(rp) = native.layout.get(a.param)
            && rp.root == RootType::Table
        {
            let table_dword = a.offset / 4 + u32::from(first);
            let static_uniform = a.dynamic.is_none()
                && !res.waterfall.loads.contains(&load)
                && !numeric_loads.contains(&load)
                && (a.offset + 4 * u32::from(first)).is_multiple_of(32);
            let inst = &p.blocks[desc.site.0].insts[desc.site.1];
            let used = native.used.iter().find(|u| {
                u.root == RootType::Table && u.slot == rp.slot && u.table_offset_dwords == table_dword
            });
            if static_uniform && let Some(used) = used {
                let depth = depths.get(desc.site.0).copied().unwrap_or(0).min(6);
                let weight = 8u64.saturating_pow(depth);
                if used.kind == ResourceType::Cbv {
                    if let Fields::Smem { offset, soffset, .. } = &inst.fields
                        && let Some(rest) = inst.name().strip_prefix("s_buffer_load_dword")
                    {
                        let count = match rest {
                            "" => Some(1u32),
                            "x2" => Some(2),
                            "x4" => Some(4),
                            "x8" => Some(8),
                            "x16" => Some(16),
                            _ => None,
                        };
                        if let Some(count) = count {
                            let off_u32 = *offset as u32;
                            let is_const_off = matches!(soffset, Operand::Scalar { code: NULL, .. });
                            let bounds_ok = if is_const_off {
                                off_u32.saturating_add(4 * count) <= MAX_CBV_BYTES
                            } else {
                                off_u32 < MAX_CBV_BYTES
                            };
                            if bounds_ok {
                                handled_as_cbv = Some((rp.slot, table_dword, weight));
                            }
                        }
                    }
                } else if promote_srvs
                    && used.kind == ResourceType::Srv
                    && let Some((dxil_kind, elem_opt)) =
                        classify_srv_use(p, readers, native, inst, used)
                {
                    handled_as_srv = Some((rp.slot, table_dword, dxil_kind, elem_opt, weight));
                }
            }
        }

        if let Some((slot, dword, weight)) = handled_as_cbv {
            if srv_candidates.remove(&(slot, dword)).is_some() {
                disqualified.insert((slot, dword));
                cbv_scores.remove(&(slot, dword));
                table_has_other_use = true;
            } else if !disqualified.contains(&(slot, dword)) {
                let entry = cbv_scores.entry((slot, dword)).or_insert(0);
                *entry = entry.saturating_add(weight);
            }
        } else if let Some((slot, dword, dxil_kind, elem_opt, weight)) = handled_as_srv {
            if cbv_scores.remove(&(slot, dword)).is_some() {
                disqualified.insert((slot, dword));
                srv_candidates.remove(&(slot, dword));
                table_has_other_use = true;
            } else if !disqualified.contains(&(slot, dword)) {
                match srv_candidates.get_mut(&(slot, dword)) {
                    Some((k, e, s)) => {
                        let elem_ok = match (*e, elem_opt) {
                            (Some(a), Some(b)) => a == b,
                            (None, Some(b)) => {
                                *e = Some(b);
                                true
                            }
                            _ => true,
                        };
                        if *k == dxil_kind && elem_ok {
                            *s = s.saturating_add(weight);
                        } else {
                            srv_candidates.remove(&(slot, dword));
                            disqualified.insert((slot, dword));
                            table_has_other_use = true;
                        }
                    }
                    None => {
                        srv_candidates.insert((slot, dword), (dxil_kind, elem_opt, weight));
                    }
                }
            }
        } else {
            // Any non-promotable, dynamic, waterfall, or multi-source use touching
            // a table entry disqualifies that entry and keeps `t<SLOT_TABLES>` live.
            for leaf in desc.source.leaves() {
                let (Source::Loaded { load, first } | Source::Fetched { load, first }) = leaf else {
                    continue;
                };
                let Some(&a) = scalar.get(load) else {
                    continue;
                };
                let Some(rp) = native.layout.get(a.param) else {
                    continue;
                };
                if rp.root == RootType::Table {
                    if desc.role == Role::Resource {
                        table_has_other_use = true;
                    }
                    if a.dynamic.is_none() {
                        let dword = a.offset / 4 + u32::from(*first);
                        disqualified.insert((rp.slot, dword));
                        cbv_scores.remove(&(rp.slot, dword));
                        srv_candidates.remove(&(rp.slot, dword));
                    } else {
                        dynamic_table_slots.insert(rp.slot);
                    }
                }
            }
        }
    }

    // Disqualify any candidate whose descriptor load was read as numbers
    // anywhere (even if another load of the same slot wasn't, or if a wide
    // `s_load_dwordx8`/`x16` spanned multiple descriptor entries).
    for &load in &numeric_loads {
        if let Some(&a) = scalar.get(&load)
            && let Some(rp) = native.layout.get(a.param)
            && rp.root == RootType::Table
        {
            if a.dynamic.is_some() {
                dynamic_table_slots.insert(rp.slot);
                continue;
            }
            let inst = &p.blocks[load.0].insts[load.1];
            let span = match inst.name().strip_prefix("s_load_dword") {
                Some("") => 1u32,
                Some("x2") => 2,
                Some("x4") => 4,
                Some("x8") => 8,
                Some("x16") => 16,
                _ => 16,
            };
            let base_dword = a.offset / 4;
            let end_dword = base_dword.saturating_add(span);
            let before = cbv_scores.len() + srv_candidates.len();
            cbv_scores.retain(|&(slot, dword), _| {
                !(slot == rp.slot && dword >= base_dword && dword < end_dword)
            });
            srv_candidates.retain(|&(slot, dword), _| {
                !(slot == rp.slot && dword >= base_dword && dword < end_dword)
            });
            if cbv_scores.len() + srv_candidates.len() != before {
                table_has_other_use = true;
            }
        }
    }

    // A table slot that is dynamically indexed anywhere must keep all its
    // `table_used` entries intact so dynamic table lookups see exact kinds.
    if !dynamic_table_slots.is_empty() {
        let before = cbv_scores.len() + srv_candidates.len();
        cbv_scores.retain(|&(slot, _), _| !dynamic_table_slots.contains(&slot));
        srv_candidates.retain(|&(slot, _), _| !dynamic_table_slots.contains(&slot));
        if cbv_scores.len() + srv_candidates.len() != before {
            table_has_other_use = true;
        }
    }

    if cbv_scores.is_empty() && srv_candidates.is_empty() {
        return DirectPlan {
            packed_shifts,
            shift_words: false,
            cbvs: Vec::new(),
            cbv_map: FxMap::default(),
            srvs: Vec::new(),
            srv_map: FxMap::default(),
        };
    }

    let cap = stage_root_cap(native.stage);
    let base_with_table = estimate_base_root_dwords(native, res, true);
    let base_no_table = estimate_base_root_dwords(native, res, false);

    if !promote_srvs {
        // Pure Phase A: preserve exact Phase A selection order and budget.
        let mut ranked: Vec<((u8, u32), u64)> = cbv_scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let all_fit_without_table = !table_has_other_use
            && ranked.len() <= MAX_PROMOTED_CBVS
            && base_no_table.saturating_add((ranked.len() as u32) * 2) <= cap;
        let base_dwords = if all_fit_without_table {
            base_no_table
        } else {
            base_with_table
        };
        let budget = cap.saturating_sub(base_dwords);

        let mut cbvs = Vec::new();
        let mut cbv_map = FxMap::default();
        let mut spent = 0u32;
        for ((table_slot, table_dword), _score) in ranked {
            if cbvs.len() >= MAX_PROMOTED_CBVS || spent.saturating_add(2) > budget {
                break;
            }
            let reg = cbvs.len() as u8;
            cbvs.push(PromotedCbv {
                reg,
                table_slot,
                table_dword,
            });
            cbv_map.insert((table_slot, table_dword), reg);
            spent += 2;
        }
        return DirectPlan {
            packed_shifts,
            shift_words: false,
            cbvs,
            cbv_map,
            srvs: Vec::new(),
            srv_map: FxMap::default(),
        };
    }

    // Phase B: unified ranking of CBV (2 DW) and SRV (1 DW) candidates by
    // `score / dword_cost`, reserving worst-case +4 user-data DWORDs once when
    // the first raw-buffer SRV (`USER_PROMOTED_SHIFTS`) is selected.
    #[derive(Clone, Copy)]
    enum Cand {
        Cbv {
            slot: u8,
            dword: u32,
            score: u64,
        },
        Srv {
            slot: u8,
            dword: u32,
            dxil_kind: u8,
            elem_type: u8,
            score: u64,
        },
    }
    impl Cand {
        fn cost(self) -> u64 {
            match self {
                Self::Cbv { .. } => 2,
                Self::Srv { .. } => 1,
            }
        }
        fn score(self) -> u64 {
            match self {
                Self::Cbv { score, .. } | Self::Srv { score, .. } => score,
            }
        }
        fn tie_key(self) -> (u8, u8, u32) {
            match self {
                Self::Cbv { slot, dword, .. } => (0, slot, dword),
                Self::Srv { slot, dword, .. } => (1, slot, dword),
            }
        }
    }

    let mut cands: Vec<Cand> = Vec::with_capacity(cbv_scores.len() + srv_candidates.len());
    let mut raw_srv_total = 0usize;
    for ((slot, dword), score) in cbv_scores {
        cands.push(Cand::Cbv { slot, dword, score });
    }
    for ((slot, dword), (dxil_kind, elem_opt, score)) in srv_candidates {
        let elem_type = if dxil_kind == 11 {
            raw_srv_total += 1;
            0
        } else {
            elem_opt.unwrap_or(9)
        };
        cands.push(Cand::Srv {
            slot,
            dword,
            dxil_kind,
            elem_type,
            score,
        });
    }
    cands.sort_by(|a, b| {
        let lhs = u128::from(b.score()) * u128::from(a.cost());
        let rhs = u128::from(a.score()) * u128::from(b.cost());
        lhs.cmp(&rhs).then_with(|| a.tie_key().cmp(&b.tie_key()))
    });

    let cbv_count = cands.iter().filter(|c| matches!(c, Cand::Cbv { .. })).count();
    let srv_count = cands.len() - cbv_count;
    let raw_shift_overhead_all = if raw_srv_total > 0 { 4u32 } else { 0u32 };
    let total_cand_dwords = (cbv_count as u32)
        .saturating_mul(2)
        .saturating_add(srv_count as u32)
        .saturating_add(raw_shift_overhead_all);
    let all_fit_without_table = !table_has_other_use
        && cbv_count <= MAX_PROMOTED_CBVS
        && srv_count <= MAX_PROMOTED_SRVS
        && raw_srv_total <= MAX_PROMOTED_RAW_SRVS
        && base_no_table.saturating_add(total_cand_dwords) <= cap;
    let base_dwords = if all_fit_without_table {
        base_no_table
    } else {
        base_with_table
    };
    let budget = cap.saturating_sub(base_dwords);

    let mut cbvs = Vec::new();
    let mut cbv_map = FxMap::default();
    let mut srvs = Vec::new();
    let mut srv_map = FxMap::default();
    let mut raw_srv_selected = 0u8;
    let mut spent = 0u32;

    for cand in cands {
        match cand {
            Cand::Cbv { slot, dword, .. } => {
                if cbvs.len() >= MAX_PROMOTED_CBVS || spent.saturating_add(2) > budget {
                    continue;
                }
                let reg = cbvs.len() as u8;
                cbvs.push(PromotedCbv {
                    reg,
                    table_slot: slot,
                    table_dword: dword,
                });
                cbv_map.insert((slot, dword), reg);
                spent += 2;
            }
            Cand::Srv {
                slot,
                dword,
                dxil_kind,
                elem_type,
                ..
            } => {
                if srvs.len() >= MAX_PROMOTED_SRVS {
                    continue;
                }
                let is_raw = dxil_kind == 11;
                if is_raw && usize::from(raw_srv_selected) >= MAX_PROMOTED_RAW_SRVS {
                    continue;
                }
                let extra = 1u32 + if is_raw && raw_srv_selected == 0 { 4 } else { 0 };
                if spent.saturating_add(extra) > budget {
                    continue;
                }
                let shift_slot = if is_raw {
                    let s = raw_srv_selected;
                    raw_srv_selected += 1;
                    s
                } else {
                    u8::MAX
                };
                let reg = srvs.len() as u8;
                let item = PromotedSrv {
                    reg,
                    table_slot: slot,
                    table_dword: dword,
                    dxil_kind,
                    elem_type,
                    shift_slot,
                };
                srvs.push(item);
                srv_map.insert((slot, dword), item);
                spent += extra;
            }
        }
    }

    DirectPlan {
        packed_shifts,
        shift_words: false,
        cbvs,
        cbv_map,
        srvs,
        srv_map,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::{UserData, shader::{SLOT_SHIFTS, USER_PROMOTED_SHIFTS}};

    #[test]
    fn parse_direct_bindings_honors_defaults_aliases_and_phase_clamping() {
        assert_eq!(parse_direct_bindings(None, None), DirectBindings::Off);
        assert_eq!(parse_direct_bindings(Some(""), Some("")), DirectBindings::Off);
        for off in ["0", " 0 ", "off", "OFF", "false", "no", "none", "garbage"] {
            assert_eq!(parse_direct_bindings(Some(off), None), DirectBindings::Off, "{off:?}");
        }
        for a in ["a", "A", " a ", "phase-a", "phase_a"] {
            assert_eq!(parse_direct_bindings(Some(a), None), DirectBindings::PhaseA, "{a:?}");
        }
        for b in ["b", "B", " b ", "phase-b", "phase_b"] {
            assert_eq!(parse_direct_bindings(Some(b), None), DirectBindings::PhaseB, "{b:?}");
        }
        for on in ["1", "on", "ON", "true", "yes", "c", "phase-c"] {
            assert_eq!(
                parse_direct_bindings(Some(on), None),
                HIGHEST_DIRECT_BINDINGS,
                "{on:?}"
            );
        }
        assert_eq!(HIGHEST_DIRECT_BINDINGS, DirectBindings::PhaseB);
        assert!(!DirectBindings::Off.phase_a() && !DirectBindings::Off.phase_b());
        assert!(DirectBindings::PhaseA.phase_a() && !DirectBindings::PhaseA.phase_b());
        assert!(DirectBindings::PhaseB.phase_a() && DirectBindings::PhaseB.phase_b());
        // Alias fallback when primary is unset or blank; primary wins when non-blank.
        assert_eq!(parse_direct_bindings(None, Some("a")), DirectBindings::PhaseA);
        assert_eq!(parse_direct_bindings(None, Some("b")), DirectBindings::PhaseB);
        assert_eq!(parse_direct_bindings(Some("   "), Some("1")), HIGHEST_DIRECT_BINDINGS);
        assert_eq!(parse_direct_bindings(Some("0"), Some("b")), DirectBindings::Off);
        assert_eq!(DirectBindings::Off.cache_key(), None);
        assert_eq!(DirectBindings::PhaseA.cache_key(), Some("a"));
        assert_eq!(DirectBindings::PhaseB.cache_key(), Some("b"));
    }

    #[test]
    fn stage_root_cap_and_root_dwords_enforce_64_dword_limit() {
        assert_eq!(stage_root_cap(HwStage::Cs), 64);
        assert_eq!(stage_root_cap(HwStage::Vs), 32);
        assert_eq!(stage_root_cap(HwStage::Ms), 32);
        assert_eq!(stage_root_cap(HwStage::Ps), 32);
        assert_eq!(stage_root_cap(HwStage::Vs) + stage_root_cap(HwStage::Ps), 64);
        assert_eq!(stage_root_cap(HwStage::Ms) + stage_root_cap(HwStage::Ps), 64);

        let shader = HostShader {
            stage: HwStage::Ps,
            dxil: Vec::new(),
            user_data: vec![UserData {
                index: 5,
                slot: 0,
                root: RootType::Constants,
                dword: 0,
            }], // user_data_dwords = 8
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: vec![1], // 2
            root_srvs: vec![SLOT_TABLES, SLOT_SHIFTS], // 1 + 2 = 3
            root_uavs: vec![SLOT_FAULTS, 2], // 2 + 1 = 3
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            packed_shifts: true,
            promoted_cbvs: vec![
                PromotedCbv { reg: 0, table_slot: 0, table_dword: 0 },
                PromotedCbv { reg: 1, table_slot: 0, table_dword: 8 },
            ], // 4
            promoted_srvs: vec![
                PromotedSrv {
                    reg: 0,
                    table_slot: 0,
                    table_dword: 16,
                    dxil_kind: 2,
                    elem_type: 9,
                    shift_slot: u8::MAX,
                },
                PromotedSrv {
                    reg: 1,
                    table_slot: 0,
                    table_dword: 24,
                    dxil_kind: 11,
                    elem_type: 0,
                    shift_slot: 0,
                },
            ], // 2 (1 DW each)
        };
        assert_eq!(root_dwords_of(&shader), 8 + 2 + 3 + 3 + 4 + 2);
    }

    const S_ENDPGM: u32 = 0xBF81_0000;

    const fn s_mov_b32(sdst: u8, src0: u32) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | (0x03 << 8) | src0
    }

    const fn s_add_u32(sdst: u8, src0: u8, src1: u8) -> u32 {
        0x8000_0000 | (sdst as u32) << 16 | (src1 as u32) << 8 | (src0 as u32)
    }

    const fn s_load_dwordx4_off(dst: u8, base: u8, offset_bytes: u32) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | (offset_bytes & 0x1F_FFFF),
        ]
    }

    const fn s_load_dwordx4_reg(dst: u8, base: u8, soffset: u8) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            (soffset as u32) << 25,
        ]
    }

    const fn s_buffer_load_dword_off(dst: u8, base: u8, offset_bytes: u32) -> [u32; 2] {
        [
            0x3D << 26 | 0x08 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | (offset_bytes & 0x1F_FFFF),
        ]
    }

    const fn v_mov_b32(vdst: u8, src0: u32) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (0x01 << 9) | src0
    }

    const fn buffer_store_dword(vdata: u8, vaddr: u8, srsrc: u8) -> [u32; 2] {
        [
            0xE070_1000,
            (128 << 24) | ((srsrc as u32 >> 2) << 16) | ((vdata as u32) << 8) | (vaddr as u32),
        ]
    }

    fn emit_synthetic_cs(
        words: &[u32],
        layout: Vec<crate::native::RootParam>,
        used: Vec<crate::native::UsedResource>,
        rsrc2_sgprs: u32,
        mode: DirectBindings,
    ) -> HostShader {
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout,
            used,
            io: crate::native::StageIo::Cs(crate::native::ComputeIo {
                rsrc2: rsrc2_sgprs << 1,
                threads: [64, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let bytes = super::super::container::build(&[]);
        let container = crate::dxbc::Container::parse(&bytes).unwrap();
        let program = crate::ir::build(&native.code, false, native.vgprs).unwrap();
        let st = crate::structure::structure(&program).unwrap();
        let io = crate::io::raise(&program, &native).unwrap();
        let res = crate::resource::track(&program, &native.layout, native.stage, Some(&st)).unwrap();
        with_direct_bindings(mode, || {
            super::super::emit_program(&container, &native, &program, &st, &io, &res)
                .unwrap()
                .0
        })
    }

    fn validate_if_available(dxil: &mut Vec<u8>) {
        if let Ok(mut v) = super::super::validator::Validator::load(
            super::super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(dxil).expect("dxil.dll validation failed");
        }
    }

    #[test]
    fn phase_a_promotes_static_table_cbv_packs_shifts_and_validates() {
        // Table at s4 (slot 1): entry 0 (byte 0) is a CBV, entry 1 (byte 32) is a UAV.
        // Reads 1 dword from the CBV and stores it to the UAV.
        let mut words = vec![s_mov_b32(5, 128)]; // s5 = 0
        words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0)); // CBV descriptor at table dword 0
        words.extend_from_slice(&s_load_dwordx4_off(12, 4, 32)); // UAV descriptor at table dword 8
        words.extend_from_slice(&s_buffer_load_dword_off(16, 8, 16)); // read CBV byte 16
        words.push(v_mov_b32(1, 16)); // v1 = s16
        words.extend_from_slice(&buffer_store_dword(1, 0, 12)); // store v1 to UAV[v0]
        words.push(S_ENDPGM);

        let layout = vec![
            crate::native::RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            crate::native::RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ];
        let used = vec![
            crate::native::UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
            crate::native::UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 8,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
        ];

        let mut off = emit_synthetic_cs(&words, layout.clone(), used.clone(), 5, DirectBindings::Off);
        let off_again = emit_synthetic_cs(&words, layout.clone(), used.clone(), 5, DirectBindings::Off);
        assert_eq!(off.dxil, off_again.dxil, "Off mode must be deterministic and byte-identical");
        assert!(!off.packed_shifts);
        assert!(off.promoted_cbvs.is_empty());
        assert!(off.root_srvs.contains(&SLOT_TABLES));
        validate_if_available(&mut off.dxil);

        let mut on = emit_synthetic_cs(&words, layout, used, 5, DirectBindings::PhaseA);
        assert!(on.packed_shifts, "Phase A must enable packed shifts");
        assert_eq!(
            on.promoted_cbvs,
            vec![PromotedCbv {
                reg: 0,
                table_slot: 1,
                table_dword: 0,
            }]
        );
        assert!(
            on.root_srvs.contains(&SLOT_SHIFTS),
            "table raw views must read shifts from SLOT_SHIFTS (t253), not stale packed bits"
        );
        assert!(
            on.root_srvs.contains(&SLOT_TABLES),
            "Table UAV still keeps t252 (SLOT_TABLES)"
        );
        assert_ne!(off.dxil, on.dxil);
        validate_if_available(&mut on.dxil);
    }

    #[test]
    fn phase_a_cbv_only_table_drops_slot_tables_completely() {
        // Table at s4 (slot 1) has ONLY a CBV at entry 0. Output goes to a root UAV at s[6:7] (slot 2).
        let mut words = vec![s_mov_b32(5, 128)]; // s5 = 0
        words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0)); // table CBV
        words.extend_from_slice(&s_buffer_load_dword_off(16, 8, 0)); // read CBV byte 0
        // Build root UAV descriptor in s[12:15] from s[6:7].
        words.push(s_mov_b32(12, 6));
        words.push(s_mov_b32(13, 7));
        words.push(s_mov_b32(14, 128));
        words.push(s_mov_b32(15, 128));
        words.push(v_mov_b32(1, 16));
        words.extend_from_slice(&buffer_store_dword(1, 0, 12));
        words.push(S_ENDPGM);

        let layout = vec![
            crate::native::RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            crate::native::RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
            crate::native::RootParam {
                root: RootType::Descriptor,
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data: 6,
                slot: 2,
            },
        ];
        let used = vec![
            crate::native::UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
            crate::native::UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Descriptor,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 6,
                slot: 2,
            },
        ];

        let off = emit_synthetic_cs(&words, layout.clone(), used.clone(), 8, DirectBindings::Off);
        assert!(off.root_srvs.contains(&SLOT_TABLES));
        assert!(off.user_data.iter().any(|u| u.root == RootType::Table));

        let mut on = emit_synthetic_cs(&words, layout, used, 8, DirectBindings::PhaseA);
        assert_eq!(on.promoted_cbvs.len(), 1);
        assert!(
            !on.root_srvs.contains(&SLOT_TABLES),
            "Promoting the sole table CBV must eliminate t252 (SLOT_TABLES)"
        );
        assert!(
            !on.user_data.iter().any(|u| u.root == RootType::Table),
            "Promoting the sole table CBV must eliminate the table-offset user-data dword"
        );
        validate_if_available(&mut on.dxil);
    }

    #[test]
    fn phase_a_qualification_rejects_disqualified_cbvs() {
        let base_layout = vec![
            crate::native::RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            crate::native::RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ];
        let uav_used = crate::native::UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 8,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };

        // 1) Non-CBV (SRV) at static table offset must NOT be promoted in Phase A.
        {
            let mut words = vec![s_mov_b32(5, 128)];
            words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0));
            words.extend_from_slice(&s_load_dwordx4_off(12, 4, 32));
            words.extend_from_slice(&s_buffer_load_dword_off(16, 8, 0));
            words.push(v_mov_b32(1, 16));
            words.extend_from_slice(&buffer_store_dword(1, 0, 12));
            words.push(S_ENDPGM);
            let used = vec![
                crate::native::UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                uav_used,
            ];
            let on = emit_synthetic_cs(&words, base_layout.clone(), used, 5, DirectBindings::PhaseA);
            assert!(on.promoted_cbvs.is_empty(), "SRV must not be promoted as CBV");
        }

        // 2) CBV read at byte offset >= 65536 must NOT be promoted.
        {
            let mut words = vec![s_mov_b32(5, 128)];
            words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0));
            words.extend_from_slice(&s_load_dwordx4_off(12, 4, 32));
            words.extend_from_slice(&s_buffer_load_dword_off(16, 8, 65536));
            words.push(v_mov_b32(1, 16));
            words.extend_from_slice(&buffer_store_dword(1, 0, 12));
            words.push(S_ENDPGM);
            let used = vec![
                crate::native::UsedResource {
                    kind: ResourceType::Cbv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                uav_used,
            ];
            let on = emit_synthetic_cs(&words, base_layout.clone(), used, 5, DirectBindings::PhaseA);
            assert!(on.promoted_cbvs.is_empty(), "CBV offset >= 64 KiB must be disqualified");
        }

        // 3) CBV whose descriptor word is read as a number must NOT be promoted.
        {
            let mut words = vec![s_mov_b32(5, 128)];
            words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0));
            words.extend_from_slice(&s_load_dwordx4_off(12, 4, 32));
            words.extend_from_slice(&s_buffer_load_dword_off(16, 8, 0));
            words.push(s_add_u32(16, 16, 8)); // reads descriptor word s8 as a number!
            words.push(v_mov_b32(1, 16));
            words.extend_from_slice(&buffer_store_dword(1, 0, 12));
            words.push(S_ENDPGM);
            let used = vec![
                crate::native::UsedResource {
                    kind: ResourceType::Cbv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                uav_used,
            ];
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 8,
                layout: base_layout.clone(),
                used,
                io: crate::native::StageIo::Cs(crate::native::ComputeIo {
                    rsrc2: 5 << 1,
                    threads: [64, 1, 1],
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let program = crate::ir::build(&native.code, false, native.vgprs).unwrap();
            let st = crate::structure::structure(&program).unwrap();
            let res = crate::resource::track(&program, &native.layout, native.stage, Some(&st)).unwrap();
            let max_val = program
                .blocks
                .iter()
                .flat_map(|b| b.insts.iter().flat_map(|i| i.writes.iter().map(|w| w.1.0 as usize)))
                .max()
                .unwrap_or(0);
            let readers = super::super::lower::Readers::of(&program, &res, max_val);
            let p = plan(&program, &native, &res, &readers, DirectBindings::PhaseA);
            assert!(p.cbvs.is_empty(), "Descriptor read as numbers must be disqualified");
        }

        // 4) Dynamic table-indexed CBV must NOT be promoted.
        {
            let s_lshl_s20_s0_5 = 0x8000_0000 | (0x1Eu32 << 23) | (20 << 16) | (133 << 8) | 0;
            let mut words = vec![s_mov_b32(5, 128), s_lshl_s20_s0_5];
            words.extend_from_slice(&s_load_dwordx4_reg(8, 4, 20)); // offset = s0 << 5
            words.extend_from_slice(&s_load_dwordx4_off(12, 4, 32));
            words.extend_from_slice(&s_buffer_load_dword_off(16, 8, 0));
            words.push(v_mov_b32(1, 16));
            words.extend_from_slice(&buffer_store_dword(1, 0, 12));
            words.push(S_ENDPGM);
            let used = vec![
                crate::native::UsedResource {
                    kind: ResourceType::Cbv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                uav_used,
            ];
            let on = emit_synthetic_cs(&words, base_layout, used, 5, DirectBindings::PhaseA);
            assert!(on.promoted_cbvs.is_empty(), "Dynamic table-indexed CBV must be disqualified");
        }
    }

    #[test]
    fn phase_a_real_corpus_shaders_validate_and_promote() {
        let mut containers: Vec<(String, Vec<u8>)> = Vec::new();
        for dir in [r"E:\vt\drefl-3shaders", r"E:\vt\c197\more"] {
            let Ok(rd) = std::fs::read_dir(dir) else { continue };
            let mut paths: Vec<_> = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("cdxil"))
                .collect();
            paths.sort();
            for p in paths {
                if let Ok(bytes) = std::fs::read(&p) {
                    containers.push((p.display().to_string(), bytes));
                }
            }
        }
        // Also sample real VS, MS, PS, CS containers from the pipeline catalog if present.
        let catalog_path = std::path::Path::new(
            r"E:\vt\localappdata-victory\cache\pipelines\created-shaders.bin",
        );
        if let Ok(raw) = std::fs::read(catalog_path)
            && raw.len() >= 8
            && &raw[..8] == b"VICPSHD1"
        {
            let mut pos = 8usize;
            let mut counts = [0usize; 4]; // VS, MS, PS, CS
            while pos + 4 <= raw.len() && counts.iter().any(|&c| c < 5) {
                let len = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                if pos + len > raw.len() {
                    break;
                }
                let slice = &raw[pos..pos + len];
                pos += len;
                let Ok(c) = crate::dxbc::Container::parse(slice) else {
                    continue;
                };
                let Ok(parsed) = super::super::translated_program(&c) else {
                    continue;
                };
                let idx = match parsed.stage {
                    HwStage::Vs => 0,
                    HwStage::Ms => 1,
                    HwStage::Ps => 2,
                    HwStage::Cs => 3,
                    _ => continue,
                };
                if counts[idx] >= 5 {
                    continue;
                }
                // Pick shaders that actually have at least one table CBV.
                if !parsed
                    .used
                    .iter()
                    .any(|u| u.root == RootType::Table && u.kind == ResourceType::Cbv)
                {
                    continue;
                }
                counts[idx] += 1;
                containers.push((format!("catalog-{:?}-{}", parsed.stage, counts[idx]), slice.to_vec()));
            }
        }
        if containers.is_empty() {
            eprintln!("no real title corpus on E:\\vt; skipping corpus check");
            return;
        }
        let mut validator = super::super::validator::Validator::load(
            super::super::validator::Validator::default_path().as_deref(),
        )
        .ok();
        let mut translated_count = 0usize;
        let mut validated_count = 0usize;
        let mut promoted_count = 0usize;
        let mut dropped_shifts_count = 0usize;
        for (name, bytes) in &containers {
            let off = match with_direct_bindings(DirectBindings::Off, || {
                super::super::translate(bytes)
            }) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let lean = super::super::translate_lean(bytes, false)
                .unwrap_or_else(|e| panic!("translate_lean failed on {name}: {e}"));
            assert_eq!(
                off.dxil, lean.dxil,
                "translate_lean must be byte-identical to DirectBindings::Off on {name}"
            );
            assert!(!off.packed_shifts && off.promoted_cbvs.is_empty());

            let mut on = with_direct_bindings(DirectBindings::PhaseA, || {
                super::super::translate(bytes)
            })
            .unwrap_or_else(|e| panic!("Phase A translate failed on {name}: {e}"));
            if let Some(v) = validator.as_mut() {
                let mut off_check = off.dxil.clone();
                if v.validate(&mut off_check).is_ok() {
                    v.validate(&mut on.dxil)
                        .unwrap_or_else(|e| panic!("dxil.dll rejected Phase A DXIL on {name}: {e}"));
                    validated_count += 1;
                } else {
                    eprintln!("skipping dxil.dll check on {name} (baseline Off container not accepted by local dxil.dll)");
                }
            }
            translated_count += 1;
            assert!(on.packed_shifts, "Phase A must set packed_shifts on {name}");
            if !on.promoted_cbvs.is_empty() {
                promoted_count += 1;
                assert!(
                    root_dwords_of(&on) <= stage_root_cap(on.stage),
                    "Phase A exceeded stage root cap on {name}: {} > {}",
                    root_dwords_of(&on),
                    stage_root_cap(on.stage),
                );
            }
            if off.root_srvs.contains(&SLOT_SHIFTS) && !on.root_srvs.contains(&SLOT_SHIFTS) {
                dropped_shifts_count += 1;
            }
        }
        assert!(translated_count > 0, "expected at least one corpus shader to translate");
        assert!(
            promoted_count > 0,
            "expected Phase A to promote CBVs on real title corpus shaders ({translated_count} tested)"
        );
        eprintln!(
            "direct-bindings Phase A corpus: translated={translated_count} validated={validated_count} promoted={promoted_count} dropped_t253={dropped_shifts_count}"
        );
    }

    const fn s_load_dwordx8_off(dst: u8, base: u8, offset_bytes: u32) -> [u32; 2] {
        [
            0x3D << 26 | 0x03 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | (offset_bytes & 0x1F_FFFF),
        ]
    }

    const fn image_load_2d(vdata: u8, vaddr: u8, srsrc: u8, dmask: u8) -> [u32; 2] {
        [
            0x3C << 26 | (dmask as u32 & 0xF) << 8 | 1 << 3,
            ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    // VOP2 `v_add_nc_u32 vdst, vsrc0, vsrc1` (RDNA2 opcode 0x25).
    const fn v_add_nc_u32(vdst: u8, vsrc0: u8, vsrc1: u8) -> u32 {
        (0x25u32 << 25) | ((vdst as u32) << 17) | ((vsrc1 as u32) << 9) | (256 + vsrc0 as u32)
    }

    // VOP2 `v_add_f32 vdst, vsrc0, vsrc1` (RDNA2 opcode 0x03).
    const fn v_add_f32(vdst: u8, vsrc0: u8, vsrc1: u8) -> u32 {
        (0x03u32 << 25) | ((vdst as u32) << 17) | ((vsrc1 as u32) << 9) | (256 + vsrc0 as u32)
    }

    #[test]
    fn phase_b_promotes_raw_and_texture_srvs_drops_tables_and_validates() {
        // Table at s4 (slot 1):
        //   entry 0 (dword 0): raw buffer SRV read via s_buffer_load_dword
        //   entry 1 (dword 8): 2D float texture SRV read via image_load
        // Output goes to root UAV at s[6:7] (slot 2).
        let mut words = vec![s_mov_b32(5, 128)]; // s5 = 0
        words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0)); // raw SRV at table dword 0
        words.extend_from_slice(&s_load_dwordx8_off(16, 4, 32)); // 2D texture SRV at table dword 8
        words.extend_from_slice(&s_buffer_load_dword_off(24, 8, 12)); // read raw SRV byte 12
        words.push(v_mov_b32(2, 0)); // v2 = s0 (x coord)
        words.push(v_mov_b32(3, 1)); // v3 = s1 (y coord)
        words.extend_from_slice(&image_load_2d(4, 2, 16, 0x1)); // v4 = tex[v2,v3].x (f32)
        words.push(v_mov_b32(5, 24)); // v5 = s24
        words.push(v_add_f32(1, 4, 5)); // v1 = v4 + v5 (float consumer -> f32 texture)
        // Build root UAV descriptor in s[12:15] from s[6:7].
        words.push(s_mov_b32(12, 6));
        words.push(s_mov_b32(13, 7));
        words.push(s_mov_b32(14, 128));
        words.push(s_mov_b32(15, 128));
        words.extend_from_slice(&buffer_store_dword(1, 0, 12));
        words.push(S_ENDPGM);

        let layout = vec![
            crate::native::RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            crate::native::RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
            crate::native::RootParam {
                root: RootType::Descriptor,
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data: 6,
                slot: 2,
            },
        ];
        let used = vec![
            crate::native::UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 4,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
            crate::native::UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 8,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 4,
                slot: 1,
            },
            crate::native::UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Descriptor,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 6,
                slot: 2,
            },
        ];

        let mut off = emit_synthetic_cs(&words, layout.clone(), used.clone(), 8, DirectBindings::Off);
        assert!(off.promoted_srvs.is_empty());
        assert!(off.root_srvs.contains(&SLOT_TABLES));
        validate_if_available(&mut off.dxil);

        let phase_a = emit_synthetic_cs(&words, layout.clone(), used.clone(), 8, DirectBindings::PhaseA);
        assert!(
            phase_a.promoted_srvs.is_empty(),
            "Phase A must never promote SRVs"
        );
        assert!(phase_a.root_srvs.contains(&SLOT_TABLES));

        let mut phase_b = emit_synthetic_cs(&words, layout, used, 8, DirectBindings::PhaseB);
        assert_eq!(phase_b.promoted_srvs.len(), 2, "expected both raw and texture SRVs promoted");
        let raw_srv = phase_b
            .promoted_srvs
            .iter()
            .find(|s| s.table_dword == 0)
            .expect("raw buffer SRV promoted");
        assert_eq!(raw_srv.dxil_kind, 11);
        assert_eq!(raw_srv.elem_type, 0);
        assert_eq!(raw_srv.shift_slot, 0);

        let tex_srv = phase_b
            .promoted_srvs
            .iter()
            .find(|s| s.table_dword == 8)
            .expect("2D texture SRV promoted");
        assert_eq!(tex_srv.dxil_kind, 2);
        assert_eq!(tex_srv.elem_type, 9);
        assert_eq!(tex_srv.shift_slot, u8::MAX);

        assert!(
            phase_b
                .user_data
                .iter()
                .any(|u| u.root == RootType::Other(USER_PROMOTED_SHIFTS)),
            "promoted raw SRV must request USER_PROMOTED_SHIFTS"
        );
        assert!(
            !phase_b.root_srvs.contains(&SLOT_TABLES),
            "promoting all table SRVs must eliminate t252 (SLOT_TABLES)"
        );
        assert!(
            !phase_b.root_srvs.contains(&SLOT_SHIFTS),
            "promoting all table SRVs must eliminate t253 (SLOT_SHIFTS)"
        );
        assert!(
            !phase_b.user_data.iter().any(|u| u.root == RootType::Table),
            "promoting all table SRVs must eliminate table-offset user data"
        );
        assert!(root_dwords_of(&phase_b) <= stage_root_cap(phase_b.stage));
        validate_if_available(&mut phase_b.dxil);
    }

    #[test]
    fn phase_b_integer_texture_and_disqualifications() {
        let base_layout = vec![
            crate::native::RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            crate::native::RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
            crate::native::RootParam {
                root: RootType::Descriptor,
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data: 6,
                slot: 2,
            },
        ];
        let uav_used = crate::native::UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Descriptor,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 6,
            slot: 2,
        };
        let tex_used = crate::native::UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 4,
            slot: 1,
        };

        // 1) Pure integer consumer promotes 2D texture SRV with elem_type = 5 (U32) and validates.
        {
            let mut words = vec![s_mov_b32(5, 128)];
            words.extend_from_slice(&s_load_dwordx8_off(16, 4, 0));
            words.push(v_mov_b32(2, 0));
            words.push(v_mov_b32(3, 1));
            words.extend_from_slice(&image_load_2d(4, 2, 16, 0x1));
            words.push(v_add_nc_u32(1, 4, 2)); // integer consumer
            words.push(s_mov_b32(12, 6));
            words.push(s_mov_b32(13, 7));
            words.push(s_mov_b32(14, 128));
            words.push(s_mov_b32(15, 128));
            words.extend_from_slice(&buffer_store_dword(1, 0, 12));
            words.push(S_ENDPGM);
            let mut phase_b = emit_synthetic_cs(
                &words,
                base_layout.clone(),
                vec![tex_used, uav_used],
                8,
                DirectBindings::PhaseB,
            );
            assert_eq!(phase_b.promoted_srvs.len(), 1);
            assert_eq!(phase_b.promoted_srvs[0].dxil_kind, 2);
            assert_eq!(phase_b.promoted_srvs[0].elem_type, 5);
            assert!(!phase_b.root_srvs.contains(&SLOT_TABLES));
            validate_if_available(&mut phase_b.dxil);
        }

        // 2) Mixed float and integer image_load on the same texture slot disqualifies promotion.
        {
            let mut words = vec![s_mov_b32(5, 128)];
            words.extend_from_slice(&s_load_dwordx8_off(16, 4, 0));
            words.push(v_mov_b32(2, 0));
            words.push(v_mov_b32(3, 1));
            words.extend_from_slice(&image_load_2d(4, 2, 16, 0x1));
            words.push(v_add_f32(5, 4, 2)); // float consumer
            words.extend_from_slice(&image_load_2d(6, 2, 16, 0x1));
            words.push(v_add_nc_u32(7, 6, 2)); // integer consumer on same texture
            words.push(v_add_nc_u32(1, 5, 7));
            words.push(s_mov_b32(12, 6));
            words.push(s_mov_b32(13, 7));
            words.push(s_mov_b32(14, 128));
            words.push(s_mov_b32(15, 128));
            words.extend_from_slice(&buffer_store_dword(1, 0, 12));
            words.push(S_ENDPGM);
            let phase_b = emit_synthetic_cs(
                &words,
                base_layout.clone(),
                vec![tex_used, uav_used],
                8,
                DirectBindings::PhaseB,
            );
            assert!(
                phase_b.promoted_srvs.is_empty(),
                "mixed F32 and U32 loads on one texture must disqualify Phase B promotion"
            );
            assert!(phase_b.root_srvs.contains(&SLOT_TABLES));
        }

        // 3) Dynamic indexing on the table slot disqualifies static SRVs on that same slot.
        {
            let s_lshl_s20_s0_5 = 0x8000_0000 | (0x1Eu32 << 23) | (20 << 16) | (133 << 8) | 0;
            let mut words = vec![s_mov_b32(5, 128), s_lshl_s20_s0_5];
            words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0)); // static raw SRV
            words.extend_from_slice(&s_load_dwordx4_reg(16, 4, 20)); // dynamic table load on same slot
            words.extend_from_slice(&s_buffer_load_dword_off(24, 8, 0));
            words.extend_from_slice(&s_buffer_load_dword_off(25, 16, 0));
            words.push(s_add_u32(24, 24, 25));
            words.push(v_mov_b32(1, 24));
            words.push(s_mov_b32(12, 6));
            words.push(s_mov_b32(13, 7));
            words.push(s_mov_b32(14, 128));
            words.push(s_mov_b32(15, 128));
            words.extend_from_slice(&buffer_store_dword(1, 0, 12));
            words.push(S_ENDPGM);
            let used = vec![
                crate::native::UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 4,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                uav_used,
            ];
            let phase_b = emit_synthetic_cs(&words, base_layout, used, 8, DirectBindings::PhaseB);
            assert!(
                phase_b.promoted_srvs.is_empty(),
                "dynamic indexing on a table slot must disqualify promotion on that slot"
            );
        }
    }

    #[test]
    fn phase_b_real_corpus_shaders_validate_and_promote() {
        let mut containers: Vec<(String, Vec<u8>)> = Vec::new();
        for dir in [r"E:\vt\drefl-3shaders", r"E:\vt\c197\more"] {
            let Ok(rd) = std::fs::read_dir(dir) else { continue };
            let mut paths: Vec<_> = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("cdxil"))
                .collect();
            paths.sort();
            for p in paths {
                if let Ok(bytes) = std::fs::read(&p) {
                    containers.push((p.display().to_string(), bytes));
                }
            }
        }
        let catalog_path = std::path::Path::new(
            r"E:\vt\localappdata-victory\cache\pipelines\created-shaders.bin",
        );
        if let Ok(raw) = std::fs::read(catalog_path)
            && raw.len() >= 8
            && &raw[..8] == b"VICPSHD1"
        {
            let mut pos = 8usize;
            let mut counts = [0usize; 4]; // VS, MS, PS, CS
            while pos + 4 <= raw.len() && counts.iter().any(|&c| c < 10) {
                let len = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                if pos + len > raw.len() {
                    break;
                }
                let slice = &raw[pos..pos + len];
                pos += len;
                let Ok(c) = crate::dxbc::Container::parse(slice) else {
                    continue;
                };
                let Ok(parsed) = super::super::translated_program(&c) else {
                    continue;
                };
                let idx = match parsed.stage {
                    HwStage::Vs => 0,
                    HwStage::Ms => 1,
                    HwStage::Ps => 2,
                    HwStage::Cs => 3,
                    _ => continue,
                };
                if counts[idx] >= 10 {
                    continue;
                }
                if !parsed
                    .used
                    .iter()
                    .any(|u| u.root == RootType::Table && u.kind == ResourceType::Srv)
                {
                    continue;
                }
                counts[idx] += 1;
                containers.push((format!("catalog-srv-{:?}-{}", parsed.stage, counts[idx]), slice.to_vec()));
            }
        }
        if containers.is_empty() {
            eprintln!("no real title corpus on E:\\vt; skipping Phase B corpus check");
            return;
        }
        let mut validator = super::super::validator::Validator::load(
            super::super::validator::Validator::default_path().as_deref(),
        )
        .ok();
        let mut translated = 0usize;
        let mut validated = 0usize;
        let mut promoted_cbv_shaders = 0usize;
        let mut promoted_srv_shaders = 0usize;
        let mut total_promoted_srvs = 0usize;
        let mut total_promoted_tex_srvs = 0usize;
        let mut total_promoted_raw_srvs = 0usize;
        let mut dropped_t252 = 0usize;
        for (name, bytes) in &containers {
            let off = match with_direct_bindings(DirectBindings::Off, || {
                super::super::translate(bytes)
            }) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let lean = super::super::translate_lean(bytes, false)
                .unwrap_or_else(|e| panic!("translate_lean failed on {name}: {e}"));
            assert_eq!(off.dxil, lean.dxil, "Off != translate_lean on {name}");
            assert!(!off.packed_shifts && off.promoted_cbvs.is_empty() && off.promoted_srvs.is_empty());

            let phase_a = with_direct_bindings(DirectBindings::PhaseA, || {
                super::super::translate(bytes)
            })
            .unwrap_or_else(|e| panic!("Phase A translate failed on {name}: {e}"));
            assert!(phase_a.promoted_srvs.is_empty(), "Phase A promoted SRVs on {name}");

            let mut phase_b = with_direct_bindings(DirectBindings::PhaseB, || {
                super::super::translate(bytes)
            })
            .unwrap_or_else(|e| panic!("Phase B translate failed on {name}: {e}"));
            if let Some(v) = validator.as_mut() {
                let mut off_check = off.dxil.clone();
                if v.validate(&mut off_check).is_ok() {
                    v.validate(&mut phase_b.dxil)
                        .unwrap_or_else(|e| panic!("dxil.dll rejected Phase B DXIL on {name}: {e}"));
                    validated += 1;
                }
            }
            translated += 1;
            assert!(phase_b.packed_shifts);
            if !phase_b.promoted_cbvs.is_empty() {
                promoted_cbv_shaders += 1;
            }
            if !phase_b.promoted_srvs.is_empty() {
                promoted_srv_shaders += 1;
                total_promoted_srvs += phase_b.promoted_srvs.len();
                for s in &phase_b.promoted_srvs {
                    if s.dxil_kind == 11 {
                        total_promoted_raw_srvs += 1;
                    } else {
                        total_promoted_tex_srvs += 1;
                    }
                }
            }
            if !phase_b.promoted_cbvs.is_empty() || !phase_b.promoted_srvs.is_empty() {
                assert!(
                    root_dwords_of(&phase_b) <= stage_root_cap(phase_b.stage),
                    "Phase B exceeded stage root cap on {name}: {} > {}",
                    root_dwords_of(&phase_b),
                    stage_root_cap(phase_b.stage),
                );
            }
            if off.root_srvs.contains(&SLOT_TABLES) && !phase_b.root_srvs.contains(&SLOT_TABLES) {
                dropped_t252 += 1;
            }
        }
        assert!(translated > 0, "expected at least one corpus shader to translate");
        assert!(
            promoted_srv_shaders > 0,
            "expected Phase B to promote SRVs on real title corpus shaders ({translated} tested)"
        );
        eprintln!(
            "direct-bindings Phase B corpus: translated={translated} validated={validated} cbv_shaders={promoted_cbv_shaders} srv_shaders={promoted_srv_shaders} srvs={total_promoted_srvs} (tex={total_promoted_tex_srvs}, raw={total_promoted_raw_srvs}) dropped_t252={dropped_t252}"
        );
    }
}
