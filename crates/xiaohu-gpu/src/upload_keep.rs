//! When an empty upload heap goes back to the system (`XIAOHU_UPLOAD_HEAP_KEEP`).
//!
//! Above `alloc_bg::RAM_PREALLOC_RESERVE` (4 GiB free physical RAM), this
//! policy is inactive and `Kind::Upload` uses the exact legacy refill and
//! release rules.
//!
//! Below the 4 GiB reserve, background workers stop pre-creating upload spares
//! and the legacy rules drop empty upload heaps within 2 s (or immediately
//! under 2 GiB), forcing the next upload burst to call `CreateHeap` on a frame
//! thread. Below the reserve this policy instead keeps empty upload heaps while
//! they were needed lately:
//!
//! - **How many.** At most [`MAX_KEPT`] (2) empty upload heaps in all
//!   ([`over_cap`]); what is over goes at once, longest idle first, off the
//!   frame thread.
//! - **How long.** Kept until [`IDLE`] (15 s) without use, then released one
//!   per second off the frame thread, longest idle first.
//! - **The floor.** Under [`FLOOR`] (1 GiB free physical RAM, or critical
//!   Windows commit pressure below the reserve), every empty upload heap idle
//!   for [`FLOOR_IDLE`] (1 s) goes in one sweep off the frame thread.
//!
//! This file only decides; `crate::heaps` owns the heaps and releases them on
//! `xiaohu-drop`.

use std::time::Duration;

/// Maximum number of empty `Kind::Upload` heaps kept below the reserve.
pub(crate) const MAX_KEPT: usize = 2;
/// Free physical memory under which every idle empty upload heap is released.
/// Above `host::host_ram_floor_mb` (768 MiB), where host copies stop being made.
pub(crate) const FLOOR: u64 = 1 << 30;
/// Disuse after which an empty heap is no longer worth keeping.
pub(crate) const IDLE: Duration = Duration::from_secs(15);
/// The same under [`FLOOR`]: longer than the gap between two bursts (a few
/// frames), so that even there the same heap is not made again every burst.
pub(crate) const FLOOR_IDLE: Duration = Duration::from_secs(1);

/// How much physical memory is free, as far as this policy cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Memory {
    /// At or above `alloc_bg::RAM_PREALLOC_RESERVE` (or unknown): exact legacy
    /// behaviour, this policy does not act.
    Plenty,
    /// Below `alloc_bg::RAM_PREALLOC_RESERVE` and at or above [`FLOOR`]:
    /// keep up to [`MAX_KEPT`] empty upload heaps until [`IDLE`], then 1/s.
    Short,
    /// Below [`FLOOR`] (or critical commit pressure below the reserve):
    /// release all empty upload heaps once idle for [`FLOOR_IDLE`].
    Floor,
}

/// Classifies free physical RAM (and whether commit pressure is critical).
/// `None` (unable to query) or `>= RAM_PREALLOC_RESERVE` is [`Memory::Plenty`],
/// guaranteeing exact legacy behaviour when memory is plentiful.
pub(crate) fn memory(free: Option<u64>, commit_critical: bool) -> Memory {
    match free {
        Some(free) if free < crate::alloc_bg::RAM_PREALLOC_RESERVE => {
            if free < FLOOR || commit_critical {
                Memory::Floor
            } else {
                Memory::Short
            }
        }
        _ => Memory::Plenty,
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

/// Numbers of empty upload heaps past [`MAX_KEPT`]: the two most recently used
/// stay; those idle longest go immediately.
pub(crate) fn over_cap(empties: &[Empty]) -> Vec<usize> {
    if empties.len() <= MAX_KEPT {
        return Vec::new();
    }
    let mut ordered: Vec<Empty> = empties.to_vec();
    ordered.sort_by_key(|e| (e.idle, e.number));
    ordered[MAX_KEPT..].iter().map(|e| e.number).collect()
}

/// Numbers of empty upload heaps a 1 Hz sweep releases below the reserve.
/// Returns empty under [`Memory::Plenty`] (legacy rules handle that band).
pub(crate) fn due(empties: &[Empty], memory: Memory) -> Vec<usize> {
    if uses_legacy(memory) {
        return Vec::new();
    }
    let mut out = over_cap(empties);
    if memory == Memory::Floor {
        for e in empties {
            if e.idle >= FLOOR_IDLE && !out.contains(&e.number) {
                out.push(e.number);
            }
        }
        return out;
    }
    if !out.is_empty() {
        return out;
    }
    empties
        .iter()
        .copied()
        .filter(|e| e.idle >= IDLE)
        .max_by_key(|e| (e.idle, std::cmp::Reverse(e.number)))
        .map(|e| e.number)
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(memory(Some(4095 * MIB), true), Memory::Floor);
        assert_eq!(memory(Some(1024 * MIB), false), Memory::Short);
        assert_eq!(memory(Some(1023 * MIB), false), Memory::Floor);
        assert!(uses_legacy(Memory::Plenty));
        assert!(!uses_legacy(Memory::Short));
        assert!(!uses_legacy(Memory::Floor));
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
    fn never_more_than_two_empty_heaps_are_held() {
        let all: Vec<Empty> = (0..5).map(|i| empty(i, 128, 100 * i as u64)).collect();
        assert_eq!(over_cap(&all), [2, 3, 4]);
        assert_eq!(due(&all, Memory::Short), [2, 3, 4]);
        assert!(over_cap(&all[..2]).is_empty());
    }

    #[test]
    fn under_the_floor_all_idle_heaps_go_in_one_sweep() {
        let all = [empty(0, 128, 1_000), empty(1, 128, 5_000), empty(2, 128, 999)];
        let mut out = due(&all, Memory::Floor);
        out.sort_unstable();
        assert_eq!(out, [0, 1]);
    }
}
