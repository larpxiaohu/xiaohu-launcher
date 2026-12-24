//! The same number of group barriers on both sides of a branch, for a thread group of several
//! console waves of which each runs as two host waves of 32 lanes.
//!
//! The two host waves of a console wave give each other their halves of a wave-wide value
//! through group memory, with group barriers the lowering adds (`Lower::group_sync`). A group
//! barrier waits for the whole group, but a branch on such a value is one console wave's own
//! decision: the waves of a group that go around code with exchanges in it pass fewer barriers
//! than the waves that run it. From there on the group's barriers are no longer the same ones for
//! all: the program's own barrier of one wave meets an added one of another, and what stands
//! behind the program's own barrier reads group memory the other wave has not written yet.
//! (`CS_ShadowUnifiedClearRaster`, 0c028454b58543f0: each wave of a 16 x 16 tile asks at 0x6cc
//! whether one of its lanes is in shadow, and only then takes the least and greatest distance
//! over the wave, four barriers; behind the program's barrier at 0x81c thread 0 reads what the
//! four waves wrote and stores the tile's word.)
//!
//! [`Module::even_barriers`] gives the side with fewer added barriers the missing ones, in a
//! block of their own on the branch's edge. They order nothing and carry nothing: the waves on
//! that side only take part in the meetings of the others.

mod every;

use super::{Module, Op, Term, successors};

/// `dx.op.barrier`.
const BARRIER: i64 = 80;
/// The bit of a barrier's mode that waits for the group's threads.
const WAIT: i64 = 1;

impl Module {
    /// Whether instruction `i` is a `dx.op.barrier`. Its own reading of the call: this pass
    /// belongs to every program, the lane pairs' helpers only to those that use them.
    fn is_barrier(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.") => {
                args.first().and_then(|&a| self.int_value(a)) == Some(BARRIER)
            }
            _ => false,
        }
    }

    /// Makes both sides of a branch pass the same number of group barriers of mode `added`,
    /// for each branch whose sides meet again. Returns the number of barriers put in.
    ///
    /// Left as it is: a branch with a side that ends the program or leaves a loop (there is no
    /// place where the waves are counted alike again, and none where a wave that has ended
    /// would read what the others write), a branch with no waiting barrier behind the place
    /// where its sides meet (nothing is counted there any more: the barriers would only cost
    /// time), a side with a loop in it or with ways through it that differ, and a side with a
    /// barrier of another mode that waits. That is the program's own, so the console's waves
    /// take that branch together. (A program that writes no view has its own barriers in the
    /// added mode. They count as added ones then, on a side no wave of the group takes alone.)
    pub(crate) fn even_barriers(&mut self, added: u32) -> usize {
        let n = self.blocks.len();
        // Per block: the added barriers in it, `None` with another that waits.
        let mut own: Vec<Option<usize>> = vec![Some(0); n];
        let mut like = None;
        for b in 0..n {
            for &i in &self.blocks[b].body {
                let Op::Call(_, args) = &self.insts[i as usize].op else {
                    continue;
                };
                if !self.is_barrier(i) {
                    continue;
                }
                match args.get(1).and_then(|&m| self.int_value(m)) {
                    Some(mode) if mode == i64::from(added) => {
                        like = Some(i);
                        own[b] = own[b].map(|k| k + 1);
                    }
                    Some(mode) if mode & WAIT == 0 => {}
                    _ => own[b] = None,
                }
            }
        }
        let Some(like) = like else {
            return 0;
        };
        let to: Vec<Vec<usize>> = (0..n).map(|b| successors(self.blocks[b].term).to_vec()).collect();
        let order = forward_order(&to);
        let mut place = vec![usize::MAX; n];
        for (at, &b) in order.iter().enumerate() {
            place[b] = at;
        }
        // (a block that ends the program with no barrier left is no way on: the early ends and
        // loop limits inside a side would otherwise hide where its other ways meet. The end a
        // loop's last block leaves to stays: it is that block's one way on.)
        let on: Vec<Vec<usize>> = to
            .iter()
            .enumerate()
            .map(|(b, next)| {
                let kept: Vec<usize> = next
                    .iter()
                    .copied()
                    .filter(|&t| !(to[t].is_empty() && own[t] == Some(0)))
                    .collect();
                if kept.iter().any(|&t| place[t] > place[b]) { kept } else { next.clone() }
            })
            .collect();
        let meet = rejoins(&on);
        // Whether a barrier that waits lies in a block or on some way on from it.
        let mut waits: Vec<bool> = own.iter().map(|&k| k != Some(0)).collect();
        let mut more = true;
        while more {
            more = false;
            for &b in order.iter().rev() {
                if !waits[b] && to[b].iter().any(|&t| waits[t]) {
                    waits[b] = true;
                    more = true;
                }
            }
        }
        // The barriers put on edges so far, (from, to, how many): the branches inside a side
        // come before the one around it.
        let mut put: Vec<(usize, usize, usize)> = Vec::new();
        for &b in order.iter().rev() {
            let [t, f] = on[b][..] else {
                continue;
            };
            let join = meet[b];
            if t == f || join >= n || !waits[join] {
                continue;
            }
            let side = |from: usize| self.barriers_to(from, join, b, &own, &on, &place, &put);
            let (Some(x), Some(y)) = (side(t), side(f)) else {
                continue;
            };
            if x != y {
                put.push((b, if x < y { t } else { f }, x.abs_diff(y)));
            }
        }
        let mut count = 0;
        for &(from, next, missing) in &put {
            self.barriers_on_edge(from, next, missing, like);
            count += missing;
        }
        self.evened |= count > 0;
        count
    }

    /// Puts a block with `missing` copies of the barrier `like` on the way from the branch
    /// that ends block `from` to `next`, whose joins then take their values from it. Returns
    /// the new block.
    fn barriers_on_edge(&mut self, from: usize, next: usize, missing: usize, like: u32) -> usize {
        let edge = self.new_block();
        let (ty, op) = {
            let inst = &self.insts[like as usize];
            (inst.ty, inst.op.clone())
        };
        for _ in 0..missing {
            self.push(edge, ty, op.clone());
        }
        self.terminate(edge, Term::Br(next));
        if let Some(Term::CondBr(cond, t, f)) = self.blocks[from].term {
            let through = |s: usize| if s == next { edge } else { s };
            self.terminate(from, Term::CondBr(cond, through(t), through(f)));
        }
        for k in 0..self.blocks[next].phis.len() {
            let phi = self.blocks[next].phis[k];
            if let Op::Phi(incoming) = &mut self.insts[phi as usize].op {
                for (_, q) in incoming.iter_mut().filter(|x| x.1 == from) {
                    *q = edge;
                }
            }
        }
        edge
    }

    /// The added barriers on every way from `from` to `join`, a side of the branch that ends
    /// block `branch`; `None` where the ways differ, one goes round, or one passes a barrier
    /// that is not an added one.
    #[allow(clippy::too_many_arguments)]
    fn barriers_to(
        &self,
        from: usize,
        join: usize,
        branch: usize,
        own: &[Option<usize>],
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
        let mut behind: Vec<Option<usize>> = vec![None; on.len()];
        behind[join] = Some(0);
        for &b in &blocks {
            let mut all = None;
            for &t in &on[b] {
                if t != join && place[t] <= place[b] {
                    return None;
                }
                let edge = put.iter().find(|p| (p.0, p.1) == (b, t)).map_or(0, |p| p.2);
                let ahead = behind[t]? + edge;
                if *all.get_or_insert(ahead) != ahead {
                    return None;
                }
            }
            behind[b] = Some(all? + own[b]?);
        }
        behind[from]
    }
}

/// The blocks reached from block 0 in reverse postorder, `to` being each block's ways on.
fn forward_order(to: &[Vec<usize>]) -> Vec<usize> {
    let mut order = Vec::new();
    if to.is_empty() {
        return order;
    }
    let mut seen = vec![false; to.len()];
    let mut stack = vec![(0usize, 0usize)];
    seen[0] = true;
    while let Some(top) = stack.last_mut() {
        let (b, k) = *top;
        top.1 += 1;
        match to[b].get(k) {
            Some(&t) if !seen[t] => {
                seen[t] = true;
                stack.push((t, 0));
            }
            Some(_) => {}
            None => {
                order.push(b);
                stack.pop();
            }
        }
    }
    order.reverse();
    order
}

/// Per block: the first block every way on from it comes through (its immediate
/// post-dominator); the number of blocks where that is only the program's end, `usize::MAX`
/// for a block with no way to the end.
fn rejoins(on: &[Vec<usize>]) -> Vec<usize> {
    let n = on.len();
    let end = [n];
    let next = |b: usize| -> &[usize] { if on[b].is_empty() { &end } else { &on[b] } };
    let mut back: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
    for b in 0..n {
        for &t in next(b) {
            back[t].push(b);
        }
    }
    // A walk from the end against the edges, in postorder.
    let mut order = Vec::new();
    let mut place = vec![usize::MAX; n + 1];
    let mut seen = vec![false; n + 1];
    let mut stack = vec![(n, 0usize)];
    seen[n] = true;
    while let Some(top) = stack.last_mut() {
        let (b, k) = *top;
        top.1 += 1;
        match back[b].get(k) {
            Some(&q) if !seen[q] => {
                seen[q] = true;
                stack.push((q, 0));
            }
            Some(_) => {}
            None => {
                place[b] = order.len();
                order.push(b);
                stack.pop();
            }
        }
    }
    let mut meet = vec![usize::MAX; n + 1];
    meet[n] = n;
    let mut changed = true;
    while changed {
        changed = false;
        for &b in order.iter().rev().skip(1) {
            let mut one = usize::MAX;
            for &t in next(b) {
                if meet[t] == usize::MAX {
                    continue;
                }
                if one == usize::MAX {
                    one = t;
                    continue;
                }
                let mut other = t;
                while one != other {
                    while place[one] < place[other] {
                        one = meet[one];
                    }
                    while place[other] < place[one] {
                        other = meet[other];
                    }
                }
            }
            if one != usize::MAX && meet[b] != one {
                meet[b] = one;
                changed = true;
            }
        }
    }
    meet
}

#[cfg(test)]
mod tests {
    use super::super::opt::{DEFAULT, DXIL_BARRIERS};
    use super::super::{Attr, V, pred};
    use super::*;
    use crate::emit::shader::Shader;

    /// The mode of the barriers the lowering adds, and of a program's own that also fences views.
    const ADDED: u32 = 1 | 8;
    const OWN: u32 = 1 | 2 | 8;

    fn barrier(s: &mut Shader, b: usize, mode: u32) {
        let void = s.t.void;
        let mode = s.m.i32(mode);
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
    }

    /// A condition of its own in block `b`.
    fn condition(s: &mut Shader, b: usize, k: u32) -> V {
        let i32t = s.t.i32;
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let k = s.m.i32(k);
        s.m.cmp(b, pred::EQ, lane, k)
    }

    /// The waiting barriers on each way from the entry to the end of a module without loops.
    fn ways(m: &Module) -> Vec<usize> {
        let mut out = Vec::new();
        let mut work = vec![(0usize, 0usize)];
        while let Some((b, passed)) = work.pop() {
            let here = m.blocks[b].body.iter().filter(|&&i| m.is_barrier(i)).count();
            let next = successors(m.blocks[b].term);
            if next.is_empty() {
                out.push(passed + here);
            }
            work.extend(next.iter().map(|&t| (t, passed + here)));
        }
        out
    }

    /// `if (some lane of this wave) { two exchanges }`, a value joined behind it, the
    /// program's own barrier: the waves that skip pass the same barriers, and the join takes
    /// its value from the new edge.
    #[test]
    fn a_wave_that_skips_an_exchange_passes_its_barriers() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let (inside, join) = (s.m.new_block(), s.m.new_block());
        let c = condition(&mut s, entry, 0);
        s.m.terminate(entry, Term::CondBr(c, inside, join));
        for _ in 0..4 {
            barrier(&mut s, inside, ADDED);
        }
        s.m.terminate(inside, Term::Br(join));
        let i32t = s.t.i32;
        let (one, two) = (s.m.i32(1), s.m.i32(2));
        let phi = s.m.phi(join, i32t);
        s.m.set_phi(phi, vec![(one, entry), (two, inside)]);
        barrier(&mut s, join, OWN);
        s.m.terminate(join, Term::Ret);

        assert_eq!(s.m.even_barriers(ADDED), 4);
        assert_eq!(ways(&s.m), vec![5, 5]);
        let Some(Term::CondBr(_, t, edge)) = s.m.blocks[entry].term else {
            panic!("the branch stays")
        };
        assert_eq!(t, inside);
        assert_ne!(edge, join);
        let V::Inst(phi) = phi else { panic!() };
        let Op::Phi(incoming) = &s.m.insts[phi as usize].op else { panic!() };
        assert_eq!(incoming, &vec![(one, edge), (two, inside)]);
        // even now: nothing more to do
        assert_eq!(s.m.even_barriers(ADDED), 0);
        // and the pass that takes barriers out for having no access between them keeps off
        s.m.optimise_with_dxil(DEFAULT, DXIL_BARRIERS, false);
        assert_eq!(ways(&s.m), vec![5, 5]);
    }

    /// Nothing waits behind the place where the sides meet: a wave that skips the exchange
    /// only goes on to its end, and gets no barriers.
    #[test]
    fn a_branch_with_no_barrier_behind_it_is_left_alone() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let (inside, join) = (s.m.new_block(), s.m.new_block());
        barrier(&mut s, entry, ADDED);
        let c = condition(&mut s, entry, 0);
        s.m.terminate(entry, Term::CondBr(c, inside, join));
        barrier(&mut s, inside, ADDED);
        s.m.terminate(inside, Term::Br(join));
        // (a barrier that only orders memory waits for nobody)
        barrier(&mut s, join, 8);
        s.m.terminate(join, Term::Ret);
        let blocks = s.m.blocks.len();
        assert_eq!(s.m.even_barriers(ADDED), 0);
        assert_eq!(s.m.blocks.len(), blocks);
    }

    /// A branch inside a side of another: the inner one first, then the outer one with what
    /// the inner one got.
    #[test]
    fn a_branch_inside_a_side_is_evened_before_the_one_around_it() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let (outer, inner, back, join) =
            (s.m.new_block(), s.m.new_block(), s.m.new_block(), s.m.new_block());
        let c = condition(&mut s, entry, 0);
        s.m.terminate(entry, Term::CondBr(c, join, outer));
        barrier(&mut s, outer, ADDED);
        let c = condition(&mut s, outer, 1);
        s.m.terminate(outer, Term::CondBr(c, back, inner));
        barrier(&mut s, inner, ADDED);
        barrier(&mut s, inner, ADDED);
        s.m.terminate(inner, Term::Br(back));
        s.m.terminate(back, Term::Br(join));
        barrier(&mut s, join, OWN);
        s.m.terminate(join, Term::Ret);

        assert_eq!(s.m.even_barriers(ADDED), 2 + 3);
        assert_eq!(ways(&s.m), vec![4, 4, 4]);
    }

    /// The program's own barrier on a side says that the group goes there together.
    #[test]
    fn a_side_with_the_programs_own_barrier_is_left_alone() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let (inside, join) = (s.m.new_block(), s.m.new_block());
        barrier(&mut s, entry, ADDED);
        let c = condition(&mut s, entry, 0);
        s.m.terminate(entry, Term::CondBr(c, inside, join));
        barrier(&mut s, inside, ADDED);
        barrier(&mut s, inside, OWN);
        s.m.terminate(inside, Term::Br(join));
        barrier(&mut s, join, OWN);
        s.m.terminate(join, Term::Ret);
        let blocks = s.m.blocks.len();
        assert_eq!(s.m.even_barriers(ADDED), 0);
        assert_eq!(s.m.blocks.len(), blocks);
    }

    /// A side that ends the program, and a loop with an exchange in it: no place where the
    /// waves are counted alike again. A branch inside the loop's body is evened.
    #[test]
    fn ends_and_loops_are_left_alone_but_not_a_branch_in_a_loop() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let (gone, head, inside, latch, end) = (
            s.m.new_block(),
            s.m.new_block(),
            s.m.new_block(),
            s.m.new_block(),
            s.m.new_block(),
        );
        let c = condition(&mut s, entry, 0);
        s.m.terminate(entry, Term::CondBr(c, gone, head));
        s.m.terminate(gone, Term::Ret);
        barrier(&mut s, head, ADDED);
        let c = condition(&mut s, head, 1);
        s.m.terminate(head, Term::CondBr(c, inside, latch));
        barrier(&mut s, inside, ADDED);
        s.m.terminate(inside, Term::Br(latch));
        let c = condition(&mut s, latch, 2);
        s.m.terminate(latch, Term::CondBr(c, head, end));
        s.m.terminate(end, Term::Ret);
        assert_eq!(s.m.even_barriers(ADDED), 1);
        assert!(matches!(s.m.blocks[entry].term, Some(Term::CondBr(_, t, f)) if (t, f) == (gone, head)));
        assert!(matches!(s.m.blocks[latch].term, Some(Term::CondBr(_, t, f)) if (t, f) == (head, end)));
        let Some(Term::CondBr(_, t, edge)) = s.m.blocks[head].term else {
            panic!("the branch stays")
        };
        assert_eq!(t, inside);
        assert!(matches!(s.m.blocks[edge].term, Some(Term::Br(b)) if b == latch));
    }
}
