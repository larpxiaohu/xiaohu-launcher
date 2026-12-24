//! When an empty upload heap goes back to the system (`XIAOHU_UPLOAD_HEAP_KEEP`).
//!
//! Above `alloc_bg::RAM_PREALLOC_RESERVE` (4 GiB free physical RAM), this
//! policy is inactive and `Kind::Upload` uses the exact legacy refill and
//! release rules.
//!
//! Below the 4 GiB reserve, background workers stop pre-creating upload spares
//! and the legacy rules drop empty upload heaps within 2 s (or immediately
//! under 2 GiB), forcing the next upload burst to call `CreateHeap` on a frame
//! thread. A PC short of memory is the one where that call is slowest (0.3 to
//! 0.9 s for a burst of them), so below the reserve one rule stands above the
//! others while Windows has commit left: **no heap goes before it lay empty for
//! [`HOLD`]**, however many there are and however little physical memory is
//! free. The same block is then never
//! made twice within [`HOLD`], and the heaps held are never more than the
//! title used at once in that time: memory it had a moment ago, not more.
//!
//! Past that, memory goes back:
//!
//! - **Under 4 GiB.** The [`MAX_KEPT`] heaps used last stay until [`IDLE`]
//!   without use, then go one per second; every other goes after [`HOLD`].
//! - **The floor.** Under [`FLOOR`] (1 GiB free physical RAM) only
//!   [`FLOOR_KEPT`] stays until [`IDLE`].
//! - **Critical commit** (`crate::commit_pressure`: under 1.5 GiB of room, the
//!   page file's growth included). A burst's heaps held for [`HOLD`] may be more
//!   than the room left, and the next request of anyone would be refused, so
//!   here the hold does not count: those past [`MAX_KEPT`] go at the next sweep,
//!   those two after [`CRITICAL_IDLE`].
//! - **Out of memory.** When the system refuses memory, all empty upload heaps
//!   go at once, whatever the level (`crate::heaps::give_back_kept_uploads`).
//!
//! Once below the reserve the policy holds until [`RESUME`] is free, so a PC
//! that moves about the reserve does not change rules every second.
//!
//! This file only decides; `crate::heaps` owns the heaps and releases them on
//! `xiaohu-drop`.

use std::time::Duration;

/// Empty `Kind::Upload` heaps kept until [`IDLE`] below the reserve.
pub(crate) const MAX_KEPT: usize = 2;
/// The same under [`FLOOR`].
pub(crate) const FLOOR_KEPT: usize = 1;
/// Free physical memory under which fewer empty upload heaps are kept long.
/// Above `host::host_ram_floor_mb` (768 MiB), where host copies stop being made.
pub(crate) const FLOOR: u64 = 1 << 30;
/// Free physical memory from which the legacy rules hold again.
pub(crate) const RESUME: u64 = 5 << 30;
/// Disuse after which an empty heap is no longer worth keeping.
pub(crate) const IDLE: Duration = Duration::from_secs(15);
/// The least disuse before any empty heap goes, at every level but
/// [`Memory::Critical`]: far longer than the gap between two upload bursts (a
/// few frames to a second).
pub(crate) const HOLD: Duration = Duration::from_secs(5);
/// Disuse after which even the [`MAX_KEPT`] go under [`Memory::Critical`]:
/// longer than the few frames between two bursts, no more.
pub(crate) const CRITICAL_IDLE: Duration = Duration::from_secs(1);

/// How much physical memory is free, as far as this policy cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Memory {
    /// At or above `alloc_bg::RAM_PREALLOC_RESERVE` (or unknown): exact legacy
    /// behaviour, this policy does not act.
    Plenty,
    /// Below `alloc_bg::RAM_PREALLOC_RESERVE` and at or above [`FLOOR`]:
    /// [`MAX_KEPT`] empty upload heaps stay until [`IDLE`], the rest for [`HOLD`].
    Short,
    /// Below [`FLOOR`]: [`FLOOR_KEPT`] stays until [`IDLE`], the rest for
    /// [`HOLD`].
    Floor,
    /// Critical commit pressure below the reserve, whatever is free:
    /// [`MAX_KEPT`] stay until [`CRITICAL_IDLE`], the rest go at once.
    Critical,
}

/// Classifies free physical RAM (and whether commit pressure is critical).
/// `None` (unable to query) or `>= RAM_PREALLOC_RESERVE` is [`Memory::Plenty`],
/// guaranteeing exact legacy behaviour when memory is plentiful.
pub(crate) fn memory(free: Option<u64>, commit_critical: bool) -> Memory {
    match free {
        Some(free) if free < crate::alloc_bg::RAM_PREALLOC_RESERVE => {
            if commit_critical {
                Memory::Critical
            } else if free < FLOOR {
                Memory::Floor
            } else {
                Memory::Short
            }
        }
        _ => Memory::Plenty,
    }
}

/// [`memory`] for a policy that was in force (`was_low`) or not: once in
/// force it stays so until [`RESUME`] is free.
pub(crate) fn memory_after(was_low: bool, free: Option<u64>, commit_critical: bool) -> Memory {
    match memory(free, commit_critical) {
        Memory::Plenty if was_low && free.is_some_and(|free| free < RESUME) => {
            if commit_critical { Memory::Critical } else { Memory::Short }
        }
        level => level,
    }
}

/// Whether `Kind::Upload` must follow the exact legacy release/refill path.
#[inline]
pub(crate) const fn uses_legacy(memory: Memory) -> bool {
    matches!(memory, Memory::Plenty)
}

/// An empty heap of the upload pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Empty {
    pub(crate) number: usize,
    pub(crate) size: u64,
    pub(crate) idle: Duration,
}

/// Numbers of empty upload heaps a 1 Hz sweep releases below the reserve:
/// those past the kept ones once idle for [`HOLD`], together; with none of
/// them, the one idle longest once idle for [`IDLE`]. Under
/// [`Memory::Critical`] those past the kept ones whatever their age, and the
/// kept ones once idle for [`CRITICAL_IDLE`], all together.
/// Returns empty under [`Memory::Plenty`] (legacy rules handle that band).
#[cfg(test)]
pub(crate) fn due(empties: &[Empty], memory: Memory) -> Vec<usize> {
    due_in_parts(empties, memory, 1)
}

/// [`due`] where `parts` heaps take the place of one (`XIAOHU_HEAP_PARTS`): as
/// many bytes are kept, in more heaps, and as many go in a second once idle.
pub(crate) fn due_in_parts(empties: &[Empty], memory: Memory, parts: usize) -> Vec<usize> {
    let kept = parts * match memory {
        Memory::Plenty => return Vec::new(),
        Memory::Short | Memory::Critical => MAX_KEPT,
        Memory::Floor => FLOOR_KEPT,
    };
    let mut ordered = empties.to_vec();
    ordered.sort_by_key(|e| (e.idle, e.number));
    if memory == Memory::Critical {
        return ordered
            .iter()
            .enumerate()
            .filter(|(i, e)| *i >= kept || e.idle >= CRITICAL_IDLE)
            .map(|(_, e)| e.number)
            .collect();
    }
    let over: Vec<usize> =
        ordered.iter().skip(kept).filter(|e| e.idle >= HOLD).map(|e| e.number).collect();
    if !over.is_empty() {
        return over;
    }
    ordered.iter().rev().take(parts).filter(|e| e.idle >= IDLE).map(|e| e.number).collect()
}

/// Whether one more heap of `room` bytes may be made ahead on the background
/// thread though less than `alloc_bg::RAM_PREALLOC_RESERVE` is free
/// (`XIAOHU_UPLOAD_AHEAD_SHORT`): [`FLOOR`] stays free after it, and Windows
/// has commit left. The burst that finds no room makes the same heap a moment
/// later on a frame thread, so refusing it here saves no memory.
pub(crate) fn one_ahead(free: Option<u64>, commit_normal: bool, room: u64) -> bool {
    commit_normal && free.is_some_and(|free| free >= FLOOR.saturating_add(room))
}

/// [`due_in_parts`] where a heap is made ahead (`ahead`): under
/// [`Memory::Short`] the last one stays however long it lay unused, else it
/// would go every [`IDLE`] and be made again at once.
pub(crate) fn due_beside_one_ahead(empties: &[Empty], memory: Memory, parts: usize, ahead: bool) -> Vec<usize> {
    let mut due = due_in_parts(empties, memory, parts);
    if ahead && memory == Memory::Short {
        due.truncate(empties.len().saturating_sub(parts));
    }
    due
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_heap_is_made_ahead_down_to_the_floor_while_there_is_commit() {
        assert!(one_ahead(Some(1714 * MIB), true, 64 * MIB));
        assert!(one_ahead(Some(1088 * MIB), true, 64 * MIB));
        assert!(!one_ahead(Some(1087 * MIB), true, 64 * MIB));
        assert!(!one_ahead(Some(1087 * MIB), true, 128 * MIB));
        assert!(!one_ahead(Some(1714 * MIB), false, 64 * MIB), "commit is short");
        assert!(!one_ahead(None, true, 64 * MIB));
    }

    #[test]
    fn the_heap_made_ahead_is_not_given_back_and_made_again() {
        let two = [empty(0, 64, 16_000), empty(1, 64, 20_000)];
        assert_eq!(due_beside_one_ahead(&two, Memory::Short, 1, true), [1]);
        assert!(due_beside_one_ahead(&two[..1], Memory::Short, 1, true).is_empty());
        assert!(due_beside_one_ahead(&[], Memory::Short, 1, true).is_empty());
        // Without the switch, and where memory is shorter still, the rules before it.
        assert_eq!(due_beside_one_ahead(&two[..1], Memory::Short, 1, false), [0]);
        assert_eq!(due_beside_one_ahead(&two[..1], Memory::Floor, 1, true), [0]);
        assert_eq!(due_beside_one_ahead(&two[..1], Memory::Critical, 1, true), [0]);
    }

    const MIB: u64 = 1 << 20;

    fn empty(number: usize, mib: u64, idle_ms: u64) -> Empty {
        Empty { number, size: mib * MIB, idle: Duration::from_millis(idle_ms) }
    }

    #[test]
    fn memory_levels_have_the_reserve_and_the_floor_as_edges() {
        assert_eq!(memory(None, false), Memory::Plenty);
        assert_eq!(memory(None, true), Memory::Plenty);
        assert_eq!(memory(Some(4096 * MIB), false), Memory::Plenty);
        assert_eq!(memory(Some(4096 * MIB), true), Memory::Plenty);
        assert_eq!(memory(Some(4095 * MIB), false), Memory::Short);
        assert_eq!(memory(Some(4095 * MIB), true), Memory::Critical);
        assert_eq!(memory(Some(900 * MIB), true), Memory::Critical);
        assert_eq!(memory(Some(1024 * MIB), false), Memory::Short);
        assert_eq!(memory(Some(1023 * MIB), false), Memory::Floor);
        assert!(uses_legacy(Memory::Plenty));
        assert!(!uses_legacy(Memory::Short));
        assert!(!uses_legacy(Memory::Floor));
        assert!(!uses_legacy(Memory::Critical));
    }

    #[test]
    fn the_policy_once_in_force_holds_until_there_is_room_again() {
        assert_eq!(memory_after(false, Some(4096 * MIB), false), Memory::Plenty);
        assert_eq!(memory_after(true, Some(4096 * MIB), false), Memory::Short);
        assert_eq!(memory_after(true, Some(5119 * MIB), false), Memory::Short);
        assert_eq!(memory_after(true, Some(5119 * MIB), true), Memory::Critical);
        assert_eq!(memory_after(true, Some(5120 * MIB), true), Memory::Plenty);
        assert_eq!(memory_after(true, Some(5120 * MIB), false), Memory::Plenty);
        assert_eq!(memory_after(true, None, false), Memory::Plenty);
        assert_eq!(memory_after(true, Some(900 * MIB), false), Memory::Floor);
        assert_eq!(memory_after(false, Some(1500 * MIB), false), Memory::Short);
    }

    #[test]
    fn plenty_delegates_completely_to_legacy_rules() {
        let all = [empty(0, 128, 60_000), empty(1, 128, 60_000), empty(2, 128, 60_000)];
        assert!(due(&all, Memory::Plenty).is_empty());
    }

    #[test]
    fn a_heap_used_lately_stays_under_the_reserve_and_goes_once_idle() {
        assert!(due(&[empty(0, 128, 14_999)], Memory::Short).is_empty());
        assert_eq!(due(&[empty(0, 128, 15_000)], Memory::Short), [0]);
    }

    #[test]
    fn heaps_go_one_at_a_time_longest_idle_first() {
        let two = [empty(0, 128, 20_000), empty(1, 128, 30_000)];
        assert_eq!(due(&two, Memory::Short), [1]);
        assert_eq!(due(&two[..1], Memory::Short), [0]);
    }

    #[test]
    fn no_heap_goes_before_the_hold_at_any_number_while_there_is_commit() {
        let all: Vec<Empty> = (0..9).map(|i| empty(i, 128, 4_999 - i as u64)).collect();
        for memory in [Memory::Plenty, Memory::Short, Memory::Floor] {
            assert!(due(&all, memory).is_empty(), "{memory:?}");
        }
    }

    #[test]
    fn past_the_hold_all_but_the_kept_go_together_longest_idle_too() {
        let all: Vec<Empty> = (0..5).map(|i| empty(i, 128, 5_000 + 100 * i as u64)).collect();
        assert_eq!(due(&all, Memory::Short), [2, 3, 4]);
        assert_eq!(due(&all, Memory::Floor), [1, 2, 3, 4]);
        // Those the hold still covers stay, whatever their number.
        let mixed = [empty(0, 128, 10), empty(1, 128, 4_000), empty(2, 128, 4_500), empty(3, 128, 6_000)];
        assert_eq!(due(&mixed, Memory::Short), [3]);
        assert_eq!(due(&mixed, Memory::Floor), [3]);
    }

    #[test]
    fn at_critical_commit_two_stay_for_a_second_and_the_rest_go_at_once() {
        // Those past the two used last, whatever their age.
        let burst: Vec<Empty> = (0..5).map(|i| empty(i, 128, 10 * i as u64)).collect();
        assert_eq!(due(&burst, Memory::Critical), [2, 3, 4]);
        // The two themselves only once idle for a second.
        assert!(due(&[empty(0, 128, 999), empty(1, 128, 0)], Memory::Critical).is_empty());
        assert_eq!(due(&[empty(0, 128, 1_000), empty(1, 128, 0)], Memory::Critical), [0]);
        assert_eq!(due(&[empty(0, 128, 1_000), empty(1, 128, 1_000)], Memory::Critical), [0, 1]);
        // With commit left the same heaps all stay.
        assert!(due(&burst, Memory::Floor).is_empty());
    }

    #[test]
    fn under_the_floor_the_last_heap_goes_too_once_idle() {
        assert!(due(&[empty(0, 128, 14_999)], Memory::Floor).is_empty());
        assert_eq!(due(&[empty(0, 128, 15_000)], Memory::Floor), [0]);
    }
}
