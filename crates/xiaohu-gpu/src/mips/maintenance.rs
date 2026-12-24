//! Once a second while above the actual budget, try to empty whole heaps.
//! The store lock freezes eligibility. Only unused cache entries can go,
//! and no driver calls or GPU waits are needed to identify their heaps.

use std::collections::HashMap;

use super::{Name, Store, StoreTexture};
use crate::cardmem::Figures;
use crate::texheap::{self, Block};

const SWEEP_MS: u64 = 1000;
const WHOLE_HEAP_MILLI: u64 = 1000;

/// A texture on the kept side, with where it lies written beside its name.
///
/// The looks over all of them (up to many thousands, under the lock the
/// title's threads wait for) then read this map alone, not the store's entry
/// and the texture of each, which lie all over the memory.
#[derive(Clone, Copy, Debug)]
pub(super) struct Kept {
    pub(super) name: Name,
    /// Its heap and its bytes there. Both stay as they are while the texture
    /// lives. None: not known when it was kept; asked for at each look.
    place: Option<(u64, u64)>,
}

impl Kept {
    pub(super) fn of(name: Name, texture: &impl StoreTexture) -> Self {
        Self { name, place: texture.placement().map(|p| (p.heap(), p.bytes())) }
    }
}

impl From<Name> for Kept {
    fn from(name: Name) -> Self {
        Self { name, place: None }
    }
}

/// Cached occupancy and store eligibility at the last pressure sweep.
#[derive(Default)]
pub(super) struct Sweep {
    last_sparse: texheap::Sparse,
    next_ms: u64,
    checked_tick: Option<u64>,
}

impl Sweep {
    // Fragmented free bytes can hide a real device deficit. The cache's
    // reserve alone, or an unreported (zero) local budget, must never start
    // a block drain.
    fn due(&mut self, card: Figures, now: impl FnOnce() -> u64) -> Option<u64> {
        if card.budget == 0 || card.used <= card.budget {
            return None;
        }
        let now = now();
        if now < self.next_ms {
            return None;
        }
        self.next_ms = now.saturating_add(SWEEP_MS);
        Some(card.used - card.budget)
    }
}

impl<T: StoreTexture> Store<T> {
    /// The kept textures that lie in a heap of streamed textures, least
    /// recently kept first.
    pub(super) fn places(&self) -> impl Iterator<Item = KeptPiece> + '_ {
        self.kept.iter().filter_map(|(&since, kept)| {
            let (heap, bytes) = kept.place.or_else(|| {
                let entry = self.by_name.get(&kept.name).filter(|entry| entry.users == 0)?;
                entry.hosted.placement().map(|p| (p.heap(), p.bytes()))
            })?;
            (heap != 0).then_some(KeptPiece { since, heap, bytes })
        })
    }

    /// Drop complete cache-only heaps up to the device deficit.
    pub(super) fn compact(&mut self, frame: u64, card: Figures) -> u64 {
        if self.kept.is_empty() {
            return 0;
        }
        let Some(over) = self.sweep.due(card, crate::host::now_ms) else {
            return 0;
        };
        let Some((draining, changed)) = self.sweep.last_sparse.refresh(WHOLE_HEAP_MILLI) else {
            return 0;
        };
        let need = over.saturating_sub(draining);
        // A newly kept texture can complete a heap even with no pool mutation.
        if need == 0 {
            self.sweep.checked_tick = None;
            return 0;
        }
        if !changed && self.sweep.checked_tick == Some(self.tick) {
            return 0;
        }
        self.sweep.checked_tick = Some(self.tick);
        let mut selected = Vec::new();
        let rejected = select(
            self.sweep.last_sparse.blocks(),
            self.places(),
            texheap::block(),
            need,
            texheap::drain,
            |since| selected.push(since),
        );
        if rejected != 0 {
            crate::cardmem::Refusal::Rejected.record(rejected);
        }
        selected
            .into_iter()
            .filter_map(|since| self.drop_kept(frame, since, crate::cardmem::KeptDrop::Target))
            .sum()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KeptPiece {
    since: u64,
    pub(super) heap: u64,
    bytes: u64,
}

#[derive(Default)]
struct Group {
    bytes: u64,
    newest: u64,
    entries: Vec<u64>,
}

fn select(
    blocks: impl IntoIterator<Item = Block>,
    kept: impl IntoIterator<Item = KeptPiece>,
    size: u64,
    need: u64,
    mut drain: impl FnMut(Block) -> bool,
    mut evict: impl FnMut(u64),
) -> u64 {
    if need == 0 {
        return 0;
    }
    let mut rejected = 0;
    let mut groups = HashMap::<u64, Group>::new();
    for KeptPiece { since, heap, bytes } in kept {
        let group = groups.entry(heap).or_default();
        group.bytes = group.bytes.saturating_add(bytes);
        group.newest = group.newest.max(since);
        group.entries.push(since);
    }
    let mut candidates: Vec<_> = blocks
        .into_iter()
        .filter_map(|b| {
            let group = groups.get(&b.heap)?;
            (group.bytes == b.taken).then_some((b, group.newest))
        })
        .collect();
    // For equal bytes, do not evict a recently returned texture when
    // an entirely older heap will cover the same deficit.
    candidates.sort_unstable_by_key(|(b, newest)| (b.taken, *newest, b.pool, b.heap));
    let mut left = need;
    for (block, _) in candidates {
        if !drain(block) {
            rejected += 1;
            continue;
        }
        for &since in &groups[&block.heap].entries {
            evict(since);
        }
        left = left.saturating_sub(size);
        if left == 0 {
            break;
        }
    }
    rejected
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use super::*;
    use crate::texheap::Placement;
    const MIB: u64 = 1 << 20;

    /// A texture that counts how often it is asked where it lies.
    #[derive(Clone)]
    struct Placed(Arc<(Option<Placement>, AtomicUsize)>);

    impl Placed {
        fn at(place: Option<(u64, u64)>) -> Self {
            let placement = place.map(|(heap, bytes)| {
                let (piece, _) = crate::pieces::test_support::counted_resource();
                Placement::test_piece_at(piece.into(), heap, bytes)
            });
            Self(Arc::new((placement, AtomicUsize::new(0))))
        }

        fn asked(&self) -> usize {
            self.0.1.load(Relaxed)
        }
    }

    impl StoreTexture for Placed {
        fn same(&self, other: &Self) -> bool {
            Arc::ptr_eq(&self.0, &other.0)
        }

        fn unmade(&self) -> bool {
            false
        }

        fn bytes(&self) -> Option<u64> {
            Some(MIB)
        }

        fn placement(&self) -> Option<&Placement> {
            self.0.1.fetch_add(1, Relaxed);
            self.0.0.as_ref()
        }

        fn leaving(&self) -> bool {
            false
        }
    }

    #[test]
    fn a_look_over_the_kept_textures_finds_what_each_would_say_and_asks_none() {
        let mut store = Store::<Placed> { limit: u64::MAX, ..Store::default() };
        // The third has no piece of a heap, the fourth's heap is not known.
        let places = [Some((7, 3 * MIB)), Some((9, MIB)), None, Some((0, MIB)), Some((7, MIB))];
        let textures = places.map(Placed::at);
        for (n, texture) in textures.iter().enumerate() {
            let name = Name { path: 1, index: n as u32, first: 0 };
            assert!(store.enter_at(name, [0; 14], texture, None, 1, false));
            assert!(store.release_at(name, texture, 1, false));
        }
        let asked = || textures.each_ref().map(Placed::asked);
        let before = asked();
        let beside: Vec<KeptPiece> = store.places().collect();
        // Only the one that said nothing when it was kept is asked again.
        let mut expected = before;
        expected[2] += 1;
        assert_eq!(asked(), expected);
        let piece = |since, heap, bytes| KeptPiece { since, heap, bytes };
        assert_eq!(beside, [piece(1, 7, 3 * MIB), piece(2, 9, MIB), piece(5, 7, MIB)]);

        // Kept with the name alone, each is asked: the same places.
        for kept in store.kept.values_mut() {
            *kept = kept.name.into();
        }
        assert_eq!(store.places().collect::<Vec<_>>(), beside);
    }

    #[test]
    fn block_evict_ignores_the_reserve_and_checks_at_most_once_a_second() {
        let mut sweep = Sweep::default();
        for gib in [8, 12, 24, 32] {
            let budget = gib << 30;
            let mut card = Figures {
                budget,
                system: budget,
                used: budget - MIB,
            };
            assert_eq!(sweep.due(card, || panic!("under budget")), None);
            card.used = budget;
            assert_eq!(sweep.due(card, || panic!("at budget")), None);
        }
        let zero_budget = Figures {
            budget: 0,
            system: 0,
            used: 4 << 30,
        };
        assert_eq!(sweep.due(zero_budget, || panic!("zero budget")), None);
        let card = Figures {
            budget: 8 << 30,
            system: 8 << 30,
            used: (8 << 30) + MIB,
        };
        assert_eq!(sweep.due(card, || 100), Some(MIB));
        assert_eq!(sweep.due(card, || 1099), None);
        assert_eq!(sweep.due(card, || 1100), Some(MIB));
    }

    #[test]
    fn block_evict_uses_whole_thinnest_heaps_across_pools_only_over_budget() {
        let blocks = [
            Block {
                heap: 1,
                pool: 0,
                taken: 20 * MIB,
            },
            Block {
                heap: 2,
                pool: 2,
                taken: 4 * MIB,
            },
            Block {
                heap: 3,
                pool: 0,
                taken: MIB,
            },
            Block {
                heap: 4,
                pool: 2,
                taken: 6 * MIB,
            },
        ];
        // Block 3 also holds a live texture, so dropping its cache cannot empty it.
        let kept = [
            (10, 1, 20 * MIB),
            (11, 2, MIB),
            (12, 3, MIB / 2),
            (13, 4, 6 * MIB),
            (14, 2, 3 * MIB),
        ]
        .map(|(since, heap, bytes)| KeptPiece { since, heap, bytes });
        for size in [32 * MIB, 64 * MIB] {
            for (over, pending, expected) in [
                (0, 0, vec![]),
                (size, size, vec![]),
                (size, 0, vec![11, 14]),
                (size + 1, 0, vec![11, 14, 13]),
                (2 * size, size, vec![11, 14]),
            ] {
                let mut selected = Vec::new();
                let rejected = select(
                    blocks,
                    kept,
                    size,
                    over.saturating_sub(pending),
                    |_| true,
                    |id| selected.push(id),
                );
                assert_eq!(rejected, 0);
                assert_eq!(
                    selected, expected,
                    "size={size}, over={over}, pending={pending}"
                );
            }
        }
    }

    #[test]
    fn equal_size_prefers_the_heap_with_the_oldest_last_return() {
        let blocks = [1, 2].map(|heap| Block { pool: 0, heap, taken: 2 * MIB });
        let kept = [(1, 1), (8, 1), (4, 2), (5, 2)]
            .map(|(since, heap)| KeptPiece { since, heap, bytes: MIB });
        let mut dropped = Vec::new();
        select(blocks, kept, 64 * MIB, 1, |_| true, |id| dropped.push(id));
        assert_eq!(dropped, [4, 5]);
    }

    #[test]
    fn compaction_refusals_count_only_the_attempted_reason() {
        let blocks = [1, 2, 3, 4].map(|heap| Block {
            pool: 0,
            heap,
            taken: MIB,
        });
        let mut selected = Vec::new();
        let rejected = select(
            blocks,
            [1, 2, 3, 4].map(|id| KeptPiece {
                since: id,
                heap: id,
                bytes: MIB,
            }),
            32 * MIB,
            1,
            |b| b.heap == 3,
            |id| selected.push(id),
        );
        assert_eq!(selected, [3]);
        assert_eq!(rejected, 2, "the fourth heap was never tried");
    }
}
