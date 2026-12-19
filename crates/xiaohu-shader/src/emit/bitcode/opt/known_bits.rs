//! Bit-exact integer known-bits and unsigned-range simplification pass
//! (`KNOWN_BITS`, opt-in via `XIAOHU_SHADER_KNOWN_BITS=1` /
//! `VICTORY_SHADER_KNOWN_BITS=1`, default OFF).
//!
//! Computes a sound forward post-fixpoint `(zero, one, umax)` over every
//! reachable integer SSA value (`width <= 32`) and applies exact algebraic and
//! range simplifications without altering any output bit for any input:
//! - Exact constant replacement when every bit of an integer value is known.
//! - Redundant `And`/`Or` mask elision (e.g. `off & 31` when `off <= 31`,
//!   `addr & !3` on 4-byte aligned offsets, redundant sub-masks).
//! - Redundant buffer-offset and heap-index `UMin(x, cap)` clamp elision when
//!   `umax(x) <= cap` (and `UMax(a, b)` when ordered).
//! - Redundant `shifted` wrap-guard elision (`UMax(off + shift, off)` and
//!   `icmp ult (off + shift), shift`) when `umax(off) + umax(shift) <= u32::MAX`.
//! - Exact folding of integer comparisons (`icmp eq/ne/ult/ule/ugt/uge/slt/sle/
//!   sgt/sge`) decided by known bits or bounds (e.g. 2-byte-aligned narrow
//!   buffer `within == 3` straddle checks and aligned `cbuffer_dword` lane
//!   selectors).

use std::sync::atomic::{AtomicU64, Ordering};

use super::super::{Bin, Cast, Module, Op, Term, TypeDef, V, pred, successors};
use super::{FuncInfo, map_operands, resolve};

static KNOWN_BITS_SHADERS: AtomicU64 = AtomicU64::new(0);
static KNOWN_BITS_SIMPLIFIED: AtomicU64 = AtomicU64::new(0);

/// Returns `(shaders_changed, instructions_simplified)` recorded by
/// [`Module::simplify_known_bits`] in this process.
pub fn known_bits_stats() -> (u64, u64) {
    (
        KNOWN_BITS_SHADERS.load(Ordering::Relaxed),
        KNOWN_BITS_SIMPLIFIED.load(Ordering::Relaxed),
    )
}

#[inline]
fn width_mask(width: u32) -> u32 {
    if width >= 32 {
        u32::MAX
    } else if width == 0 {
        0
    } else {
        (1u32 << width) - 1
    }
}

#[inline]
fn high_zero_bits_from_umax(umax: u32) -> u32 {
    if umax == 0 {
        u32::MAX
    } else {
        let used_bits = 32 - umax.leading_zeros();
        if used_bits >= 32 {
            0
        } else {
            !0u32 << used_bits
        }
    }
}

#[inline]
fn sign_extend_u32(val: u32, width: u32) -> i32 {
    if width >= 32 {
        val as i32
    } else {
        let shift = 32 - width;
        ((val << shift) as i32) >> shift
    }
}

/// Sound bit-level and unsigned-upper-bound abstraction for an integer of
/// `width <= 32` bits (zero-extended in the low `width` bits of a `u32`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct IntInfo {
    /// Bit `k` is 1 iff bit `k` is provably `0` (bits `>= width` are always 1).
    zero: u32,
    /// Bit `k` is 1 iff bit `k` is provably `1` (disjoint from `zero`).
    one: u32,
    /// Provable unsigned upper bound (`always <= !zero`).
    umax: u32,
}

impl IntInfo {
    #[inline]
    fn unknown(width: u32) -> Self {
        let m = width_mask(width);
        Self {
            zero: !m,
            one: 0,
            umax: m,
        }
    }

    #[inline]
    fn exact(val: u32, width: u32) -> Self {
        let m = width_mask(width);
        let v = val & m;
        Self {
            zero: !v,
            one: v,
            umax: v,
        }
    }

    #[inline]
    fn normalize(self, width: u32) -> Self {
        let m = width_mask(width);
        let one = self.one & m;
        let mut zero = self.zero | !m;
        if (zero & one) != 0 {
            return Self::unknown(width);
        }
        let umax = self.umax.min(!zero & m);
        zero |= high_zero_bits_from_umax(umax);
        if (zero & one) != 0 || umax < one {
            return Self::unknown(width);
        }
        Self { zero, one, umax }
    }

    #[inline]
    fn meet(self, other: Self, width: u32) -> Self {
        Self {
            zero: self.zero & other.zero,
            one: self.one & other.one,
            umax: self.umax.max(other.umax),
        }
        .normalize(width)
    }

    #[inline]
    fn exact_val(self) -> Option<u32> {
        ((self.zero | self.one) == u32::MAX).then_some(self.one)
    }

    #[inline]
    fn signed_bounds(self, width: u32) -> (i32, i32) {
        let m = width_mask(width);
        let sign_bit = 1u32 << (width - 1);
        if (self.zero & sign_bit) != 0 {
            // Provably non-negative.
            (self.one as i32, self.umax as i32)
        } else if (self.one & sign_bit) != 0 {
            // Provably negative.
            let lo = sign_extend_u32(self.one, width);
            let hi = sign_extend_u32((!self.zero) & m, width).min(sign_extend_u32(self.umax, width));
            (lo, hi)
        } else {
            // Sign bit unknown: smallest has sign=1 and unknown bits=0;
            // largest has sign=0 and unknown bits=1.
            let lo = sign_extend_u32((self.one | sign_bit) & m, width);
            let hi_u = (!self.zero) & (sign_bit - 1);
            let hi = hi_u.min(self.umax) as i32;
            (lo, hi)
        }
    }
}

/// Exact bit-level addition transfer (`a + b` mod `2^width`).
fn transfer_add(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    let m = width_mask(width);
    let a_min = a.one & m;
    let a_max = (!a.zero) & m;
    let b_min = b.one & m;
    let b_max = (!b.zero) & m;

    let sum_min = a_min.wrapping_add(b_min) & m;
    let sum_max = a_max.wrapping_add(b_max) & m;
    let carry_min = (sum_min ^ a_min ^ b_min) & m;
    let carry_max = (sum_max ^ a_max ^ b_max) & m;
    let known_carry = !(carry_min ^ carry_max);
    let known_in = (a.zero | a.one) & (b.zero | b.one);
    let known = known_carry & known_in & m;

    let zero = (known & !sum_min) | !m;
    let one = known & sum_min;
    let umax = {
        let sum = u64::from(a.umax) + u64::from(b.umax);
        if sum <= u64::from(m) {
            sum as u32
        } else {
            !zero & m
        }
    };
    IntInfo { zero, one, umax }.normalize(width)
}

/// Exact bit-level subtraction transfer (`a - b = a + !b + 1` mod `2^width`).
fn transfer_sub(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    let m = width_mask(width);
    let a_min = a.one & m;
    let a_max = (!a.zero) & m;
    let nb_min = b.zero & m;
    let nb_max = (!b.one) & m;

    let sum_min = a_min.wrapping_add(nb_min).wrapping_add(1) & m;
    let sum_max = a_max.wrapping_add(nb_max).wrapping_add(1) & m;
    let carry_min = (sum_min ^ a_min ^ nb_min) & m;
    let carry_max = (sum_max ^ a_max ^ nb_max) & m;
    let known_carry = !(carry_min ^ carry_max);
    let known_in = (a.zero | a.one) & (b.zero | b.one);
    let known = known_carry & known_in & m;

    let zero = (known & !sum_min) | !m;
    let one = known & sum_min;
    let umax = if b.umax <= a.one {
        // Guaranteed non-borrowing subtraction: `a - b <= a_max - b_min`.
        a.umax.saturating_sub(b.one)
    } else {
        !zero & m
    };
    IntInfo { zero, one, umax }.normalize(width)
}

fn transfer_and(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    IntInfo {
        zero: a.zero | b.zero,
        one: a.one & b.one,
        umax: a.umax.min(b.umax),
    }
    .normalize(width)
}

fn transfer_or(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    let m = width_mask(width);
    let zero = a.zero & b.zero;
    let one = a.one | b.one;
    let disjoint = ((!a.zero) & (!b.zero) & m) == 0;
    let umax = if disjoint {
        a.umax.saturating_add(b.umax).min(m)
    } else {
        !zero & m
    };
    IntInfo { zero, one, umax }.normalize(width)
}

fn transfer_xor(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    let m = width_mask(width);
    let zero = (a.zero & b.zero) | (a.one & b.one);
    let one = (a.one & b.zero) | (a.zero & b.one);
    IntInfo {
        zero,
        one,
        umax: !zero & m,
    }
    .normalize(width)
}

fn transfer_shl(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    let m = width_mask(width);
    let Some(s) = b.exact_val() else {
        return IntInfo::unknown(width);
    };
    if s >= width {
        return IntInfo::unknown(width);
    }
    let zero = ((a.zero << s) | width_mask(s)) | !m;
    let one = (a.one << s) & m;
    let shifted_max = u64::from(a.umax) << s;
    let umax = if shifted_max <= u64::from(m) {
        shifted_max as u32
    } else {
        !zero & m
    };
    IntInfo { zero, one, umax }.normalize(width)
}

fn transfer_lshr(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    let m = width_mask(width);
    if let Some(s) = b.exact_val() {
        if s >= width {
            return IntInfo::unknown(width);
        }
        let hi_zeros = !width_mask(width - s);
        let zero = ((a.zero & m) >> s) | hi_zeros;
        let one = (a.one & m) >> s;
        let umax = a.umax >> s;
        return IntInfo { zero, one, umax }.normalize(width);
    }
    if b.umax < width {
        return IntInfo {
            zero: high_zero_bits_from_umax(a.umax) | !m,
            one: 0,
            umax: a.umax,
        }
        .normalize(width);
    }
    IntInfo::unknown(width)
}

fn transfer_ashr(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    let m = width_mask(width);
    let Some(s) = b.exact_val() else {
        return IntInfo::unknown(width);
    };
    if s >= width {
        return IntInfo::unknown(width);
    }
    let sign_bit = 1u32 << (width - 1);
    if (a.zero & sign_bit) != 0 {
        return transfer_lshr(a, b, width);
    }
    let hi_fill = (!width_mask(width - s)) & m;
    let mut zero = ((a.zero & m) >> s) | !m;
    let mut one = (a.one & m) >> s;
    if (a.one & sign_bit) != 0 {
        one |= hi_fill;
    } else {
        zero &= !hi_fill;
    }
    IntInfo {
        zero,
        one,
        umax: !zero & m,
    }
    .normalize(width)
}

fn transfer_mul(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    let m = width_mask(width);
    if let (Some(x), Some(y)) = (a.exact_val(), b.exact_val()) {
        return IntInfo::exact(x.wrapping_mul(y), width);
    }
    let tz = a.zero.trailing_ones().saturating_add(b.zero.trailing_ones()).min(width);
    let zero = width_mask(tz) | !m;
    let prod = u64::from(a.umax) * u64::from(b.umax);
    let umax = if prod <= u64::from(m) {
        prod as u32
    } else {
        !zero & m
    };
    IntInfo {
        zero,
        one: 0,
        umax,
    }
    .normalize(width)
}

fn transfer_udiv(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    if let Some(d) = b.exact_val()
        && d > 0
    {
        let umax = a.umax / d;
        return IntInfo {
            zero: high_zero_bits_from_umax(umax) | !width_mask(width),
            one: 0,
            umax,
        }
        .normalize(width);
    }
    IntInfo::unknown(width)
}

fn transfer_urem(a: IntInfo, b: IntInfo, width: u32) -> IntInfo {
    if let Some(d) = b.exact_val()
        && d > 0
    {
        let umax = a.umax.min(d - 1);
        return IntInfo {
            zero: high_zero_bits_from_umax(umax) | !width_mask(width),
            one: 0,
            umax,
        }
        .normalize(width);
    }
    IntInfo::unknown(width)
}

/// Evaluates an integer comparison `p(a, b)` when known bits or bounds force a
/// single boolean result across every possible input value.
fn eval_known_icmp(p: u8, a: IntInfo, b: IntInfo, width: u32) -> Option<bool> {
    if !(pred::EQ..=pred::SLE).contains(&p) || width == 0 || width > 32 {
        return None;
    }
    let m = width_mask(width);
    if let (Some(x), Some(y)) = (a.exact_val(), b.exact_val()) {
        let (sx, sy) = (sign_extend_u32(x, width), sign_extend_u32(y, width));
        return Some(match p {
            pred::EQ => x == y,
            pred::NE => x != y,
            pred::IUGT => x > y,
            pred::IUGE => x >= y,
            pred::IULT => x < y,
            pred::IULE => x <= y,
            pred::SGT => sx > sy,
            pred::SGE => sx >= sy,
            pred::SLT => sx < sy,
            pred::SLE => sx <= sy,
            _ => return None,
        });
    }
    let a_min = a.one & m;
    let a_max = a.umax & m;
    let b_min = b.one & m;
    let b_max = b.umax & m;
    let disjoint = (((a.zero & b.one) | (a.one & b.zero)) & m) != 0
        || a_max < b_min
        || b_max < a_min;
    match p {
        pred::EQ => disjoint.then_some(false),
        pred::NE => disjoint.then_some(true),
        pred::IULT => {
            if a_max < b_min {
                Some(true)
            } else if a_min >= b_max {
                Some(false)
            } else {
                None
            }
        }
        pred::IULE => {
            if a_max <= b_min {
                Some(true)
            } else if a_min > b_max {
                Some(false)
            } else {
                None
            }
        }
        pred::IUGT => {
            if a_min > b_max {
                Some(true)
            } else if a_max <= b_min {
                Some(false)
            } else {
                None
            }
        }
        pred::IUGE => {
            if a_min >= b_max {
                Some(true)
            } else if a_max < b_min {
                Some(false)
            } else {
                None
            }
        }
        pred::SLT | pred::SLE | pred::SGT | pred::SGE => {
            let (as_min, as_max) = a.signed_bounds(width);
            let (bs_min, bs_max) = b.signed_bounds(width);
            match p {
                pred::SLT => {
                    if as_max < bs_min {
                        Some(true)
                    } else if as_min >= bs_max {
                        Some(false)
                    } else {
                        None
                    }
                }
                pred::SLE => {
                    if as_max <= bs_min {
                        Some(true)
                    } else if as_min > bs_max {
                        Some(false)
                    } else {
                        None
                    }
                }
                pred::SGT => {
                    if as_min > bs_max {
                        Some(true)
                    } else if as_max <= bs_min {
                        Some(false)
                    } else {
                        None
                    }
                }
                pred::SGE => {
                    if as_min >= bs_max {
                        Some(true)
                    } else if as_max < bs_min {
                        Some(false)
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

impl Module {
    fn int_width_of_val(&self, v: V) -> Option<u32> {
        match self.types[self.type_of(v).0 as usize] {
            TypeDef::Int(w) if (1..=32).contains(&w) => Some(w),
            _ => None,
        }
    }

    fn val_int_info(&self, v: V, table: &[Option<IntInfo>]) -> Option<(u32, IntInfo)> {
        let w = self.int_width_of_val(v)?;
        if let Some((bits, k)) = self.int_k(v)
            && bits == w
        {
            return Some((w, IntInfo::exact(k as u32, w)));
        }
        match v {
            V::Inst(id) => Some((w, table[id as usize].unwrap_or_else(|| IntInfo::unknown(w)))),
            _ => Some((w, IntInfo::unknown(w))),
        }
    }

    fn match_sub_self_and_const(&self, a: V, b: V) -> Option<u32> {
        let V::Inst(bi) = b else { return None };
        let Op::Bin(Bin::And, x, y) = self.insts[bi as usize].op else {
            return None;
        };
        if x == a {
            self.int_k(y).map(|(_, k)| k as u32)
        } else if y == a {
            self.int_k(x).map(|(_, k)| k as u32)
        } else {
            None
        }
    }

    fn transfer_inst_int_info(
        &self,
        id: u32,
        w: u32,
        table: &[Option<IntInfo>],
        reached: &[bool],
    ) -> IntInfo {
        let inst = &self.insts[id as usize];
        let get = |v: V| -> IntInfo {
            self.val_int_info(v, table)
                .map_or_else(|| IntInfo::unknown(w), |(_, i)| i)
        };
        match &inst.op {
            Op::Bin(op, a, b) => {
                let (ia, ib) = (get(*a), get(*b));
                match op {
                    Bin::And => transfer_and(ia, ib, w),
                    Bin::Or => transfer_or(ia, ib, w),
                    Bin::Xor => transfer_xor(ia, ib, w),
                    Bin::Shl => transfer_shl(ia, ib, w),
                    Bin::LShr => transfer_lshr(ia, ib, w),
                    Bin::AShr => transfer_ashr(ia, ib, w),
                    Bin::Add => transfer_add(ia, ib, w),
                    Bin::Sub => {
                        if let Some(mask) = self.match_sub_self_and_const(*a, *b) {
                            // `x - (x & mask) == x & !mask` bit-exactly for all `x`.
                            transfer_and(ia, IntInfo::exact(!mask, w), w)
                        } else {
                            transfer_sub(ia, ib, w)
                        }
                    }
                    Bin::Mul => transfer_mul(ia, ib, w),
                    Bin::UDiv => transfer_udiv(ia, ib, w),
                    Bin::URem => transfer_urem(ia, ib, w),
                    Bin::SDiv => IntInfo::unknown(w),
                }
            }
            Op::Cast(op, x) => {
                let Some((sw, ix)) = self.val_int_info(*x, table) else {
                    return IntInfo::unknown(w);
                };
                match op {
                    Cast::ZExt if sw <= w => ix.normalize(w),
                    Cast::Trunc => IntInfo {
                        zero: ix.zero | !width_mask(w),
                        one: ix.one & width_mask(w),
                        umax: ix.umax.min(width_mask(w)),
                    }
                    .normalize(w),
                    Cast::SExt if sw < w => {
                        let sign = 1u32 << (sw - 1);
                        let ext_mask = width_mask(w) & !width_mask(sw);
                        if (ix.zero & sign) != 0 {
                            ix.normalize(w)
                        } else if (ix.one & sign) != 0 {
                            IntInfo {
                                zero: (ix.zero & width_mask(sw)) | !width_mask(w),
                                one: ix.one | ext_mask,
                                umax: !((ix.zero & width_mask(sw)) | !width_mask(w)),
                            }
                            .normalize(w)
                        } else {
                            IntInfo {
                                zero: (ix.zero & width_mask(sw)) | !width_mask(w),
                                one: ix.one & width_mask(sw),
                                umax: width_mask(w),
                            }
                            .normalize(w)
                        }
                    }
                    _ => IntInfo::unknown(w),
                }
            }
            Op::Cmp(p, a, b) if w == 1 && (pred::EQ..=pred::SLE).contains(p) => {
                if let (Some((aw, ia)), Some((bw, ib))) =
                    (self.val_int_info(*a, table), self.val_int_info(*b, table))
                    && aw == bw
                    && let Some(res) = eval_known_icmp(*p, ia, ib, aw)
                {
                    IntInfo::exact(u32::from(res), 1)
                } else {
                    IntInfo::unknown(1)
                }
            }
            Op::Select(c, t, f) => {
                if let Some((_, ic)) = self.val_int_info(*c, table)
                    && let Some(cv) = ic.exact_val()
                {
                    return if cv != 0 { get(*t) } else { get(*f) };
                }
                get(*t).meet(get(*f), w)
            }
            Op::Phi(edges) => {
                let mut acc: Option<IntInfo> = None;
                for &(val, pred_b) in edges {
                    if !reached.get(pred_b).copied().unwrap_or(false) {
                        continue;
                    }
                    if let V::Inst(src_id) = val {
                        let Some(src_info) = table[src_id as usize] else {
                            continue;
                        };
                        acc = Some(match acc {
                            None => src_info,
                            Some(cur) => cur.meet(src_info, w),
                        });
                    } else if let Some((bits, k)) = self.int_k(val)
                        && bits == w
                    {
                        let exact = IntInfo::exact(k as u32, w);
                        acc = Some(match acc {
                            None => exact,
                            Some(cur) => cur.meet(exact, w),
                        });
                    } else {
                        return IntInfo::unknown(w);
                    }
                }
                acc.unwrap_or_else(|| IntInfo::unknown(w))
            }
            Op::Call(f, args) if w == 32 => {
                let name = self.funcs[*f as usize].name.as_str();
                match (name, args.as_slice()) {
                    ("dx.op.binary.i32", [op, a, b]) => match self.int_value(*op) {
                        // UMin (40)
                        Some(40) => {
                            let (ia, ib) = (get(*a), get(*b));
                            let umax = ia.umax.min(ib.umax);
                            IntInfo {
                                zero: (ia.zero & ib.zero) | high_zero_bits_from_umax(umax),
                                one: ia.one & ib.one,
                                umax,
                            }
                            .normalize(32)
                        }
                        // UMax (39)
                        Some(39) => {
                            let (ia, ib) = (get(*a), get(*b));
                            IntInfo {
                                zero: ia.zero & ib.zero,
                                one: ia.one & ib.one,
                                umax: ia.umax.max(ib.umax),
                            }
                            .normalize(32)
                        }
                        // IMax (37) / IMin (38)
                        Some(37 | 38) => {
                            let (ia, ib) = (get(*a), get(*b));
                            ia.meet(ib, 32)
                        }
                        _ => IntInfo::unknown(32),
                    },
                    // Ubfe (52): [op, width, offset, val]
                    ("dx.op.tertiary.i32", [op, bw, bo, bv])
                        if self.int_value(*op) == Some(52) =>
                    {
                        let iw = get(*bw);
                        if let Some(width_raw) = iw.exact_val() {
                            let bw5 = width_raw & 31;
                            if bw5 == 0 {
                                return IntInfo::exact(0, 32);
                            }
                            let mask = width_mask(bw5);
                            let io = get(*bo);
                            if let Some(off_raw) = io.exact_val() {
                                let o5 = off_raw & 31;
                                let iv = get(*bv);
                                let shifted = transfer_lshr(iv, IntInfo::exact(o5, 32), 32);
                                return transfer_and(shifted, IntInfo::exact(mask, 32), 32);
                            }
                            return IntInfo {
                                zero: !mask,
                                one: 0,
                                umax: mask,
                            }
                            .normalize(32);
                        }
                        IntInfo::unknown(32)
                    }
                    // Countbits (31): 0..=32
                    ("dx.op.unaryBits.i32", [op, _]) if self.int_value(*op) == Some(31) => {
                        IntInfo {
                            zero: high_zero_bits_from_umax(32),
                            one: 0,
                            umax: 32,
                        }
                        .normalize(32)
                    }
                    // FlattenedThreadIdInGroup (96) / ThreadIdInGroup (95): 0..=1023
                    ("dx.op.flattenedThreadIdInGroup.i32" | "dx.op.flattenedThreadIdInGroup", [op])
                        if self.int_value(*op) == Some(96) =>
                    {
                        IntInfo {
                            zero: !1023u32,
                            one: 0,
                            umax: 1023,
                        }
                        .normalize(32)
                    }
                    ("dx.op.threadIdInGroup.i32" | "dx.op.threadIdInGroup", [op, _])
                        if self.int_value(*op) == Some(95) =>
                    {
                        IntInfo {
                            zero: !1023u32,
                            one: 0,
                            umax: 1023,
                        }
                        .normalize(32)
                    }
                    // WaveGetLaneIndex (111): 0..=127
                    ("dx.op.waveGetLaneIndex", [op]) if self.int_value(*op) == Some(111) => {
                        IntInfo {
                            zero: !127u32,
                            one: 0,
                            umax: 127,
                        }
                        .normalize(32)
                    }
                    // WaveActiveCountBits (117) / WavePrefixCountBits (121): 0..=128
                    ("dx.op.waveActiveCountBits" | "dx.op.wavePrefixCountBits", [op, _])
                        if matches!(self.int_value(*op), Some(117 | 121)) =>
                    {
                        IntInfo {
                            zero: high_zero_bits_from_umax(128),
                            one: 0,
                            umax: 128,
                        }
                        .normalize(32)
                    }
                    _ => IntInfo::unknown(32),
                }
            }
            _ => IntInfo::unknown(w),
        }
    }

    /// Computes a sound post-fixpoint of `(zero, one, umax)` over all reachable
    /// integer instructions (`width <= 32`) in reverse postorder.
    fn compute_int_info(&self, order: &[usize], reached: &[bool]) -> Vec<Option<IntInfo>> {
        let ni = self.insts.len();
        let mut table: Vec<Option<IntInfo>> = vec![None; ni];

        // Up to 6 rounds; widen changing phis on rounds >= 2 so loops converge
        // cleanly to a guaranteed-sound post-fixpoint.
        for round in 0..6 {
            let mut changed = false;
            for &b in order {
                for &id in &self.blocks[b].phis {
                    let Some(w) = self.int_bits(self.insts[id as usize].ty) else {
                        continue;
                    };
                    if w == 0 || w > 32 {
                        continue;
                    }
                    let mut next = self.transfer_inst_int_info(id, w, &table, reached);
                    if let Some(prev) = table[id as usize]
                        && next != prev
                    {
                        // Monotone join with previous round + widening on loops.
                        next = prev.meet(next, w);
                        if round >= 2 && next.umax > prev.umax {
                            next.umax = !next.zero & width_mask(w);
                        }
                        if round >= 4 {
                            next = IntInfo::unknown(w);
                        }
                    }
                    if table[id as usize] != Some(next) {
                        table[id as usize] = Some(next);
                        changed = true;
                    }
                }
                for &id in &self.blocks[b].body {
                    let Some(w) = self.int_bits(self.insts[id as usize].ty) else {
                        continue;
                    };
                    if w == 0 || w > 32 {
                        continue;
                    }
                    let next = self.transfer_inst_int_info(id, w, &table, reached);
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

        // Soundness fallback: if any phi still differs on a verification pass,
        // widen all non-converged phis to unknown and re-propagate body once.
        let mut need_fallback = false;
        for &b in order {
            for &id in &self.blocks[b].phis {
                if let Some(w) = self.int_bits(self.insts[id as usize].ty)
                    && (1..=32).contains(&w)
                {
                    let check = self.transfer_inst_int_info(id, w, &table, reached);
                    if table[id as usize] != Some(check) {
                        table[id as usize] = Some(IntInfo::unknown(w));
                        need_fallback = true;
                    }
                }
            }
        }
        if need_fallback {
            for &b in order {
                for &id in &self.blocks[b].body {
                    if let Some(w) = self.int_bits(self.insts[id as usize].ty)
                        && (1..=32).contains(&w)
                    {
                        table[id as usize] =
                            Some(self.transfer_inst_int_info(id, w, &table, reached));
                    }
                }
            }
        }
        table
    }

    /// Checks whether `v` is `Add(off, shift)` (either order) where
    /// `umax(off) + umax(shift) <= u32::MAX`, returning `Some((off, shift))`.
    fn match_non_wrapping_add(&self, v: V, table: &[Option<IntInfo>]) -> Option<(V, V)> {
        let V::Inst(id) = v else { return None };
        let Op::Bin(Bin::Add, a, b) = self.insts[id as usize].op else {
            return None;
        };
        let (32, ia) = self.val_int_info(a, table)? else {
            return None;
        };
        let (32, ib) = self.val_int_info(b, table)? else {
            return None;
        };
        (u64::from(ia.umax) + u64::from(ib.umax) <= u64::from(u32::MAX)).then_some((a, b))
    }

    /// Bit-exact known-bits and unsigned-range simplification pass.
    /// Returns the number of instructions simplified (0 when unchanged).
    pub(super) fn simplify_known_bits(&mut self, info: &FuncInfo) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let tree = self.dominator_tree();
        let reached = self.reached();
        let table = self.compute_int_info(&tree.order, &reached);

        let ni = self.insts.len();
        let mut repl: Vec<Option<V>> = vec![None; ni];
        let mut simplified = 0usize;

        for &b in &tree.order {
            // Check if any reachable integer phi has all bits proven constant.
            let phis = self.blocks[b].phis.clone();
            for id in phis {
                let ty = self.insts[id as usize].ty;
                let Some(w) = self.int_bits(ty) else { continue };
                if !(1..=32).contains(&w) {
                    continue;
                }
                if let Some(ii) = table[id as usize]
                    && let Some(k) = ii.exact_val()
                {
                    let c = self.k(ty, w, u64::from(k));
                    repl[id as usize] = Some(c);
                    simplified += 1;
                }
            }

            let body = self.blocks[b].body.clone();
            for id in body {
                let ty = self.insts[id as usize].ty;
                let Some(w) = self.int_bits(ty) else { continue };
                if !(1..=32).contains(&w) {
                    continue;
                }
                let is_pure = self.class(&info.effects, id) == super::Effect::Pure;
                if !is_pure {
                    continue;
                }
                let replacement = self.simplify_inst_with_known_bits(id, ty, w, &table);
                if let Some(v) = replacement
                    && v != V::Inst(id)
                    && self.type_of(v) == ty
                {
                    repl[id as usize] = Some(v);
                    simplified += 1;
                }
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
            self.blocks[b].phis.retain(|&id| repl[id as usize].is_none());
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

        // Ensure CFG successors remain valid when any CondBr became constant
        // (left for `prune` in the next merge step).
        let _ = successors;
        simplified
    }

    /// Records per-shader known-bits stats once per shader optimization run.
    pub(super) fn note_known_bits_run(saved: usize) {
        if saved > 0 {
            KNOWN_BITS_SHADERS.fetch_add(1, Ordering::Relaxed);
            KNOWN_BITS_SIMPLIFIED.fetch_add(saved as u64, Ordering::Relaxed);
        }
    }

    fn simplify_inst_with_known_bits(
        &mut self,
        id: u32,
        ty: super::super::Ty,
        w: u32,
        table: &[Option<IntInfo>],
    ) -> Option<V> {
        let m = width_mask(w);
        // 1. Exact constant result.
        if let Some(ii) = table[id as usize]
            && let Some(k) = ii.exact_val()
        {
            return Some(self.k(ty, w, u64::from(k)));
        }

        match self.insts[id as usize].op.clone() {
            Op::Bin(Bin::And, a, b) => {
                let (_, ia) = self.val_int_info(a, table)?;
                let (_, ib) = self.val_int_info(b, table)?;
                // Every bit that can be 1 in `a` is already proven 1 in `b`.
                if ((!ia.zero) & (!ib.one) & m) == 0 {
                    return Some(a);
                }
                if ((!ib.zero) & (!ia.one) & m) == 0 {
                    return Some(b);
                }
                None
            }
            Op::Bin(Bin::Or, a, b) => {
                let (_, ia) = self.val_int_info(a, table)?;
                let (_, ib) = self.val_int_info(b, table)?;
                // Every bit that can be 1 in `b` is already proven 1 in `a`.
                if ((!ib.zero) & (!ia.one) & m) == 0 {
                    return Some(a);
                }
                if ((!ia.zero) & (!ib.one) & m) == 0 {
                    return Some(b);
                }
                None
            }
            Op::Cmp(pred::IULT, a, b) => {
                // Non-wrapping `icmp ult (off + shift), shift` -> `false`.
                if let Some((x, y)) = self.match_non_wrapping_add(a, table)
                    && (b == x || b == y)
                {
                    return Some(self.bool(false));
                }
                None
            }
            Op::Call(f, args) if w == 32 && self.funcs[f as usize].name == "dx.op.binary.i32" => {
                let [op, a, b] = args.as_slice() else {
                    return None;
                };
                match self.int_value(*op) {
                    // UMin(a, b)
                    Some(40) => {
                        let (_, ia) = self.val_int_info(*a, table)?;
                        let (_, ib) = self.val_int_info(*b, table)?;
                        if ia.umax <= ib.one {
                            return Some(*a);
                        }
                        if ib.umax <= ia.one {
                            return Some(*b);
                        }
                        None
                    }
                    // UMax(a, b)
                    Some(39) => {
                        let (_, ia) = self.val_int_info(*a, table)?;
                        let (_, ib) = self.val_int_info(*b, table)?;
                        if ia.umax <= ib.one {
                            return Some(*b);
                        }
                        if ib.umax <= ia.one {
                            return Some(*a);
                        }
                        // Non-wrapping `UMax(off + shift, off)` -> `off + shift`.
                        if let Some((x, y)) = self.match_non_wrapping_add(*a, table)
                            && (*b == x || *b == y)
                        {
                            return Some(*a);
                        }
                        if let Some((x, y)) = self.match_non_wrapping_add(*b, table)
                            && (*a == x || *a == y)
                        {
                            return Some(*b);
                        }
                        None
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::opt::{DEAD, DEFAULT, FOLD, KNOWN_BITS};
    use crate::emit::bitcode::{Attr, Module, Term};
    use crate::emit::shader::Shader;

    fn assert_sound(actual: u32, info: IntInfo, w: u32, ctx: &str) {
        let m = width_mask(w);
        let a = actual & m;
        assert_eq!(
            info.zero & info.one,
            0,
            "{ctx}: zero & one overlap: {info:?}"
        );
        assert_eq!(
            a & info.zero,
            0,
            "{ctx}: actual {a:#x} violated known zero {:#x}",
            info.zero
        );
        assert_eq!(
            a & info.one,
            info.one,
            "{ctx}: actual {a:#x} violated known one {:#x}",
            info.one
        );
        assert!(
            a <= info.umax,
            "{ctx}: actual {a:#x} exceeded umax {:#x}",
            info.umax
        );
    }

    /// Exhaustively tests every 4-bit `(zero, one)` pair for `add`, `sub`,
    /// `and`, `or`, `xor`, `mul`, `shl`, `lshr`, `ashr`, and `eval_known_icmp`
    /// against all matching concrete 4-bit inputs.
    #[test]
    fn four_bit_transfer_functions_are_exhaustively_sound() {
        let w = 4u32;
        let m = width_mask(w);
        // Generate all valid 4-bit patterns (3^4 = 81).
        let mut patterns = Vec::new();
        for mask in 0..81u32 {
            let mut z = !m;
            let mut o = 0u32;
            let mut tmp = mask;
            for bit in 0..4u32 {
                match tmp % 3 {
                    0 => z |= 1 << bit,
                    1 => o |= 1 << bit,
                    _ => {}
                }
                tmp /= 3;
            }
            patterns.push(IntInfo {
                zero: z,
                one: o,
                umax: !z & m,
            });
        }

        let concrete = |ii: IntInfo| -> Vec<u32> {
            (0..16u32)
                .filter(|&v| (v & ii.zero) == 0 && (v & ii.one) == ii.one && v <= ii.umax)
                .collect()
        };

        for &a in &patterns {
            let va = concrete(a);
            for &b in &patterns {
                let vb = concrete(b);
                let add_i = transfer_add(a, b, w);
                let sub_i = transfer_sub(a, b, w);
                let and_i = transfer_and(a, b, w);
                let or_i = transfer_or(a, b, w);
                let xor_i = transfer_xor(a, b, w);
                let mul_i = transfer_mul(a, b, w);
                let shl_i = transfer_shl(a, b, w);
                let lshr_i = transfer_lshr(a, b, w);
                let ashr_i = transfer_ashr(a, b, w);

                for &x in &va {
                    for &y in &vb {
                        assert_sound(x.wrapping_add(y), add_i, w, "add");
                        assert_sound(x.wrapping_sub(y), sub_i, w, "sub");
                        assert_sound(x & y, and_i, w, "and");
                        assert_sound(x | y, or_i, w, "or");
                        assert_sound(x ^ y, xor_i, w, "xor");
                        assert_sound(x.wrapping_mul(y), mul_i, w, "mul");
                        if y < w {
                            assert_sound(x << y, shl_i, w, "shl");
                            assert_sound(x >> y, lshr_i, w, "lshr");
                            assert_sound((sign_extend_u32(x, w) >> y) as u32, ashr_i, w, "ashr");
                        }
                    }
                }

                for p in pred::EQ..=pred::SLE {
                    if let Some(expected) = eval_known_icmp(p, a, b, w) {
                        for &x in &va {
                            for &y in &vb {
                                let (sx, sy) = (sign_extend_u32(x, w), sign_extend_u32(y, w));
                                let actual = match p {
                                    pred::EQ => x == y,
                                    pred::NE => x != y,
                                    pred::IUGT => x > y,
                                    pred::IUGE => x >= y,
                                    pred::IULT => x < y,
                                    pred::IULE => x <= y,
                                    pred::SGT => sx > sy,
                                    pred::SGE => sx >= sy,
                                    pred::SLT => sx < sy,
                                    pred::SLE => sx <= sy,
                                    _ => unreachable!(),
                                };
                                assert_eq!(actual, expected, "icmp p={p} a={a:?} b={b:?} x={x} y={y}");
                            }
                        }
                    }
                }
            }
        }
    }

    fn count_calls(m: &Module, op_code: i64) -> usize {
        m.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&id| {
                matches!(&m.insts[id as usize].op, Op::Call(_, args) if args.first().and_then(|&a| m.int_value(a)) == Some(op_code))
            })
            .count()
    }

    #[test]
    fn elides_bounded_buffer_umin_clamp_and_keeps_unbounded() {
        let build = |bounded: bool| {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(0);
            let uav = s.root_uav_handle(0);
            let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);
            let off = if bounded {
                let k4 = s.m.i32(4);
                s.m.bin(b, Bin::Mul, tid, k4) // max = 1023 * 4 = 4092 <= 0x7fffffc0
            } else {
                // Unknown buffer value could be >= 0x7fffffc0.
                let zero = s.m.i32(0);
                let r = s.raw_buffer_load_i32(b, h, zero, 1, 4, true);
                s.m.extract(b, r, 0)
            };
            let iu = s.m.undef(s.t.i32);
            let mask = s.m.i8(1);
            let align = s.m.i32(4);
            let loaded = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, off, iu, mask, align]);
            let val = s.m.extract(b, loaded, 0);
            let iv = s.m.cast(b, Cast::Bitcast, val, s.t.i32);
            let zero = s.m.i32(0);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, zero, iu, iv, iu, iu, iu, mask, align]);
            s.m.terminate(b, Term::Ret);
            s.m
        };

        let mut base = build(true);
        base.optimise(DEFAULT);
        let base_umins = count_calls(&base, 40);
        assert!(base_umins >= 1, "baseline should retain UMin clamp");

        let mut opt = build(true);
        opt.optimise(DEFAULT | KNOWN_BITS);
        assert_eq!(count_calls(&opt, 40), 0, "bounded tid*4 clamp must be elided");

        let mut unb = build(false);
        unb.optimise(DEFAULT | KNOWN_BITS);
        assert_eq!(count_calls(&unb, 40), 1, "unbounded dynamic offset must keep UMin clamp");
    }

    #[test]
    fn elides_narrow_16bit_straddle_load_on_even_offset_and_keeps_on_odd() {
        let build = |shift_bits: u32| {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(0);
            let uav = s.root_uav_handle(0);
            let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);
            let ksh = s.m.i32(shift_bits);
            let byte = s.m.bin(b, Bin::Shl, tid, ksh);
            let (k3, k4, k8, zero, ffff) = (
                s.m.i32(3),
                s.m.i32(4),
                s.m.i32(8),
                s.m.i32(0),
                s.m.i32(0xffff),
            );
            let within = s.m.bin(b, Bin::And, byte, k3);
            let aligned = s.m.bin(b, Bin::Sub, byte, within);
            let sh = s.m.bin(b, Bin::Shl, within, k3);
            let next = s.m.bin(b, Bin::Add, aligned, k4);
            let straddles = s.m.cmp(b, pred::EQ, within, k3);
            let iu = s.m.undef(s.t.i32);
            let mask = s.m.i8(1);
            let low_r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, aligned, iu, mask, k4]);
            let low_e = s.m.extract(b, low_r, 0);
            let low = s.m.cast(b, Cast::Bitcast, low_e, s.t.i32);
            let x0 = s.m.bin(b, Bin::LShr, low, sh);
            let hi_r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, next, iu, mask, k4]);
            let hi_e = s.m.extract(b, hi_r, 0);
            let hi = s.m.cast(b, Cast::Bitcast, hi_e, s.t.i32);
            let hi_s = s.m.bin(b, Bin::Shl, hi, k8);
            let hi_sel = s.m.select(b, straddles, hi_s, zero);
            let merged = s.m.bin(b, Bin::Or, x0, hi_sel);
            let res = s.m.bin(b, Bin::And, merged, ffff);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, zero, iu, res, iu, iu, iu, mask, k4]);
            s.m.terminate(b, Term::Ret);
            s.m
        };

        // 2-byte aligned (`tid << 1`): `straddles` folds to false -> 2nd rawBufferLoad deleted!
        let mut base = build(1);
        base.optimise(DEFAULT);
        assert_eq!(count_calls(&base, 139), 2);

        let mut opt2 = build(1);
        opt2.optimise(DEFAULT | KNOWN_BITS);
        assert_eq!(count_calls(&opt2, 139), 1, "2-byte aligned short load must drop straddle load");

        // 1-byte aligned (`tid << 0`): can straddle when tid % 4 == 3 -> must keep both loads!
        let mut opt1 = build(0);
        opt1.optimise(DEFAULT | KNOWN_BITS);
        assert_eq!(count_calls(&opt1, 139), 2, "unaligned short load must keep straddle load");
    }

    #[test]
    fn elides_non_wrapping_shift_max_and_redundant_shift_mask() {
        let build = || {
            let mut s = Shader::new(false);
            let b = s.entry;
            let uav = s.root_uav_handle(0);
            let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);
            let k4 = s.m.i32(4);
            let off = s.m.bin(b, Bin::Mul, tid, k4); // <= 4092
            let k12 = s.m.i32(12);
            let shift = s.m.bin(b, Bin::And, tid, k12); // <= 12
            let biased = s.m.bin(b, Bin::Add, off, shift);
            let guarded = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 39, &[biased, off]); // UMax
            let k31 = s.m.i32(31);
            let k15 = s.m.i32(15);
            let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
            let low4 = s.m.bin(b, Bin::And, lane, k15);
            let redundant_mask = s.m.bin(b, Bin::And, low4, k31); // low4 <= 15 => & 31 redundant
            let out = s.m.bin(b, Bin::Add, guarded, redundant_mask);
            let zero = s.m.i32(0);
            let iu = s.m.undef(s.t.i32);
            let mask = s.m.i8(1);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, zero, iu, out, iu, iu, iu, mask, k4]);
            s.m.terminate(b, Term::Ret);
            s.m
        };

        let mut base = build();
        base.optimise(DEFAULT);
        assert_eq!(count_calls(&base, 39), 1);

        let mut opt = build();
        opt.optimise(DEFAULT | KNOWN_BITS);
        assert_eq!(count_calls(&opt, 39), 0, "non-wrapping UMax(off+shift, off) must be elided");
        // Verify `& 31` disappeared.
        let has_and31 = opt.blocks.iter().flat_map(|blk| &blk.body).any(|&id| {
            matches!(opt.insts[id as usize].op, Op::Bin(Bin::And, _, r) if opt.int_value(r) == Some(31))
        });
        assert!(!has_and31, "redundant `& 31` on 4-bit value must be elided");
    }

    #[test]
    fn loop_induction_phi_is_widened_soundly() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let loop_b = s.m.new_block();
        let exit = s.m.new_block();
        let uav = s.root_uav_handle(0);
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let k10 = s.m.i32(10);
        s.m.terminate(entry, Term::Br(loop_b));
        let phi = s.m.phi(loop_b, s.t.i32);
        let next = s.m.bin(loop_b, Bin::Add, phi, k1);
        let done = s.m.cmp(loop_b, pred::IUGE, next, k10);
        s.m.set_phi(phi, vec![(k0, entry), (next, loop_b)]);
        s.m.terminate(loop_b, Term::CondBr(done, exit, loop_b));
        let iu = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let k4 = s.m.i32(4);
        s.op(exit, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k0, iu, next, iu, iu, iu, mask, k4]);
        s.m.terminate(exit, Term::Ret);

        let mut opt = s.m;
        opt.optimise(FOLD | DEAD | KNOWN_BITS);
        // Loop must NOT collapse to `done == false` or `phi == 0`.
        assert!(matches!(opt.blocks[loop_b].term, Some(Term::CondBr(V::Inst(_), _, _))));
    }

    #[test]
    fn known_bits_is_idempotent() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);
        let k4 = s.m.i32(4);
        let off = s.m.bin(b, Bin::Mul, tid, k4);
        let iu = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, off, iu, mask, k4]);
        let re = s.m.extract(b, r, 0);
        let v = s.m.cast(b, Cast::Bitcast, re, s.t.i32);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, off, iu, v, iu, iu, iu, mask, k4]);
        s.m.terminate(b, Term::Ret);

        s.m.optimise(DEFAULT | KNOWN_BITS);
        let first = s.m.write();
        s.m.optimise(DEFAULT | KNOWN_BITS);
        let second = s.m.write();
        assert_eq!(first, second);
    }
}
