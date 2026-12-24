//! The group barriers of threads that leave a compute program early.
//!
//! The console's barrier is the wave's, and a wave that has ended is not waited for: a thread
//! that has nothing to do may leave before the program's barriers. In D3D12 every thread of
//! the group has to reach a barrier that waits; what happens otherwise is not defined. A card
//! that counts arrivals against the size of the group stands there until Windows resets it.
//! (`CS_VecMatMulAlignedOperation`, 7de0f9db96ddd295: a group of 4 x 64 threads multiplies a
//! row by a column in six steps with a barrier each, and the threads past the matrix's edge
//! go straight to the end.)
//!
//! [`Module::every_thread_waits`] gives such a way out the barriers it goes around, on the
//! branch's edge, for a host wave of which no lane stays. Nothing stands between them: these
//! threads only take part in the others' meetings, whose reads and writes stay in the order the
//! program asks for. (Leaving out the wait instead would cure the hang and let the others read
//! group memory too early.)
//!
//! Only where no lane of the wave stays, because a card counts waves: one whose lanes part
//! runs both sides, one after the other, and arrives for all its lanes on the side that stays.
//! With barriers on the other side too it would arrive twice as often as the waves beside it:
//! a picture whose last row in a group of 16 x 16 is the 15th has just one such wave.

use super::super::opt::Effect;
use super::super::{Attr, Module, Op, Term, V, for_each_operand, successors};
use super::{WAIT, forward_order, rejoins};

/// The mode of the barriers the lowering adds where the host waves of a console wave meet
/// (`lower::MEETING_MODE`): a program with these alone has no barrier of its own.
const MEETING: i64 = 1 | 8;

/// `dx.op.threadId`, `threadIdInGroup` and `flattenedThreadIdInGroup`: pure calls whose
/// answer is each thread's own.
const THREAD_IDS: [i64; 3] = [93, 95, 96];

impl Module {
    /// Gives both sides of each branch that single threads decide the same number of waiting
    /// barriers, in a program with barriers of its own. Returns the number of barriers put in
    /// and the number of such branches left as they were. Where it put some in, the program
    /// asks its wave (`waveAllTrue`, `waveAnyTrue`), which its flags have to say.
    ///
    /// Left as it is: a branch the whole group takes together (its condition follows from
    /// constants, the group's number and what is read at places those give), and one with a
    /// side whose barriers cannot be counted, because a loop has some or its ways differ. An
    /// end without a barrier inside a loop is the iteration limit's and no way out.
    pub(crate) fn every_thread_waits(&mut self) -> (usize, usize) {
        let n = self.blocks.len();
        let mut own = vec![0usize; n];
        let mut like = None;
        for b in 0..n {
            for &i in &self.blocks[b].body {
                let Op::Call(_, args) = &self.insts[i as usize].op else {
                    continue;
                };
                if !self.is_barrier(i) {
                    continue;
                }
                let Some(mode) = args.get(1).and_then(|&m| self.int_value(m)) else {
                    return (0, 0);
                };
                if mode & WAIT == 0 {
                    continue;
                }
                own[b] += 1;
                if mode != MEETING {
                    like = Some(i);
                }
            }
        }
        let Some(like) = like else {
            return (0, 0);
        };
        let to: Vec<Vec<usize>> = (0..n).map(|b| successors(self.blocks[b].term).to_vec()).collect();
        let order = forward_order(&to);
        let mut place = vec![usize::MAX; n];
        for (at, &b) in order.iter().enumerate() {
            place[b] = at;
        }
        let on: Vec<Vec<usize>> = (0..n)
            .map(|b| {
                let limit = |t: usize| to[t].is_empty() && own[t] == 0;
                if !to[b].iter().any(|&t| limit(t)) || !comes_round(&to, b) {
                    return to[b].clone();
                }
                let kept: Vec<usize> = to[b].iter().copied().filter(|&t| !limit(t)).collect();
                if kept.is_empty() { to[b].clone() } else { kept }
            })
            .collect();
        let meet = rejoins(&on);
        let alike = self.alike_in_the_group(&order);
        // (from, to, how many): the branches inside a side come before the one around it.
        let mut put: Vec<(usize, usize, usize)> = Vec::new();
        let mut left = 0;
        for &b in order.iter().rev() {
            let [t, f] = on[b][..] else {
                continue;
            };
            let join = meet[b];
            if t == f || join > n {
                continue;
            }
            if !waits_before(&on, &own, t, join) && !waits_before(&on, &own, f, join) {
                continue;
            }
            match self.blocks[b].term {
                Some(Term::CondBr(V::Inst(cond), ..)) if !alike[cond as usize] => {}
                _ => continue,
            }
            let x = waits_to(t, join, b, &own, &on, &place, &put);
            let y = waits_to(f, join, b, &own, &on, &place, &put);
            match (x, y) {
                (Some(x), Some(y)) if x != y => put.push((b, if x < y { t } else { f }, x.abs_diff(y))),
                (Some(_), Some(_)) => {}
                _ => left += 1,
            }
        }
        let mut count = 0;
        for &(from, next, missing) in &put {
            self.barriers_where_all_leave(from, next, missing, like);
            count += missing;
        }
        self.evened |= count > 0;
        (count, left)
    }

    /// Puts a block with `missing` copies of the barrier `like` on the way from the branch that
    /// ends block `from` to `next`, and one before it that goes around them where a lane of the
    /// same host wave takes the branch's other way.
    fn barriers_where_all_leave(&mut self, from: usize, next: usize, missing: usize, like: u32) {
        let Some(Term::CondBr(cond, t, _)) = self.blocks[from].term else {
            return;
        };
        // Asked in the branch's own block, where the lanes of both ways still run.
        let on_true = t == next;
        let (name, code) = if on_true { ("dx.op.waveAllTrue", 114) } else { ("dx.op.waveAnyTrue", 113) };
        let (i32t, i1t) = (self.int(32), self.int(1));
        let ty = self.func_ty(i1t, vec![i32t, i1t]);
        self.ptr(ty);
        let ask = self.function(name, ty, Some(Attr::NoUnwind), false);
        let code = self.i32(code);
        let told = self.call(from, ask, vec![code, cond]);

        let fill = self.barriers_on_edge(from, next, missing, like);
        let gate = self.new_block();
        self.terminate(gate, if on_true { Term::CondBr(told, fill, next) } else { Term::CondBr(told, next, fill) });
        if let Some(Term::CondBr(cond, t, f)) = self.blocks[from].term {
            let through = |s: usize| if s == fill { gate } else { s };
            self.terminate(from, Term::CondBr(cond, through(t), through(f)));
        }
        for k in 0..self.blocks[next].phis.len() {
            let phi = self.blocks[next].phis[k];
            if let Op::Phi(incoming) = &mut self.insts[phi as usize].op {
                let value = incoming.iter().find(|x| x.1 == fill).map(|x| x.0);
                incoming.extend(value.map(|v| (v, gate)));
            }
        }
    }

    /// Per instruction: whether every thread of the group that comes to it gets the same
    /// value. `false` where that is not plain (a join, group memory, other lanes).
    fn alike_in_the_group(&self, order: &[usize]) -> Vec<bool> {
        let effects = self.effects();
        let mut alike = vec![false; self.insts.len()];
        for &b in order {
            for &i in &self.blocks[b].body {
                let op = &self.insts[i as usize].op;
                let mut same = match op {
                    Op::Call(_, args) => {
                        matches!(self.class(&effects, i), Effect::Pure | Effect::Reads)
                            && !args
                                .first()
                                .and_then(|&a| self.int_value(a))
                                .is_some_and(|code| THREAD_IDS.contains(&code))
                    }
                    // (a constant table, not group memory)
                    Op::Load(_) => self.class(&effects, i) == Effect::Pure,
                    Op::Phi(_) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
                    _ => true,
                };
                if same {
                    for_each_operand(op, |v| {
                        if let V::Inst(d) = v {
                            same &= alike[d as usize];
                        }
                    });
                }
                alike[i as usize] = same;
            }
        }
        alike
    }
}

/// Whether some way on from block `b` comes back to it.
fn comes_round(to: &[Vec<usize>], b: usize) -> bool {
    let mut seen = vec![false; to.len()];
    let mut work = to[b].clone();
    while let Some(x) = work.pop() {
        if x == b {
            return true;
        }
        if !std::mem::replace(&mut seen[x], true) {
            work.extend_from_slice(&to[x]);
        }
    }
    false
}

/// Whether a waiting barrier stands on some way from `from` before `join`.
fn waits_before(on: &[Vec<usize>], own: &[usize], from: usize, join: usize) -> bool {
    let mut seen = vec![false; on.len()];
    let mut work = vec![from];
    while let Some(b) = work.pop() {
        if b == join || std::mem::replace(&mut seen[b], true) {
            continue;
        }
        if own[b] != 0 {
            return true;
        }
        work.extend_from_slice(&on[b]);
    }
    false
}

/// The waiting barriers on every way from `from` to `join` (the number of blocks: the
/// program's end), a side of the branch that ends block `branch`; `None` where the ways differ
/// or one goes round.
fn waits_to(
    from: usize,
    join: usize,
    branch: usize,
    own: &[usize],
    on: &[Vec<usize>],
    place: &[usize],
    put: &[(usize, usize, usize)],
) -> Option<usize> {
    if from == join {
        return Some(0);
    }
    let mut blocks = vec![from];
    let mut seen = vec![false; on.len()];
    seen[from] = true;
    let mut at = 0;
    while let Some(&b) = blocks.get(at) {
        at += 1;
        if b == branch {
            return None;
        }
        for &t in &on[b] {
            if t != join && !seen[t] {
                seen[t] = true;
                blocks.push(t);
            }
        }
    }
    // The last block first, so that what lies behind a block is counted before it.
    blocks.sort_unstable_by_key(|&b| std::cmp::Reverse(place[b]));
    let end = [on.len()];
    let mut behind: Vec<Option<usize>> = vec![None; on.len() + 1];
    behind[join] = Some(0);
    for &b in &blocks {
        let next: &[usize] = if on[b].is_empty() { &end } else { &on[b] };
        let mut all = None;
        for &t in next {
            if t != join && t != end[0] && place[t] <= place[b] {
                return None;
            }
            let edge = put.iter().find(|p| (p.0, p.1) == (b, t)).map_or(0, |p| p.2);
            let ahead = behind[t]? + edge;
            if *all.get_or_insert(ahead) != ahead {
                return None;
            }
        }
        behind[b] = Some(all? + own[b]);
    }
    behind[from]
}

#[cfg(test)]
mod tests {
    use super::super::super::pred;
    use super::*;
    use crate::emit::shader::Shader;

    /// The mode of a program's own barrier.
    const OWN: u32 = 1 | 2 | 8;

    fn barrier(s: &mut Shader, b: usize, mode: u32) {
        let void = s.t.void;
        let mode = s.m.i32(mode);
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
    }

    /// `threadIdInGroup.x == k` (each thread's own answer) or `groupId.x == k` (the group's).
    fn condition(s: &mut Shader, b: usize, of_the_group: bool, k: u32) -> V {
        let i32t = s.t.i32;
        let x = s.m.i32(0);
        let id = if of_the_group {
            s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[x])
        } else {
            s.op(b, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[x])
        };
        let k = s.m.i32(k);
        s.m.cmp(b, pred::EQ, id, k)
    }

    /// The lanes of a wave in these tests.
    const LANES: u32 = 0b1111;
    /// Every lane goes one way, every lane the other, and the wave parts.
    const WAVES: [u32; 5] = [LANES, 0, 0b0101, 0b1000, 0b0111];

    /// How often a wave arrives at a waiting barrier in a module without loops, where each
    /// condition of the program's own holds for the lanes `yes`: a block is run once if any
    /// lane comes to it.
    fn arrivals(m: &Module, yes: u32) -> usize {
        let to: Vec<Vec<usize>> = m.blocks.iter().map(|b| successors(b.term).to_vec()).collect();
        let mut here = vec![0u32; m.blocks.len()];
        here[0] = LANES;
        // What the wave was told, by the instruction that asked.
        let mut told = std::collections::HashMap::new();
        let mut passed = 0;
        for b in forward_order(&to) {
            let lanes = here[b];
            if lanes == 0 {
                continue;
            }
            for &i in &m.blocks[b].body {
                passed += usize::from(m.is_barrier(i));
                let Op::Call(f, _) = &m.insts[i as usize].op else {
                    continue;
                };
                let name = m.funcs[*f as usize].name.as_str();
                if name == "dx.op.waveAllTrue" {
                    told.insert(i, yes & lanes == lanes);
                } else if name == "dx.op.waveAnyTrue" {
                    told.insert(i, yes & lanes != 0);
                }
            }
            match m.blocks[b].term {
                Some(Term::Br(t)) => here[t] |= lanes,
                Some(Term::CondBr(V::Inst(c), t, f)) => {
                    let on = match told.get(&c) {
                        Some(true) => lanes,
                        Some(false) => 0,
                        None => yes & lanes,
                    };
                    here[t] |= on;
                    here[f] |= lanes & !on;
                }
                _ => {}
            }
        }
        passed
    }

    /// `if (this thread has work) { six steps with a barrier each }`, then the end; with
    /// `apart` an end of its own for the threads that leave, as an early return is written.
    fn early_leavers(of_the_group: bool, apart: bool) -> Shader {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let (steps, end) = (s.m.new_block(), s.m.new_block());
        let gone = if apart { s.m.new_block() } else { end };
        let c = condition(&mut s, entry, of_the_group, 7);
        s.m.terminate(entry, Term::CondBr(c, gone, steps));
        for _ in 0..6 {
            barrier(&mut s, steps, OWN);
        }
        s.m.terminate(steps, Term::Br(end));
        s.m.terminate(end, Term::Ret);
        if apart {
            s.m.terminate(gone, Term::Ret);
        }
        s
    }

    #[test]
    fn threads_that_leave_early_pass_the_barriers_of_the_others() {
        for apart in [false, true] {
            let mut s = early_leavers(false, apart);
            // (the condition holds for the lanes that leave)
            assert_eq!(WAVES.map(|w| arrivals(&s.m, w)), [0, 6, 6, 6, 6], "apart={apart}");
            assert_eq!(s.m.every_thread_waits(), (6, 0), "apart={apart}");
            assert_eq!(WAVES.map(|w| arrivals(&s.m, w)), [6; 5], "apart={apart}");
        }
    }

    #[test]
    fn a_group_that_leaves_together_needs_no_barriers() {
        let mut s = early_leavers(true, false);
        let blocks = s.m.blocks.len();
        assert_eq!(s.m.every_thread_waits(), (0, 0));
        assert_eq!(s.m.blocks.len(), blocks);
    }

    /// Only barriers the lowering added: the host waves of one console wave, which go the same
    /// way.
    #[test]
    fn a_program_without_barriers_of_its_own_is_left_alone() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let (inside, end) = (s.m.new_block(), s.m.new_block());
        let c = condition(&mut s, entry, false, 0);
        s.m.terminate(entry, Term::CondBr(c, inside, end));
        barrier(&mut s, inside, MEETING as u32);
        s.m.terminate(inside, Term::Br(end));
        s.m.terminate(end, Term::Ret);
        assert_eq!(s.m.every_thread_waits(), (0, 0));
    }

    /// A join takes its value from the new block, and barriers of both kinds count.
    #[test]
    fn a_join_behind_the_barriers_keeps_its_values() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let (inside, join) = (s.m.new_block(), s.m.new_block());
        let c = condition(&mut s, entry, false, 0);
        s.m.terminate(entry, Term::CondBr(c, inside, join));
        barrier(&mut s, inside, MEETING as u32);
        barrier(&mut s, inside, OWN);
        s.m.terminate(inside, Term::Br(join));
        let i32t = s.t.i32;
        let (one, two) = (s.m.i32(1), s.m.i32(2));
        let phi = s.m.phi(join, i32t);
        s.m.set_phi(phi, vec![(one, entry), (two, inside)]);
        barrier(&mut s, join, OWN);
        s.m.terminate(join, Term::Ret);

        assert_eq!(s.m.every_thread_waits(), (2, 0));
        assert_eq!(WAVES.map(|w| arrivals(&s.m, w)), [3; 5]);
        let Some(Term::CondBr(_, t, gate)) = s.m.blocks[entry].term else {
            panic!("the branch stays")
        };
        assert_eq!(t, inside);
        let Some(Term::CondBr(_, around, fill)) = s.m.blocks[gate].term else {
            panic!("the wave is asked before the barriers")
        };
        assert_eq!(around, join);
        let V::Inst(phi) = phi else { panic!() };
        let Op::Phi(incoming) = &s.m.insts[phi as usize].op else { panic!() };
        assert_eq!(incoming, &vec![(one, fill), (two, inside), (one, gate)]);
    }

    /// A loop with a barrier in it that each thread leaves on its own cannot be counted: the
    /// branch around it is left and said. The iteration limit's end is no way out.
    #[test]
    fn a_loop_of_barriers_is_left_and_counted() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let (head, latch, limit, end) =
            (s.m.new_block(), s.m.new_block(), s.m.new_block(), s.m.new_block());
        let c = condition(&mut s, entry, false, 0);
        s.m.terminate(entry, Term::CondBr(c, end, head));
        barrier(&mut s, head, OWN);
        let c = condition(&mut s, head, false, 1);
        s.m.terminate(head, Term::CondBr(c, limit, latch));
        s.m.terminate(limit, Term::Ret);
        let c = condition(&mut s, latch, false, 2);
        s.m.terminate(latch, Term::CondBr(c, head, end));
        s.m.terminate(end, Term::Ret);
        let blocks = s.m.blocks.len();
        let (put, left) = s.m.every_thread_waits();
        assert_eq!(put, 0);
        assert_eq!(left, 1, "the way around the loop");
        assert_eq!(s.m.blocks.len(), blocks);
    }
}
