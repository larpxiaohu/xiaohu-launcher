//! Which title slots of a view heap may show a resource placed in the
//! title's alias pool (`crate::poolheap`).
//!
//! When the title places its pool again (a change of scale, of the upscaler,
//! of the world), the slots that go on showing a resource of the old layout
//! are looked for up to eleven times in 45 seconds, under the submission lock.
//! A view heap has 600,000 title slots and more, and each look took the lock
//! of every one of them. With `XIAOHU_POOL_SLOT_MARKS` a look goes over the
//! marked slots alone.
//!
//! No slot is missed:
//! - A resource is noted ([`note_placed`]) as it is made to hold its heap
//!   (`crate::poolheap::hold_in_pool`), before anything else knows of it, and
//!   is never forgotten. So whoever puts one in a slot finds it noted.
//! - A slot's mark is set or cleared under the lock of what the slot keeps, as
//!   that changes ([`PoolSlots::shows`]). A slot filled before a look began is
//!   marked by then; one filled during it is as one filled behind the old
//!   walk, and the next look finds it.
//! - A mark says "may": two resources can fall on one note, and an address is
//!   used again. The look asks the resource itself, as before.

use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

/// 2^18 notes, 32 KiB. A layout has a few hundred resources, and a new one's
/// often get the addresses of the one before.
const NOTES: usize = 4096;
static PLACED: [AtomicU64; NOTES] = [const { AtomicU64::new(0) }; NOTES];

/// The word and the bit of the resource at `address`.
#[inline]
fn note_of(address: usize) -> (usize, u64) {
    let hash = (address as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 46;
    ((hash >> 6) as usize, 1 << (hash & 63))
}

/// The resource at `address` lies in a heap of the alias pool.
pub(crate) fn note_placed(address: usize) {
    let (word, bit) = note_of(address);
    PLACED[word].fetch_or(bit, Release);
}

/// Whether the resource at `address` may lie in a heap of the alias pool.
#[inline]
pub(super) fn may_be_placed(address: usize) -> bool {
    let (word, bit) = note_of(address);
    PLACED[word].load(Acquire) & bit != 0
}

/// The marks of a view heap's title slots.
pub(super) struct PoolSlots {
    count: u32,
    /// A bit a slot; empty without the switch, and in a sampler heap.
    marks: Box<[AtomicU64]>,
    /// Slots given out to look at.
    #[cfg(test)]
    pub(super) looked: AtomicU64,
}

impl PoolSlots {
    /// For `count` title slots that show nothing. Not `marked`: every slot is
    /// looked at.
    pub(super) fn new(count: u32, marked: bool) -> Self {
        let words = if marked { (count as usize).div_ceil(64) } else { 0 };
        Self {
            count,
            marks: (0..words).map(|_| AtomicU64::new(0)).collect(),
            #[cfg(test)]
            looked: AtomicU64::new(0),
        }
    }

    /// Slot `index` keeps the resource at this address from now on. Called
    /// under the lock of what the slot keeps, so nobody else changes its mark.
    #[inline]
    pub(super) fn shows(&self, index: u32, resource: Option<usize>) {
        // (The heap's own slots lie past the title's, some in the last word.)
        if index >= self.count {
            return;
        }
        let Some(word) = self.marks.get(index as usize >> 6) else { return };
        let bit = 1u64 << (index & 63);
        let marked = resource.is_some_and(may_be_placed);
        if (word.load(Relaxed) & bit != 0) == marked {
            return;
        }
        if marked {
            word.fetch_or(bit, Release);
        } else {
            word.fetch_and(!bit, Release);
        }
    }

    /// The title slots to look at, in order: the marked ones, or all without
    /// the switch.
    pub(super) fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        let every = if self.marks.is_empty() { 0..self.count } else { 0..0 };
        let marked = self.marks.iter().zip(0u32..).flat_map(|(word, at)| {
            let mut bits = word.load(Acquire);
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let index = at * 64 + bits.trailing_zeros();
                bits &= bits - 1;
                Some(index)
            })
        });
        let slots = every.chain(marked);
        #[cfg(test)]
        let slots = slots.inspect(|_| {
            self.looked.fetch_add(1, Relaxed);
        });
        slots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Addresses no resource of another test has.
    const POOLED: usize = 0x7fff_0000_1230;

    /// The marked slots come out in order, across words and at the last slot;
    /// a slot past the title's is not marked, though its bit has a place.
    #[test]
    fn marked_title_slots_come_out_in_order_and_no_others() {
        note_placed(POOLED);
        let slots = PoolSlots::new(200, true);
        for index in [199, 64, 0, 63, 130] {
            slots.shows(index, Some(POOLED));
        }
        slots.shows(200, Some(POOLED));
        slots.shows(255, Some(POOLED));
        slots.shows(100_000, Some(POOLED));
        assert!(slots.iter().eq([0u32, 63, 64, 130, 199]));
        assert_eq!(slots.looked.load(Relaxed), 5);
        slots.shows(63, None);
        slots.shows(64, Some(POOLED));
        slots.shows(5, None);
        assert!(slots.iter().eq([0u32, 64, 130, 199]));
    }

    #[test]
    fn without_the_switch_every_slot_is_looked_at() {
        let slots = PoolSlots::new(70, false);
        slots.shows(3, Some(POOLED));
        slots.shows(3, None);
        assert!(slots.iter().eq(0..70u32));
    }

    /// Slots that share a word are marked from several threads at once, each
    /// slot by one: no mark is lost, and none stands that was taken back.
    #[test]
    fn neighbours_marked_at_once_keep_their_own_marks() {
        note_placed(POOLED);
        let slots = PoolSlots::new(64, true);
        std::thread::scope(|scope| {
            for thread in 0..4u32 {
                let slots = &slots;
                scope.spawn(move || {
                    for round in 0..2_000u32 {
                        for index in (thread..64).step_by(4) {
                            let on = (round + index / 4) % 2 == 1;
                            slots.shows(index, on.then_some(POOLED));
                        }
                    }
                });
            }
        });
        // The last round is odd: those with an even `index / 4` are on.
        assert!(slots.iter().eq((0..64u32).filter(|index| index / 4 % 2 == 0)));
    }
}
