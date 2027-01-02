//! Masks that say nothing, taken out for an RX 9000 ([`crate::emit::radeon::bare_halves`]).
//!
//! Widening a half reads the low 16 bits of its operand, so `x & 0xffff` before it says nothing. AMD's compiler for the RX 9000 takes that mask for all there
//! is to know of the half where a program hands both halves of a word to a target of two halves: it joins them into one export and writes (high, 0) in place
//! of (low, high). The movement of every pane of glass went to the upscaler so, and lamps and windows trembled as soon as the camera moved (an RX 9060 XT,
//! driver 32.0.32031.5009). Without the mask the word goes out as it is.

use super::*;

impl Module {
    /// Hands every widening of a half the word itself where it has a mask of the low 16 bits; how many had one. The mask stays for its other readers.
    pub(crate) fn bare_halves(&mut self) -> usize {
        let mut bare = 0;
        // (Those in a block alone: one taken out may name a function that is gone.)
        let written: Vec<u32> = self.blocks.iter().flat_map(|b| b.body.iter().copied()).collect();
        for i in written.into_iter().map(|i| i as usize) {
            let Op::Call(f, args) = &self.insts[i].op else { continue };
            let &[_, operand] = &args[..] else { continue };
            if self.funcs[*f as usize].name != "dx.op.legacyF16ToF32" {
                continue;
            }
            let mut word = operand;
            while let Some(whole) = self.under_low_mask(word) {
                word = whole;
            }
            if word != operand
                && let Op::Call(_, args) = &mut self.insts[i].op
            {
                args[1] = word;
                bare += 1;
            }
        }
        bare
    }

    /// `x`, where `v` is `x & 0xffff`.
    fn under_low_mask(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        let Op::Bin(Bin::And, a, b) = self.insts[i as usize].op else { return None };
        let low = Some((32, 0xffff));
        match (self.int_k(a) == low, self.int_k(b) == low) {
            (_, true) => Some(a),
            (true, _) => Some(b),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_half_is_widened_from_the_word_itself() {
        let mut m = Module::default();
        let (i32t, f32t) = (m.int(32), m.float());
        let widen = m.func_ty(f32t, vec![i32t, i32t]);
        let widen = m.function("dx.op.legacyF16ToF32", widen, Some(Attr::ReadNone), false);
        let id = m.func_ty(i32t, vec![i32t, i32t]);
        let id = m.function("dx.op.threadId.i32", id, Some(Attr::ReadNone), false);
        let b = m.new_block();
        let (op, zero, half, byte, sixteen, code) = (m.i32(93), m.i32(0), m.i32(0xffff), m.i32(0xff), m.i32(16), m.i32(131));
        let word = m.call(b, id, vec![op, zero]);
        let low = m.bin(b, Bin::And, word, half);
        let low = m.bin(b, Bin::And, half, low);
        let other = m.bin(b, Bin::And, word, byte);
        let high = m.bin(b, Bin::LShr, word, sixteen);
        let made = [low, other, high].map(|v| m.call(b, widen, vec![code, v]));
        m.terminate(b, Term::Ret);
        // One that was taken out, of a function that is gone.
        let V::Inst(gone) = m.bin(b, Bin::Add, word, op) else { panic!("an instruction") };
        m.insts[gone as usize].op = Op::Call(99, vec![code, low]);
        m.blocks[0].body.retain(|&i| i != gone);
        assert_eq!(m.bare_halves(), 1);
        let reads = made.map(|v| {
            let V::Inst(i) = v else { panic!("a call") };
            let Op::Call(_, args) = &m.insts[i as usize].op else { panic!("a call") };
            args[1]
        });
        assert!(reads == [word, other, high], "a narrower mask and a shift say something");
        assert_eq!(m.bare_halves(), 0);
    }
}
