//! Bit-exact forward + backward f32 dataflow clean-up pass (`FP_CLEAN`,
//! opt-in via `XIAOHU_SHADER_FP_CLEAN=1` / `VICTORY_SHADER_FP_CLEAN=1`,
//! default OFF).
//!
//! Computes:
//! 1. Forward `FpFwd` lattice over every reachable `f32` SSA instruction:
//!    `not_nan`, `finite`, `nonzero_bits` (`|bits| != 0`), `nonzero_exp`
//!    (`(bits & 0x7F80_0000) != 0`), and `non_subnorm` (zero, normal, Inf, or
//!    NaN; strictly IEEE-754 valid without assuming host FTZ).
//! 2. Backward `observes_zero_sign` cone over every reachable `f32` SSA
//!    instruction: `false` iff every reachable consumer produces identical
//!    results for `+0.0` and `-0.0`.
//!
//! Bit-exact simplifications (no fast-math):
//! - Elides the 8-instruction `max_min` signed-zero fixup when either operand
//!   is provably non-zero (`nonzero_bits`) or when `no_zero_sign` holds on the
//!   result (including nested `v_max3_f32` / `v_min3_f32` chains).
//! - Elides `ftz(f)` denormal scrub sequences (`v_cube*_f32`) when `f` is
//!   provably `non_subnorm`.
//! - Folds `is_nan_f32(f)` checks to `false` when `f` is provably `not_nan`,
//!   and `is_zero_exp(f)` checks to `false` when `f` is provably `nonzero_exp`.
//! - Collapses `med3(x, lo, hi)` with non-NaN constants `lo <= hi` to
//!   `FMin(FMax(x, lo), hi)` when neither constant is `±0.0` or `no_zero_sign`
//!   holds on the result (bit-exact including `x = NaN`).
//! - Relaxes `legacy_mul` guards (`select(z, +0.0, fmul(a, b))`) when the
//!   guarded operands are provably finite, non-subnormal, and `no_zero_sign`
//!   holds on the result.

use std::sync::atomic::{AtomicU64, Ordering};

use super::super::{Bin, Cast, Const, Inst, Module, Op, Term, TypeDef, V, for_each_operand, pred};
use super::{map_operands, resolve};

static FP_CLEAN_SHADERS: AtomicU64 = AtomicU64::new(0);
static FP_CLEAN_SIMPLIFIED: AtomicU64 = AtomicU64::new(0);

/// Returns `(shaders_changed, instructions_simplified)` recorded by
/// [`Module::simplify_fp_clean`] in this process.
pub fn fp_clean_stats() -> (u64, u64) {
    (
        FP_CLEAN_SHADERS.load(Ordering::Relaxed),
        FP_CLEAN_SIMPLIFIED.load(Ordering::Relaxed),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
struct FpFwd {
    /// Provably NOT NaN (`|bits| <= 0x7F80_0000`).
    not_nan: bool,
    /// Provably finite (`|bits| < 0x7F80_0000`; implies `not_nan`).
    finite: bool,
    /// Provably NOT `±0.0` (`|bits| != 0`).
    nonzero_bits: bool,
    /// Provably NOT zero and NOT subnormal (`(bits & 0x7F80_0000) != 0`; implies `nonzero_bits`).
    nonzero_exp: bool,
    /// Provably NOT an f32 subnormal (`(bits & 0x7F80_0000) != 0 || (bits & 0x007F_FFFF) == 0`).
    non_subnorm: bool,
}

impl FpFwd {
    const UNKNOWN: Self = Self {
        not_nan: false,
        finite: false,
        nonzero_bits: false,
        nonzero_exp: false,
        non_subnorm: false,
    };

    #[inline]
    fn from_const_bits(bits: u32) -> Self {
        let abs = bits & 0x7FFF_FFFF;
        let nonzero_exp = (bits & 0x7F80_0000) != 0;
        Self {
            not_nan: abs <= 0x7F80_0000,
            finite: abs < 0x7F80_0000,
            nonzero_bits: abs != 0,
            nonzero_exp,
            non_subnorm: nonzero_exp || abs == 0,
        }
    }

    #[inline]
    fn meet(self, other: Self) -> Self {
        Self {
            not_nan: self.not_nan && other.not_nan,
            finite: self.finite && other.finite,
            nonzero_bits: self.nonzero_bits && other.nonzero_bits,
            nonzero_exp: self.nonzero_exp && other.nonzero_exp,
            non_subnorm: self.non_subnorm && other.non_subnorm,
        }
    }
}

/// Matched `max_min` zero-sign fixup (`lower.rs::max_min`).
#[derive(Clone, Copy, Debug)]
struct MaxMinFixup {
    /// The underlying `dx.op.binary.f32(35|36, a, b)` value.
    raw: V,
    a: V,
    b: V,
    /// Bitcast instructions internal to this fixup (`%ia`, `%ib`), so the
    /// backward zero-sign pass does not mistake the fixup's own bitcasts for
    /// external zero-sign observers of `a` / `b`.
    bitcast_a: Option<u32>,
    bitcast_b: Option<u32>,
}

/// Matched `med3(a, b, c)` pattern (`lower.rs::med3`).
#[derive(Clone, Copy, Debug)]
struct Med3Clamp {
    /// Dynamic value operand.
    var: V,
    /// Ordered non-NaN constant bounds `(lo, hi)` with `lo <= hi`.
    lo_val: V,
    hi_val: V,
    lo_f: f32,
    hi_f: f32,
    /// `dx.op.binary.f32` function index.
    binary_fn: u32,
}

impl Module {
    fn fp_is_f32(&self, v: V) -> bool {
        self.types.get(self.type_of(v).0 as usize) == Some(&TypeDef::Float)
    }

    fn fp_const_bits(&self, v: V) -> Option<u32> {
        match v {
            V::Const(c) => match self.consts.get(c as usize) {
                Some((_, Const::Float(bits))) => Some(*bits),
                _ => None,
            },
            _ => None,
        }
    }

    fn fp_dx_call(&self, id: u32) -> Option<(u32, &[V])> {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        if !self.funcs[*f as usize].name.starts_with("dx.op.") {
            return None;
        }
        let (_, op) = self.int_k(*args.first()?)?;
        Some((op as u32, &args[1..]))
    }

    fn fp_fwd_of(&self, v: V, table: &[Option<FpFwd>]) -> FpFwd {
        if let Some(bits) = self.fp_const_bits(v) {
            return FpFwd::from_const_bits(bits);
        }
        match v {
            V::Inst(id) => table[id as usize].unwrap_or(FpFwd::UNKNOWN),
            _ => FpFwd::UNKNOWN,
        }
    }

    /// Matches an `i32` value `i_val` that equals the exact bit pattern of
    /// `f_val` (either `bitcast float f_val to i32` or matching constant bits).
    /// Returns `Some(Some(bitcast_inst_id))` when it goes through a bitcast
    /// instruction, or `Some(None)` when both are matching constants.
    fn fp_bits_of_float(&self, f_val: V, i_val: V) -> Option<Option<u32>> {
        if let (Some(fb), Some((32, ik))) = (self.fp_const_bits(f_val), self.int_k(i_val))
            && fb == ik as u32
        {
            return Some(None);
        }
        if let V::Inst(id) = i_val
            && let Op::Cast(Cast::Bitcast, inner) = self.insts[id as usize].op
            && inner == f_val
        {
            return Some(Some(id));
        }
        if let V::Inst(id) = f_val
            && let Op::Cast(Cast::Bitcast, inner) = self.insts[id as usize].op
            && inner == i_val
        {
            return Some(None);
        }
        None
    }

    /// Matches `bitcast float %f to i32` -> returns `Some(%f)`.
    fn fp_unbitcast_to_f32(&self, i_val: V) -> Option<V> {
        if let V::Inst(id) = i_val
            && let Op::Cast(Cast::Bitcast, inner) = self.insts[id as usize].op
            && self.fp_is_f32(inner)
        {
            return Some(inner);
        }
        None
    }

    /// Matches `icmp eq (and x, 0x7FFF_FFFF), 0` -> returns `Some(x)`.
    fn match_abs_eq_zero(&self, cond: V) -> Option<V> {
        let V::Inst(ci) = cond else { return None };
        let Op::Cmp(pred::EQ, a, b) = self.insts[ci as usize].op else {
            return None;
        };
        let masked = if self.int_k(a).is_some_and(|(_, k)| k == 0) {
            b
        } else if self.int_k(b).is_some_and(|(_, k)| k == 0) {
            a
        } else {
            return None;
        };
        let V::Inst(mi) = masked else { return None };
        let Op::Bin(Bin::And, x, y) = self.insts[mi as usize].op else {
            return None;
        };
        if self.int_k(x).is_some_and(|(_, k)| k == 0x7FFF_FFFF) {
            Some(y)
        } else if self.int_k(y).is_some_and(|(_, k)| k == 0x7FFF_FFFF) {
            Some(x)
        } else {
            None
        }
    }

    /// Matches `icmp eq (and x, 0x7F80_0000), 0` -> returns `Some(x)`.
    fn match_exp_eq_zero(&self, cond: V) -> Option<V> {
        let V::Inst(ci) = cond else { return None };
        let Op::Cmp(pred::EQ, a, b) = self.insts[ci as usize].op else {
            return None;
        };
        let masked = if self.int_k(a).is_some_and(|(_, k)| k == 0) {
            b
        } else if self.int_k(b).is_some_and(|(_, k)| k == 0) {
            a
        } else {
            return None;
        };
        let V::Inst(mi) = masked else { return None };
        let Op::Bin(Bin::And, x, y) = self.insts[mi as usize].op else {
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

    /// Matches `icmp ugt (and x, 0x7FFF_FFFF), 0x7F80_0000` (or swapped `ult`)
    /// -> returns `Some(x)`.
    fn match_is_nan_cmp(&self, id: u32) -> Option<V> {
        let Op::Cmp(p, a, b) = self.insts[id as usize].op else {
            return None;
        };
        let masked = match p {
            pred::IUGT if self.int_k(b).is_some_and(|(_, k)| k == 0x7F80_0000) => a,
            pred::IULT if self.int_k(a).is_some_and(|(_, k)| k == 0x7F80_0000) => b,
            _ => return None,
        };
        let V::Inst(mi) = masked else { return None };
        let Op::Bin(Bin::And, x, y) = self.insts[mi as usize].op else {
            return None;
        };
        if self.int_k(x).is_some_and(|(_, k)| k == 0x7FFF_FFFF) {
            Some(y)
        } else if self.int_k(y).is_some_and(|(_, k)| k == 0x7FFF_FFFF) {
            Some(x)
        } else {
            None
        }
    }

    /// Matches `lower.rs::max_min`'s signed-zero fixup select (both general
    /// two-variable form and constant-folded `+0.0`/`-0.0`/constant forms).
    fn match_max_min_fixup(&self, id: u32) -> Option<MaxMinFixup> {
        let inst = &self.insts[id as usize];
        if self.types.get(inst.ty.0 as usize) != Some(&TypeDef::Float) {
            return None;
        }
        let Op::Select(cond, true_val, false_val) = inst.op else {
            return None;
        };
        let V::Inst(r_id) = false_val else {
            return None;
        };
        let (op_code, args) = self.fp_dx_call(r_id)?;
        if !matches!(op_code, 35 | 36) {
            return None;
        }
        let [a, b] = *args else { return None };
        let is_max = op_code == 35;

        let either = self.match_abs_eq_zero(cond)?;
        let (bitcast_a, bitcast_b) = if let V::Inst(ei) = either
            && let Op::Bin(Bin::Or, x, y) = self.insts[ei as usize].op
        {
            if let (Some(ba), Some(bb)) =
                (self.fp_bits_of_float(a, x), self.fp_bits_of_float(b, y))
            {
                (ba, bb)
            } else if let (Some(ba), Some(bb)) =
                (self.fp_bits_of_float(a, y), self.fp_bits_of_float(b, x))
            {
                (ba, bb)
            } else {
                return None;
            }
        } else if self.fp_const_bits(b) == Some(0)
            && let Some(ba) = self.fp_bits_of_float(a, either)
        {
            (ba, None)
        } else if self.fp_const_bits(a) == Some(0)
            && let Some(bb) = self.fp_bits_of_float(b, either)
        {
            (None, bb)
        } else {
            return None;
        };

        // Verify `true_val` can ONLY be `±0.0` whenever `cond` holds (both `a`
        // and `b` are `±0.0`).
        let expected_sign_op = if is_max { Bin::And } else { Bin::Or };
        let valid_true = if let Some(tb) = self.fp_const_bits(true_val) {
            // `+0.0` (e.g. `and(ia, 0)` when `is_max` and one operand is `+0.0`)
            // or `-0.0` (e.g. `or(ia, 0x8000_0000)` when `!is_max` and one operand is `-0.0`).
            (tb & 0x7FFF_FFFF) == 0
        } else if true_val == a || true_val == b {
            // `bitcast(or(ia, 0))` folded to `a` (or `b`), still `±0.0` under `cond`.
            true
        } else if let V::Inst(ti) = true_val
            && let Op::Cast(Cast::Bitcast, sign_v) = self.insts[ti as usize].op
            && let V::Inst(si) = sign_v
            && let Op::Bin(sop, sx, sy) = self.insts[si as usize].op
            && sop == expected_sign_op
        {
            (self.fp_bits_of_float(a, sx).is_some() && self.fp_bits_of_float(b, sy).is_some())
                || (self.fp_bits_of_float(a, sy).is_some()
                    && self.fp_bits_of_float(b, sx).is_some())
        } else {
            false
        };
        if !valid_true {
            return None;
        }
        Some(MaxMinFixup {
            raw: false_val,
            a,
            b,
            bitcast_a,
            bitcast_b,
        })
    }

    /// Matches `lower.rs::ftz`'s inner select:
    /// `select(icmp eq (and x, 0x7F80_0000), 0, and(x, 0x8000_0000), x)`
    /// returning `Some((x, float_src))`.
    fn match_ftz_select(&self, id: u32) -> Option<(V, V)> {
        let Op::Select(cond, t_val, f_val) = self.insts[id as usize].op else {
            return None;
        };
        let tested = self.match_exp_eq_zero(cond)?;
        if tested != f_val {
            return None;
        }
        let V::Inst(ti) = t_val else { return None };
        let Op::Bin(Bin::And, sx, sy) = self.insts[ti as usize].op else {
            return None;
        };
        let sign_of_x = (sx == f_val && self.int_k(sy).is_some_and(|(_, k)| k == 0x8000_0000))
            || (sy == f_val && self.int_k(sx).is_some_and(|(_, k)| k == 0x8000_0000));
        if !sign_of_x {
            return None;
        }
        let f_src = self.fp_unbitcast_to_f32(f_val)?;
        Some((f_val, f_src))
    }

    /// Checks whether `cond` is a boolean expression composed only of `Or` and
    /// `is_nan` checks over operands in `allowed`.
    fn is_nan_guard_for(&self, cond: V, allowed: [V; 3], depth: u8) -> bool {
        if depth == 0 {
            return false;
        }
        let V::Inst(ci) = cond else { return false };
        if let Some(x) = self.match_is_nan_cmp(ci) {
            return allowed
                .iter()
                .any(|&f| self.fp_bits_of_float(f, x).is_some());
        }
        if let Op::Bin(Bin::Or, a, b) = self.insts[ci as usize].op {
            return self.is_nan_guard_for(a, allowed, depth - 1)
                && self.is_nan_guard_for(b, allowed, depth - 1);
        }
        false
    }

    /// Matches `lower.rs::med3` with two non-NaN constant bounds `lo <= hi`,
    /// either before or after NaN-guard folding.
    fn match_med3_const_clamp(&self, id: u32) -> Option<Med3Clamp> {
        let inst = &self.insts[id as usize];
        if self.types.get(inst.ty.0 as usize) != Some(&TypeDef::Float) {
            return None;
        }
        let (median_v, nan_select) = match inst.op {
            Op::Select(cond, least_v, med_v) => (med_v, Some((cond, least_v))),
            Op::Call(_, _) => (V::Inst(id), None),
            _ => return None,
        };
        let V::Inst(med_id) = median_v else {
            return None;
        };
        let Op::Call(binary_fn, _) = self.insts[med_id as usize].op else {
            return None;
        };
        // `median = FMax(lo, FMin(FMax(a, b), c))` where `lo = FMin(a, b)`.
        let (35, med_args) = self.fp_dx_call(med_id)? else {
            return None;
        };
        let [m0, m1] = *med_args else { return None };
        let extract_pair = |lo_cand: V, t_cand: V| -> Option<(V, V, V, V)> {
            let (V::Inst(lo_id), V::Inst(t_id)) = (lo_cand, t_cand) else {
                return None;
            };
            let (36, lo_args) = self.fp_dx_call(lo_id)? else {
                return None;
            };
            let [a, b] = *lo_args else { return None };
            let (36, t_args) = self.fp_dx_call(t_id)? else {
                return None;
            };
            let [t0, t1] = *t_args else { return None };
            let check_hi = |hi_cand: V, c_cand: V| -> Option<(V, V, V, V)> {
                let V::Inst(hi_id) = hi_cand else {
                    return None;
                };
                let (35, hi_args) = self.fp_dx_call(hi_id)? else {
                    return None;
                };
                let [ha, hb] = *hi_args else { return None };
                if (ha == a && hb == b) || (ha == b && hb == a) {
                    Some((a, b, c_cand, lo_cand))
                } else {
                    None
                }
            };
            check_hi(t0, t1).or_else(|| check_hi(t1, t0))
        };
        let (a, b, c, lo_v) = extract_pair(m0, m1).or_else(|| extract_pair(m1, m0))?;
        if let Some((cond, least_v)) = nan_select {
            let V::Inst(least_id) = least_v else {
                return None;
            };
            let (36, least_args) = self.fp_dx_call(least_id)? else {
                return None;
            };
            let [la, lb] = *least_args else { return None };
            if !((la == lo_v && lb == c) || (la == c && lb == lo_v)) {
                return None;
            }
            if !self.is_nan_guard_for(cond, [a, b, c], 4) {
                return None;
            }
        }
        // Require exactly two non-NaN constants and one dynamic operand.
        let ks = [a, b, c].map(|v| self.fp_const_bits(v).map(f32::from_bits));
        let (var, k1_v, k2_v, k1, k2) = match ks {
            [None, Some(x), Some(y)] => (a, b, c, x, y),
            [Some(x), None, Some(y)] => (b, a, c, x, y),
            [Some(x), Some(y), None] => (c, a, b, x, y),
            _ => return None,
        };
        if k1.is_nan() || k2.is_nan() {
            return None;
        }
        let (lo_val, hi_val, lo_f, hi_f) = if k1.total_cmp(&k2).is_le() {
            (k1_v, k2_v, k1, k2)
        } else {
            (k2_v, k1_v, k2, k1)
        };
        Some(Med3Clamp {
            var,
            lo_val,
            hi_val,
            lo_f,
            hi_f,
            binary_fn,
        })
    }

    /// Matches `lower.rs::legacy_mul`'s `select(z, +0.0, fmul(a, b))`,
    /// returning `Some((fmul_v, a, b, guards_a, guards_b))`.
    fn match_fp_legacy_mul(&self, id: u32) -> Option<(V, V, V, bool, bool)> {
        let inst = &self.insts[id as usize];
        if self.types.get(inst.ty.0 as usize) != Some(&TypeDef::Float) {
            return None;
        }
        let Op::Select(cond, t_val, f_val) = inst.op else {
            return None;
        };
        if self.fp_const_bits(t_val) != Some(0) {
            return None;
        }
        let V::Inst(m_id) = f_val else { return None };
        let Op::Bin(Bin::Mul, a, b) = self.insts[m_id as usize].op else {
            return None;
        };
        if self.types.get(self.insts[m_id as usize].ty.0 as usize) != Some(&TypeDef::Float) {
            return None;
        }
        if let Some(tested) = self.match_exp_eq_zero(cond) {
            let ma = self.fp_bits_of_float(a, tested).is_some();
            let mb = self.fp_bits_of_float(b, tested).is_some();
            if ma || mb {
                return Some((f_val, a, b, ma, !ma && mb));
            }
            return None;
        }
        if let V::Inst(oi) = cond
            && let Op::Bin(Bin::Or, z1, z2) = self.insts[oi as usize].op
            && let (Some(t1), Some(t2)) = (self.match_exp_eq_zero(z1), self.match_exp_eq_zero(z2))
        {
            if (self.fp_bits_of_float(a, t1).is_some() && self.fp_bits_of_float(b, t2).is_some())
                || (self.fp_bits_of_float(a, t2).is_some()
                    && self.fp_bits_of_float(b, t1).is_some())
            {
                return Some((f_val, a, b, true, true));
            }
        }
        None
    }

    fn fp_is_nonneg_finite(&self, v: V, table: &[Option<FpFwd>], depth: u8) -> bool {
        if let Some(bits) = self.fp_const_bits(v) {
            let f = f32::from_bits(bits);
            return f.is_finite() && (bits & 0x8000_0000) == 0;
        }
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(id) = v else { return false };
        if !self.fp_is_f32(v) {
            return false;
        }
        match self.insts[id as usize].op {
            Op::Cast(Cast::UiToFp, _) => true,
            Op::Bin(Bin::Add, a, b) => {
                self.fp_fwd_of(v, table).finite
                    && self.fp_is_nonneg_finite(a, table, depth)
                    && self.fp_is_nonneg_finite(b, table, depth)
            }
            Op::Bin(Bin::Mul, a, b) => {
                self.fp_fwd_of(v, table).finite
                    && (a == b
                        || (self.fp_is_nonneg_finite(a, table, depth)
                            && self.fp_is_nonneg_finite(b, table, depth)))
            }
            Op::Select(_, t, f) => {
                self.fp_is_nonneg_finite(t, table, depth)
                    && self.fp_is_nonneg_finite(f, table, depth)
            }
            Op::Call(_, _) => match self.fp_dx_call(id) {
                Some((6, [x])) => self.fp_fwd_of(*x, table).finite,
                Some((7, [_])) => true,
                Some((35, [a, b])) => {
                    self.fp_fwd_of(v, table).finite
                        && (self
                            .fp_const_bits(*a)
                            .is_some_and(|bits| f32::from_bits(bits).is_finite() && f32::from_bits(bits) >= 0.0)
                            || self
                                .fp_const_bits(*b)
                                .is_some_and(|bits| f32::from_bits(bits).is_finite() && f32::from_bits(bits) >= 0.0))
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn transfer_fp_fwd(&self, id: u32, table: &[Option<FpFwd>], reached: &[bool]) -> FpFwd {
        let inst = &self.insts[id as usize];
        let get = |v: V| self.fp_fwd_of(v, table);
        let bounded_fin = self.bounded(V::Inst(id), 8).is_some();

        let mut out = match &inst.op {
            Op::Cast(Cast::SiToFp | Cast::UiToFp, _) => FpFwd {
                not_nan: true,
                finite: true,
                nonzero_bits: false,
                nonzero_exp: false,
                non_subnorm: true,
            },
            Op::Cast(Cast::Bitcast, x) => {
                if let Some((32, bits)) = self.int_k(*x) {
                    FpFwd::from_const_bits(bits as u32)
                } else if let V::Inst(xi) = *x
                    && let Op::Bin(Bin::And | Bin::Xor | Bin::Or, a, b) = self.insts[xi as usize].op
                {
                    let check_sign_tweak = |op_v: V, mask_v: V| -> Option<FpFwd> {
                        let (_, m) = self.int_k(mask_v)?;
                        let f_in = self.fp_unbitcast_to_f32(op_v)?;
                        let f = get(f_in);
                        match self.insts[xi as usize].op {
                            Op::Bin(Bin::And, _, _) if m == 0x7FFF_FFFF => Some(f),
                            Op::Bin(Bin::Xor | Bin::Or, _, _) if m == 0x8000_0000 => Some(f),
                            _ => None,
                        }
                    };
                    check_sign_tweak(a, b)
                        .or_else(|| check_sign_tweak(b, a))
                        .unwrap_or(FpFwd::UNKNOWN)
                } else {
                    FpFwd::UNKNOWN
                }
            }
            Op::Select(_, t, f) => get(*t).meet(get(*f)),
            Op::Phi(edges) => {
                let mut acc: Option<FpFwd> = None;
                for &(val, pred_b) in edges {
                    if !reached.get(pred_b).copied().unwrap_or(false) {
                        continue;
                    }
                    let elem = if let Some(bits) = self.fp_const_bits(val) {
                        FpFwd::from_const_bits(bits)
                    } else if let V::Inst(src_id) = val {
                        let Some(sf) = table[src_id as usize] else {
                            continue;
                        };
                        sf
                    } else {
                        return FpFwd::UNKNOWN;
                    };
                    acc = Some(match acc {
                        None => elem,
                        Some(cur) => cur.meet(elem),
                    });
                }
                acc.unwrap_or(FpFwd::UNKNOWN)
            }
            Op::Bin(Bin::Sub, a, b) if self.fp_const_bits(*a) == Some(0x8000_0000) => {
                // IEEE fneg (`-0.0 - x`) preserves finiteness, non-NaN, non-zero, non-subnormal.
                get(*b)
            }
            Op::Bin(Bin::Add, a, b) => {
                let (fa, fb) = (get(*a), get(*b));
                let pos_normal = |v: V| {
                    self.fp_const_bits(v)
                        .is_some_and(|bits| f32::from_bits(bits).is_normal() && f32::from_bits(bits) > 0.0)
                };
                if (pos_normal(*a) && self.fp_is_nonneg_finite(*b, table, 4))
                    || (pos_normal(*b) && self.fp_is_nonneg_finite(*a, table, 4))
                {
                    FpFwd {
                        not_nan: true,
                        finite: bounded_fin,
                        nonzero_bits: true,
                        nonzero_exp: true,
                        non_subnorm: true,
                    }
                } else {
                    FpFwd {
                        not_nan: fa.finite && fb.finite,
                        finite: bounded_fin,
                        nonzero_bits: false,
                        nonzero_exp: false,
                        non_subnorm: false,
                    }
                }
            }
            Op::Bin(Bin::Sub | Bin::Mul, a, b) => {
                let (fa, fb) = (get(*a), get(*b));
                FpFwd {
                    not_nan: fa.finite && fb.finite,
                    finite: bounded_fin,
                    nonzero_bits: false,
                    nonzero_exp: false,
                    non_subnorm: false,
                }
            }
            Op::Call(_, _) => match self.fp_dx_call(id) {
                // FAbs (6)
                Some((6, [x])) => get(*x),
                // Saturate (7): maps NaN -> +0.0, clamps to [0.0, 1.0].
                Some((7, [x])) => FpFwd {
                    not_nan: true,
                    finite: true,
                    nonzero_bits: false,
                    nonzero_exp: false,
                    non_subnorm: get(*x).non_subnorm,
                },
                // Cos (12), Sin (13), Frc (22)
                Some((12 | 13 | 22, [x])) => {
                    let fx = get(*x);
                    FpFwd {
                        not_nan: fx.finite,
                        finite: fx.finite,
                        nonzero_bits: false,
                        nonzero_exp: false,
                        non_subnorm: false,
                    }
                }
                // Exp (21)
                Some((21, [x])) => FpFwd {
                    not_nan: get(*x).finite,
                    finite: bounded_fin,
                    nonzero_bits: false,
                    nonzero_exp: false,
                    non_subnorm: false,
                },
                // Round_ne/ni/pi/z (26..=29): always integer-valued, Inf, or NaN (never subnormal).
                Some((26..=29, [x])) => {
                    let fx = get(*x);
                    FpFwd {
                        not_nan: fx.not_nan,
                        finite: fx.finite,
                        nonzero_bits: false,
                        nonzero_exp: false,
                        non_subnorm: true,
                    }
                }
                // FMax (35)
                Some((35, [a, b])) => {
                    let (fa, fb) = (get(*a), get(*b));
                    let k_pos_norm = [*a, *b].into_iter().any(|v| {
                        self.fp_const_bits(v)
                            .is_some_and(|bits| f32::from_bits(bits).is_normal() && f32::from_bits(bits) > 0.0)
                    });
                    FpFwd {
                        not_nan: fa.not_nan || fb.not_nan,
                        finite: fa.finite && fb.finite,
                        nonzero_bits: (fa.nonzero_bits && fb.nonzero_bits) || k_pos_norm,
                        nonzero_exp: (fa.nonzero_exp && fb.nonzero_exp) || k_pos_norm,
                        non_subnorm: (fa.non_subnorm && fb.non_subnorm) || k_pos_norm,
                    }
                }
                // FMin (36)
                Some((36, [a, b])) => {
                    let (fa, fb) = (get(*a), get(*b));
                    let k_neg_norm = [*a, *b].into_iter().any(|v| {
                        self.fp_const_bits(v)
                            .is_some_and(|bits| f32::from_bits(bits).is_normal() && f32::from_bits(bits) < 0.0)
                    });
                    FpFwd {
                        not_nan: fa.not_nan || fb.not_nan,
                        finite: fa.finite && fb.finite,
                        nonzero_bits: (fa.nonzero_bits && fb.nonzero_bits) || k_neg_norm,
                        nonzero_exp: (fa.nonzero_exp && fb.nonzero_exp) || k_neg_norm,
                        non_subnorm: (fa.non_subnorm && fb.non_subnorm) || k_neg_norm,
                    }
                }
                // FMad (46)
                Some((46, [a, b, c])) => {
                    let (fa, fb, fc) = (get(*a), get(*b), get(*c));
                    FpFwd {
                        not_nan: fa.finite && fb.finite && fc.finite,
                        finite: bounded_fin,
                        nonzero_bits: false,
                        nonzero_exp: false,
                        non_subnorm: false,
                    }
                }
                _ => FpFwd::UNKNOWN,
            },
            _ => FpFwd::UNKNOWN,
        };
        if bounded_fin {
            out.finite = true;
            out.not_nan = true;
        }
        out
    }

    fn compute_fp_fwd(&self, order: &[usize], reached: &[bool]) -> Vec<Option<FpFwd>> {
        let ni = self.insts.len();
        let mut table: Vec<Option<FpFwd>> = vec![None; ni];
        // Lattice height is 5 booleans, so 8 rounds always converges cleanly.
        for _ in 0..8 {
            let mut changed = false;
            for &b in order {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    if self.types.get(self.insts[id as usize].ty.0 as usize) != Some(&TypeDef::Float)
                    {
                        continue;
                    }
                    let mut next = self.transfer_fp_fwd(id, &table, reached);
                    if let Some(prev) = table[id as usize]
                        && matches!(self.insts[id as usize].op, Op::Phi(_))
                    {
                        next = prev.meet(next);
                    }
                    if table[id as usize] != Some(next) {
                        table[id as usize] = Some(next);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        table
    }

    /// Computes `observes[id] = true` iff some reachable path from `f32`
    /// instruction `id` can observe the sign bit of `±0.0`.
    ///
    /// Bitcasts that are used ONLY by matched `max_min` fixup patterns are
    /// treated as propagating from the fixup's result rather than as direct
    /// zero-sign observers, so chains of `v_max3_f32`/`v_min3_f32` simplify in
    /// a single pass.
    fn compute_observes_zero_sign(
        &self,
        reached: &[bool],
        fixups: &[Option<MaxMinFixup>],
    ) -> Vec<bool> {
        let ni = self.insts.len();
        // Count total reachable uses of every bitcast instruction so we know
        // which bitcasts belong exclusively to matched `max_min` fixups.
        let mut bitcast_total_uses = vec![0u32; ni];
        let mut bitcast_fixup_uses = vec![0u32; ni];
        let mut internal_fixup_bitcast = vec![false; ni];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v
                        && matches!(self.insts[src as usize].op, Op::Cast(Cast::Bitcast, _))
                    {
                        bitcast_total_uses[src as usize] =
                            bitcast_total_uses[src as usize].saturating_add(1);
                    }
                });
            }
        }
        // Mark the two bitcasts inside each matched `max_min` fixup if every
        // instruction reading them is part of that fixup (`or`, `and`, `select`
        // chain). Simpler & 100% sound: count uses inside `either`, `sign`, and
        // `mag`; if `fixup_uses == total_uses`, the bitcast has no outside use.
        for (id, fx) in fixups.iter().enumerate() {
            let Some(fx) = fx else { continue };
            let Op::Select(cond, t_val, _) = self.insts[id].op else {
                continue;
            };
            let mut count_in = |bc_opt: Option<u32>| {
                let Some(bc) = bc_opt else { return };
                let bcv = V::Inst(bc);
                let mut used = 0u32;
                if let Some(either) = self.match_abs_eq_zero(cond) {
                    if either == bcv {
                        // `and(bc, 0x7FFF_FFFF)` directly
                        used += 1;
                    } else if let V::Inst(ei) = either
                        && let Op::Bin(Bin::Or, x, y) = self.insts[ei as usize].op
                    {
                        if x == bcv {
                            used += 1;
                        }
                        if y == bcv {
                            used += 1;
                        }
                    }
                }
                if let V::Inst(ti) = t_val
                    && let Op::Cast(Cast::Bitcast, sv) = self.insts[ti as usize].op
                    && let V::Inst(si) = sv
                    && let Op::Bin(_, x, y) = self.insts[si as usize].op
                {
                    if x == bcv {
                        used += 1;
                    }
                    if y == bcv {
                        used += 1;
                    }
                }
                bitcast_fixup_uses[bc as usize] =
                    bitcast_fixup_uses[bc as usize].saturating_add(used);
            };
            count_in(fx.bitcast_a);
            if fx.bitcast_b != fx.bitcast_a {
                count_in(fx.bitcast_b);
            }
        }
        for id in 0..ni {
            if bitcast_total_uses[id] > 0 && bitcast_fixup_uses[id] == bitcast_total_uses[id] {
                internal_fixup_bitcast[id] = true;
            }
        }

        let mut observes = vec![false; ni];
        let mut is_propagator = vec![false; ni];
        let mut work = Vec::<u32>::new();
        let mark = |v: V, observes: &mut [bool], work: &mut Vec<u32>| {
            if let V::Inst(id) = v
                && self.types.get(self.insts[id as usize].ty.0 as usize) == Some(&TypeDef::Float)
                && !observes[id as usize]
            {
                observes[id as usize] = true;
                work.push(id);
            }
        };

        let is_non_nan_not_neg_zero = |bits: u32| -> bool {
            let f = f32::from_bits(bits);
            !f.is_nan() && bits != 0x8000_0000
        };
        let is_non_nan_not_pos_zero = |bits: u32| -> bool {
            let f = f32::from_bits(bits);
            !f.is_nan() && bits != 0
        };

        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                if internal_fixup_bitcast[i as usize] {
                    // Handled via the enclosing `max_min` fixup propagator.
                    continue;
                }
                if fixups[i as usize].is_some() {
                    is_propagator[i as usize] = true;
                    continue;
                }
                let inst = &self.insts[i as usize];
                let ty_f32 = self.types.get(inst.ty.0 as usize) == Some(&TypeDef::Float);
                match &inst.op {
                    Op::Cmp(p, _, _) if *p <= pred::TRUE => {
                        // IEEE float compares cannot distinguish +0.0 from -0.0.
                    }
                    Op::Cast(Cast::FpToSi | Cast::FpToUi, _) => {
                        // Both ±0.0 convert to integer 0.
                    }
                    Op::Bin(Bin::Add, a, b) if ty_f32 => {
                        // In RNE, `(±0.0) + k` is identical for any non-NaN `k != -0.0`.
                        let absorb_a = self.fp_const_bits(*b).is_some_and(is_non_nan_not_neg_zero);
                        let absorb_b = self.fp_const_bits(*a).is_some_and(is_non_nan_not_neg_zero);
                        if !absorb_a || !absorb_b {
                            is_propagator[i as usize] = true;
                        }
                    }
                    Op::Bin(Bin::Sub, a, b) if ty_f32 => {
                        let absorb_a = self.fp_const_bits(*b).is_some_and(is_non_nan_not_pos_zero);
                        let absorb_b = self.fp_const_bits(*a).is_some_and(is_non_nan_not_neg_zero);
                        if !absorb_a || !absorb_b {
                            is_propagator[i as usize] = true;
                        }
                    }
                    Op::Bin(Bin::Mul, _, _) if ty_f32 => {
                        is_propagator[i as usize] = true;
                    }
                    Op::Select(_, _, _) | Op::Phi(_) if ty_f32 => {
                        is_propagator[i as usize] = true;
                    }
                    Op::Call(_, _) => {
                        if let Some((code, args)) = self.fp_dx_call(i) {
                            match (code, args) {
                                // FAbs (6), Saturate (7), Cos (12), Exp (21), Log (23)
                                (6 | 7 | 12 | 21 | 23, [_]) => continue,
                                // FMax(x, k > 0): strictly positive result
                                (35, [a, b])
                                    if self
                                        .fp_const_bits(*a)
                                        .is_some_and(|bits| f32::from_bits(bits).is_finite() && f32::from_bits(bits) > 0.0)
                                        || self
                                            .fp_const_bits(*b)
                                            .is_some_and(|bits| f32::from_bits(bits).is_finite() && f32::from_bits(bits) > 0.0) =>
                                {
                                    continue;
                                }
                                // FMin(x, k < 0): strictly negative result
                                (36, [a, b])
                                    if self
                                        .fp_const_bits(*a)
                                        .is_some_and(|bits| f32::from_bits(bits).is_finite() && f32::from_bits(bits) < 0.0)
                                        || self
                                            .fp_const_bits(*b)
                                            .is_some_and(|bits| f32::from_bits(bits).is_finite() && f32::from_bits(bits) < 0.0) =>
                                {
                                    continue;
                                }
                                // Propagators: Sin (13), Frc (22), Sqrt (24), Round* (26..=29),
                                // FMax (35), FMin (36), FMad (46).
                                (13 | 22 | 24 | 26..=29, [_])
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
                        for_each_operand(&inst.op, |v| mark(v, &mut observes, &mut work));
                    }
                    _ => {
                        // Direct observers: Bitcast, fdiv (`Bin::SDiv`), FpTrunc, Store, etc.
                        for_each_operand(&inst.op, |v| mark(v, &mut observes, &mut work));
                    }
                }
            }
        }

        while let Some(u) = work.pop() {
            if !is_propagator[u as usize] {
                continue;
            }
            if let Some(fx) = fixups[u as usize] {
                mark(fx.raw, &mut observes, &mut work);
                mark(fx.a, &mut observes, &mut work);
                mark(fx.b, &mut observes, &mut work);
                continue;
            }
            match &self.insts[u as usize].op {
                Op::Bin(Bin::Add, a, b) => {
                    if !self.fp_const_bits(*b).is_some_and(is_non_nan_not_neg_zero) {
                        mark(*a, &mut observes, &mut work);
                    }
                    if !self.fp_const_bits(*a).is_some_and(is_non_nan_not_neg_zero) {
                        mark(*b, &mut observes, &mut work);
                    }
                }
                Op::Bin(Bin::Sub, a, b) => {
                    if !self.fp_const_bits(*b).is_some_and(is_non_nan_not_pos_zero) {
                        mark(*a, &mut observes, &mut work);
                    }
                    if !self.fp_const_bits(*a).is_some_and(is_non_nan_not_neg_zero) {
                        mark(*b, &mut observes, &mut work);
                    }
                }
                Op::Select(_, t, f) => {
                    mark(*t, &mut observes, &mut work);
                    mark(*f, &mut observes, &mut work);
                }
                op => {
                    for_each_operand(op, |v| mark(v, &mut observes, &mut work));
                }
            }
        }
        observes
    }

    /// Bit-exact forward + backward f32 clean-up pass.
    /// Returns the number of instructions simplified (0 when unchanged).
    pub(super) fn simplify_fp_clean(&mut self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let tree = self.dominator_tree();
        let reached = self.reached();
        let ni = self.insts.len();

        let fwd = self.compute_fp_fwd(&tree.order, &reached);
        let mut fixups: Vec<Option<MaxMinFixup>> = vec![None; ni];
        for &b in &tree.order {
            for &id in &self.blocks[b].body {
                fixups[id as usize] = self.match_max_min_fixup(id);
            }
        }
        let observes_zs = self.compute_observes_zero_sign(&reached, &fixups);

        let mut repl: Vec<Option<V>> = vec![None; ni];
        // Pending `med3` clamp replacements: `(block, orig_inst_id, Med3Clamp)`.
        let mut med3_clamps: Vec<(usize, u32, Med3Clamp)> = Vec::new();
        let mut simplified = 0usize;

        for &b in &tree.order {
            let body = self.blocks[b].body.clone();
            for id in body {
                // 1. `max_min` signed-zero fixup elision.
                if let Some(fx) = fixups[id as usize] {
                    let fa = self.fp_fwd_of(fx.a, &fwd);
                    let fb = self.fp_fwd_of(fx.b, &fwd);
                    if fa.nonzero_bits || fb.nonzero_bits || !observes_zs[id as usize] {
                        repl[id as usize] = Some(fx.raw);
                        simplified += 1;
                        continue;
                    }
                }

                // 2. `ftz(f)` denormal scrub elision when `f` is provably non-subnormal.
                if let Some((raw_x, f_src)) = self.match_ftz_select(id)
                    && self.fp_fwd_of(f_src, &fwd).non_subnorm
                {
                    repl[id as usize] = Some(raw_x);
                    simplified += 1;
                    continue;
                }

                // 3. `is_nan_f32(f)` -> `false` when `f` is provably not NaN.
                if let Some(x) = self.match_is_nan_cmp(id)
                    && let Some(f_src) = self.fp_unbitcast_to_f32(x)
                    && self.fp_fwd_of(f_src, &fwd).not_nan
                {
                    repl[id as usize] = Some(self.bool(false));
                    simplified += 1;
                    continue;
                }

                // 4. `is_zero_exp(f)` -> `false` when `f` has provably non-zero exponent.
                if let Some(x) = self.match_exp_eq_zero(V::Inst(id))
                    && let Some(f_src) = self.fp_unbitcast_to_f32(x)
                    && self.fp_fwd_of(f_src, &fwd).nonzero_exp
                {
                    repl[id as usize] = Some(self.bool(false));
                    simplified += 1;
                    continue;
                }

                // 5. `med3(x, lo_const, hi_const)` -> `FMin(FMax(x, lo), hi)`
                //    when both constants are non-zero OR zero-sign is unobserved.
                if let Some(mc) = self.match_med3_const_clamp(id)
                    && ((mc.lo_f != 0.0 && mc.hi_f != 0.0) || !observes_zs[id as usize])
                {
                    med3_clamps.push((b, id, mc));
                    continue;
                }

                // 6. `legacy_mul` relaxation when inputs are provably finite +
                //    non-subnormal and zero-sign is unobserved.
                if let Some((fmul_v, a, b, ga, gb)) = self.match_fp_legacy_mul(id)
                    && !observes_zs[id as usize]
                {
                    let (fa, fb) = (self.fp_fwd_of(a, &fwd), self.fp_fwd_of(b, &fwd));
                    let a_safe = !ga || (fb.finite && fa.non_subnorm);
                    let b_safe = !gb || (fa.finite && fb.non_subnorm);
                    if a_safe && b_safe {
                        repl[id as usize] = Some(fmul_v);
                        simplified += 1;
                    }
                }
            }
        }

        // Materialize `med3` clamp replacements (`FMax(var, lo)` + `FMin(..., hi)`).
        if !med3_clamps.is_empty() {
            let f32_ty = self.float();
            let op_max = self.i32(35);
            let op_min = self.i32(36);
            let mut inserted_by_block: Vec<Vec<(u32, u32, u32)>> = vec![Vec::new(); self.blocks.len()];
            for (b, orig_id, mc) in med3_clamps {
                let raised_id = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: f32_ty,
                    op: Op::Call(mc.binary_fn, vec![op_max, mc.var, mc.lo_val]),
                });
                let clamped_id = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: f32_ty,
                    op: Op::Call(mc.binary_fn, vec![op_min, V::Inst(raised_id), mc.hi_val]),
                });
                repl.resize(self.insts.len(), None);
                repl[orig_id as usize] = Some(V::Inst(clamped_id));
                inserted_by_block[b].push((orig_id, raised_id, clamped_id));
                simplified += 1;
            }
            for (b, inserts) in inserted_by_block.into_iter().enumerate() {
                if inserts.is_empty() {
                    continue;
                }
                let old_body = std::mem::take(&mut self.blocks[b].body);
                let mut new_body = Vec::with_capacity(old_body.len() + inserts.len() * 2);
                for id in old_body {
                    if let Some(&(_, raised_id, clamped_id)) =
                        inserts.iter().find(|&&(orig, _, _)| orig == id)
                    {
                        new_body.push(raised_id);
                        new_body.push(clamped_id);
                    } else {
                        new_body.push(id);
                    }
                }
                self.blocks[b].body = new_body;
            }
        }

        if simplified == 0 {
            return 0;
        }

        // Rewrite all uses and drop replaced instructions.
        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            for &id in &self.blocks[b].phis {
                map_operands(&mut self.insts[id as usize].op, |v| resolve(&repl, v));
            }
            self.blocks[b].body.retain(|&id| repl[id as usize].is_none());
            for &id in &self.blocks[b].body {
                map_operands(&mut self.insts[id as usize].op, |v| resolve(&repl, v));
            }
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                self.blocks[b].term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }

        simplified
    }

    /// Records per-shader fp-clean stats once per shader optimization run.
    pub(super) fn note_fp_clean_run(saved: usize) {
        if saved > 0 {
            FP_CLEAN_SHADERS.fetch_add(1, Ordering::Relaxed);
            FP_CLEAN_SIMPLIFIED.fetch_add(saved as u64, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::opt::{DEFAULT, FP_CLEAN};
    use crate::emit::bitcode::{Attr, Module, Term};
    use crate::emit::shader::Shader;

    fn emit_max_min(s: &mut Shader, b: usize, is_max: bool, a: V, bv: V) -> V {
        let r = s.op(
            b,
            "binary.f32",
            Attr::ReadNone,
            s.t.f32,
            if is_max { 35 } else { 36 },
            &[a, bv],
        );
        let ia = s.m.cast(b, Cast::Bitcast, a, s.t.i32);
        let ib = s.m.cast(b, Cast::Bitcast, bv, s.t.i32);
        let either = s.m.bin(b, Bin::Or, ia, ib);
        let k_abs = s.m.i32(0x7FFF_FFFF);
        let k_zero = s.m.i32(0);
        let mag = s.m.bin(b, Bin::And, either, k_abs);
        let zeros = s.m.cmp(b, pred::EQ, mag, k_zero);
        let sign = s.m.bin(b, if is_max { Bin::And } else { Bin::Or }, ia, ib);
        let signed = s.m.cast(b, Cast::Bitcast, sign, s.t.f32);
        s.m.select(b, zeros, signed, r)
    }

    fn emit_ftz(s: &mut Shader, b: usize, f: V) -> V {
        let x = s.m.cast(b, Cast::Bitcast, f, s.t.i32);
        let k_exp = s.m.i32(0x7F80_0000);
        let k_zero = s.m.i32(0);
        let k_sign = s.m.i32(0x8000_0000);
        let e = s.m.bin(b, Bin::And, x, k_exp);
        let den = s.m.cmp(b, pred::EQ, e, k_zero);
        let sign = s.m.bin(b, Bin::And, x, k_sign);
        let r = s.m.select(b, den, sign, x);
        s.m.cast(b, Cast::Bitcast, r, s.t.f32)
    }

    fn emit_is_nan(s: &mut Shader, b: usize, f: V) -> V {
        let bits = s.m.cast(b, Cast::Bitcast, f, s.t.i32);
        let k_abs = s.m.i32(0x7FFF_FFFF);
        let k_inf = s.m.i32(0x7F80_0000);
        let abs = s.m.bin(b, Bin::And, bits, k_abs);
        s.m.cmp(b, pred::IUGT, abs, k_inf)
    }

    fn emit_med3(s: &mut Shader, b: usize, a: V, bv: V, c: V) -> V {
        let lo = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 36, &[a, bv]);
        let hi = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 35, &[a, bv]);
        let t = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 36, &[hi, c]);
        let median = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 35, &[lo, t]);
        let least = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 36, &[lo, c]);
        let na = emit_is_nan(s, b, a);
        let nb = emit_is_nan(s, b, bv);
        let nc = emit_is_nan(s, b, c);
        let nab = s.m.bin(b, Bin::Or, na, nb);
        let nan = s.m.bin(b, Bin::Or, nab, nc);
        s.m.select(b, nan, least, median)
    }

    fn count_selects(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Select(..)))
            .count()
    }

    fn total_body_insts(m: &Module) -> usize {
        m.blocks.iter().map(|blk| blk.body.len()).sum()
    }

    #[test]
    fn elides_max_min_zero_sign_fixup_when_unobserved_or_nonzero_and_preserves_when_observed() {
        let build = |use_kind: &str| {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(0);
            let uav = s.root_uav_handle(0);
            let iu = s.m.undef(s.t.i32);
            let mask = s.m.i8(1);
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k0, iu, mask, k4]);
            let x = s.m.extract(b, r, 0);
            let f0 = s.m.f32(0);
            let f1 = s.m.f32(1.0f32.to_bits());
            let y = match use_kind {
                "nonzero_const" => {
                    // `max(x, 1.0)` stored raw -> `1.0` is non-zero, so fixup is dead even with bitcast store!
                    let m = emit_max_min(&mut s, b, true, x, f1);
                    s.m.cast(b, Cast::Bitcast, m, s.t.i32)
                }
                "unobserved_zero" => {
                    // `saturate(max(x, 0.0))`: saturate absorbs zero-sign -> fixup elided!
                    let m = emit_max_min(&mut s, b, true, x, f0);
                    let sat = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 7, &[m]);
                    s.m.cast(b, Cast::Bitcast, sat, s.t.i32)
                }
                "chained_max3_unobserved" => {
                    // `max(max(x, 0.0), 0.0) + 1.0`: `+ 1.0` absorbs zero-sign -> BOTH fixups elided!
                    let m1 = emit_max_min(&mut s, b, true, x, f0);
                    let m2 = emit_max_min(&mut s, b, true, m1, f0);
                    let added = s.m.bin(b, Bin::Add, m2, f1);
                    s.m.cast(b, Cast::Bitcast, added, s.t.i32)
                }
                "observed_zero" => {
                    // `max(x, 0.0)` directly bitcast & stored -> zero-sign IS observed, MUST keep fixup!
                    let m = emit_max_min(&mut s, b, true, x, f0);
                    s.m.cast(b, Cast::Bitcast, m, s.t.i32)
                }
                _ => unreachable!(),
            };
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k0, iu, y, iu, iu, iu, mask, k4]);
            s.m.terminate(b, Term::Ret);
            s.m
        };

        for kind in ["nonzero_const", "unobserved_zero", "chained_max3_unobserved"] {
            let mut base = build(kind);
            base.optimise(DEFAULT);
            let base_sel = count_selects(&base);
            assert!(base_sel >= 1, "{kind}: baseline must have fixup select");

            let mut opt = build(kind);
            opt.optimise(DEFAULT | FP_CLEAN);
            assert_eq!(count_selects(&opt), 0, "{kind}: FP_CLEAN must elide fixup select");
            assert!(
                total_body_insts(&opt) < total_body_insts(&base),
                "{kind}: FP_CLEAN must shrink instruction count"
            );
        }

        let mut obs = build("observed_zero");
        obs.optimise(DEFAULT | FP_CLEAN);
        assert_eq!(
            count_selects(&obs),
            1,
            "observed max(x, 0.0) must keep zero-sign fixup"
        );
    }

    #[test]
    fn elides_ftz_on_clean_f32_and_preserves_on_raw_load() {
        let build = |clean: bool| {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(0);
            let uav = s.root_uav_handle(0);
            let iu = s.m.undef(s.t.i32);
            let mask = s.m.i8(1);
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k0, iu, mask, k4]);
            let raw = s.m.extract(b, r, 0);
            let x = if clean {
                let iv = s.m.cast(b, Cast::Bitcast, raw, s.t.i32);
                s.m.cast(b, Cast::SiToFp, iv, s.t.f32) // guaranteed non-subnormal!
            } else {
                raw // loaded float could be a subnormal!
            };
            let flushed = emit_ftz(&mut s, b, x);
            let out = s.m.cast(b, Cast::Bitcast, flushed, s.t.i32);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k0, iu, out, iu, iu, iu, mask, k4]);
            s.m.terminate(b, Term::Ret);
            s.m
        };

        let mut clean_opt = build(true);
        clean_opt.optimise(DEFAULT | FP_CLEAN);
        assert_eq!(count_selects(&clean_opt), 0, "ftz on sitofp must be elided");

        let mut raw_opt = build(false);
        raw_opt.optimise(DEFAULT | FP_CLEAN);
        assert_eq!(count_selects(&raw_opt), 1, "ftz on raw loaded f32 must be preserved");
    }

    #[test]
    fn collapses_med3_const_clamp_and_respects_zero_sign_observation() {
        let build = |lo: f32, hi: f32, observe_zero: bool| {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(0);
            let uav = s.root_uav_handle(0);
            let iu = s.m.undef(s.t.i32);
            let mask = s.m.i8(1);
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k0, iu, mask, k4]);
            let x = s.m.extract(b, r, 0);
            let flo = s.m.f32(lo.to_bits());
            let fhi = s.m.f32(hi.to_bits());
            let m = emit_med3(&mut s, b, x, flo, fhi);
            let out = if observe_zero {
                s.m.cast(b, Cast::Bitcast, m, s.t.i32)
            } else {
                let half = s.m.f32(0.5f32.to_bits());
                let cmp = s.m.cmp(b, pred::OGT, m, half);
                s.m.cast(b, Cast::ZExt, cmp, s.t.i32)
            };
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k0, iu, out, iu, iu, iu, mask, k4]);
            s.m.terminate(b, Term::Ret);
            s.m
        };

        // `med3(x, 0.0, 1.0)` when zero-sign is unobserved -> collapses to 2-op FMax/FMin!
        let mut base = build(0.0, 1.0, false);
        base.optimise(DEFAULT);
        let mut opt = build(0.0, 1.0, false);
        opt.optimise(DEFAULT | FP_CLEAN);
        assert_eq!(count_selects(&opt), 0);
        assert!(total_body_insts(&opt) + 5 <= total_body_insts(&base));

        // `med3(x, 0.1, 1.0)` even when zero-sign IS observed -> both bounds non-zero, collapses!
        let mut nz_opt = build(0.1, 1.0, true);
        nz_opt.optimise(DEFAULT | FP_CLEAN);
        assert_eq!(count_selects(&nz_opt), 0);

        // `med3(x, 0.0, 1.0)` when zero-sign IS observed -> must keep NaN/zero guard!
        let mut z_obs = build(0.0, 1.0, true);
        z_obs.optimise(DEFAULT | FP_CLEAN);
        assert_eq!(count_selects(&z_obs), 1);
    }

    #[test]
    fn fp_clean_is_idempotent() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let iu = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k0, iu, mask, k4]);
        let x = s.m.extract(b, r, 0);
        let f0 = s.m.f32(0);
        let m = emit_max_min(&mut s, b, true, x, f0);
        let sat = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 7, &[m]);
        let out = s.m.cast(b, Cast::Bitcast, sat, s.t.i32);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k0, iu, out, iu, iu, iu, mask, k4]);
        s.m.terminate(b, Term::Ret);

        s.m.optimise(DEFAULT | FP_CLEAN);
        let first = s.m.write();
        s.m.optimise(DEFAULT | FP_CLEAN);
        let second = s.m.write();
        assert_eq!(first, second);
    }
}
