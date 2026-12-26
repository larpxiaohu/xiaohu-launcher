//! Opt-in exact DXIL optimization passes gated by `XIAOHU_DXIL_OPT`
//! (alias `VICTORY_DXIL_OPT`, default OFF).
//!
//! Every pass here preserves bit-exact shader results for every input:
//! - [`DXIL_BARRIERS`]: exact `dx.op.barrier` mode narrowing and redundant
//!   barrier deduplication / same-block merging.
//! - [`DXIL_MUL`]: exact relaxation of `v_mul_legacy_f32` guards to plain
//!   `fmul` outside the backward cone of float-class / sign-of-zero checks
//!   when `0 * Inf` / `0 * NaN` is provably impossible or unobservable.
//! - [`DXIL_QUAD`]: exact pixel-shader folding of fine quad-lane differences
//!   (`[1,1,3,3] - [0,0,2,2]` and `[2,3,2,3] - [0,1,0,1]`) to hardware
//!   `DerivFineX` (85) / `DerivFineY` (86) in uniform quad control flow.
//! - [`DXIL_WAVE`]: NVIDIA-only wave-uniform `dx.op.waveAnyTrue(113)` early-out
//!   fast-skip around expensive private dependency cones feeding guarded
//!   `Select` instructions (e.g. lighting-loop bodies).
//! - [`DXIL_REGS`]: generic register-pressure cross-block/intra-block sinking
//!   and selective cheap rematerialization across high-pressure spans (never
//!   sinking or cloning into deeper loops).

use super::super::{
    Attr, Bin, Cast, Const, Inst, Module, Op, Term, Ty, TypeDef, V, for_each_operand, pred,
    successors,
};
use super::{Effect, FuncInfo, dominates, map_operands};

/// Exact `dx.op.barrier` deduplication and mode narrowing.
pub const DXIL_BARRIERS: u32 = 1 << 0;
/// Exact `v_mul_legacy_f32` guard relaxation outside float-class / sign-zero cones.
pub const DXIL_MUL: u32 = 1 << 1;
/// Exact pixel-shader quad-lane difference folding to `DerivFineX`/`DerivFineY`.
pub const DXIL_QUAD: u32 = 1 << 2;
/// NVIDIA-only `waveAnyTrue` early-out fast-skip around guarded lighting/material cones.
pub const DXIL_WAVE: u32 = 1 << 3;
/// Generic register-pressure sinking and selective cheap rematerialization.
pub const DXIL_REGS: u32 = 1 << 4;
/// Every recognized `XIAOHU_DXIL_OPT` pass bit.
pub const DXIL_ALL: u32 = DXIL_BARRIERS | DXIL_MUL | DXIL_QUAD | DXIL_WAVE | DXIL_REGS;

/// DXIL `BarrierMode` bits (`dx.op.barrier`, opcode 80).
const BARRIER_SYNC_GROUP: u32 = 1;
const BARRIER_UAV_GLOBAL: u32 = 2;
const BARRIER_UAV_GROUP: u32 = 4;
const BARRIER_TGSM: u32 = 8;
const BARRIER_UAV_ANY: u32 = BARRIER_UAV_GLOBAL | BARRIER_UAV_GROUP;
const BARRIER_FENCE_ANY: u32 = BARRIER_UAV_ANY | BARRIER_TGSM;

/// Per-instruction memory-domain classification for barrier analysis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct MemDomain {
    tgsm_read: bool,
    tgsm_write: bool,
    uav_read: bool,
    uav_write: bool,
    /// Any other effect or memory/lane op that breaks consecutive-barrier dedup
    /// without participating in TGSM or UAV ordering (e.g. wave ops, outputs,
    /// discards, ray queries).
    other: bool,
}

impl MemDomain {
    fn breaks_dedup(self) -> bool {
        self.tgsm_read || self.tgsm_write || self.uav_read || self.uav_write || self.other
    }
}

/// Reachability summary bitmask for memory accesses before or after a barrier.
const DOM_TGSM_R: u8 = 1 << 0;
const DOM_TGSM_W: u8 = 1 << 1;
const DOM_UAV_R: u8 = 1 << 2;
const DOM_UAV_W: u8 = 1 << 3;

impl MemDomain {
    fn bits(self) -> u8 {
        let mut b = 0u8;
        if self.tgsm_read {
            b |= DOM_TGSM_R;
        }
        if self.tgsm_write {
            b |= DOM_TGSM_W;
        }
        if self.uav_read {
            b |= DOM_UAV_R;
        }
        if self.uav_write {
            b |= DOM_UAV_W;
        }
        b
    }
}

impl Module {
    /// Runs any enabled `XIAOHU_DXIL_OPT` passes on `self`. Returns `true` if
    /// the module was modified.
    pub(super) fn run_dxil_passes(&mut self, dxil_opt: u32, info: &FuncInfo, is_pixel: bool) -> bool {
        let mut changed = false;
        if dxil_opt & DXIL_BARRIERS != 0 {
            changed |= self.dedup_and_narrow_barriers(info);
        }
        if dxil_opt & DXIL_MUL != 0 {
            changed |= self.relax_legacy_muls();
        }
        if dxil_opt & DXIL_QUAD != 0 && is_pixel {
            changed |= self.fold_quad_derivatives();
        }
        if dxil_opt & DXIL_WAVE != 0 {
            changed |= self.guard_wave_any_true_cones(is_pixel);
        }
        if dxil_opt & DXIL_REGS != 0 {
            changed |= self.sink_and_rematerialize_regs();
        }
        changed
    }

    fn ensure_dx_op(&mut self, name: &str, ret: Ty, params: Vec<Ty>, attr: Attr) -> u32 {
        let full = format!("dx.op.{name}");
        if let Some(&id) = self.func_ids.get(&full) {
            return id;
        }
        let fty = self.func_ty(ret, params);
        self.ptr(fty);
        let V::Func(id) = self.function(&full, fty, Some(attr), false) else {
            unreachable!()
        };
        id
    }

    fn is_tgsm_ptr(&self, v: V) -> bool {
        matches!(self.types[self.type_of(v).0 as usize], TypeDef::Ptr(_, 3))
    }

    fn is_const_global_ptr(&self, mut v: V) -> bool {
        for _ in 0..16 {
            match v {
                V::Global(g) => return self.globals[g as usize].init.is_some(),
                V::Inst(i) => match self.insts[i as usize].op {
                    Op::Gep(_, ptr, _) | Op::Cast(_, ptr) => v = ptr,
                    _ => return false,
                },
                _ => return false,
            }
        }
        false
    }

    fn barrier_fn_id(&self) -> Option<u32> {
        self.funcs
            .iter()
            .position(|f| f.name == "dx.op.barrier")
            .map(|i| i as u32)
    }

    /// Returns `Some(Some(mode))` for a constant-mode `dx.op.barrier` call,
    /// `Some(None)` for a dynamic-mode `dx.op.barrier` call, and `None` for any
    /// other instruction.
    fn barrier_mode(&self, barrier_fn: u32, inst_id: u32) -> Option<Option<u32>> {
        let Op::Call(f, args) = &self.insts[inst_id as usize].op else {
            return None;
        };
        if *f != barrier_fn {
            return None;
        }
        let mode = args
            .get(1)
            .and_then(|&v| self.int_k(v))
            .map(|(_, k)| k as u32);
        Some(mode)
    }

    /// Classifies a non-barrier instruction's memory-ordering domain.
    ///
    /// Conservative against SRV/UAV aliasing: every buffer/texture read except
    /// host-owned immutable tables (`fixed_read`) counts as a potential UAV
    /// read so WAR/RAW dependencies across aliased views are never broken.
    fn classify_mem_domain(&self, info: &FuncInfo, inst_id: u32) -> MemDomain {
        match &self.insts[inst_id as usize].op {
            Op::Load(ptr) => {
                if self.is_tgsm_ptr(*ptr) {
                    MemDomain {
                        tgsm_read: true,
                        ..Default::default()
                    }
                } else if self.is_const_global_ptr(*ptr) {
                    MemDomain::default()
                } else {
                    MemDomain {
                        other: true,
                        ..Default::default()
                    }
                }
            }
            Op::Store(ptr, _) => {
                if self.is_tgsm_ptr(*ptr) {
                    MemDomain {
                        tgsm_write: true,
                        ..Default::default()
                    }
                } else {
                    MemDomain {
                        other: true,
                        ..Default::default()
                    }
                }
            }
            Op::AtomicRmw(_, ptr, _) | Op::CmpXchg(ptr, _, _) => {
                if self.is_tgsm_ptr(*ptr) {
                    MemDomain {
                        tgsm_read: true,
                        tgsm_write: true,
                        ..Default::default()
                    }
                } else {
                    MemDomain {
                        other: true,
                        ..Default::default()
                    }
                }
            }
            Op::Call(f, _) => {
                let eff = info.effects[*f as usize];
                if eff == Effect::Pure {
                    return MemDomain::default();
                }
                if eff == Effect::Lanes {
                    return MemDomain {
                        other: true,
                        ..Default::default()
                    };
                }
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                // Stage outputs, mesh exports, discards, and ray queries do not
                // write TGSM or UAVs, but still break consecutive-barrier dedup.
                if short.starts_with("storeOutput")
                    || short.starts_with("storeVertexOutput")
                    || short.starts_with("storePrimitiveOutput")
                    || short == "emitIndices"
                    || short == "setMeshOutputCounts"
                    || short == "emitStream"
                    || short == "cutStream"
                    || short == "discard"
                    || short == "allocateRayQuery"
                    || short.starts_with("rayQuery_")
                {
                    return MemDomain {
                        other: true,
                        ..Default::default()
                    };
                }
                // UAV writes, atomics, and counter updates.
                if short.starts_with("rawBufferStore")
                    || short.starts_with("bufferStore")
                    || short.starts_with("textureStore")
                    || short.starts_with("atomicBinOp")
                    || short.starts_with("atomicCompareExchange")
                    || short == "bufferUpdateCounter"
                {
                    return MemDomain {
                        uav_read: true,
                        uav_write: true,
                        ..Default::default()
                    };
                }
                // Device memory reads (buffer/texture loads, samples, gathers).
                if short.starts_with("rawBufferLoad")
                    || short.starts_with("bufferLoad")
                    || short.starts_with("textureLoad")
                    || short.starts_with("sample")
                    || short.starts_with("textureGather")
                    || short == "calculateLOD"
                {
                    if self.fixed_read(info, inst_id, false) {
                        // Host-owned immutable descriptor tables cannot alias UAVs.
                        return MemDomain::default();
                    }
                    return MemDomain {
                        uav_read: true,
                        ..Default::default()
                    };
                }
                // Unknown Effect::Reads or Effect::Writes call: maximally conservative.
                if eff == Effect::Reads {
                    MemDomain {
                        tgsm_read: true,
                        uav_read: true,
                        other: true,
                        ..Default::default()
                    }
                } else {
                    MemDomain {
                        tgsm_read: true,
                        tgsm_write: true,
                        uav_read: true,
                        uav_write: true,
                        other: true,
                    }
                }
            }
            _ => MemDomain::default(),
        }
    }

    /// Pass 1 (`barriers`): exact `dx.op.barrier` mode narrowing and redundant
    /// barrier deduplication / same-block merging.
    ///
    /// Proof of exactness:
    /// 1. Mode narrowing: a TGSM fence (bit 3) is only observable if some path
    ///    reaches the barrier after a TGSM access and some path leaves it to a
    ///    TGSM access with at least one TGSM write/atomic on either side. The
    ///    exact same criterion applies to UAV fences (bits 1..2), conservatively
    ///    treating every non-table buffer/texture read as a possible UAV read
    ///    against SRV/UAV aliasing. If no fence bit remains needed, no memory
    ///    dependency crosses the barrier and it is removed.
    /// 2. Deduplication & merging: forward MUST-analysis tracks `(synced,
    ///    unsynced)` barrier mode bits satisfied along every reachable path
    ///    since the last memory/lane/effectful instruction. A subsequent
    ///    barrier whose mode is already a subset of `synced` (if bit 0 is set)
    ///    or `unsynced` (if bit 0 is clear) is deleted. Two barriers in the
    ///    same basic block with only pure register ops between them merge into
    ///    one barrier with mode `m1 | m2`.
    ///
    /// Not in a module whose waves were given the same number of barriers on both sides of a
    /// branch ([`Module::even_barriers`]): those have no access between them, and the number
    /// is all they are for.
    pub(super) fn dedup_and_narrow_barriers(&mut self, info: &FuncInfo) -> bool {
        if self.evened {
            return false;
        }
        let Some(barrier_fn) = self.barrier_fn_id() else {
            return false;
        };
        if self.blocks.is_empty() {
            return false;
        }
        let reached = self.reached();
        let n = self.blocks.len();

        // Precompute per-block predecessors over reachable blocks.
        let mut preds = vec![Vec::<usize>::new(); n];
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            for &s in successors(self.blocks[b].term).iter() {
                if reached[s] {
                    preds[s].push(b);
                }
            }
        }

        // Step A: exact per-barrier mode narrowing via forward/backward memory reachability.
        let mut block_gen = vec![0u8; n];
        let mut has_any_barrier = false;
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            let mut bits = 0u8;
            for &i in &self.blocks[b].body {
                if self.barrier_mode(barrier_fn, i).is_some() {
                    has_any_barrier = true;
                } else {
                    bits |= self.classify_mem_domain(info, i).bits();
                }
            }
            block_gen[b] = bits;
        }
        if !has_any_barrier {
            return false;
        }

        let mut before_in = vec![0u8; n];
        let mut before_out = vec![0u8; n];
        loop {
            let mut moved = false;
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                let mut bin = 0u8;
                for &p in &preds[b] {
                    bin |= before_out[p];
                }
                let bout = bin | block_gen[b];
                if bin != before_in[b] || bout != before_out[b] {
                    before_in[b] = bin;
                    before_out[b] = bout;
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }

        let mut after_in = vec![0u8; n];
        let mut after_out = vec![0u8; n];
        loop {
            let mut moved = false;
            for b in (0..n).rev() {
                if !reached[b] {
                    continue;
                }
                let mut aout = 0u8;
                for &s in successors(self.blocks[b].term).iter() {
                    if reached[s] {
                        aout |= after_in[s];
                    }
                }
                let ain = aout | block_gen[b];
                if aout != after_out[b] || ain != after_in[b] {
                    after_out[b] = aout;
                    after_in[b] = ain;
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }

        let mut changed = false;
        let mut suffix = Vec::<u8>::new();
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            let body_len = self.blocks[b].body.len();
            if !self.blocks[b]
                .body
                .iter()
                .any(|&i| self.barrier_mode(barrier_fn, i).is_some())
            {
                continue;
            }
            suffix.clear();
            suffix.resize(body_len + 1, 0);
            suffix[body_len] = after_out[b];
            for pos in (0..body_len).rev() {
                let i = self.blocks[b].body[pos];
                let d = if self.barrier_mode(barrier_fn, i).is_some() {
                    0
                } else {
                    self.classify_mem_domain(info, i).bits()
                };
                suffix[pos] = suffix[pos + 1] | d;
            }

            let mut pref = before_in[b];
            let mut new_body = Vec::with_capacity(body_len);
            let old_body = std::mem::take(&mut self.blocks[b].body);
            for (pos, i) in old_body.into_iter().enumerate() {
                if let Some(Some(mode)) = self.barrier_mode(barrier_fn, i) {
                    let aft = suffix[pos + 1];
                    let tgsm_before = pref & (DOM_TGSM_R | DOM_TGSM_W) != 0;
                    let tgsm_after = aft & (DOM_TGSM_R | DOM_TGSM_W) != 0;
                    let tgsm_write = (pref | aft) & DOM_TGSM_W != 0;
                    let need_tgsm = tgsm_before && tgsm_after && tgsm_write;

                    let uav_before = pref & (DOM_UAV_R | DOM_UAV_W) != 0;
                    let uav_after = aft & (DOM_UAV_R | DOM_UAV_W) != 0;
                    let uav_write = (pref | aft) & DOM_UAV_W != 0;
                    let need_uav = uav_before && uav_after && uav_write;

                    let mut narrowed = mode;
                    if !need_tgsm {
                        narrowed &= !BARRIER_TGSM;
                    }
                    if !need_uav {
                        narrowed &= !BARRIER_UAV_ANY;
                    }
                    if narrowed & BARRIER_FENCE_ANY == 0 {
                        // No cross-barrier memory dependency in any domain: delete.
                        changed = true;
                        continue;
                    }
                    if narrowed != mode {
                        let k = self.i32(narrowed);
                        if let Op::Call(_, args) = &mut self.insts[i as usize].op {
                            args[1] = k;
                        }
                        changed = true;
                    }
                    new_body.push(i);
                } else if self.barrier_mode(barrier_fn, i).is_some() {
                    new_body.push(i);
                } else {
                    pref |= self.classify_mem_domain(info, i).bits();
                    new_body.push(i);
                }
            }
            self.blocks[b].body = new_body;
        }

        // Step B: forward MUST-analysis for redundant barrier dedup & same-block merging.
        // `None` represents top (unvisited) in the intersection lattice.
        let mut avail_in: Vec<(u32, u32)> = vec![(0, 0); n];
        let mut avail_out: Vec<Option<(u32, u32)>> = vec![None; n];

        loop {
            let mut moved = false;
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                let (sin, uin) = if b == 0 {
                    (0u32, 0u32)
                } else {
                    let mut acc: Option<(u32, u32)> = None;
                    for &p in &preds[b] {
                        if let Some((ps, pu)) = avail_out[p] {
                            acc = Some(match acc {
                                None => (ps, pu),
                                Some((as_, au)) => (as_ & ps, au & pu),
                            });
                        }
                    }
                    let Some(pair) = acc else {
                        continue;
                    };
                    pair
                };
                let (mut s, mut u) = (sin, uin);
                for &i in &self.blocks[b].body {
                    match self.barrier_mode(barrier_fn, i) {
                        Some(Some(m)) => {
                            if m & BARRIER_SYNC_GROUP != 0 {
                                s |= m;
                                u |= m;
                            } else {
                                u |= m;
                            }
                        }
                        Some(None) => {
                            s = 0;
                            u = 0;
                        }
                        None => {
                            if self.classify_mem_domain(info, i).breaks_dedup() {
                                s = 0;
                                u = 0;
                            }
                        }
                    }
                }
                if avail_in[b] != (sin, uin) || avail_out[b] != Some((s, u)) {
                    avail_in[b] = (sin, uin);
                    avail_out[b] = Some((s, u));
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }

        for b in 0..n {
            if !reached[b] {
                continue;
            }
            if !self.blocks[b]
                .body
                .iter()
                .any(|&i| self.barrier_mode(barrier_fn, i).is_some())
            {
                continue;
            }
            let (mut s, mut u) = avail_in[b];
            let mut last_in_block: Option<(u32, u32)> = None;
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len());
            for i in old_body {
                match self.barrier_mode(barrier_fn, i) {
                    Some(Some(m)) => {
                        let redundant = if m & BARRIER_SYNC_GROUP != 0 {
                            (m & !s) == 0
                        } else {
                            (m & !u) == 0
                        };
                        if redundant {
                            changed = true;
                            continue;
                        }
                        if let Some((prev_id, prev_m)) = last_in_block {
                            let merged = prev_m | m;
                            let k = self.i32(merged);
                            if let Op::Call(_, args) = &mut self.insts[prev_id as usize].op {
                                args[1] = k;
                            }
                            last_in_block = Some((prev_id, merged));
                            if merged & BARRIER_SYNC_GROUP != 0 {
                                s |= merged;
                                u |= merged;
                            } else {
                                u |= merged;
                            }
                            changed = true;
                            continue;
                        }
                        if m & BARRIER_SYNC_GROUP != 0 {
                            s |= m;
                            u |= m;
                        } else {
                            u |= m;
                        }
                        last_in_block = Some((i, m));
                        new_body.push(i);
                    }
                    Some(None) => {
                        s = 0;
                        u = 0;
                        last_in_block = None;
                        new_body.push(i);
                    }
                    None => {
                        if self.classify_mem_domain(info, i).breaks_dedup() {
                            s = 0;
                            u = 0;
                            last_in_block = None;
                        }
                        new_body.push(i);
                    }
                }
            }
            self.blocks[b].body = new_body;
        }

        changed
    }

    // ---- Pass 2 (`mul`): exact legacy-multiply relaxation ----

    fn is_f32_type(&self, ty: super::super::Ty) -> bool {
        self.types.get(ty.0 as usize) == Some(&TypeDef::Float)
    }

    fn is_pos_zero_f32(&self, v: V) -> bool {
        match v {
            V::Const(c) => matches!(self.consts.get(c as usize), Some((_, Const::Float(0)))),
            _ => false,
        }
    }

    /// Matches `icmp eq (and bits, 0x7F80_0000), 0` (either operand order) and
    /// returns `Some(bits)` — the i32 (or bitcasted f32) operand whose exponent
    /// is tested against zero/denormal.
    fn match_zero_exp_test(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        let Op::Cmp(pred::EQ, a, b) = self.insts[i as usize].op else {
            return None;
        };
        let masked = if self.int_k(a).is_some_and(|(_, k)| k == 0) {
            b
        } else if self.int_k(b).is_some_and(|(_, k)| k == 0) {
            a
        } else {
            return None;
        };
        let V::Inst(m_id) = masked else { return None };
        let Op::Bin(Bin::And, x, y) = self.insts[m_id as usize].op else {
            return None;
        };
        if self.int_k(x).is_some_and(|(_, k)| k == 0x7F80_0000) {
            Some(y)
        } else if self.int_k(y).is_some_and(|(_, k)| k == 0x7F80_0000) {
            Some(x)
        } else {
            None
        }
    }

    /// Whether `f_val` (an `f32`) and `tested` (an `i32` or `bitcast<i32>(f32)`)
    /// represent the exact same 32-bit float value.
    fn same_float_bits(&self, f_val: V, tested: V) -> bool {
        if f_val == tested {
            return true;
        }
        if let V::Inst(i) = f_val
            && let Op::Cast(Cast::Bitcast, inner) = self.insts[i as usize].op
            && inner == tested
        {
            return true;
        }
        if let V::Inst(i) = tested
            && let Op::Cast(Cast::Bitcast, inner) = self.insts[i as usize].op
            && inner == f_val
        {
            return true;
        }
        false
    }

    /// Matches the exact `legacy_mul` select emitted by `lower.rs`:
    /// `select(z, +0.0, fmul(a, b))`, where `z` is either a 1-sided zero-exponent
    /// test on `a` or `b`, or `or(is_zero(a), is_zero(b))`.
    /// Returns `(mul_v, a, b, guard_a, guard_b)`.
    fn match_legacy_mul(&self, inst_id: u32) -> Option<(V, V, V, Option<V>, Option<V>)> {
        let inst = &self.insts[inst_id as usize];
        if !self.is_f32_type(inst.ty) {
            return None;
        }
        let Op::Select(cond, t_val, f_val) = inst.op else {
            return None;
        };
        if !self.is_pos_zero_f32(t_val) {
            return None;
        }
        let V::Inst(m_id) = f_val else { return None };
        let m_inst = &self.insts[m_id as usize];
        if !self.is_f32_type(m_inst.ty) {
            return None;
        }
        let Op::Bin(Bin::Mul, a, b) = m_inst.op else {
            return None;
        };
        if let Some(tested) = self.match_zero_exp_test(cond) {
            let ma = self.same_float_bits(a, tested);
            let mb = self.same_float_bits(b, tested);
            if ma || mb {
                return Some((
                    f_val,
                    a,
                    b,
                    ma.then_some(cond),
                    (!ma && mb).then_some(cond),
                ));
            }
            return None;
        }
        if let V::Inst(or_id) = cond
            && let Op::Bin(Bin::Or, z1, z2) = self.insts[or_id as usize].op
        {
            let t1 = self.match_zero_exp_test(z1)?;
            let t2 = self.match_zero_exp_test(z2)?;
            if self.same_float_bits(a, t1) && self.same_float_bits(b, t2) {
                return Some((f_val, a, b, Some(z1), Some(z2)));
            }
            if self.same_float_bits(a, t2) && self.same_float_bits(b, t1) {
                return Some((f_val, a, b, Some(z2), Some(z1)));
            }
        }
        None
    }

    fn dx_f32_op(&self, inst_id: u32) -> Option<(u32, &[V])> {
        let Op::Call(f, args) = &self.insts[inst_id as usize].op else {
            return None;
        };
        let name = self.funcs[*f as usize].name.as_str();
        if !name.starts_with("dx.op.") {
            return None;
        }
        let (_, code) = self.int_k(*args.first()?)?;
        Some((code as u32, &args[1..]))
    }

    /// Exact IEEE-754 f32 compare evaluation for DXIL float predicates `0..=15`.
    fn eval_fcmp(p: u8, x: f32, y: f32) -> bool {
        if x.is_nan() || y.is_nan() {
            p & 8 != 0
        } else {
            (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
        }
    }

    /// Backward cone of instructions that can observe `+0.0` vs `-0.0` (including
    /// every `bitcast f32->i32` / `v_cmp_class_f32` / `is_nan` check, `fdiv`,
    /// `rcp`, `rsqrt`, `log`, `isSpecialFloat`, and all memory/output stores).
    fn compute_sign_zero_cone(&self, reached: &[bool]) -> Vec<bool> {
        let ni = self.insts.len();
        let mut in_cone = vec![false; ni];
        let mut work = Vec::<u32>::new();
        let mark = |v: V, in_cone: &mut [bool], work: &mut Vec<u32>| {
            if let V::Inst(id) = v
                && self.is_f32_type(self.insts[id as usize].ty)
                && !in_cone[id as usize]
            {
                in_cone[id as usize] = true;
                work.push(id);
            }
        };

        // Classify each reachable f32-consuming instruction as Barrier/Absorber,
        // Propagator, or Direct Observer (seed).
        let mut is_propagator = vec![false; ni];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                let ty_f32 = self.is_f32_type(inst.ty);
                match &inst.op {
                    Op::Cmp(p, _, _) if *p <= pred::TRUE => {
                        // Float compares cannot distinguish +0.0 from -0.0.
                    }
                    Op::Cast(Cast::FpToSi | Cast::FpToUi, _) => {
                        // Both +0.0 and -0.0 convert to integer 0.
                    }
                    Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, _, _) if ty_f32 => {
                        is_propagator[i as usize] = true;
                    }
                    Op::Select(_, _, _) | Op::Phi(_) if ty_f32 => {
                        is_propagator[i as usize] = true;
                    }
                    Op::Call(_, _) => {
                        if let Some((code, args)) = self.dx_f32_op(i) {
                            match (code, args) {
                                // FAbs (6), Saturate (7), Cos (12): sign-of-zero invariant.
                                (6 | 7 | 12, [_]) => continue,
                                // FMax(x, k>0): always >= k > 0 (sign-of-zero invariant).
                                (35, [a, b])
                                    if self.float_k(*a).is_some_and(|k| k.is_finite() && k > 0.0)
                                        || self
                                            .float_k(*b)
                                            .is_some_and(|k| k.is_finite() && k > 0.0) =>
                                {
                                    continue;
                                }
                                // FMin(x, k<0): always <= k < 0 (sign-of-zero invariant).
                                (36, [a, b])
                                    if self.float_k(*a).is_some_and(|k| k.is_finite() && k < 0.0)
                                        || self
                                            .float_k(*b)
                                            .is_some_and(|k| k.is_finite() && k < 0.0) =>
                                {
                                    continue;
                                }
                                // Propagators: Sin (13), Frc (22), Round* (26..=29),
                                // FMax (35), FMin (36), FMad (46).
                                (13 | 22 | 26..=29, [_])
                                | (35 | 36, [_, _])
                                | (46, [_, _, _])
                                    if ty_f32 =>
                                {
                                    is_propagator[i as usize] = true;
                                    continue;
                                }
                                _ => {}
                            }
                        }
                        // All other calls (stores, outputs, rcp, rsqrt, sqrt, log, exp,
                        // isSpecialFloat, derivs, samples, wave/quad, dots) observe bits/sign.
                        for_each_operand(&inst.op, |v| mark(v, &mut in_cone, &mut work));
                    }
                    _ => {
                        // Direct observers: Bitcast (covers v_cmp_class_f32 & is_nan),
                        // fdiv, Store, Atomic, etc.
                        for_each_operand(&inst.op, |v| mark(v, &mut in_cone, &mut work));
                    }
                }
            }
        }

        while let Some(u) = work.pop() {
            if !is_propagator[u as usize] {
                continue;
            }
            match &self.insts[u as usize].op {
                Op::Select(_, t, f) => {
                    mark(*t, &mut in_cone, &mut work);
                    mark(*f, &mut in_cone, &mut work);
                }
                op => {
                    for_each_operand(op, |v| mark(v, &mut in_cone, &mut work));
                }
            }
        }
        in_cone
    }

    /// Computes `absorbed[i]` for `f32` instructions: `true` iff every reachable
    /// consumer of `i` maps `+0.0`, `-0.0`, and `NaN` to the exact same result.
    fn compute_zero_nan_absorbed(&self, reached: &[bool], sign_zero_cone: &[bool]) -> Vec<bool> {
        let ni = self.insts.len();
        let mut uses: Vec<Vec<u32>> = vec![Vec::new(); ni];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(id) = v
                        && self.is_f32_type(self.insts[id as usize].ty)
                    {
                        uses[id as usize].push(i);
                    }
                });
            }
        }

        let mut absorbed = vec![false; ni];
        for _ in 0..8 {
            let mut moved = false;
            for id in 0..ni {
                if absorbed[id] || uses[id].is_empty() || !self.is_f32_type(self.insts[id].ty) {
                    continue;
                }
                let target = V::Inst(id as u32);
                let all_ok = uses[id].iter().all(|&u| {
                    match &self.insts[u as usize].op {
                        Op::Cmp(p, a, b) if *p <= pred::TRUE => {
                            if *a == target && *b != target {
                                self.float_k(*b).is_some_and(|k| {
                                    k.is_finite()
                                        && Self::eval_fcmp(*p, 0.0, k)
                                            == Self::eval_fcmp(*p, -0.0, k)
                                        && Self::eval_fcmp(*p, 0.0, k)
                                            == Self::eval_fcmp(*p, f32::NAN, k)
                                })
                            } else if *b == target && *a != target {
                                self.float_k(*a).is_some_and(|k| {
                                    k.is_finite()
                                        && Self::eval_fcmp(*p, k, 0.0)
                                            == Self::eval_fcmp(*p, k, -0.0)
                                        && Self::eval_fcmp(*p, k, 0.0)
                                            == Self::eval_fcmp(*p, k, f32::NAN)
                                })
                            } else {
                                false
                            }
                        }
                        Op::Select(c, t, f) => {
                            *c != target && (*t == target || *f == target) && absorbed[u as usize]
                        }
                        Op::Call(_, _) => {
                            let Some((code, args)) = self.dx_f32_op(u) else {
                                return false;
                            };
                            match (code, args) {
                                // Saturate (7): maps +0.0, -0.0, and NaN to +0.0.
                                (7, [x]) if *x == target => true,
                                // FAbs (6): preserves {+0.0, -0.0, NaN} into absorbed uses.
                                (6, [x]) if *x == target => absorbed[u as usize],
                                // FMax (35) with finite k > 0 (or +0.0 outside sign_zero_cone).
                                (35, [a, b]) => {
                                    let other = if *a == target && *b != target {
                                        *b
                                    } else if *b == target && *a != target {
                                        *a
                                    } else {
                                        return false;
                                    };
                                    self.float_k(other).is_some_and(|k| {
                                        k.is_finite()
                                            && (k > 0.0
                                                || (k.to_bits() == 0 && !sign_zero_cone[u as usize]))
                                    })
                                }
                                // FMin (36) with finite k < 0.
                                (36, [a, b]) => {
                                    let other = if *a == target && *b != target {
                                        *b
                                    } else if *b == target && *a != target {
                                        *a
                                    } else {
                                        return false;
                                    };
                                    self.float_k(other).is_some_and(|k| k.is_finite() && k < 0.0)
                                }
                                _ => false,
                            }
                        }
                        _ => false,
                    }
                });
                if all_ok {
                    absorbed[id] = true;
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        absorbed
    }

    fn is_nonneg_f32(&self, v: V, depth: u8) -> bool {
        if let Some(k) = self.float_k(v) {
            return k.is_finite() && (k.to_bits() & 0x8000_0000) == 0;
        }
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(i) = v else { return false };
        let inst = &self.insts[i as usize];
        if !self.is_f32_type(inst.ty) {
            return false;
        }
        match &inst.op {
            Op::Cast(Cast::UiToFp, _) => true,
            Op::Bin(Bin::Add, a, b) => {
                self.is_nonneg_f32(*a, depth) && self.is_nonneg_f32(*b, depth)
            }
            Op::Bin(Bin::Mul, a, b) => {
                (*a == *b && self.bounded(*a, 8).is_some())
                    || (self.is_nonneg_f32(*a, depth) && self.is_nonneg_f32(*b, depth))
            }
            Op::Select(_, t, f) => self.is_nonneg_f32(*t, depth) && self.is_nonneg_f32(*f, depth),
            Op::Call(_, _) => {
                let Some((code, args)) = self.dx_f32_op(i) else {
                    return false;
                };
                match (code, args) {
                    // FAbs (6), Saturate (7)
                    (6 | 7, [_]) => true,
                    // FMax (35) with finite strictly positive constant (> 0.0)
                    (35, [a, b]) => {
                        self.float_k(*a).is_some_and(|k| k.is_finite() && k > 0.0)
                            || self.float_k(*b).is_some_and(|k| k.is_finite() && k > 0.0)
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Provably non-zero / non-denormal (`(bits & 0x7F80_0000) != 0`; may still
    /// be Inf or NaN), including dominating branch facts in block `at_block`.
    fn is_nonzero_f32(
        &self,
        v: V,
        at_block: usize,
        tree: &super::Tree,
        depth: u8,
    ) -> bool {
        if let Some(k) = self.float_k(v) {
            return (k.to_bits() & 0x7F80_0000) != 0;
        }
        if self.dominating_branch_proves_nonzero(v, at_block, tree) {
            return true;
        }
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(i) = v else { return false };
        let inst = &self.insts[i as usize];
        if !self.is_f32_type(inst.ty) {
            return false;
        }
        match &inst.op {
            Op::Select(_, t, f) => {
                self.is_nonzero_f32(*t, at_block, tree, depth)
                    && self.is_nonzero_f32(*f, at_block, tree, depth)
            }
            Op::Bin(Bin::Add, a, b) => {
                let pos_normal = |x: V| {
                    self.float_k(x)
                        .is_some_and(|k| k.is_normal() && k > 0.0)
                };
                (pos_normal(*a) && self.is_nonneg_f32(*b, depth))
                    || (pos_normal(*b) && self.is_nonneg_f32(*a, depth))
            }
            Op::Call(_, _) => {
                let Some((code, args)) = self.dx_f32_op(i) else {
                    return false;
                };
                match (code, args) {
                    (6, [x]) => self.is_nonzero_f32(*x, at_block, tree, depth),
                    (35, [a, b]) => {
                        self.float_k(*a).is_some_and(|k| k.is_normal() && k > 0.0)
                            || self.float_k(*b).is_some_and(|k| k.is_normal() && k > 0.0)
                    }
                    (36, [a, b]) => {
                        self.float_k(*a).is_some_and(|k| k.is_normal() && k < 0.0)
                            || self.float_k(*b).is_some_and(|k| k.is_normal() && k < 0.0)
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Checks whether a strictly dominating single-predecessor branch edge proves
    /// `v` has non-zero exponent bits in `at_block`.
    fn dominating_branch_proves_nonzero(
        &self,
        v: V,
        at_block: usize,
        tree: &super::Tree,
    ) -> bool {
        let mut cur = at_block;
        let mut steps = 0usize;
        while cur != 0 && steps < 64 {
            steps += 1;
            let dom = tree.idom[cur];
            if dom == usize::MAX || dom == cur {
                break;
            }
            if let Some(Term::CondBr(cond, t_bb, f_bb)) = self.blocks[dom].term
                && t_bb != f_bb
            {
                let on_true = tree.preds[t_bb].len() == 1 && dominates(&tree.idom, t_bb, at_block);
                let on_false =
                    tree.preds[f_bb].len() == 1 && dominates(&tree.idom, f_bb, at_block);
                if on_true != on_false {
                    if self.cond_implies_nonzero(cond, on_true, v) {
                        return true;
                    }
                }
            }
            cur = dom;
        }
        false
    }

    fn cond_implies_nonzero(&self, cond: V, holds: bool, v: V) -> bool {
        let V::Inst(ci) = cond else { return false };
        match self.insts[ci as usize].op {
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                if !holds {
                    return false;
                }
                let check = |pred: u8, k: f32| {
                    k.is_normal()
                        && match pred {
                            pred::OGT | pred::OGE => k > 0.0,
                            pred::OLT | pred::OLE => k < 0.0,
                            _ => false,
                        }
                };
                if a == v && self.float_k(b).is_some_and(|k| check(p, k)) {
                    return true;
                }
                if b == v {
                    let swapped = match p {
                        pred::OGT => pred::OLT,
                        pred::OGE => pred::OLE,
                        pred::OLT => pred::OGT,
                        pred::OLE => pred::OGE,
                        _ => return false,
                    };
                    return self.float_k(a).is_some_and(|k| check(swapped, k));
                }
                false
            }
            Op::Cmp(p, a, b) if (p == pred::EQ && !holds) || (p == pred::NE && holds) => {
                let masked = if self.int_k(a).is_some_and(|(_, k)| k == 0) {
                    b
                } else if self.int_k(b).is_some_and(|(_, k)| k == 0) {
                    a
                } else {
                    return false;
                };
                let V::Inst(mi) = masked else { return false };
                let Op::Bin(Bin::And, x, y) = self.insts[mi as usize].op else {
                    return false;
                };
                let tested = if self.int_k(x).is_some_and(|(_, k)| k == 0x7F80_0000) {
                    y
                } else if self.int_k(y).is_some_and(|(_, k)| k == 0x7F80_0000) {
                    x
                } else {
                    return false;
                };
                self.same_float_bits(v, tested)
            }
            _ => false,
        }
    }

    /// Provably finite (never Inf or NaN) with extended post-opt SSA support
    /// (adds non-growing `Phi`s on top of `Module::bounded`).
    fn is_finite_f32(&self, v: V, depth: u8) -> bool {
        if self.bounded(v, 12).is_some() {
            return true;
        }
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(i) = v else { return false };
        let inst = &self.insts[i as usize];
        if !self.is_f32_type(inst.ty) {
            return false;
        }
        match &inst.op {
            Op::Select(_, t, f) => self.is_finite_f32(*t, depth) && self.is_finite_f32(*f, depth),
            Op::Phi(inc) if !inc.is_empty() => {
                // Only non-growing incoming values (no recursive cycle through arithmetic).
                inc.iter()
                    .all(|&(val, _)| val == v || self.bounded(val, 8).is_some())
            }
            Op::Cast(Cast::Bitcast, x) => {
                if let V::Inst(j) = *x
                    && let Op::Select(_, t, f) = self.insts[j as usize].op
                {
                    let is_fin_bits = |b: V| {
                        self.int_k(b)
                            .is_some_and(|(_, k)| f32::from_bits(k as u32).is_finite())
                            || matches!(b, V::Inst(k) if matches!(self.insts[k as usize].op, Op::Cast(Cast::Bitcast, inner) if self.bounded(inner, 8).is_some()))
                    };
                    is_fin_bits(t) && is_fin_bits(f)
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Pass 2 (`mul`): exact post-optimization relaxation of `v_mul_legacy_f32`
    /// guards (`select(is_zero(a) [|| is_zero(b)], +0.0, fmul(a, b))`).
    ///
    /// Bit-exact by construction for every input including `±0.0`, denormals,
    /// `±Inf`, and `NaN`:
    /// - Rule 0: `a == b` (discovered post-GVN) -> plain `fmul(a, a)`.
    /// - Rule 1: every consumer absorbs `{+0.0, -0.0, NaN}` (`Saturate`,
    ///   `FMax(>0)`, `FMin(<0)`, predicate-invariant `FCmp`, etc.) -> plain `fmul`.
    /// - Rule 2: both `a` and `b` provably non-zero -> plain `fmul` unconditionally.
    /// - Rule 3: `0 * Inf` / `0 * NaN` impossible (both finite, or one finite
    ///   normal) AND sign-of-zero unobservable (both non-negative OR outside
    ///   `sign_zero_cone`, which includes all float-class / bitcast checks) ->
    ///   plain `fmul`.
    /// - Rule 4: narrows 2-sided guard `is_zero(a) || is_zero(b)` to 1-sided
    ///   when one operand is provably non-zero, or finite outside `sign_zero_cone`.
    pub(super) fn relax_legacy_muls(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let mut any_changed = false;
        for _ in 0..3 {
            let reached = self.reached();
            let has_candidate = (0..self.blocks.len()).any(|b| {
                reached[b]
                    && self.blocks[b]
                        .body
                        .iter()
                        .any(|&i| self.match_legacy_mul(i).is_some())
            });
            if !has_candidate {
                break;
            }
            let tree = self.dominator_tree();
            let sign_zero_cone = self.compute_sign_zero_cone(&reached);
            let zero_nan_absorbed = self.compute_zero_nan_absorbed(&reached, &sign_zero_cone);

            let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
            let mut narrowed_cond: Vec<(u32, V)> = Vec::new();
            let mut round_changed = false;

            for b in 0..self.blocks.len() {
                if !reached[b] {
                    continue;
                }
                for &i in &self.blocks[b].body {
                    let Some((mul_v, a, b_op, ga, gb)) = self.match_legacy_mul(i) else {
                        continue;
                    };
                    // Rule 0: same operand after post-opt GVN.
                    if a == b_op {
                        repl[i as usize] = Some(mul_v);
                        round_changed = true;
                        continue;
                    }
                    // Rule 1: every consumer maps +0.0, -0.0, and NaN identically.
                    if zero_nan_absorbed[i as usize] {
                        repl[i as usize] = Some(mul_v);
                        round_changed = true;
                        continue;
                    }
                    let nza = self.is_nonzero_f32(a, b, &tree, 6);
                    let nzb = self.is_nonzero_f32(b_op, b, &tree, 6);
                    // Rule 2: neither operand can be zero/denormal.
                    if nza && nzb {
                        repl[i as usize] = Some(mul_v);
                        round_changed = true;
                        continue;
                    }
                    let fa = self.is_finite_f32(a, 6);
                    let fb = self.is_finite_f32(b_op, 6);
                    let sign_ok = !sign_zero_cone[i as usize]
                        || (self.is_nonneg_f32(a, 6) && self.is_nonneg_f32(b_op, 6));
                    // Rule 3: 0*Inf / 0*NaN impossible AND sign-of-zero unobservable.
                    let no_zero_nonfinite = (fa && fb) || (fa && nza) || (fb && nzb);
                    if no_zero_nonfinite && sign_ok {
                        repl[i as usize] = Some(mul_v);
                        round_changed = true;
                        continue;
                    }
                    // Rule 4: narrow 2-sided guard to 1-sided.
                    if let (Some(za), Some(zb)) = (ga, gb) {
                        if nza || (fb && sign_ok) {
                            // `a` cannot be 0, or `b` is finite and sign-of-zero is unobservable
                            // (so `a == 0` with finite `b` cannot produce NaN).
                            narrowed_cond.push((i, zb));
                            round_changed = true;
                        } else if nzb || (fa && sign_ok) {
                            narrowed_cond.push((i, za));
                            round_changed = true;
                        }
                    } else if ga.is_some() {
                        if nza || (fb && sign_ok) {
                            repl[i as usize] = Some(mul_v);
                            round_changed = true;
                        }
                    } else if gb.is_some() {
                        if nzb || (fa && sign_ok) {
                            repl[i as usize] = Some(mul_v);
                            round_changed = true;
                        }
                    }
                }
            }

            if !round_changed {
                break;
            }
            for (sel_id, new_cond) in narrowed_cond {
                if let Op::Select(ref mut c, _, _) = self.insts[sel_id as usize].op {
                    *c = new_cond;
                }
            }
            let resolve = |mut v: V| -> V {
                while let V::Inst(id) = v {
                    if let Some(next) = repl[id as usize] {
                        v = next;
                    } else {
                        break;
                    }
                }
                v
            };
            for inst in &mut self.insts {
                map_operands(&mut inst.op, resolve);
            }
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(ref mut c, _, _)) = blk.term {
                    *c = resolve(*c);
                }
            }
            any_changed = true;
        }
        any_changed
    }

    // ---- Pass 3 (`quad`): exact pixel-shader quad-lane difference folding ----

    /// Recognizes `lower.rs::quad_position()`:
    /// `select(eq(qrl(lane, 3), lane), 3, select(eq(qrl(lane, 2), lane), 2, select(eq(qrl(lane, 1), lane), 1, 0)))`
    /// where `lane = dx.op.waveGetLaneIndex(111)`.
    fn find_quad_pos_value(&self, reached: &[bool]) -> Option<V> {
        let lane_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.waveGetLaneIndex")? as u32;
        let qrl_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.quadReadLaneAt.i32")? as u32;

        let is_lane_call = |v: V| -> bool {
            matches!(v, V::Inst(i) if matches!(&self.insts[i as usize].op, Op::Call(f, _) if *f == lane_fn))
        };
        let is_qrl_lane_k = |v: V, want_k: u64| -> Option<V> {
            let V::Inst(i) = v else { return None };
            let Op::Call(f, args) = &self.insts[i as usize].op else {
                return None;
            };
            if *f != qrl_fn || args.len() < 3 {
                return None;
            }
            if is_lane_call(args[1]) && self.int_k(args[2]).is_some_and(|(_, k)| k == want_k) {
                Some(args[1])
            } else {
                None
            }
        };
        let is_lane_eq_k = |cond: V, want_k: u64| -> Option<V> {
            let V::Inst(ci) = cond else { return None };
            let Op::Cmp(pred::EQ, a, b) = self.insts[ci as usize].op else {
                return None;
            };
            if let Some(l) = is_qrl_lane_k(a, want_k)
                && b == l
            {
                return Some(l);
            }
            if let Some(l) = is_qrl_lane_k(b, want_k)
                && a == l
            {
                return Some(l);
            }
            None
        };

        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                let Op::Select(c3, t3, f3) = self.insts[i as usize].op else {
                    continue;
                };
                if !self.int_k(t3).is_some_and(|(_, k)| k == 3) {
                    continue;
                }
                let Some(l3) = is_lane_eq_k(c3, 3) else {
                    continue;
                };
                let V::Inst(i2) = f3 else { continue };
                let Op::Select(c2, t2, f2) = self.insts[i2 as usize].op else {
                    continue;
                };
                if !self.int_k(t2).is_some_and(|(_, k)| k == 2) || is_lane_eq_k(c2, 2) != Some(l3)
                {
                    continue;
                }
                let V::Inst(i1) = f2 else { continue };
                let Op::Select(c1, t1, f1) = self.insts[i1 as usize].op else {
                    continue;
                };
                if self.int_k(t1).is_some_and(|(_, k)| k == 1)
                    && self.int_k(f1).is_some_and(|(_, k)| k == 0)
                    && is_lane_eq_k(c1, 1) == Some(l3)
                {
                    return Some(V::Inst(i));
                }
            }
        }
        None
    }

    /// Evaluates a predicate `cond` that depends solely on `quad_pos` into a
    /// 4-element truth table `[q0, q1, q2, q3]`.
    fn eval_quad_pos_pred(&self, cond: V, quad_pos: V, depth: u8) -> Option<[bool; 4]> {
        let depth = depth.checked_sub(1)?;
        let V::Inst(i) = cond else { return None };
        match self.insts[i as usize].op {
            Op::Cmp(p @ (pred::EQ | pred::NE), a, b) => {
                let (lhs, k) = if let Some((_, k)) = self.int_k(b) {
                    (a, k)
                } else if let Some((_, k)) = self.int_k(a) {
                    (b, k)
                } else {
                    return None;
                };
                let mut vals = [0u64; 4];
                if lhs == quad_pos {
                    vals = [0, 1, 2, 3];
                } else if let V::Inst(li) = lhs
                    && let Op::Bin(Bin::And, x, y) = self.insts[li as usize].op
                {
                    let m = if x == quad_pos {
                        self.int_k(y)?.1
                    } else if y == quad_pos {
                        self.int_k(x)?.1
                    } else {
                        return None;
                    };
                    for q in 0..4u64 {
                        vals[q as usize] = q & m;
                    }
                } else {
                    return None;
                }
                Some(std::array::from_fn(|q| {
                    if p == pred::EQ {
                        vals[q] == k
                    } else {
                        vals[q] != k
                    }
                }))
            }
            Op::Bin(Bin::Or, a, b) => {
                let ma = self.eval_quad_pos_pred(a, quad_pos, depth)?;
                let mb = self.eval_quad_pos_pred(b, quad_pos, depth)?;
                Some(std::array::from_fn(|q| ma[q] || mb[q]))
            }
            Op::Bin(Bin::And, a, b) => {
                let ma = self.eval_quad_pos_pred(a, quad_pos, depth)?;
                let mb = self.eval_quad_pos_pred(b, quad_pos, depth)?;
                Some(std::array::from_fn(|q| ma[q] && mb[q]))
            }
            Op::Bin(Bin::Xor, a, b) => {
                if self.int_k(b).is_some_and(|(_, k)| k == 1) {
                    let ma = self.eval_quad_pos_pred(a, quad_pos, depth)?;
                    Some(std::array::from_fn(|q| !ma[q]))
                } else if self.int_k(a).is_some_and(|(_, k)| k == 1) {
                    let mb = self.eval_quad_pos_pred(b, quad_pos, depth)?;
                    Some(std::array::from_fn(|q| !mb[q]))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn peel_bitcast_to_base(&self, v: V) -> V {
        if let V::Inst(i) = v
            && let Op::Cast(Cast::Bitcast, inner) = self.insts[i as usize].op
            && self.is_f32_type(self.type_of(inner))
        {
            return inner;
        }
        v
    }

    /// Evaluates `v` as a pure quad-lane permutation `(base_x, [p0, p1, p2, p3])`
    /// where every `quadOp` / `quadReadLaneAt` involved executes in `in_block`.
    fn eval_quad_lane_map(
        &self,
        v: V,
        in_block: usize,
        def_block: &[usize],
        quad_pos: Option<V>,
        qop_fn: Option<u32>,
        qrl_fn: Option<u32>,
        depth: u8,
    ) -> Option<(V, [u8; 4])> {
        let depth = depth.checked_sub(1)?;
        let V::Inst(i) = v else { return None };
        match &self.insts[i as usize].op {
            Op::Cast(Cast::Bitcast, inner) => {
                self.eval_quad_lane_map(*inner, in_block, def_block, quad_pos, qop_fn, qrl_fn, depth)
            }
            Op::Call(f, args) if def_block[i as usize] == in_block => {
                if Some(*f) == qop_fn && args.len() >= 3 {
                    let (_, op) = self.int_k(args[2])?;
                    let map = match op {
                        0 => [1, 0, 3, 2], // ReadAcrossX
                        1 => [2, 3, 0, 1], // ReadAcrossY
                        2 => [3, 2, 1, 0], // ReadAcrossDiagonal
                        _ => return None,
                    };
                    return Some((self.peel_bitcast_to_base(args[1]), map));
                }
                if Some(*f) == qrl_fn && args.len() >= 3 {
                    let (_, lane) = self.int_k(args[2])?;
                    if lane < 4 {
                        let k = lane as u8;
                        return Some((self.peel_bitcast_to_base(args[1]), [k, k, k, k]));
                    }
                }
                None
            }
            Op::Select(cond, t_val, f_val) => {
                let qp = quad_pos?;
                let mask = self.eval_quad_pos_pred(*cond, qp, 6)?;
                let mt = self.eval_quad_lane_map(
                    *t_val, in_block, def_block, quad_pos, qop_fn, qrl_fn, depth,
                );
                let mf = self.eval_quad_lane_map(
                    *f_val, in_block, def_block, quad_pos, qop_fn, qrl_fn, depth,
                );
                match (mt, mf) {
                    (Some((bx1, m1)), Some((bx2, m2))) if bx1 == bx2 => {
                        Some((bx1, std::array::from_fn(|q| if mask[q] { m1[q] } else { m2[q] })))
                    }
                    (Some((bx, m1)), None) if self.peel_bitcast_to_base(*f_val) == bx => {
                        let id = [0u8, 1, 2, 3];
                        Some((bx, std::array::from_fn(|q| if mask[q] { m1[q] } else { id[q] })))
                    }
                    (None, Some((bx, m2))) if self.peel_bitcast_to_base(*t_val) == bx => {
                        let id = [0u8, 1, 2, 3];
                        Some((bx, std::array::from_fn(|q| if mask[q] { id[q] } else { m2[q] })))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Whether `cond` is provably quad-uniform (same boolean across all 4 lanes
    /// of a pixel quad): constants, `quadReadLaneAt`, `waveAnyTrue`/`waveAllTrue`,
    /// `cbufferLoadLegacy`, or pure boolean ops of quad-uniform values.
    fn is_quad_uniform_val(&self, v: V, depth: u8) -> bool {
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(i) = v else { return true };
        match &self.insts[i as usize].op {
            Op::Bin(_, a, b) | Op::Cmp(_, a, b) => {
                self.is_quad_uniform_val(*a, depth) && self.is_quad_uniform_val(*b, depth)
            }
            Op::Cast(_, a) | Op::Extract(a, _) => self.is_quad_uniform_val(*a, depth),
            Op::Select(c, t, f) => {
                self.is_quad_uniform_val(*c, depth)
                    && self.is_quad_uniform_val(*t, depth)
                    && self.is_quad_uniform_val(*f, depth)
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                if short.starts_with("quadReadLaneAt")
                    || short == "waveAnyTrue"
                    || short == "waveAllTrue"
                    || short.starts_with("waveReadLaneFirst")
                {
                    return true;
                }
                if short.starts_with("cbufferLoadLegacy") || short.starts_with("getDimensions") {
                    return args.iter().all(|&a| self.is_quad_uniform_val(a, depth));
                }
                false
            }
            _ => false,
        }
    }

    /// Whether block `target` is guaranteed to execute with uniform 2x2 pixel
    /// quads (not inside any cycle, and post-dominates every non-uniform
    /// `CondBr` that can reach it).
    fn is_quad_uniform_block(
        &self,
        target: usize,
        reached: &[bool],
        preds: &[Vec<usize>],
        non_uniform_branches: &[usize],
    ) -> bool {
        let n = self.blocks.len();
        // Check `target` is not in a cycle (cannot reach itself in >= 1 step).
        let mut seen = vec![false; n];
        let mut stack: Vec<usize> = successors(self.blocks[target].term)
            .iter()
            .copied()
            .filter(|&s| reached[s])
            .collect();
        while let Some(cur) = stack.pop() {
            if cur == target {
                return false;
            }
            if seen[cur] {
                continue;
            }
            seen[cur] = true;
            for &s in successors(self.blocks[cur].term).iter() {
                if reached[s] && !seen[s] {
                    stack.push(s);
                }
            }
        }
        if target == 0 || non_uniform_branches.is_empty() {
            return true;
        }
        // Backward BFS from `target`: blocks that can reach `target`.
        let mut can_reach_target = vec![false; n];
        can_reach_target[target] = true;
        let mut q = vec![target];
        while let Some(cur) = q.pop() {
            for &p in &preds[cur] {
                if !can_reach_target[p] {
                    can_reach_target[p] = true;
                    q.push(p);
                }
            }
        }
        // Backward BFS from all exit blocks, avoiding `target`.
        let mut escapes_without_target = vec![false; n];
        let mut eq = Vec::new();
        for b in 0..n {
            if reached[b] && b != target && matches!(self.blocks[b].term, Some(Term::Ret) | None) {
                escapes_without_target[b] = true;
                eq.push(b);
            }
        }
        while let Some(cur) = eq.pop() {
            for &p in &preds[cur] {
                if p != target && !escapes_without_target[p] {
                    escapes_without_target[p] = true;
                    eq.push(p);
                }
            }
        }
        // If any non-uniform branch can both reach `target` AND reach an exit
        // without passing through `target`, quads may be split at `target`.
        !non_uniform_branches
            .iter()
            .any(|&d| can_reach_target[d] && escapes_without_target[d])
    }

    /// Pass 3 (`quad`): exact folding of pixel-shader fine quad-lane differences
    /// to hardware `dx.op.unary.f32` `DerivFineX` (85) / `DerivFineY` (86).
    ///
    /// Proof of exactness:
    /// - D3D12 specifies `DerivFineX(x)` as `[x[1]-x[0], x[1]-x[0], x[3]-x[2], x[3]-x[2]]`
    ///   and `DerivFineY(x)` as `[x[2]-x[0], x[3]-x[1], x[2]-x[0], x[3]-x[1]]` across
    ///   all 4 lanes of each 2x2 pixel quad (including helper lanes at triangle edges).
    /// - Coarse patterns (`[1,1,1,1] - [0,0,0,0]`) are intentionally NOT folded to
    ///   `DerivCoarseX/Y` because D3D12 allows hardware to compute coarse derivatives
    ///   per-row or top-row, which would differ from `[1,1,1,1] - [0,0,0,0]` on rows
    ///   2..3 and at triangle edges.
    /// - Restricted to pixel shaders (`is_pixel == true`) and uniform quad blocks
    ///   (no cycle, post-dominates every non-uniform branch above it).
    pub(super) fn fold_quad_derivatives(&mut self) -> bool {
        let qop_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.quadOp.i32")
            .map(|i| i as u32);
        let qrl_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.quadReadLaneAt.i32")
            .map(|i| i as u32);
        if qop_fn.is_none() && qrl_fn.is_none() {
            return false;
        }
        if self.blocks.is_empty() {
            return false;
        }
        let reached = self.reached();
        let quad_pos = self.find_quad_pos_value(&reached);
        if quad_pos.is_none() {
            return false;
        }

        let n = self.blocks.len();
        let mut def_block = vec![usize::MAX; self.insts.len()];
        let mut preds = vec![Vec::<usize>::new(); n];
        let mut non_uniform_branches = Vec::<usize>::new();
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def_block[i as usize] = b;
            }
            for &s in successors(self.blocks[b].term).iter() {
                if reached[s] {
                    preds[s].push(b);
                }
            }
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term
                && t != f
                && !self.is_quad_uniform_val(c, 8)
            {
                non_uniform_branches.push(b);
            }
        }

        // Helper to unpack `fsub(a, b)` or `fadd(a, neg(b))` into `(a, b)`.
        let extract_fsub = |m: &Module, inst_id: u32| -> Option<(V, V)> {
            let inst = &m.insts[inst_id as usize];
            if !m.is_f32_type(inst.ty) {
                return None;
            }
            let peel_neg = |v: V| -> Option<V> {
                let V::Inst(ni) = v else { return None };
                match m.insts[ni as usize].op {
                    Op::Bin(Bin::Sub, z, x)
                        if matches!(z, V::Const(c) if matches!(m.consts.get(c as usize), Some((_, Const::Float(0x8000_0000))))) =>
                    {
                        Some(x)
                    }
                    Op::Cast(Cast::Bitcast, xi) => {
                        let V::Inst(xid) = xi else { return None };
                        let Op::Bin(Bin::Xor, p, q) = m.insts[xid as usize].op else {
                            return None;
                        };
                        if m.int_k(p).is_some_and(|(_, k)| k == 0x8000_0000) {
                            Some(q)
                        } else if m.int_k(q).is_some_and(|(_, k)| k == 0x8000_0000) {
                            Some(p)
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };
            match inst.op {
                Op::Bin(Bin::Sub, a, b) => Some((a, b)),
                Op::Bin(Bin::Add, a, b) => {
                    if let Some(nb) = peel_neg(b) {
                        Some((a, nb))
                    } else if let Some(na) = peel_neg(a) {
                        Some((b, na))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };

        let mut folds: Vec<(usize, u32, u32, V)> = Vec::new();
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            let mut block_uniform: Option<bool> = None;
            for &i in &self.blocks[b].body {
                let Some((lhs, rhs)) = extract_fsub(self, i) else {
                    continue;
                };
                let Some((bx_l, map_l)) =
                    self.eval_quad_lane_map(lhs, b, &def_block, quad_pos, qop_fn, qrl_fn, 8)
                else {
                    continue;
                };
                let Some((bx_r, map_r)) =
                    self.eval_quad_lane_map(rhs, b, &def_block, quad_pos, qop_fn, qrl_fn, 8)
                else {
                    continue;
                };
                if bx_l != bx_r {
                    continue;
                }
                let deriv_op = match (map_l, map_r) {
                    ([1, 1, 3, 3], [0, 0, 2, 2]) => 85u32, // DerivFineX
                    ([2, 3, 2, 3], [0, 1, 0, 1]) => 86u32, // DerivFineY
                    _ => continue,
                };
                let uniform = *block_uniform.get_or_insert_with(|| {
                    self.is_quad_uniform_block(b, &reached, &preds, &non_uniform_branches)
                });
                if uniform {
                    folds.push((b, i, deriv_op, bx_l));
                }
            }
        }

        if folds.is_empty() {
            return false;
        }

        let i32t = self.int(32);
        let f32t = self.float();
        let unary_fn = self.ensure_dx_op("unary.f32", f32t, vec![i32t, f32t], Attr::ReadNone);

        // Group insertions by block so any needed i32->f32 bitcast is placed
        // immediately before the folded fsub instruction in `block.body`.
        let mut by_block: Vec<Vec<(u32, u32, V)>> = vec![Vec::new(); n];
        for (b, fsub_id, deriv_op, base_x) in folds {
            by_block[b].push((fsub_id, deriv_op, base_x));
        }

        for (b, list) in by_block.into_iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len() + list.len());
            for inst_id in old_body {
                if let Some(&(_, deriv_op, base_x)) = list.iter().find(|&&(id, _, _)| id == inst_id)
                {
                    let xf = if self.is_f32_type(self.type_of(base_x)) {
                        base_x
                    } else {
                        let bc_id = self.insts.len() as u32;
                        self.insts.push(Inst {
                            ty: f32t,
                            op: Op::Cast(Cast::Bitcast, base_x),
                        });
                        new_body.push(bc_id);
                        V::Inst(bc_id)
                    };
                    let op_k = self.i32(deriv_op);
                    self.insts[inst_id as usize].op = Op::Call(unary_fn, vec![op_k, xf]);
                }
                new_body.push(inst_id);
            }
            self.blocks[b].body = new_body;
        }
        true
    }

    // ---- Pass 4 (`wave`): waveAnyTrue early-out for guarded lighting/material cones ----

    /// Returns `(admissible, is_mem_read, cost_weight)` for moving instruction
    /// `inst_id` into a wave-uniform `waveAnyTrue` fast-skip block.
    fn wave_cone_inst_info(&self, effects: &[Effect], inst_id: u32) -> (bool, bool, u32) {
        let inst = &self.insts[inst_id as usize];
        match &inst.op {
            Op::Bin(Bin::SDiv, _, _) if self.is_f32_type(inst.ty) => (true, false, 4),
            Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, _, _) => (true, false, 3),
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..)
            | Op::Gep(..) => (true, false, 1),
            Op::Load(ptr) if self.is_const_global_ptr(*ptr) => (true, false, 2),
            Op::Call(f, args) => {
                let eff = effects[*f as usize];
                if eff == Effect::Writes || eff == Effect::Lanes {
                    return (false, false, 0);
                }
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                // Reject screen derivatives and implicit-LOD texture ops.
                if short.starts_with("unary.")
                    && args
                        .first()
                        .and_then(|&v| self.int_k(v))
                        .is_some_and(|(_, c)| (83..=86).contains(&c))
                {
                    return (false, false, 0);
                }
                if short == "calculateLOD"
                    || short.starts_with("sample.")
                    || short.starts_with("sampleBias.")
                    || short.starts_with("sampleCmp.")
                {
                    return (false, false, 0);
                }
                if eff == Effect::Pure {
                    let cost = if short.starts_with("unary.") {
                        match args.first().and_then(|&v| self.int_k(v)).map(|(_, c)| c) {
                            Some(12..=25) => 4, // trig, exp, log, sqrt, rsqrt
                            _ => 1,
                        }
                    } else if short.starts_with("cbufferLoadLegacy") {
                        2
                    } else {
                        1
                    };
                    return (true, false, cost);
                }
                // Explicit-LOD / direct buffer & texture reads.
                if short.starts_with("rawBufferLoad")
                    || short.starts_with("bufferLoad")
                    || short.starts_with("textureLoad")
                    || short.starts_with("sampleLevel")
                    || short.starts_with("sampleGrad")
                    || short.starts_with("sampleCmpLevelZero")
                    || short.starts_with("textureGather")
                {
                    return (true, true, 8);
                }
                (false, false, 0)
            }
            _ => (false, false, 0),
        }
    }

    fn is_write_or_barrier_for_wave(&self, effects: &[Effect], inst_id: u32) -> bool {
        match &self.insts[inst_id as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
            _ => false,
        }
    }

    /// In a pixel shader, marks every instruction whose result can transitively
    /// reach a derivative (`Deriv*`), quad/wave op, or implicit-LOD sample.
    /// `waveAnyTrue` ignores helper lanes, so any select feeding these must NOT
    /// be fast-skipped (preserving exact triangle-edge derivative behavior).
    fn compute_pixel_deriv_sensitive(&self, reached: &[bool], effects: &[Effect]) -> Vec<bool> {
        let ni = self.insts.len();
        let mut sensitive = vec![false; ni];
        let mut work = Vec::<u32>::new();
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                let Op::Call(f, args) = &self.insts[i as usize].op else {
                    continue;
                };
                let eff = effects[*f as usize];
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                let is_deriv_seed = eff == Effect::Lanes
                    || short == "calculateLOD"
                    || short.starts_with("sample.")
                    || short.starts_with("sampleBias.")
                    || short.starts_with("sampleCmp.")
                    || (short.starts_with("unary.")
                        && args
                            .first()
                            .and_then(|&v| self.int_k(v))
                            .is_some_and(|(_, c)| (83..=86).contains(&c)));
                if is_deriv_seed && !sensitive[i as usize] {
                    sensitive[i as usize] = true;
                    work.push(i);
                }
            }
        }
        while let Some(u) = work.pop() {
            for_each_operand(&self.insts[u as usize].op, |v| {
                if let V::Inst(id) = v
                    && !sensitive[id as usize]
                {
                    sensitive[id as usize] = true;
                    work.push(id);
                }
            });
        }
        sensitive
    }

    /// Pass 4 (`wave`): wraps expensive private dependency cones feeding guarded
    /// `Select(cond, heavy, fallback)` (or negated `Select(cond, fallback, heavy)`)
    /// inside a wave-uniform `CondBr(dx.op.waveAnyTrue(113, cond_eff), cone_bb, merge_bb)`.
    ///
    /// Proof of exactness:
    /// - `waveAnyTrue(cond_eff)` returns the identical `i1` for every active lane
    ///   in the wave (zero intra-wave divergence).
    /// - When `false`, every active lane has `cond_eff == false`, so every gated
    ///   `Select` evaluates to `fallback`; skipping the strictly-private side-effect-free
    ///   cone is bit-exact.
    /// - When `true`, all active lanes enter `cone_bb` together with the exact same
    ///   active lane mask and evaluate the original `Select`s.
    /// - In pixel shaders, any `Select` whose output can reach a derivative, quad/wave
    ///   op, or implicit-LOD sample is excluded so helper lanes stay bit-exact at
    ///   triangle edges.
    pub(super) fn guard_wave_any_true_cones(&mut self, is_pixel: bool) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        const MAX_CONES_PER_SHADER: usize = 8;
        let mut transformed = 0usize;

        while transformed < MAX_CONES_PER_SHADER {
            let effects = self.effects();
            let reached = self.reached();
            let deriv_sensitive = if is_pixel {
                self.compute_pixel_deriv_sensitive(&reached, &effects)
            } else {
                Vec::new()
            };

            let ni = self.insts.len();
            // Build per-instruction use counts and user lists across all reachable blocks.
            let mut def_block = vec![usize::MAX; ni];
            let mut def_pos = vec![usize::MAX; ni];
            let mut uses: Vec<Vec<u32>> = vec![Vec::new(); ni];
            let mut used_in_term = vec![false; ni];
            for (b, blk) in self.blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &i in &blk.phis {
                    def_block[i as usize] = b;
                    for_each_operand(&self.insts[i as usize].op, |v| {
                        if let V::Inst(id) = v {
                            uses[id as usize].push(i);
                        }
                    });
                }
                for (pos, &i) in blk.body.iter().enumerate() {
                    def_block[i as usize] = b;
                    def_pos[i as usize] = pos;
                    for_each_operand(&self.insts[i as usize].op, |v| {
                        if let V::Inst(id) = v {
                            uses[id as usize].push(i);
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(id), _, _)) = blk.term {
                    used_in_term[id as usize] = true;
                }
            }

            let wave_any_fn = self
                .funcs
                .iter()
                .position(|f| f.name == "dx.op.waveAnyTrue")
                .map(|i| i as u32);
            let is_already_wave_any = |v: V| -> bool {
                matches!(
                    v,
                    V::Inst(id)
                        if matches!(&self.insts[id as usize].op, Op::Call(f, _) if Some(*f) == wave_any_fn)
                )
            };

            // Precompute single-predecessor map to avoid re-guarding a `cone_bb`
            // that is already gated by `waveAnyTrue(cond)` (guarantees idempotency).
            let mut pred_counts = vec![0usize; self.blocks.len()];
            let mut only_pred = vec![usize::MAX; self.blocks.len()];
            for b in 0..self.blocks.len() {
                if !reached[b] {
                    continue;
                }
                for &s in successors(self.blocks[b].term).iter() {
                    if reached[s] {
                        pred_counts[s] += 1;
                        only_pred[s] = b;
                    }
                }
            }
            let already_wave_guarded = |b: usize, cond: V, arm_is_true: bool| -> bool {
                let Some(wfn) = wave_any_fn else {
                    return false;
                };
                if pred_counts[b] != 1 {
                    return false;
                }
                let p = only_pred[b];
                let Some(Term::CondBr(V::Inst(any_id), t_bb, _)) = self.blocks[p].term else {
                    return false;
                };
                if t_bb != b {
                    return false;
                }
                let Op::Call(f, args) = &self.insts[any_id as usize].op else {
                    return false;
                };
                if *f != wfn || args.len() < 2 {
                    return false;
                }
                if arm_is_true {
                    args[1] == cond
                } else if let V::Inst(xi) = args[1]
                    && let Op::Bin(Bin::Xor, x, y) = self.insts[xi as usize].op
                {
                    (x == cond && self.int_k(y).is_some_and(|(_, k)| k == 1))
                        || (y == cond && self.int_k(x).is_some_and(|(_, k)| k == 1))
                } else {
                    false
                }
            };

            // Pick the highest-cost valid candidate `(block, cond, arm_is_true, sels, cone_positions)`.
            struct Candidate {
                block: usize,
                cond: V,
                arm_is_true: bool,
                sels: Vec<u32>,
                cone_positions: Vec<usize>,
                cost: u32,
            }
            let mut best: Option<Candidate> = None;

            for b in 0..self.blocks.len() {
                if !reached[b] || self.blocks[b].body.len() < 5 {
                    continue;
                }
                let body = &self.blocks[b].body;
                // Group candidate selects by condition in a single linear pass (deterministic order).
                let mut cond_map = std::collections::HashMap::<u32, usize>::new();
                let mut groups: Vec<(V, Vec<u32>, Vec<u32>)> = Vec::new();
                for &i in body {
                    if let Op::Select(c @ V::Inst(cid), t, f) = self.insts[i as usize].op
                        && !is_already_wave_any(c)
                        && !(is_pixel && deriv_sensitive[i as usize])
                        && t != f
                    {
                        let t_local = matches!(
                            t,
                            V::Inst(hid) if def_block[hid as usize] == b && def_pos[hid as usize] != usize::MAX
                        );
                        let f_local = matches!(
                            f,
                            V::Inst(hid) if def_block[hid as usize] == b && def_pos[hid as usize] != usize::MAX
                        );
                        if !t_local && !f_local {
                            continue;
                        }
                        let idx = *cond_map.entry(cid).or_insert_with(|| {
                            let idx = groups.len();
                            groups.push((c, Vec::new(), Vec::new()));
                            idx
                        });
                        if t_local {
                            groups[idx].1.push(i);
                        }
                        if f_local {
                            groups[idx].2.push(i);
                        }
                    }
                }
                if groups.is_empty() {
                    continue;
                }

                // Precompute write/barrier prefix counts once per block for O(1) hazard checks.
                let mut writes = 0u32;
                let mut write_prefix = Vec::with_capacity(body.len());
                let mut write_positions = Vec::<usize>::new();
                for (pos, &id) in body.iter().enumerate() {
                    if self.is_write_or_barrier_for_wave(&effects, id) {
                        writes += 1;
                        write_positions.push(pos);
                    }
                    write_prefix.push(writes);
                }

                let mut in_sel_stamp = vec![0u32; body.len()];
                let mut in_cone_stamp = vec![0u32; body.len()];
                let mut queued_stamp = vec![0u32; body.len()];
                let mut stamp = 0u32;
                let mut heap = std::collections::BinaryHeap::<usize>::new();
                let mut cone_positions = Vec::<usize>::new();

                for (cond, true_sels, false_sels) in groups {
                    for (arm_is_true, sels) in [(true, true_sels), (false, false_sels)] {
                        if sels.is_empty() || already_wave_guarded(b, cond, arm_is_true) {
                            continue;
                        }
                        let first_sel_pos = def_pos[sels[0] as usize];
                        let last_sel_pos = def_pos[*sels.last().unwrap() as usize];

                        // `cond` and all `fallback` values must be defined strictly before `first_sel_pos`
                        // (or in a dominating block).
                        let defined_before = |v: V| -> bool {
                            match v {
                                V::Inst(id) => {
                                    def_block[id as usize] != b
                                        || def_pos[id as usize] == usize::MAX
                                        || def_pos[id as usize] < first_sel_pos
                                }
                                _ => true,
                            }
                        };
                        if !defined_before(cond) {
                            continue;
                        }
                        let mut fallbacks_ok = true;
                        for &s in &sels {
                            let Op::Select(_, t, f) = self.insts[s as usize].op else {
                                unreachable!()
                            };
                            let fb = if arm_is_true { f } else { t };
                            if !defined_before(fb) {
                                fallbacks_ok = false;
                                break;
                            }
                        }
                        if !fallbacks_ok {
                            continue;
                        }

                        // Sparse reverse privacy closure in descending block-position order
                        // (exact equivalent of scanning `0..last_sel_pos` in reverse, visiting
                        // only operands reachable from `sels`'s heavy arms).
                        stamp = stamp.wrapping_add(1);
                        if stamp == 0 {
                            in_sel_stamp.fill(0);
                            in_cone_stamp.fill(0);
                            queued_stamp.fill(0);
                            stamp = 1;
                        }
                        let cur_stamp = stamp;
                        for &s in &sels {
                            in_sel_stamp[def_pos[s as usize]] = cur_stamp;
                        }
                        heap.clear();
                        cone_positions.clear();
                        for &s in &sels {
                            let Op::Select(_, t, f) = self.insts[s as usize].op else {
                                unreachable!()
                            };
                            let heavy = if arm_is_true { t } else { f };
                            if let V::Inst(hid) = heavy {
                                let hp = def_pos[hid as usize];
                                if hp < last_sel_pos
                                    && in_sel_stamp[hp] != cur_stamp
                                    && queued_stamp[hp] != cur_stamp
                                {
                                    queued_stamp[hp] = cur_stamp;
                                    heap.push(hp);
                                }
                            }
                        }

                        let mut cone_count = 0usize;
                        let mut cone_cost = 0u32;
                        let mut has_mem_read = false;
                        let mut last_cone_read = 0usize;
                        let mut has_cone_read_after_first_sel = false;

                        while let Some(pos) = heap.pop() {
                            let id = body[pos];
                            if in_sel_stamp[pos] == cur_stamp {
                                continue;
                            }
                            if V::Inst(id) == cond || used_in_term[id as usize] {
                                continue;
                            }
                            let (admissible, is_read, weight) =
                                self.wave_cone_inst_info(&effects, id);
                            let saw_write_between = write_prefix[last_sel_pos] > write_prefix[pos];
                            if !admissible || (is_read && saw_write_between) {
                                continue;
                            }
                            let ulist = &uses[id as usize];
                            if ulist.is_empty() {
                                continue;
                            }
                            let all_private = ulist.iter().all(|&u| {
                                if def_block[u as usize] != b || def_pos[u as usize] == usize::MAX {
                                    return false;
                                }
                                let up = def_pos[u as usize];
                                if in_cone_stamp[up] == cur_stamp {
                                    return true;
                                }
                                if in_sel_stamp[up] == cur_stamp {
                                    // Must ONLY feed the heavy arm of `u`, never `cond` or `fallback`.
                                    let Op::Select(uc, ut, uf) = self.insts[u as usize].op else {
                                        return false;
                                    };
                                    let (heavy, fb) = if arm_is_true { (ut, uf) } else { (uf, ut) };
                                    return V::Inst(id) == heavy
                                        && V::Inst(id) != uc
                                        && V::Inst(id) != fb;
                                }
                                false
                            });
                            if all_private {
                                in_cone_stamp[pos] = cur_stamp;
                                cone_positions.push(pos);
                                cone_count += 1;
                                cone_cost += weight;
                                has_mem_read |= is_read;
                                if is_read && pos > first_sel_pos && pos > last_cone_read {
                                    last_cone_read = pos;
                                    has_cone_read_after_first_sel = true;
                                }
                                for_each_operand(&self.insts[id as usize].op, |v| {
                                    if let V::Inst(oid) = v
                                        && def_block[oid as usize] == b
                                        && def_pos[oid as usize] != usize::MAX
                                    {
                                        let op = def_pos[oid as usize];
                                        if op < pos
                                            && in_sel_stamp[op] != cur_stamp
                                            && queued_stamp[op] != cur_stamp
                                        {
                                            queued_stamp[op] = cur_stamp;
                                            heap.push(op);
                                        }
                                    }
                                });
                            }
                        }

                        let profitable = (has_mem_read && cone_count >= 4 && cone_cost >= 14)
                            || (cone_count >= 8 && cone_cost >= 18);
                        if !profitable {
                            continue;
                        }

                        // Verify no `in_merge` write precedes an `Effect::Reads` in `cone`
                        // after `first_sel_pos`, and no instruction in `cone ∪ sels` reads
                        // a value defined in `in_merge`.
                        if has_cone_read_after_first_sel
                            && write_positions
                                .iter()
                                .any(|&wp| wp > first_sel_pos && wp < last_cone_read)
                        {
                            continue;
                        }
                        let mut deps_ok = true;
                        'dep_check: for pos in cone_positions
                            .iter()
                            .copied()
                            .chain(sels.iter().map(|&s| def_pos[s as usize]))
                        {
                            let id = body[pos];
                            let mut bad = false;
                            for_each_operand(&self.insts[id as usize].op, |v| {
                                if let V::Inst(oid) = v
                                    && def_block[oid as usize] == b
                                    && def_pos[oid as usize] != usize::MAX
                                {
                                    let op = def_pos[oid as usize];
                                    if op > first_sel_pos
                                        && in_cone_stamp[op] != cur_stamp
                                        && in_sel_stamp[op] != cur_stamp
                                    {
                                        bad = true;
                                    }
                                }
                            });
                            if bad {
                                deps_ok = false;
                                break 'dep_check;
                            }
                        }
                        if !deps_ok {
                            continue;
                        }

                        if best.as_ref().is_none_or(|b_cur| cone_cost > b_cur.cost) {
                            best = Some(Candidate {
                                block: b,
                                cond,
                                arm_is_true,
                                sels,
                                cone_positions: cone_positions.clone(),
                                cost: cone_cost,
                            });
                        }
                    }
                }
            }

            let Some(cand) = best else {
                break;
            };

            // Materialize the wave-uniform diamond:
            //   pre_bb (cand.block) -> CondBr(waveAnyTrue(cond_eff), cone_bb, merge_bb)
            //   cone_bb             -> Br(merge_bb)
            //   merge_bb            -> original terminator (with successor Phis updated!)
            let i1t = self.int(1);
            let i32t = self.int(32);
            let wave_fn = self.ensure_dx_op("waveAnyTrue", i1t, vec![i32t, i1t], Attr::NoUnwind);

            let pre_bb = cand.block;
            let cone_bb = self.new_block();
            let merge_bb = self.new_block();

            let old_body = std::mem::take(&mut self.blocks[pre_bb].body);
            let old_term = self.blocks[pre_bb].term;
            let first_sel_pos = def_pos[cand.sels[0] as usize];
            let mut in_cone_or_sel = vec![false; old_body.len()];
            for &pos in &cand.cone_positions {
                in_cone_or_sel[pos] = true;
            }
            for &s in &cand.sels {
                in_cone_or_sel[def_pos[s as usize]] = true;
            }

            let mut pre_body = Vec::new();
            let mut cone_body = Vec::new();
            let mut merge_body = Vec::new();
            for (pos, id) in old_body.into_iter().enumerate() {
                if in_cone_or_sel[pos] {
                    cone_body.push(id);
                } else if pos < first_sel_pos {
                    pre_body.push(id);
                } else {
                    merge_body.push(id);
                }
            }

            self.blocks[pre_bb].body = pre_body;
            let cond_eff = if cand.arm_is_true {
                cand.cond
            } else {
                let k_true = self.bool(true);
                self.bin(pre_bb, Bin::Xor, cand.cond, k_true)
            };
            let op_113 = self.i32(113);
            let any_v = self.call(pre_bb, V::Func(wave_fn), vec![op_113, cond_eff]);
            self.blocks[pre_bb].term = Some(Term::CondBr(any_v, cone_bb, merge_bb));

            self.blocks[cone_bb].body = cone_body;
            self.blocks[cone_bb].term = Some(Term::Br(merge_bb));

            // Create merge Phis for each gated Select and map external uses to them.
            let mut sel_to_phi: Vec<(u32, V)> = Vec::with_capacity(cand.sels.len());
            for &s in &cand.sels {
                let ty = self.insts[s as usize].ty;
                let Op::Select(_, t, f) = self.insts[s as usize].op else {
                    unreachable!()
                };
                let fb = if cand.arm_is_true { f } else { t };
                let phi_v = self.phi(merge_bb, ty);
                self.set_phi(phi_v, vec![(V::Inst(s), cone_bb), (fb, pre_bb)]);
                sel_to_phi.push((s, phi_v));
            }
            self.blocks[merge_bb].body = merge_body;
            self.blocks[merge_bb].term = old_term;

            // Rewrite all uses of each `s` outside `cone_bb` (and outside `merge_bb`'s own Phis)
            // to the corresponding `phi_v` in O(insts).
            let mut skip_rewrite = vec![false; self.insts.len()];
            for &id in &self.blocks[cone_bb].body {
                skip_rewrite[id as usize] = true;
            }
            for &(_, pv) in &sel_to_phi {
                if let V::Inst(id) = pv {
                    skip_rewrite[id as usize] = true;
                }
            }
            let map_sel = |v: V| -> V {
                if let V::Inst(id) = v
                    && let Some(&(_, pv)) = sel_to_phi.iter().find(|&&(s, _)| s == id)
                {
                    return pv;
                }
                v
            };
            for id in 0..self.insts.len() {
                if skip_rewrite[id] {
                    continue;
                }
                map_operands(&mut self.insts[id].op, map_sel);
            }
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(ref mut c, _, _)) = blk.term {
                    *c = map_sel(*c);
                }
            }

            // Update incoming block in Phis of all successors of `old_term` (`pre_bb` -> `merge_bb`).
            for &succ in successors(old_term).iter() {
                let succ_phis = self.blocks[succ].phis.clone();
                for pid in succ_phis {
                    if let Op::Phi(ref mut incoming) = self.insts[pid as usize].op {
                        for (_, from) in incoming.iter_mut() {
                            if *from == pre_bb {
                                *from = merge_bb;
                            }
                        }
                    }
                }
            }

            transformed += 1;
        }

        transformed > 0
    }

    // ---- Pass 5 (`regs`): generic register-pressure sinking & rematerialization ----

    pub(super) fn compute_loop_depths(&self, tree: &super::Tree) -> Vec<u32> {
        let n = self.blocks.len();
        let mut depths = vec![0u32; n];
        // Group back-edge latches by loop header.
        let mut latches: Vec<Vec<usize>> = vec![Vec::new(); n];
        for &b in &tree.order {
            for &s in successors(self.blocks[b].term).iter() {
                if dominates(&tree.idom, s, b) {
                    latches[s].push(b);
                }
            }
        }
        let mut in_loop = vec![false; n];
        let mut stack = Vec::<usize>::new();
        for header in 0..n {
            if latches[header].is_empty() {
                continue;
            }
            in_loop.fill(false);
            in_loop[header] = true;
            stack.clear();
            for &latch in &latches[header] {
                if !in_loop[latch] {
                    in_loop[latch] = true;
                    stack.push(latch);
                }
            }
            while let Some(cur) = stack.pop() {
                for &p in &tree.preds[cur] {
                    if !in_loop[p] {
                        in_loop[p] = true;
                        stack.push(p);
                    }
                }
            }
            for b in 0..n {
                if in_loop[b] {
                    depths[b] += 1;
                }
            }
        }
        depths
    }

    fn dom_lca(idom: &[usize], mut a: usize, mut b: usize) -> usize {
        if a == b {
            return a;
        }
        let mut depth_a = 0usize;
        let mut x = a;
        while x != 0 && idom[x] != usize::MAX && idom[x] != x && depth_a < idom.len() {
            x = idom[x];
            depth_a += 1;
        }
        let mut depth_b = 0usize;
        let mut y = b;
        while y != 0 && idom[y] != usize::MAX && idom[y] != y && depth_b < idom.len() {
            y = idom[y];
            depth_b += 1;
        }
        while depth_a > depth_b {
            a = idom[a];
            depth_a -= 1;
        }
        while depth_b > depth_a {
            b = idom[b];
            depth_b -= 1;
        }
        while a != b && a != 0 && b != 0 {
            a = idom[a];
            b = idom[b];
        }
        if a == b { a } else { 0 }
    }

    /// Whether instruction `inst_id` is pure and safe to sink across or within
    /// blocks (never `Phi`, `Load`, `Store`, `Atomic`, `Effect != Pure`, or
    /// screen derivatives `83..=86`).
    fn is_sinkable_pure(&self, effects: &[Effect], inst_id: u32) -> bool {
        match &self.insts[inst_id as usize].op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..)
            | Op::Gep(..) => true,
            Op::Call(f, args) => {
                if effects[*f as usize] != Effect::Pure {
                    return false;
                }
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                // Keep screen derivatives pinned in their original uniform block.
                if short.starts_with("unary.")
                    && args
                        .first()
                        .and_then(|&v| self.int_k(v))
                        .is_some_and(|(_, c)| (83..=86).contains(&c))
                {
                    return false;
                }
                true
            }
            _ => false,
        }
    }

    /// If `inst_id` is cheaply rematerializable (0..=1 ALU cycle, pure, at most
    /// one `V::Inst` operand), returns `Some(single_inst_operand)`.
    fn cheap_remat_operand(&self, inst_id: u32) -> Option<u32> {
        let inst = &self.insts[inst_id as usize];
        match &inst.op {
            Op::Cast(Cast::Bitcast | Cast::ZExt | Cast::SExt | Cast::Trunc, V::Inst(x)) => {
                Some(*x)
            }
            Op::Extract(V::Inst(x), _) => Some(*x),
            Op::Bin(
                Bin::Add
                | Bin::Sub
                | Bin::And
                | Bin::Or
                | Bin::Xor
                | Bin::Shl
                | Bin::LShr
                | Bin::AShr,
                a,
                b,
            ) if matches!(self.types.get(inst.ty.0 as usize), Some(TypeDef::Int(32))) => {
                match (*a, *b) {
                    (V::Inst(x), V::Const(_)) | (V::Const(_), V::Inst(x)) => Some(x),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Pass 5 (`regs`): generic register-pressure sinking and selective cheap
    /// rematerialization (no per-shader profile table).
    ///
    /// 1. Cross-block sinking: moves pure instructions down the dominator tree
    ///    to the LCA of their uses without ever increasing loop depth.
    /// 2. Intra-block live-range tightening: sinks single-block pure values
    ///    with span > 12 down to immediately before their first use (zero extra
    ///    instructions).
    /// 3. Pressure-gated cheap rematerialization: in blocks with peak live
    ///    register count >= 32, clones cheap single-operand pure ops (bitcast,
    ///    zext/sext/trunc, extract, i32 immediate ALU) near distant uses
    ///    (span >= 16) ONLY when their operand is already live at the distant
    ///    use (strictly reducing live-range overlap without extending operand
    ///    liveness).
    pub(super) fn sink_and_rematerialize_regs(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let loop_depth = self.compute_loop_depths(&tree);
        let n = self.blocks.len();
        let mut reached = vec![false; n];
        for &b in &tree.order {
            reached[b] = true;
        }

        let mut changed = false;

        // Phase 1: cross-block sinking in bottom-up postorder.
        // Track each instruction's current defining block so cascading sinks
        // see updated user blocks immediately.
        let mut def_block = vec![usize::MAX; self.insts.len()];
        // Per instruction: list of (user_inst_or_term_block, is_phi_edge).
        // `Phi` uses are pinned to their incoming predecessor block `pred_b`;
        // non-Phi uses follow the user instruction's `def_block`.
        #[derive(Clone, Copy)]
        enum UseSite {
            Inst(u32),
            PhiEdge(usize),
            Term(usize),
        }
        let mut use_sites: Vec<Vec<UseSite>> = vec![Vec::new(); self.insts.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].phis {
                def_block[i as usize] = b;
                if let Op::Phi(inc) = &self.insts[i as usize].op {
                    for &(v, pred_b) in inc {
                        if reached[pred_b]
                            && let V::Inst(id) = v
                        {
                            use_sites[id as usize].push(UseSite::PhiEdge(pred_b));
                        }
                    }
                }
            }
            for &i in &self.blocks[b].body {
                def_block[i as usize] = b;
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(id) = v {
                        use_sites[id as usize].push(UseSite::Inst(i));
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(id), _, _)) = self.blocks[b].term {
                use_sites[id as usize].push(UseSite::Term(b));
            }
        }

        let mut prepends: Vec<Vec<u32>> = vec![Vec::new(); n];
        for &b in tree.order.iter().rev() {
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut kept_rev = Vec::with_capacity(old_body.len());
            for &i in old_body.iter().rev() {
                if !self.is_sinkable_pure(&effects, i) || use_sites[i as usize].is_empty() {
                    kept_rev.push(i);
                    continue;
                }
                let mut lca: Option<usize> = None;
                let mut all_valid = true;
                for &site in &use_sites[i as usize] {
                    let ub = match site {
                        UseSite::Inst(u) => def_block[u as usize],
                        UseSite::PhiEdge(pb) | UseSite::Term(pb) => pb,
                    };
                    if ub == usize::MAX || !reached[ub] {
                        all_valid = false;
                        break;
                    }
                    lca = Some(match lca {
                        None => ub,
                        Some(cur) => Self::dom_lca(&tree.idom, cur, ub),
                    });
                }
                if !all_valid {
                    kept_rev.push(i);
                    continue;
                }
                let Some(mut target) = lca else {
                    kept_rev.push(i);
                    continue;
                };
                while target != b && loop_depth[target] > loop_depth[b] {
                    let next = tree.idom[target];
                    if next == target || next == usize::MAX {
                        target = b;
                        break;
                    }
                    target = next;
                }
                if target != b && dominates(&tree.idom, b, target) {
                    def_block[i as usize] = target;
                    prepends[target].push(i);
                    changed = true;
                } else {
                    kept_rev.push(i);
                }
            }
            kept_rev.reverse();
            self.blocks[b].body = kept_rev;
        }
        // Prepend sunk instructions to their target blocks (reversing `prepends[b]`
        // because bottom-up iteration pushed users before their operands).
        for b in 0..n {
            if prepends[b].is_empty() {
                continue;
            }
            prepends[b].reverse();
            let mut merged =
                Vec::with_capacity(prepends[b].len() + self.blocks[b].body.len());
            merged.extend_from_slice(&prepends[b]);
            merged.extend_from_slice(&self.blocks[b].body);
            self.blocks[b].body = merged;
        }

        // Phase 2: intra-block live-range tightening (local sinking for spans > 12).
        const LOCAL_SINK_SPAN: usize = 12;
        // Recompute escape status (whether an instruction is used outside its own block
        // or in a Phi) after Phase 1.
        let mut escapes = vec![false; self.insts.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].phis {
                if let Op::Phi(inc) = &self.insts[i as usize].op {
                    for &(v, pred_b) in inc {
                        if reached[pred_b]
                            && let V::Inst(id) = v
                        {
                            escapes[id as usize] = true;
                        }
                    }
                }
            }
            for &i in &self.blocks[b].body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(id) = v
                        && def_block[id as usize] != b
                    {
                        escapes[id as usize] = true;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(id), _, _)) = self.blocks[b].term
                && def_block[id as usize] != b
            {
                escapes[id as usize] = true;
            }
        }

        let mut pos_in_block = vec![usize::MAX; self.insts.len()];

        for &b in &tree.order {
            let len = self.blocks[b].body.len();
            if len < LOCAL_SINK_SPAN + 4 {
                continue;
            }
            let body = &self.blocks[b].body;
            for (p, &id) in body.iter().enumerate() {
                pos_in_block[id as usize] = p;
            }
            let term_cond = match self.blocks[b].term {
                Some(Term::CondBr(V::Inst(id), _, _)) => Some(id),
                _ => None,
            };
            let mut first_anchor = vec![usize::MAX; len];
            if let Some(cid) = term_cond {
                let cp = pos_in_block[cid as usize];
                if cp != usize::MAX {
                    first_anchor[cp] = len;
                }
            }
            let mut buckets: Vec<Vec<u32>> = vec![Vec::new(); len + 1];
            let mut sunk = vec![false; len];
            let mut block_changed = false;

            // Single O(len) reverse pass: chains sink together into `buckets[anchor]`
            // without shifting the body vector.
            for pos in (0..len).rev() {
                let id = body[pos];
                let anchor = if !escapes[id as usize]
                    && self.is_sinkable_pure(&effects, id)
                    && first_anchor[pos] != usize::MAX
                    && first_anchor[pos] > pos + LOCAL_SINK_SPAN
                {
                    let target = first_anchor[pos];
                    sunk[pos] = true;
                    buckets[target].push(id);
                    block_changed = true;
                    target
                } else {
                    pos
                };
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(oid) = v {
                        let op = pos_in_block[oid as usize];
                        if op != usize::MAX && anchor < first_anchor[op] {
                            first_anchor[op] = anchor;
                        }
                    }
                });
            }
            for &id in body {
                pos_in_block[id as usize] = usize::MAX;
            }
            if block_changed {
                let mut new_body = Vec::with_capacity(len);
                for pos in 0..len {
                    for &sid in buckets[pos].iter().rev() {
                        new_body.push(sid);
                    }
                    if !sunk[pos] {
                        new_body.push(self.blocks[b].body[pos]);
                    }
                }
                for &sid in buckets[len].iter().rev() {
                    new_body.push(sid);
                }
                self.blocks[b].body = new_body;
                changed = true;
            }
        }

        // Phase 3: pressure-gated selective cheap rematerialization (O(total_insts)).
        const PRESSURE_THRESHOLD: u32 = 32;
        const REMAT_SPAN: usize = 16;
        const MAX_REMAT_USES: usize = 4;
        const MAX_CLONES_PER_BLOCK: usize = 32;

        for &b in &tree.order {
            let len = self.blocks[b].body.len();
            if len < REMAT_SPAN + 8 {
                continue;
            }
            let body = &self.blocks[b].body;
            for (p, &id) in body.iter().enumerate() {
                pos_in_block[id as usize] = p;
            }
            let term_cond = match self.blocks[b].term {
                Some(Term::CondBr(V::Inst(id), _, _)) => Some(id),
                _ => None,
            };

            // Compute local use positions and last-use position per instruction in `b`.
            let mut local_uses: Vec<Vec<usize>> = vec![Vec::new(); len];
            let mut local_last_use: Vec<usize> = vec![0; len];
            for (p, &id) in body.iter().enumerate() {
                local_last_use[p] = if escapes[id as usize] || term_cond == Some(id) {
                    len
                } else {
                    p
                };
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(oid) = v
                        && (oid as usize) < pos_in_block.len()
                    {
                        let op = pos_in_block[oid as usize];
                        if op != usize::MAX {
                            if local_last_use[op] < p {
                                local_last_use[op] = p;
                            }
                            if local_uses[op].last() != Some(&p) {
                                local_uses[op].push(p);
                            }
                        }
                    }
                });
            }

            // Compute exact local live-value pressure curve across `body`.
            let mut delta = vec![0i32; len + 2];
            for p in 0..len {
                let end = local_last_use[p].min(len);
                if end > p {
                    delta[p] += 1;
                    delta[end] -= 1;
                }
            }
            let mut pressure = vec![0u32; len];
            let mut cur_p = 0i32;
            let mut peak = 0u32;
            for p in 0..len {
                cur_p += delta[p];
                let u = cur_p.max(0) as u32;
                pressure[p] = u;
                if u > peak {
                    peak = u;
                }
            }

            let mut remats: Vec<(usize, u32)> = Vec::new();
            if peak >= PRESSURE_THRESHOLD {
                // Collect (use_pos, orig_inst_id) rematerializations where the operand is
                // already live at `use_pos`, strictly reducing live-range overlap.
                let mut clones = 0usize;
                for (p, &id) in body.iter().enumerate() {
                    if clones >= MAX_CLONES_PER_BLOCK {
                        break;
                    }
                    if escapes[id as usize] || term_cond == Some(id) {
                        continue;
                    }
                    let ulist = &local_uses[p];
                    if ulist.is_empty() || ulist.len() > MAX_REMAT_USES {
                        continue;
                    }
                    let Some(opnd) = self.cheap_remat_operand(id) else {
                        continue;
                    };
                    let max_u = *ulist.last().unwrap();
                    if max_u < p + REMAT_SPAN {
                        continue;
                    }
                    // Operand must already be live at `max_u` (no live-range extension!).
                    let opnd_idx = opnd as usize;
                    let opnd_live = if opnd_idx < pos_in_block.len()
                        && pos_in_block[opnd_idx] != usize::MAX
                    {
                        local_last_use[pos_in_block[opnd_idx]] >= max_u
                    } else {
                        opnd_idx < def_block.len()
                            && (escapes[opnd_idx]
                                || (def_block[opnd_idx] != b && def_block[opnd_idx] != usize::MAX))
                    };
                    if !opnd_live {
                        continue;
                    }
                    // Check peak pressure inside `[p, max_u)` meets threshold.
                    let span_peak = pressure[p..max_u].iter().copied().max().unwrap_or(0);
                    if span_peak < PRESSURE_THRESHOLD {
                        continue;
                    }
                    let distant: Vec<usize> = ulist
                        .iter()
                        .copied()
                        .filter(|&up| up >= p + REMAT_SPAN)
                        .collect();
                    if distant.is_empty() || clones + distant.len() > MAX_CLONES_PER_BLOCK {
                        continue;
                    }
                    for up in distant {
                        remats.push((up, id));
                        clones += 1;
                    }
                }
            }

            for &id in body {
                pos_in_block[id as usize] = usize::MAX;
            }

            if remats.is_empty() {
                continue;
            }
            remats.sort_unstable();

            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len() + remats.len());
            let mut ri = 0usize;
            for (pos, inst_id) in old_body.into_iter().enumerate() {
                while ri < remats.len() && remats[ri].0 == pos {
                    let orig_id = remats[ri].1;
                    let cloned_inst = self.insts[orig_id as usize].clone();
                    let clone_id = self.insts.len() as u32;
                    self.insts.push(cloned_inst);
                    new_body.push(clone_id);
                    map_operands(&mut self.insts[inst_id as usize].op, |v| {
                        if v == V::Inst(orig_id) {
                            V::Inst(clone_id)
                        } else {
                            v
                        }
                    });
                    ri += 1;
                }
                new_body.push(inst_id);
            }
            self.blocks[b].body = new_body;
            changed = true;
        }

        changed
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Cast, Module, Op, Term, Ty, V, pred};
    use super::super::{ALL, DEFAULT};
    use super::*;

    fn declare(
        m: &mut Module,
        name: &str,
        ret: Ty,
        params: Vec<Ty>,
        attr: Option<Attr>,
        body: bool,
    ) -> V {
        let fty = m.func_ty(ret, params);
        m.ptr(fty);
        m.function(name, fty, attr, body)
    }

    fn emit_barrier(m: &mut Module, b: usize, barrier_fn: V, mode: u32) -> V {
        let op = m.i32(80);
        let mk = m.i32(mode);
        m.call(b, barrier_fn, vec![op, mk])
    }

    fn barrier_modes_in(m: &Module) -> Vec<(usize, u32)> {
        let Some(bfn) = m.barrier_fn_id() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (b, blk) in m.blocks.iter().enumerate() {
            for &i in &blk.body {
                if let Some(Some(mode)) = m.barrier_mode(bfn, i) {
                    out.push((b, mode));
                }
            }
        }
        out
    }

    #[test]
    fn barriers_dedups_consecutive_and_merges_modes() {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        declare(&mut m, "main", void, vec![], None, true);
        let bfn = declare(
            &mut m,
            "dx.op.barrier",
            void,
            vec![i32t, i32t],
            Some(Attr::NoDuplicate),
            false,
        );
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let b0 = m.new_block();
        let idx0 = m.i32(0);
        let idx1 = m.i32(1);
        let p0 = m.element(b0, lds, idx0);
        let v = m.i32(42);
        m.store(b0, p0, v);
        // s_barrier (9) + pure address math + split_lds barrier (9) + redundant fence (8)
        emit_barrier(&mut m, b0, bfn, 9);
        let p1 = m.element(b0, lds, idx1);
        emit_barrier(&mut m, b0, bfn, 9);
        emit_barrier(&mut m, b0, bfn, 8);
        let loaded = m.load(b0, p1);
        // Keep loaded live via store back to lds[0] after a distinct barrier
        emit_barrier(&mut m, b0, bfn, 8);
        emit_barrier(&mut m, b0, bfn, 9);
        m.store(b0, p0, loaded);
        m.terminate(b0, Term::Ret);

        m.optimise_with_dxil(DEFAULT, DXIL_BARRIERS, false);
        assert_eq!(barrier_modes_in(&m), vec![(b0, 9), (b0, 9)]);
    }

    #[test]
    fn barriers_narrows_uav_fence_when_no_uav_writes_exist() {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        declare(&mut m, "main", void, vec![], None, true);
        let bfn = declare(
            &mut m,
            "dx.op.barrier",
            void,
            vec![i32t, i32t],
            Some(Attr::NoDuplicate),
            false,
        );
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let b0 = m.new_block();
        let (k0, k1, k7) = (m.i32(0), m.i32(1), m.i32(7));
        let p0 = m.element(b0, lds, k0);
        let p1 = m.element(b0, lds, k1);
        m.store(b0, p0, k7);
        // Emitted with UAVFenceGlobal | SyncThreadGroup | TGSMFence (11), but no UAV ops exist.
        emit_barrier(&mut m, b0, bfn, 11);
        let loaded = m.load(b0, p1);
        let sum = m.bin(b0, Bin::Add, loaded, k1);
        m.store(b0, p0, sum);
        m.terminate(b0, Term::Ret);

        m.optimise_with_dxil(DEFAULT, DXIL_BARRIERS, false);
        assert_eq!(barrier_modes_in(&m), vec![(b0, 9)]);
    }

    #[test]
    fn barriers_preserves_uav_fence_when_uav_read_and_write_span_barrier() {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        declare(&mut m, "main", void, vec![], None, true);
        let bfn = declare(
            &mut m,
            "dx.op.barrier",
            void,
            vec![i32t, i32t],
            Some(Attr::NoDuplicate),
            false,
        );
        let rload = declare(
            &mut m,
            "dx.op.rawBufferLoad.i32",
            i32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let rstore = declare(
            &mut m,
            "dx.op.rawBufferStore.i32",
            void,
            vec![i32t, i32t],
            Some(Attr::NoUnwind),
            false,
        );
        let b0 = m.new_block();
        let (h, op_ld, op_st) = (m.i32(0), m.i32(139), m.i32(140));
        let v = m.call(b0, rload, vec![op_ld, h]);
        // WAR hazard across barrier: read before, write after -> UAV fence (2) must stay.
        // No TGSM exists at all -> TGSM bit (8) narrows out, leaving 1 | 2 = 3.
        emit_barrier(&mut m, b0, bfn, 11);
        m.call(b0, rstore, vec![op_st, v]);
        m.terminate(b0, Term::Ret);

        m.optimise_with_dxil(DEFAULT, DXIL_BARRIERS, false);
        assert_eq!(barrier_modes_in(&m), vec![(b0, 3)]);
    }

    #[test]
    fn barriers_cross_block_dedup_respects_loop_memory_ops() {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        declare(&mut m, "main", void, vec![], None, true);
        let bfn = declare(
            &mut m,
            "dx.op.barrier",
            void,
            vec![i32t, i32t],
            Some(Attr::NoDuplicate),
            false,
        );
        let tid = declare(
            &mut m,
            "dx.op.threadId.i32",
            i32t,
            vec![i32t, i32t],
            Some(Attr::ReadNone),
            false,
        );
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let entry = m.new_block();
        let header = m.new_block();
        let exit = m.new_block();

        let (op_tid, k0, k1, k4) = (m.i32(93), m.i32(0), m.i32(1), m.i32(4));
        let t = m.call(entry, tid, vec![op_tid, k0]);
        let pe = m.element(entry, lds, t);
        m.store(entry, pe, t);
        emit_barrier(&mut m, entry, bfn, 9);
        m.terminate(entry, Term::Br(header));

        // Loop header has a barrier, followed by TGSM load+store on back-edge.
        // The header barrier CANNOT be deleted because the back-edge writes TGSM!
        let iv = m.phi(header, i32t);
        emit_barrier(&mut m, header, bfn, 9);
        let ph = m.element(header, lds, iv);
        let lv = m.load(header, ph);
        let next = m.bin(header, Bin::Add, iv, k1);
        m.store(header, ph, lv);
        let cond = m.cmp(header, super::super::super::pred::IULT, next, k4);
        m.terminate(header, Term::CondBr(cond, header, exit));
        m.set_phi(iv, vec![(k0, entry), (next, header)]);

        // Exit has a trailing barrier with no TGSM/UAV ops after it -> narrowed & deleted!
        emit_barrier(&mut m, exit, bfn, 9);
        m.terminate(exit, Term::Ret);

        m.optimise_with_dxil(ALL, DXIL_BARRIERS, false);
        assert_eq!(barrier_modes_in(&m), vec![(entry, 9), (header, 9)]);
    }

    #[test]
    fn barriers_deletes_trailing_and_leading_orphan_barriers() {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        declare(&mut m, "main", void, vec![], None, true);
        let bfn = declare(
            &mut m,
            "dx.op.barrier",
            void,
            vec![i32t, i32t],
            Some(Attr::NoDuplicate),
            false,
        );
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let b0 = m.new_block();
        let (k0, k1) = (m.i32(0), m.i32(1));
        // Leading barrier before any memory op -> dead.
        emit_barrier(&mut m, b0, bfn, 9);
        let p0 = m.element(b0, lds, k0);
        m.store(b0, p0, k1);
        emit_barrier(&mut m, b0, bfn, 9);
        let v = m.load(b0, p0);
        m.store(b0, p0, v);
        // Trailing barrier after all memory ops -> dead.
        emit_barrier(&mut m, b0, bfn, 9);
        m.terminate(b0, Term::Ret);

        m.optimise_with_dxil(DEFAULT, DXIL_BARRIERS, false);
        assert_eq!(barrier_modes_in(&m), vec![(b0, 9)]);
    }

    #[test]
    fn barriers_preserves_unsynced_vs_synced_distinction() {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        declare(&mut m, "main", void, vec![], None, true);
        let bfn = declare(
            &mut m,
            "dx.op.barrier",
            void,
            vec![i32t, i32t],
            Some(Attr::NoDuplicate),
            false,
        );
        let arr = m.array(64, i32t);
        let lds = m.global("lds", arr, 3);
        let b0 = m.new_block();
        let b1 = m.new_block();
        let (k0, k5) = (m.i32(0), m.i32(5));
        let p0 = m.element(b0, lds, k0);
        m.store(b0, p0, k5);
        // Unsynced fence (8) in b0, followed by synced barrier (9) in b1.
        // Cross-block must NOT treat (8) as satisfying (9).
        emit_barrier(&mut m, b0, bfn, 8);
        m.terminate(b0, Term::Br(b1));
        emit_barrier(&mut m, b1, bfn, 9);
        let v = m.load(b1, p0);
        m.store(b1, p0, v);
        m.terminate(b1, Term::Ret);

        m.optimise_with_dxil(DEFAULT, DXIL_BARRIERS, false);
        assert_eq!(barrier_modes_in(&m), vec![(b0, 8), (b1, 9)]);
    }

    fn emit_legacy_mul(m: &mut Module, b: usize, a: V, bb: V) -> V {
        let i32t = m.int(32);
        let prod = m.bin(b, Bin::Mul, a, bb);
        let exp = m.i32(0x7F80_0000);
        let iz = m.i32(0);
        let ab = m.cast(b, Cast::Bitcast, a, i32t);
        let ae = m.bin(b, Bin::And, ab, exp);
        let az = m.cmp(b, pred::EQ, ae, iz);
        let b_bits = m.cast(b, Cast::Bitcast, bb, i32t);
        let be = m.bin(b, Bin::And, b_bits, exp);
        let bz = m.cmp(b, pred::EQ, be, iz);
        let z = m.bin(b, Bin::Or, az, bz);
        let fz = m.f32(0);
        m.select(b, z, fz, prod)
    }

    fn count_f32_selects(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|blk| blk.body.iter())
            .filter(|&&i| {
                matches!(m.insts[i as usize].op, Op::Select(_, _, _))
                    && m.is_f32_type(m.insts[i as usize].ty)
            })
            .count()
    }

    #[test]
    fn mul_relaxes_into_saturate_and_preserves_inside_class_cone() {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        declare(&mut m, "main", void, vec![], None, true);
        let load = declare(
            &mut m,
            "dx.op.rawBufferLoad.f32",
            f32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.i32",
            void,
            vec![i32t, i32t],
            Some(Attr::NoUnwind),
            false,
        );
        let unary = declare(
            &mut m,
            "dx.op.unary.f32",
            f32t,
            vec![i32t, f32t],
            Some(Attr::ReadNone),
            false,
        );
        let b0 = m.new_block();
        let (op_ld, op_st, op_sat) = (m.i32(139), m.i32(140), m.i32(7));
        let (k0, k4, k8, k12) = (m.i32(0), m.i32(4), m.i32(8), m.i32(12));
        let a = m.call(b0, load, vec![op_ld, k0]);
        let b = m.call(b0, load, vec![op_ld, k4]);

        // 1) legacy_mul feeding Saturate (op 7): +0.0, -0.0, NaN all map to +0.0 -> RELAXED.
        let lm1 = emit_legacy_mul(&mut m, b0, a, b);
        let sat = m.call(b0, unary, vec![op_sat, lm1]);
        let sat_bits = m.cast(b0, Cast::Bitcast, sat, i32t);
        m.call(b0, store, vec![op_st, sat_bits]);

        // 2) legacy_mul feeding bitcast (float-class / direct bit store) with unknown a, b -> KEPT.
        let c = m.call(b0, load, vec![op_ld, k8]);
        let d = m.call(b0, load, vec![op_ld, k12]);
        let lm2 = emit_legacy_mul(&mut m, b0, c, d);
        let raw_bits = m.cast(b0, Cast::Bitcast, lm2, i32t);
        m.call(b0, store, vec![op_st, raw_bits]);

        m.terminate(b0, Term::Ret);

        let before = count_f32_selects(&m);
        assert_eq!(before, 2);
        m.optimise_with_dxil(DEFAULT, DXIL_MUL, false);
        assert_eq!(
            count_f32_selects(&m),
            1,
            "saturate-consumed legacy_mul must relax while bitcast-observed legacy_mul stays guarded"
        );
    }

    #[test]
    fn mul_respects_sign_zero_cone_for_finite_operands() {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        declare(&mut m, "main", void, vec![], None, true);
        let load = declare(
            &mut m,
            "dx.op.rawBufferLoad.i32",
            i32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.i32",
            void,
            vec![i32t, i32t],
            Some(Attr::NoUnwind),
            false,
        );
        let b0 = m.new_block();
        let (op_ld, op_st) = (m.i32(139), m.i32(140));
        let (k0, k4, k8, k12, f0k) = (m.i32(0), m.i32(4), m.i32(8), m.i32(12), m.f32(0));
        let i0 = m.call(b0, load, vec![op_ld, k0]);
        let i1 = m.call(b0, load, vec![op_ld, k4]);
        // Signed int -> float: finite, but may be negative or zero!
        let f0 = m.cast(b0, Cast::SiToFp, i0, f32t);
        let f1 = m.cast(b0, Cast::SiToFp, i1, f32t);

        // Case A: feeds bitcast (class check / raw bits) -> -0.0 vs +0.0 IS observable -> KEPT!
        let lm_in_cone = emit_legacy_mul(&mut m, b0, f0, f1);
        let bits = m.cast(b0, Cast::Bitcast, lm_in_cone, i32t);
        m.call(b0, store, vec![op_st, bits]);

        // Case B: feeds only float compare (outside sign_zero_cone) -> -0.0 == +0.0 -> RELAXED!
        let i2 = m.call(b0, load, vec![op_ld, k8]);
        let i3 = m.call(b0, load, vec![op_ld, k12]);
        let f2 = m.cast(b0, Cast::SiToFp, i2, f32t);
        let f3 = m.cast(b0, Cast::SiToFp, i3, f32t);
        let lm_out_cone = emit_legacy_mul(&mut m, b0, f2, f3);
        let cmp = m.cmp(b0, pred::OEQ, lm_out_cone, f0k);
        let cmp_i = m.cast(b0, Cast::ZExt, cmp, i32t);
        m.call(b0, store, vec![op_st, cmp_i]);

        // Case C: both UiToFp (non-negative AND finite) -> even bitcast can't observe -0.0 -> RELAXED!
        let u0 = m.cast(b0, Cast::UiToFp, i0, f32t);
        let u1 = m.cast(b0, Cast::UiToFp, i1, f32t);
        let lm_nonneg = emit_legacy_mul(&mut m, b0, u0, u1);
        let nonneg_bits = m.cast(b0, Cast::Bitcast, lm_nonneg, i32t);
        m.call(b0, store, vec![op_st, nonneg_bits]);

        m.terminate(b0, Term::Ret);

        assert_eq!(count_f32_selects(&m), 3);
        m.optimise_with_dxil(DEFAULT, DXIL_MUL, false);
        assert_eq!(count_f32_selects(&m), 1);
    }

    #[test]
    fn mul_relaxes_nonzero_operands_even_inside_class_cone() {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        declare(&mut m, "main", void, vec![], None, true);
        let load = declare(
            &mut m,
            "dx.op.rawBufferLoad.f32",
            f32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.i32",
            void,
            vec![i32t, i32t],
            Some(Attr::NoUnwind),
            false,
        );
        let binary = declare(
            &mut m,
            "dx.op.binary.f32",
            f32t,
            vec![i32t, f32t, f32t],
            Some(Attr::ReadNone),
            false,
        );
        let b0 = m.new_block();
        let (op_ld, op_st, op_fmax) = (m.i32(139), m.i32(140), m.i32(35));
        let (k0, k4) = (m.i32(0), m.i32(4));
        let a = m.call(b0, load, vec![op_ld, k0]);
        let b = m.call(b0, load, vec![op_ld, k4]);
        let one = m.f32(1.0f32.to_bits());
        // FMax(a, 1.0) and FMax(b, 1.0) are provably >= 1.0 (never zero/denormal; may be +Inf).
        let nza = m.call(b0, binary, vec![op_fmax, a, one]);
        let nzb = m.call(b0, binary, vec![op_fmax, b, one]);
        let lm = emit_legacy_mul(&mut m, b0, nza, nzb);
        let bits = m.cast(b0, Cast::Bitcast, lm, i32t);
        m.call(b0, store, vec![op_st, bits]);
        m.terminate(b0, Term::Ret);

        assert_eq!(count_f32_selects(&m), 1);
        m.optimise_with_dxil(DEFAULT, DXIL_MUL, false);
        assert_eq!(count_f32_selects(&m), 0);
    }

    #[test]
    fn mul_branch_nonzero_requires_normal_threshold_for_denormal_safety() {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        declare(&mut m, "main", void, vec![], None, true);
        let load = declare(
            &mut m,
            "dx.op.rawBufferLoad.f32",
            f32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.i32",
            void,
            vec![i32t, i32t],
            Some(Attr::NoUnwind),
            false,
        );
        let binary = declare(
            &mut m,
            "dx.op.binary.f32",
            f32t,
            vec![i32t, f32t, f32t],
            Some(Attr::ReadNone),
            false,
        );
        let entry = m.new_block();
        let gt_zero = m.new_block();
        let gt_one = m.new_block();
        let exit = m.new_block();
        let (op_ld, op_st, op_fmax, k0, k4) =
            (m.i32(139), m.i32(140), m.i32(35), m.i32(0), m.i32(4));
        let (f0, f1) = (m.f32(0), m.f32(1.0f32.to_bits()));
        let a = m.call(entry, load, vec![op_ld, k0]);
        let b_raw = m.call(entry, load, vec![op_ld, k4]);
        // `b >= 1.0` is provably non-zero, but may still be `+Inf`.
        let b = m.call(entry, binary, vec![op_fmax, b_raw, f1]);
        let c_gt0 = m.cmp(entry, pred::OGT, a, f0);
        m.terminate(entry, Term::CondBr(c_gt0, gt_zero, exit));

        // Inside `a > 0.0`, `a` can still be a positive denormal (`exp == 0`) while `b` can be `+Inf`:
        // `is_zero(a)` guard MUST stay (cannot relax completely!).
        let lm_denorm_risk = emit_legacy_mul(&mut m, gt_zero, a, b);
        let b1 = m.cast(gt_zero, Cast::Bitcast, lm_denorm_risk, i32t);
        m.call(gt_zero, store, vec![op_st, b1]);
        let c_gt1 = m.cmp(gt_zero, pred::OGT, a, f1);
        m.terminate(gt_zero, Term::CondBr(c_gt1, gt_one, exit));

        // Inside `a > 1.0`, `a` is strictly normal (`exp != 0`) and `b >= 1.0` is non-zero:
        // relaxes completely to plain `fmul`!
        let lm_both = emit_legacy_mul(&mut m, gt_one, a, b);
        let b2 = m.cast(gt_one, Cast::Bitcast, lm_both, i32t);
        m.call(gt_one, store, vec![op_st, b2]);
        m.terminate(gt_one, Term::Br(exit));
        m.terminate(exit, Term::Ret);

        assert_eq!(count_f32_selects(&m), 2);
        m.optimise_with_dxil(DEFAULT, DXIL_MUL, false);
        assert_eq!(
            count_f32_selects(&m),
            1,
            "`a > 1.0` relaxes with non-zero `b`, while `a > 0.0` must stay guarded for denormal safety"
        );
    }

    fn emit_quad_position(m: &mut Module, b: usize) -> (V, V, V) {
        let i32t = m.int(32);
        let i8t = m.int(8);
        let lane_fn = declare(
            m,
            "dx.op.waveGetLaneIndex",
            i32t,
            vec![i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let qrl_fn = declare(
            m,
            "dx.op.quadReadLaneAt.i32",
            i32t,
            vec![i32t, i32t, i32t],
            Some(Attr::NoUnwind),
            false,
        );
        let qop_fn = declare(
            m,
            "dx.op.quadOp.i32",
            i32t,
            vec![i32t, i32t, i8t],
            Some(Attr::NoUnwind),
            false,
        );
        let (op_lane, op_qrl) = (m.i32(111), m.i32(122));
        let lane = m.call(b, lane_fn, vec![op_lane]);
        let mut pos = m.i32(0);
        for n in 1..4u32 {
            let kn = m.i32(n);
            let theirs = m.call(b, qrl_fn, vec![op_qrl, lane, kn]);
            let is = m.cmp(b, pred::EQ, theirs, lane);
            pos = m.select(b, is, kn, pos);
        }
        (pos, qop_fn, qrl_fn)
    }

    fn count_deriv_op(m: &Module, want_op: u32) -> usize {
        m.blocks
            .iter()
            .flat_map(|blk| blk.body.iter())
            .filter(|&&i| {
                m.dx_f32_op(i)
                    .is_some_and(|(code, _)| code == want_op)
            })
            .count()
    }

    #[test]
    fn quad_folds_fine_x_and_y_in_uniform_pixel_block_and_skips_coarse_and_divergent() {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        declare(&mut m, "main", void, vec![], None, true);
        let load = declare(
            &mut m,
            "dx.op.rawBufferLoad.f32",
            f32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.f32",
            void,
            vec![i32t, f32t],
            Some(Attr::NoUnwind),
            false,
        );

        let b0 = m.new_block();
        let b_div = m.new_block();
        let b_join = m.new_block();

        let (pos, qop_fn, qrl_fn) = emit_quad_position(&mut m, b0);
        let (op_ld, op_st, op_qop, op_qrl) = (m.i32(139), m.i32(140), m.i32(123), m.i32(122));
        let (k0, k1, k2, k3, k8_0, k8_1, f0k) = (
            m.i32(0),
            m.i32(1),
            m.i32(2),
            m.i32(3),
            m.i8(0),
            m.i8(1),
            m.f32(0),
        );
        let xf = m.call(b0, load, vec![op_ld, k0]);
        let xi = m.cast(b0, Cast::Bitcast, xf, i32t);

        // 1) Fine X in entry block b0: [1,1,3,3] - [0,0,2,2] -> DerivFineX (85)
        let ax = m.call(b0, qop_fn, vec![op_qop, xi, k8_0]);
        let eq1 = m.cmp(b0, pred::EQ, pos, k1);
        let eq3 = m.cmp(b0, pred::EQ, pos, k3);
        let hi_x0 = m.select(b0, eq1, xi, ax);
        let hi_x = m.select(b0, eq3, xi, hi_x0);
        let lo_x0 = m.select(b0, eq1, ax, xi);
        let lo_x = m.select(b0, eq3, ax, lo_x0);
        let hi_xf = m.cast(b0, Cast::Bitcast, hi_x, f32t);
        let lo_xf = m.cast(b0, Cast::Bitcast, lo_x, f32t);
        let ddx = m.bin(b0, Bin::Sub, hi_xf, lo_xf);
        m.call(b0, store, vec![op_st, ddx]);

        // 2) Coarse X in entry block b0: [1,1,1,1] - [0,0,0,0] -> MUST NOT FOLD (exactness!)
        let q1 = m.call(b0, qrl_fn, vec![op_qrl, xi, k1]);
        let q0 = m.call(b0, qrl_fn, vec![op_qrl, xi, k0]);
        let q1f = m.cast(b0, Cast::Bitcast, q1, f32t);
        let q0f = m.cast(b0, Cast::Bitcast, q0, f32t);
        let coarse_x = m.bin(b0, Bin::Sub, q1f, q0f);
        m.call(b0, store, vec![op_st, coarse_x]);

        // Divergent per-lane branch on xf > 0.0
        let cond = m.cmp(b0, pred::OGT, xf, f0k);
        m.terminate(b0, Term::CondBr(cond, b_div, b_join));

        // 3) Fine X inside divergent block b_div -> MUST NOT FOLD!
        let ax_d = m.call(b_div, qop_fn, vec![op_qop, xi, k8_0]);
        let hi_d0 = m.select(b_div, eq1, xi, ax_d);
        let hi_d = m.select(b_div, eq3, xi, hi_d0);
        let lo_d0 = m.select(b_div, eq1, ax_d, xi);
        let lo_d = m.select(b_div, eq3, ax_d, lo_d0);
        let hi_df = m.cast(b_div, Cast::Bitcast, hi_d, f32t);
        let lo_df = m.cast(b_div, Cast::Bitcast, lo_d, f32t);
        let ddx_d = m.bin(b_div, Bin::Sub, hi_df, lo_df);
        m.call(b_div, store, vec![op_st, ddx_d]);
        m.terminate(b_div, Term::Br(b_join));

        // 4) Fine Y in reconverged join block b_join: [2,3,2,3] - [0,1,0,1] -> DerivFineY (86)
        let ay = m.call(b_join, qop_fn, vec![op_qop, xi, k8_1]);
        let eq2 = m.cmp(b_join, pred::EQ, pos, k2);
        let hi_y0 = m.select(b_join, eq2, xi, ay);
        let hi_y = m.select(b_join, eq3, xi, hi_y0);
        let lo_y0 = m.select(b_join, eq2, ay, xi);
        let lo_y = m.select(b_join, eq3, ay, lo_y0);
        let hi_yf = m.cast(b_join, Cast::Bitcast, hi_y, f32t);
        let lo_yf = m.cast(b_join, Cast::Bitcast, lo_y, f32t);
        let ddy = m.bin(b_join, Bin::Sub, hi_yf, lo_yf);
        m.call(b_join, store, vec![op_st, ddy]);
        m.terminate(b_join, Term::Ret);

        // Non-pixel call must NOT fold anything.
        m.optimise_with_dxil(DEFAULT, DXIL_QUAD, false);
        assert_eq!(count_deriv_op(&m, 85), 0);
        assert_eq!(count_deriv_op(&m, 86), 0);

        // Pixel call folds entry FineX (1) and reconverged FineY (1), keeps coarse & divergent!
        m.optimise_with_dxil(DEFAULT, DXIL_QUAD, true);
        assert_eq!(count_deriv_op(&m, 85), 1, "only uniform entry FineX must fold");
        assert_eq!(count_deriv_op(&m, 86), 1, "reconverged FineY must fold");
    }

    fn count_wave_any_true(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|blk| blk.body.iter())
            .filter(|&&i| {
                matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.waveAnyTrue")
            })
            .count()
    }

    #[test]
    fn wave_wraps_expensive_lighting_cone_once_and_is_idempotent() {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        declare(&mut m, "main", void, vec![], None, true);
        let load = declare(
            &mut m,
            "dx.op.rawBufferLoad.f32",
            f32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.f32",
            void,
            vec![i32t, f32t],
            Some(Attr::NoUnwind),
            false,
        );
        let unary = declare(
            &mut m,
            "dx.op.unary.f32",
            f32t,
            vec![i32t, f32t],
            Some(Attr::ReadNone),
            false,
        );

        let b0 = m.new_block();
        let (op_ld, op_st, op_rsq) = (m.i32(139), m.i32(140), m.i32(25));
        let (k0, k4, k16, k20, f0k) = (m.i32(0), m.i32(4), m.i32(16), m.i32(20), m.f32(0));
        let dist = m.call(b0, load, vec![op_ld, k0]);
        let fb = m.call(b0, load, vec![op_ld, k4]);
        let cond = m.cmp(b0, pred::OGT, dist, f0k);

        // Private expensive lighting cone (explicit loads + rsqrt + ALU) feeding Select(cond, light, fb).
        let l0 = m.call(b0, load, vec![op_ld, k16]);
        let l1 = m.call(b0, load, vec![op_ld, k20]);
        let rsq = m.call(b0, unary, vec![op_rsq, l0]);
        let att = m.bin(b0, Bin::Mul, rsq, l1);
        let lit = m.bin(b0, Bin::Add, att, fb);
        let out = m.select(b0, cond, lit, fb);
        m.call(b0, store, vec![op_st, out]);
        m.terminate(b0, Term::Ret);

        let blocks_before = m.blocks.len();
        m.optimise_with_dxil(DEFAULT, DXIL_WAVE, false);
        assert_eq!(count_wave_any_true(&m), 1);
        assert_eq!(m.blocks.len(), blocks_before + 2);
        assert!(m.usage().wave_ops);

        // Second run must be a strict no-op (idempotent).
        let blocks_after = m.blocks.len();
        m.optimise_with_dxil(DEFAULT, DXIL_WAVE, false);
        assert_eq!(count_wave_any_true(&m), 1);
        assert_eq!(m.blocks.len(), blocks_after);
    }

    #[test]
    fn wave_skips_pixel_cone_feeding_derivative() {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        declare(&mut m, "main", void, vec![], None, true);
        let load = declare(
            &mut m,
            "dx.op.rawBufferLoad.f32",
            f32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.f32",
            void,
            vec![i32t, f32t],
            Some(Attr::NoUnwind),
            false,
        );
        let unary = declare(
            &mut m,
            "dx.op.unary.f32",
            f32t,
            vec![i32t, f32t],
            Some(Attr::ReadNone),
            false,
        );

        let b0 = m.new_block();
        let (op_ld, op_st, op_rsq, op_dx) = (m.i32(139), m.i32(140), m.i32(25), m.i32(85));
        let (k0, k4, k16, k20, f0k) = (m.i32(0), m.i32(4), m.i32(16), m.i32(20), m.f32(0));
        let dist = m.call(b0, load, vec![op_ld, k0]);
        let fb = m.call(b0, load, vec![op_ld, k4]);
        let cond = m.cmp(b0, pred::OGT, dist, f0k);
        let l0 = m.call(b0, load, vec![op_ld, k16]);
        let l1 = m.call(b0, load, vec![op_ld, k20]);
        let rsq = m.call(b0, unary, vec![op_rsq, l0]);
        let att = m.bin(b0, Bin::Mul, rsq, l1);
        let lit = m.bin(b0, Bin::Add, att, fb);
        let out = m.select(b0, cond, lit, fb);
        // Feeds DerivFineX (85) in a pixel shader -> helper lanes matter -> MUST NOT gate!
        let dx = m.call(b0, unary, vec![op_dx, out]);
        m.call(b0, store, vec![op_st, dx]);
        m.terminate(b0, Term::Ret);

        m.optimise_with_dxil(DEFAULT, DXIL_WAVE, true);
        assert_eq!(count_wave_any_true(&m), 0);
    }

    #[test]
    fn regs_sinks_pure_ops_into_dominated_branch_but_never_into_deeper_loop() {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        declare(&mut m, "main", void, vec![], None, true);
        let load = declare(
            &mut m,
            "dx.op.rawBufferLoad.i32",
            i32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.i32",
            void,
            vec![i32t, i32t],
            Some(Attr::NoUnwind),
            false,
        );

        let entry = m.new_block();
        let branch = m.new_block();
        let loop_hdr = m.new_block();
        let exit = m.new_block();

        let (op_ld, op_st) = (m.i32(139), m.i32(140));
        let (k0, k1, k3, k4, k7) = (m.i32(0), m.i32(1), m.i32(3), m.i32(4), m.i32(7));
        let x = m.call(entry, load, vec![op_ld, k0]);
        // 1) Pure op only used in `branch` (same loop depth 0) -> MUST sink into `branch`.
        let only_branch = m.bin(entry, Bin::Add, x, k7);
        // 2) Loop-invariant pure op only used inside `loop_hdr` (depth 1 > 0) -> MUST stay in `entry`!
        let loop_inv = m.bin(entry, Bin::Mul, x, k3);
        let cond = m.cmp(entry, pred::NE, x, k0);
        m.terminate(entry, Term::CondBr(cond, branch, exit));

        m.call(branch, store, vec![op_st, only_branch]);
        m.terminate(branch, Term::Br(loop_hdr));

        let iv = m.phi(loop_hdr, i32t);
        let sum = m.bin(loop_hdr, Bin::Add, iv, loop_inv);
        m.call(loop_hdr, store, vec![op_st, sum]);
        let next = m.bin(loop_hdr, Bin::Add, iv, k1);
        let lcond = m.cmp(loop_hdr, pred::IULT, next, k4);
        m.terminate(loop_hdr, Term::CondBr(lcond, loop_hdr, exit));
        m.set_phi(iv, vec![(k0, branch), (next, loop_hdr)]);

        m.terminate(exit, Term::Ret);

        let V::Inst(branch_id) = only_branch else { unreachable!() };
        let V::Inst(inv_id) = loop_inv else { unreachable!() };

        m.optimise_with_dxil(DEFAULT, DXIL_REGS, false);
        assert!(
            m.blocks[branch].body.contains(&branch_id),
            "pure op used only in dominated branch at same loop depth must sink"
        );
        assert!(
            !m.blocks[entry].body.contains(&branch_id),
            "sunk op must no longer live in entry"
        );
        // `loop_inv` may sink from `entry` (depth 0) into loop preheader `branch` (depth 0),
        // but must NEVER sink into `loop_hdr` (depth 1).
        assert!(
            m.blocks[branch].body.contains(&inv_id) && !m.blocks[loop_hdr].body.contains(&inv_id),
            "loop-invariant op may sink to loop preheader (depth 0) but NEVER into deeper loop"
        );
    }

    #[test]
    fn regs_rematerializes_cheap_op_across_high_pressure_span() {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        declare(&mut m, "main", void, vec![], None, true);
        let load = declare(
            &mut m,
            "dx.op.rawBufferLoad.i32",
            i32t,
            vec![i32t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let store = declare(
            &mut m,
            "dx.op.rawBufferStore.i32",
            void,
            vec![i32t, i32t],
            Some(Attr::NoUnwind),
            false,
        );

        let b0 = m.new_block();
        let (op_ld, op_st, k0, k16) = (m.i32(139), m.i32(140), m.i32(0), m.i32(16));
        let base = m.call(b0, load, vec![op_ld, k0]);
        // Cheap single-operand pure op: `base + 16`, used both early AND after a
        // 36-live-value high-pressure span where `base` itself stays live!
        let cheap = m.bin(b0, Bin::Add, base, k16);
        m.call(b0, store, vec![op_st, cheap]);

        // Create 36 simultaneously live values across the span (peak pressure >= 32).
        let mut live_vals = Vec::new();
        for k in 1..=36u32 {
            let off = m.i32(k * 4);
            live_vals.push(m.call(b0, load, vec![op_ld, off]));
        }
        // Distant use of `cheap` AND distant use of `base` (so `base` is already live!).
        let mut acc = m.bin(b0, Bin::Xor, cheap, base);
        for v in live_vals {
            acc = m.bin(b0, Bin::Add, acc, v);
        }
        m.call(b0, store, vec![op_st, acc]);
        m.terminate(b0, Term::Ret);

        let before_adds = m.blocks[b0]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::Add, _, _)))
            .count();
        m.optimise_with_dxil(DEFAULT, DXIL_REGS, false);
        let after_adds = m.blocks[b0]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::Add, _, _)))
            .count();
        assert_eq!(
            after_adds,
            before_adds + 1,
            "cheap `base + 16` must be rematerialized at its distant use under high pressure"
        );
    }
}
