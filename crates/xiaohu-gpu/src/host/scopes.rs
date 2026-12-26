//! The ExecuteCommandLists calls inside a submission's existing fence groups.

#[derive(Default)]
pub(super) struct Scopes {
    named: super::FastMap<usize, bool>,
    pool_spans: Vec<(crate::poolheap::PoolSpan, bool)>,
    cuts: Vec<usize>,
}

impl Scopes {
    pub(super) fn end(&mut self) {
        self.named.clear();
        self.pool_spans.clear();
    }

    /// The calls begun anew so far.
    pub(super) fn cuts(&self) -> usize {
        self.cuts.len()
    }

    /// Forces a new `ExecuteCommandLists` call at `at` and clears tracked
    /// per-scope uses so a mid-submission alias-pool discard-init list never
    /// shares an execution scope with earlier lists in the submission.
    pub(super) fn cut(&mut self, at: usize) {
        if at > 0 && self.cuts.last().copied() != Some(at) {
            self.cuts.push(at);
        }
        self.named.clear();
        self.pool_spans.clear();
    }

    pub(super) fn title(
        &mut self,
        first: usize,
        named: impl IntoIterator<Item = (usize, [bool; 2], Option<crate::poolheap::PoolSpan>), IntoIter: Clone>,
    ) {
        let uses = named
            .into_iter()
            .map(|(copy, [before, after], span)| (copy, before, after, span));
        if crate::barriers::scope_cut_with_spans(&mut self.named, &mut self.pool_spans, uses) {
            self.cuts.push(first);
        }
    }

    pub(super) fn copyback<T>(
        &mut self,
        lists: &mut Vec<T>,
        list: T,
        sources: &[(usize, bool, bool, Option<crate::poolheap::PoolSpan>)],
    ) {
        if crate::barriers::scope_cut_with_spans(&mut self.named, &mut self.pool_spans, sources.iter().copied()) {
            self.cuts.push(lists.len());
        }
        lists.push(list);
    }

    pub(super) fn execute<T>(&self, lists: &[T], base: usize, mut call: impl FnMut(&[T])) {
        self.execute_ranges(lists, base, |_, slice| call(slice));
    }

    pub(super) fn execute_ranges<T>(
        &self,
        lists: &[T],
        base: usize,
        mut call: impl FnMut(std::ops::Range<usize>, &[T]),
    ) {
        let mut from = 0;
        for &cut in &self.cuts {
            let at = cut.saturating_sub(base).min(lists.len());
            if at > from {
                call(base + from..base + at, &lists[from..at]);
                from = at;
            }
        }
        if from < lists.len() {
            call(base + from..base + lists.len(), &lists[from..]);
        }
    }
}

pub(super) fn fence_groups<T, E>(
    lists: &[T],
    ends: &[usize],
    mut send: impl FnMut(&[T], usize, bool) -> Result<u64, E>,
) -> Result<(Vec<u64>, u64), E> {
    let mut marks = Vec::with_capacity(ends.len());
    let mut start = 0;
    for &end in ends {
        marks.push(send(&lists[start..end], start, false)?);
        start = end;
    }
    Ok((marks, send(&lists[start..], start, true)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Event {
        Execute(Vec<&'static str>),
        Signal(u64),
    }

    fn submit(
        scopes: &Scopes,
        lists: &[&'static str],
        ends: &[usize],
    ) -> (Vec<Event>, Vec<u64>, u64) {
        let mut events = Vec::new();
        let mut fence = 40;
        let (marks, last) = fence_groups(lists, ends, |group, base, _last| {
            scopes.execute(group, base, |call| {
                events.push(Event::Execute(call.to_vec()))
            });
            fence += 1;
            events.push(Event::Signal(fence));
            Ok::<_, std::convert::Infallible>(fence)
        })
        .unwrap();
        (events, marks, last)
    }

    #[test]
    fn barriers_cut_a_shader_read_without_a_barrier_before_sync_none() {
        use Event::*;
        let mut scopes = Scopes::default();
        // Only the keys from HostList::uses; no title barrier in the first list.
        scopes.title(0, [(7, [false; 2], None)]);
        scopes.title(1, [(7, [true, false], None)]);
        assert_eq!(
            submit(&scopes, &["shader read", "from undefined"], &[]),
            (
                vec![
                    Execute(vec!["shader read"]),
                    Execute(vec!["from undefined"]),
                    Signal(41)
                ],
                vec![],
                41,
            )
        );
    }

    #[test]
    fn barriers_do_not_split_work_for_an_access_before_a_group_fence() {
        use Event::*;
        let mut scopes = Scopes::default();
        scopes.title(0, [(7, [false; 2], None)]);
        scopes.end();
        scopes.title(1, [(8, [false; 2], None)]);
        scopes.title(2, [(7, [true, false], None)]);
        assert_eq!(
            submit(&scopes, &["read", "unrelated", "from undefined"], &[1]),
            (
                vec![
                    Execute(vec!["read"]),
                    Signal(41),
                    Execute(vec!["unrelated", "from undefined"]),
                    Signal(42)
                ],
                vec![41],
                42,
            )
        );
    }

    #[test]
    fn barriers_cut_generated_copyback_after_discard_without_moving_fence_marks() {
        use Event::*;
        let mut lists = vec!["value write", "prelude", "discard"];
        let mut scopes = Scopes::default();
        scopes.title(1, [(7, [false, true], None)]);
        scopes.copyback(&mut lists, "readback", &[(7, true, true, None)]);
        // The late value write is marked immediately. Neither the cut before
        // the copy nor its return to UNDEFINED adds a signal of its own.
        assert_eq!(
            submit(&scopes, &lists, &[1]),
            (
                vec![
                    Execute(vec!["value write"]),
                    Signal(41),
                    Execute(vec!["prelude", "discard"]),
                    Execute(vec!["readback"]),
                    Signal(42)
                ],
                vec![41],
                42,
            )
        );
        // Synchronous, untimed: only the fence at the end of the submission.
        assert_eq!(
            submit(&scopes, &lists, &[]),
            (
                vec![
                    Execute(vec!["value write", "prelude", "discard"]),
                    Execute(vec!["readback"]),
                    Signal(41)
                ],
                vec![],
                41,
            )
        );
    }

    #[test]
    fn explicit_cut_separates_mid_submission_init_list_from_prior_readers() {
        use Event::*;
        let mut scopes = Scopes::default();
        scopes.title(0, [(1, [false; 2], None)]);
        scopes.cut(1);
        scopes.cut(2);
        scopes.title(2, [(2, [true, false], None)]);
        assert_eq!(
            submit(&scopes, &["read_A", "discard_B", "use_B"], &[]),
            (
                vec![
                    Execute(vec!["read_A"]),
                    Execute(vec!["discard_B"]),
                    Execute(vec!["use_B"]),
                    Signal(41),
                ],
                vec![],
                41,
            )
        );
    }

    #[test]
    fn overlapping_pool_spans_cut_execution_scope_on_split_barriers() {
        use crate::poolheap::PoolSpan;
        use Event::*;

        let span_a = PoolSpan { pool_id: 1, heap: 0, offset: 0, size: 4 << 20, has_overlap: true };
        let span_b = PoolSpan { pool_id: 1, heap: 0, offset: 2 << 20, size: 4 << 20, has_overlap: true };
        let span_c = PoolSpan { pool_id: 1, heap: 0, offset: 8 << 20, size: 4 << 20, has_overlap: true };

        // 1. List 0 ends texture A with SyncAfter=NONE; List 1 uses DIFFERENT texture B
        // overlapping A's heap span -> must cut ExecuteCommandLists between them.
        let mut scopes = Scopes::default();
        scopes.title(0, [(1, [false, true], Some(span_a))]);
        scopes.title(1, [(2, [false, false], Some(span_b))]);
        assert_eq!(
            submit(&scopes, &["release_A_none", "use_overlapping_B"], &[]),
            (
                vec![
                    Execute(vec!["release_A_none"]),
                    Execute(vec!["use_overlapping_B"]),
                    Signal(41),
                ],
                vec![],
                41,
            )
        );

        // 2. List 0 uses A without NONE; List 1 takes overlapping B with SyncBefore=NONE -> cut.
        let mut scopes = Scopes::default();
        scopes.title(0, [(1, [false, false], Some(span_a))]);
        scopes.title(1, [(2, [true, false], Some(span_b))]);
        assert_eq!(
            submit(&scopes, &["use_A", "take_overlapping_B_none"], &[]),
            (
                vec![
                    Execute(vec!["use_A"]),
                    Execute(vec!["take_overlapping_B_none"]),
                    Signal(41),
                ],
                vec![],
                41,
            )
        );

        // 3. Disjoint pool span C does NOT force a cut even after A's SyncAfter=NONE.
        let mut scopes = Scopes::default();
        scopes.title(0, [(1, [false, true], Some(span_a))]);
        scopes.title(1, [(3, [true, false], Some(span_c))]);
        assert_eq!(
            submit(&scopes, &["release_A_none", "take_disjoint_C_none"], &[]),
            (
                vec![
                    Execute(vec!["release_A_none", "take_disjoint_C_none"]),
                    Signal(41),
                ],
                vec![],
                41,
            )
        );

        // 4. Overlapping spans with NO NONE sides do NOT force an unnecessary cut.
        let mut scopes = Scopes::default();
        scopes.title(0, [(1, [false, false], Some(span_a))]);
        scopes.title(1, [(2, [false, false], Some(span_b))]);
        assert_eq!(
            submit(&scopes, &["synced_A", "synced_B"], &[]),
            (vec![Execute(vec!["synced_A", "synced_B"]), Signal(41)], vec![], 41)
        );
    }

    #[test]
    fn execute_ranges_respects_fence_groups_and_scope_cuts_for_barrier_dropping() {
        use crate::barriers::drop_covered::{BarrierRun, ListKind, plan_execute_group};
        use crate::barriers::{
            ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, Global, SYNC_COMPUTE_SHADING,
        };

        let mut uav = BarrierRun::empty();
        uav.push(Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        });

        // 5 lists across 2 fence groups (`ends = &[2]`) and 1 scope cut at index 4:
        // Group 0 (0..2): [Work(tail=FULL), Barriers(UAV)] -> Barriers(UAV) dropped (same ExecuteCommandLists)
        // Group 1 (2..5) split by cut at 4:
        //   Slice (2..4): [Barriers(UAV), Work(tail=FULL)] -> Barriers(UAV) NOT covered by group 0's FULL!
        //   Slice (4..5): [Barriers(UAV)] -> NOT covered across scope cut at 4!
        let names = ["w0_full_tail", "b1_uav", "b2_uav", "w3_full_tail", "b4_uav"];
        let kinds = [
            ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::full() },
            ListKind::Barriers { run: uav, is_sync: false },
            ListKind::Barriers { run: uav, is_sync: false },
            ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::full() },
            ListKind::Barriers { run: uav, is_sync: false },
        ];
        let mut scopes = Scopes::default();
        scopes.cut(4);

        let mut executed: Vec<Vec<&'static str>> = Vec::new();
        let mut decisions = Vec::new();
        fence_groups(&names, &[2], |group, base, _last| {
            scopes.execute_ranges(group, base, |range, call| {
                plan_execute_group(&kinds[range], &mut decisions);
                let kept: Vec<&'static str> = call
                    .iter()
                    .zip(decisions.iter())
                    .filter(|(_, d)| !d.is_dropped())
                    .map(|(&name, _)| name)
                    .collect();
                if !kept.is_empty() {
                    executed.push(kept);
                }
            });
            Ok::<_, std::convert::Infallible>(0u64)
        })
        .unwrap();

        assert_eq!(
            executed,
            vec![
                vec!["w0_full_tail"],
                vec!["b2_uav", "w3_full_tail"],
                vec!["b4_uav"],
            ]
        );
    }
}
