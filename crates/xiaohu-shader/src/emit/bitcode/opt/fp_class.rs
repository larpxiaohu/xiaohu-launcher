//! Float-class tests on the float pipe (`FP_CLASS`, opt-in via
//! `XIAOHU_SHADER_FP_CLASS=1` / `VICTORY_SHADER_FP_CLASS=1`, default OFF).
//!
//! The lowering asks "is this f32 zero or subnormal?" (every `v_mul_legacy_f32`,
//! `v_mac_legacy_f32` and `v_mad_legacy_f32` guard, one or two per multiply) and
//! "is this f32 a NaN?" (the `v_med3_f32` / `v_max3` NaN guards) with integer
//! code on the value's bits:
//!
//! - `icmp eq (and (bitcast x), 0x7F80_0000), 0`  (exponent field zero),
//! - `icmp ugt (and (bitcast x), 0x7FFF_FFFF), 0x7F80_0000`  (NaN).
//!
//! After the other passes, this pass asks the same with one float compare:
//!
//! - exponent zero  -> `fcmp olt (FAbs x), 0x0080_0000` (2^-126, the least normal),
//! - exponent non-zero (`icmp ne`) -> `fcmp uge (FAbs x), 2^-126`,
//! - NaN -> `fcmp uno x, x`.
//!
//! Each rewrite is exact for every one of the 2^32 bit patterns of `x`, on any
//! host, whatever it does with subnormals:
//! - `±0` and every subnormal have exponent zero and `|x| < 2^-126` (a host that
//!   flushes subnormal inputs compares `±0 < 2^-126`, true as well);
//! - a normal number has `|x| >= 2^-126` (the least normal compares equal, not less);
//! - `±Inf` has exponent 255 and `Inf < 2^-126` is false;
//! - a NaN (any payload, either sign) has exponent 255; `olt` with a NaN is false
//!   and `uge` true, as the integer tests give; `FAbs` clears only the sign bit.
//! - `uno x, x` is true exactly for a NaN (subnormals do not matter).
//!
//! It changes no value the program computes, only how the condition is asked.
//! The integer form costs `and` + `icmp` on the integer pipe per operand (four
//! integer instructions and an `or` for the two-sided guard of a legacy
//! multiply); the float form is one compare per operand with `|x|` as a free
//! source modifier on NVIDIA, AMD and Intel hardware.
//!
//! The pass runs once, after the fixed-point loop and the `XIAOHU_DXIL_OPT`
//! passes, so the passes that recognise the integer forms (`FP_CLEAN`,
//! `DXIL_MUL`) still see them; dead `and`/`bitcast` instructions left behind
//! are removed by [`super::DEAD`] afterwards.

use std::sync::atomic::{AtomicU64, Ordering};

use super::super::{Attr, Bin, Cast, Inst, Module, Op, TypeDef, V, pred};
use crate::fx::FxMap;

static FP_CLASS_SHADERS: AtomicU64 = AtomicU64::new(0);
static FP_CLASS_REWRITTEN: AtomicU64 = AtomicU64::new(0);

/// Returns `(shaders_changed, tests_rewritten)` recorded by
/// [`Module::fp_class_tests`] in this process.
pub fn fp_class_stats() -> (u64, u64) {
    (
        FP_CLASS_SHADERS.load(Ordering::Relaxed),
        FP_CLASS_REWRITTEN.load(Ordering::Relaxed),
    )
}

/// The f32 exponent field.
const EXP_MASK: u64 = 0x7F80_0000;
/// Every bit of an f32 but its sign.
const ABS_MASK: u64 = 0x7FFF_FFFF;
/// The bits of 2^-126, the least normal f32.
const LEAST_NORMAL: u32 = 0x0080_0000;
/// DXIL `FAbs` (`dx.op.unary.f32`).
const OP_FABS: u32 = 6;

/// What one integer test asks, and of which `i32` value.
#[derive(Clone, Copy)]
enum ClassTest {
    /// Exponent field zero (`±0` or subnormal); `negated` for `icmp ne`.
    ExpZero { bits: V, negated: bool },
    /// A NaN.
    Nan { bits: V },
}

impl Module {
    /// `v` is `and x, mask` (either order) of 32-bit integers: `x`.
    fn fc_masked(&self, v: V, mask: u64) -> Option<V> {
        let V::Inst(i) = v else { return None };
        let inst = &self.insts[i as usize];
        if self.types[inst.ty.0 as usize] != TypeDef::Int(32) {
            return None;
        }
        let Op::Bin(Bin::And, a, b) = inst.op else {
            return None;
        };
        let is_mask = |m: &Self, x: V| m.int_k(x).is_some_and(|(bits, k)| bits == 32 && k & 0xFFFF_FFFF == mask);
        if is_mask(self, b) {
            Some(a)
        } else if is_mask(self, a) {
            Some(b)
        } else {
            None
        }
    }

    /// Matches one integer float-class test at instruction `id`.
    fn fc_match(&self, id: u32) -> Option<ClassTest> {
        let Op::Cmp(p, a, b) = self.insts[id as usize].op else {
            return None;
        };
        let k = |m: &Self, x: V| m.int_k(x).filter(|&(bits, _)| bits == 32).map(|(_, k)| k & 0xFFFF_FFFF);
        match p {
            pred::EQ | pred::NE => {
                let masked = if k(self, b) == Some(0) {
                    a
                } else if k(self, a) == Some(0) {
                    b
                } else {
                    return None;
                };
                let bits = self.fc_masked(masked, EXP_MASK)?;
                Some(ClassTest::ExpZero {
                    bits,
                    negated: p == pred::NE,
                })
            }
            // `(x & 0x7FFF_FFFF) > 0x7F80_0000`, or the same written the other way round.
            pred::IUGT if k(self, b) == Some(EXP_MASK) => {
                Some(ClassTest::Nan { bits: self.fc_masked(a, ABS_MASK)? })
            }
            pred::IULT if k(self, a) == Some(EXP_MASK) => {
                Some(ClassTest::Nan { bits: self.fc_masked(b, ABS_MASK)? })
            }
            _ => None,
        }
    }

    /// The function index of `dx.op.unary.f32`, declared if the module has none.
    fn fc_unary_f32(&mut self) -> u32 {
        if let Some(&id) = self.func_ids.get("dx.op.unary.f32") {
            return id;
        }
        let f32t = self.float();
        let i32t = self.int(32);
        let fty = self.func_ty(f32t, vec![i32t, f32t]);
        self.ptr(fty);
        let V::Func(id) = self.function("dx.op.unary.f32", fty, Some(Attr::ReadNone), false) else {
            unreachable!("function() returns a function")
        };
        id
    }

    /// [`super::FP_CLASS`]: rewrites the integer float-class tests (see the
    /// module documentation) in place. Returns how many it rewrote.
    pub(super) fn fp_class_tests(&mut self) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let reached = self.reached();
        // First collect, so a declaration added below cannot shift what is matched.
        let mut found: Vec<(usize, u32, ClassTest)> = Vec::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in &block.body {
                if let Some(t) = self.fc_match(id) {
                    found.push((b, id, t));
                }
            }
        }
        if found.is_empty() {
            return 0;
        }
        let f32t = self.float();
        let unary = self.fc_unary_f32();
        let op_fabs = self.i32(OP_FABS);
        let least_normal = self.f32(LEAST_NORMAL);
        // Per block: the instructions to put right before each rewritten test,
        // and the float (and its absolute value) already made for a bit value.
        let mut before: FxMap<u32, Vec<u32>> = FxMap::default();
        let mut floats: FxMap<(usize, V), V> = FxMap::default();
        let mut abs: FxMap<(usize, V), V> = FxMap::default();
        let push = |m: &mut Self, before: &mut FxMap<u32, Vec<u32>>, at: u32, inst: Inst| -> V {
            let i = m.insts.len() as u32;
            m.insts.push(inst);
            before.entry(at).or_default().push(i);
            V::Inst(i)
        };
        for &(b, id, test) in &found {
            let bits = match test {
                ClassTest::ExpZero { bits, .. } | ClassTest::Nan { bits } => bits,
            };
            // The float whose bits are `bits`: the bitcast's source, or a new bitcast.
            let x = match bits {
                V::Inst(i)
                    if matches!(self.insts[i as usize].op, Op::Cast(Cast::Bitcast, src)
                        if self.types[self.type_of(src).0 as usize] == TypeDef::Float) =>
                {
                    let Op::Cast(_, src) = self.insts[i as usize].op else { unreachable!() };
                    src
                }
                _ => match floats.get(&(b, bits)) {
                    Some(&f) => f,
                    None => {
                        let f = push(self, &mut before, id, Inst { ty: f32t, op: Op::Cast(Cast::Bitcast, bits) });
                        floats.insert((b, bits), f);
                        f
                    }
                },
            };
            let new_op = match test {
                ClassTest::ExpZero { negated, .. } => {
                    let a = match abs.get(&(b, x)) {
                        Some(&a) => a,
                        None => {
                            let a = push(
                                self,
                                &mut before,
                                id,
                                Inst { ty: f32t, op: Op::Call(unary, vec![op_fabs, x]) },
                            );
                            abs.insert((b, x), a);
                            a
                        }
                    };
                    Op::Cmp(if negated { pred::UGE } else { pred::OLT }, a, least_normal)
                }
                ClassTest::Nan { .. } => Op::Cmp(pred::UNO, x, x),
            };
            // Same instruction, same `i1` result: no use changes.
            self.insts[id as usize].op = new_op;
        }
        for (b, block) in self.blocks.iter_mut().enumerate() {
            if !reached[b] {
                continue;
            }
            if !block.body.iter().any(|id| before.contains_key(id)) {
                continue;
            }
            let old = std::mem::take(&mut block.body);
            let mut body = Vec::with_capacity(old.len() + 2 * found.len());
            for id in old {
                if let Some(add) = before.get(&id) {
                    body.extend_from_slice(add);
                }
                body.push(id);
            }
            block.body = body;
        }
        found.len()
    }

    /// Records per-shader `FP_CLASS` stats once per shader optimisation run.
    pub(super) fn note_fp_class_run(rewritten: usize) {
        if rewritten > 0 {
            FP_CLASS_SHADERS.fetch_add(1, Ordering::Relaxed);
            FP_CLASS_REWRITTEN.fetch_add(rewritten as u64, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::Term;
    use crate::emit::bitcode::opt::{DEFAULT, FP_CLASS};
    use crate::emit::shader::Shader;

    /// A loaded f32 `x` (and `y`), the two-sided legacy-multiply guard of
    /// `x * y`, and a NaN test of `x`, stored as raw bits.
    fn build(phi_bits: bool) -> Module {
        let mut s = Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let iu = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let k8 = s.m.i32(8);
        let r0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k0, iu, mask, k4]);
        let x = s.m.extract(b, r0, 0);
        let r1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k4, iu, mask, k4]);
        let y_loaded = s.m.extract(b, r1, 0);
        let y_bits_loaded = s.m.cast(b, Cast::Bitcast, y_loaded, s.t.i32);
        let exp = s.m.i32(0x7F80_0000);
        let absm = s.m.i32(0x7FFF_FFFF);
        let zero = s.m.i32(0);
        let x_bits = s.m.cast(b, Cast::Bitcast, x, s.t.i32);
        // `y` arrives as integer bits picked by a select (as registers merged
        // under EXEC are in translated code), or straight from the bitcast.
        let y_bits = if phi_bits {
            let r2 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k8, iu, mask, k4]);
            let w = s.m.extract(b, r2, 0);
            let w_bits = s.m.cast(b, Cast::Bitcast, w, s.t.i32);
            let pick = s.m.cmp(b, pred::NE, w_bits, zero);
            s.m.select(b, pick, y_bits_loaded, w_bits)
        } else {
            y_bits_loaded
        };
        let y = s.m.cast(b, Cast::Bitcast, y_bits, s.t.f32);
        let ex = s.m.bin(b, Bin::And, x_bits, exp);
        let zx = s.m.cmp(b, pred::EQ, ex, zero);
        let ey = s.m.bin(b, Bin::And, exp, y_bits);
        let zy = s.m.cmp(b, pred::EQ, zero, ey);
        let z = s.m.bin(b, Bin::Or, zx, zy);
        let prod = s.m.bin(b, Bin::Mul, x, y);
        let f0 = s.m.f32(0);
        let lm = s.m.select(b, z, f0, prod);
        let ax = s.m.bin(b, Bin::And, x_bits, absm);
        let nan = s.m.cmp(b, pred::IUGT, ax, exp);
        let one = s.m.i32(1);
        let nan_i = s.m.select(b, nan, one, zero);
        let lm_bits = s.m.cast(b, Cast::Bitcast, lm, s.t.i32);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k0, iu, lm_bits, iu, iu, iu, mask, k4]);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k8, iu, nan_i, iu, iu, iu, mask, k4]);
        s.m.terminate(b, Term::Ret);
        s.m
    }

    fn count(m: &Module, f: impl Fn(&Op) -> bool) -> usize {
        m.blocks.iter().flat_map(|blk| &blk.body).filter(|&&id| f(&m.insts[id as usize].op)).count()
    }

    fn int_and_tests(m: &Module) -> usize {
        count(m, |op| matches!(op, Op::Bin(Bin::And, ..)))
    }

    #[test]
    fn rewrites_exponent_and_nan_tests_to_float_compares() {
        for phi_bits in [false, true] {
            let mut off = build(phi_bits);
            off.optimise(DEFAULT);
            let mut on = build(phi_bits);
            on.optimise(DEFAULT | FP_CLASS);
            assert_eq!(int_and_tests(&off), 3, "off keeps both exponent masks and the NaN mask");
            assert_eq!(int_and_tests(&on), 0, "on leaves no integer mask:\n{}", on.listing());
            assert_eq!(count(&on, |op| matches!(op, Op::Cmp(pred::OLT, ..))), 2, "{}", on.listing());
            assert_eq!(count(&on, |op| matches!(op, Op::Cmp(pred::UNO, ..))), 1, "{}", on.listing());
            // `FAbs` of each operand, compared with 2^-126.
            let fabs = count(&on, |op| {
                matches!(op, Op::Call(f, args)
                    if on.funcs[*f as usize].name == "dx.op.unary.f32"
                        && args.first().and_then(|&a| on.int_k(a)).is_some_and(|(_, k)| k == u64::from(OP_FABS)))
            });
            assert_eq!(fabs, 2, "{}", on.listing());
            assert!(on.listing().contains("Float(8388608)"), "{}", on.listing());
            // The select and the multiply stay as they were.
            assert_eq!(count(&on, |op| matches!(op, Op::Select(..))), count(&off, |op| matches!(op, Op::Select(..))));
        }
    }

    #[test]
    fn fp_class_is_idempotent_and_off_is_unchanged() {
        let mut once = build(false);
        once.optimise(DEFAULT | FP_CLASS);
        let first = once.listing();
        once.optimise(DEFAULT | FP_CLASS);
        assert_eq!(first, once.listing());
        let mut a = build(true);
        a.optimise(DEFAULT);
        let mut b = build(true);
        b.optimise(DEFAULT);
        assert_eq!(a.listing(), b.listing());
    }

    fn build_other() -> Module {
        let mut s = Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let iu = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k0, iu, mask, k4]);
        let f = s.m.extract(b, r, 0);
        let v = s.m.cast(b, Cast::Bitcast, f, s.t.i32);
        // Exponent mask compared with a non-zero value, the sign-and-exponent
        // mask compared with zero, and a NaN-like compare with the wrong bound.
        let exp = s.m.i32(0x7F80_0000);
        let other = s.m.i32(0xFF80_0000);
        let one = s.m.i32(1);
        let zero = s.m.i32(0);
        let e = s.m.bin(b, Bin::And, v, exp);
        let c1 = s.m.cmp(b, pred::EQ, e, one);
        let o = s.m.bin(b, Bin::And, v, other);
        let c2 = s.m.cmp(b, pred::EQ, o, zero);
        let c3 = s.m.cmp(b, pred::IUGT, e, exp);
        let c12 = s.m.bin(b, Bin::Or, c1, c2);
        let c = s.m.bin(b, Bin::Or, c12, c3);
        let out = s.m.select(b, c, one, zero);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k0, iu, out, iu, iu, iu, mask, k4]);
        s.m.terminate(b, Term::Ret);
        s.m
    }

    #[test]
    fn leaves_other_masks_and_compares_alone() {
        let mut off = build_other();
        off.optimise(DEFAULT);
        let mut on = build_other();
        on.optimise(DEFAULT | FP_CLASS);
        assert_eq!(off.listing(), on.listing());
    }
}
