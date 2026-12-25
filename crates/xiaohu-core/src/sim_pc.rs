//! The PC's size as the layer sees it: logical processors and installed
//! memory, which its thread counts and memory limits go by.
//!
//! Two test switches (process environment only) let a large PC stand in for a
//! smaller one: `XIAOHU_SIMULATE_CPUS=<2..256>` and
//! `XIAOHU_SIMULATE_RAM_MB=<4096..1048576>`. They only ever lower the real
//! figure, and they change what the layer decides, not what the PC has: the
//! processor affinity and the memory have to be taken away beside them.
//! `std::thread::available_parallelism` counts the processors of the machine
//! on Windows, whatever the process's affinity mask says.

use std::sync::OnceLock;

const CPUS: &str = "XIAOHU_SIMULATE_CPUS";
const RAM_MB: &str = "XIAOHU_SIMULATE_RAM_MB";

fn number(name: &str, value: Option<&str>, least: u64, most: u64) -> Option<u64> {
    let text = value?.trim();
    if matches!(text.to_ascii_lowercase().as_str(), "" | "0" | "off" | "no" | "false" | "default") {
        return None;
    }
    match text.parse::<u64>() {
        Ok(n) if (least..=most).contains(&n) => Some(n),
        _ => {
            tracing::warn!("{name}: {text:?} is not a number from {least} to {most}, ignored");
            None
        }
    }
}

fn simulated_cpus() -> Option<usize> {
    static CPU_COUNT: OnceLock<Option<usize>> = OnceLock::new();
    *CPU_COUNT.get_or_init(|| {
        number(CPUS, std::env::var(CPUS).ok().as_deref(), 2, 256).and_then(|n| usize::try_from(n).ok())
    })
}

fn simulated_ram() -> Option<u64> {
    static RAM: OnceLock<Option<u64>> = OnceLock::new();
    *RAM.get_or_init(|| {
        number(RAM_MB, std::env::var(RAM_MB).ok().as_deref(), 4096, 1 << 20).map(|mb| mb << 20)
    })
}

/// Says once in the log what is simulated; nothing when nothing is.
pub fn report() {
    if let Some(n) = simulated_cpus() {
        tracing::info!("test: thread counts go by {n} logical processors at most ({CPUS})");
    }
    if let Some(bytes) = simulated_ram() {
        tracing::info!("test: memory limits go by {} MB of installed memory at most ({RAM_MB})", bytes >> 20);
    }
}

/// Logical processors, `unknown` where they cannot be counted.
pub fn logical_processors(unknown: usize) -> usize {
    let real = std::thread::available_parallelism().map_or(unknown, std::num::NonZeroUsize::get);
    simulated_cpus().map_or(real, |n| real.min(n))
}

/// [`logical_processors`], or fewer where this process may run on a part of
/// them only (an affinity mask). For a decision that needs processors to
/// spare; the thread pools go by [`logical_processors`].
pub fn usable_processors(unknown: usize) -> usize {
    within(logical_processors(unknown), affinity())
}

/// `affinity`: the processors of the process and of the machine. Equal, or
/// zero (a process in several processor groups), they narrow nothing.
fn within(count: usize, affinity: Option<(usize, usize)>) -> usize {
    match affinity {
        Some((own, all)) if own != 0 && own != all => count.min(own.count_ones() as usize),
        _ => count,
    }
}

#[cfg(windows)]
fn affinity() -> Option<(usize, usize)> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (mut own, mut all) = (0usize, 0usize);
    // SAFETY: the pseudo-handle of this process; both masks outlive the call.
    let known = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut all) } != 0;
    known.then_some((own, all))
}

#[cfg(not(windows))]
fn affinity() -> Option<(usize, usize)> {
    None
}

/// Installed memory in bytes, given what Windows said (0: not known).
pub fn total_ram(real: u64) -> u64 {
    lowered(real, simulated_ram())
}

fn lowered(real: u64, simulated: Option<u64>) -> u64 {
    match simulated {
        Some(n) if real > 0 => real.min(n),
        _ => real,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_figures_are_read_within_their_bounds() {
        assert_eq!(number(CPUS, None, 2, 256), None);
        for off in ["", " ", "0", "off", "default"] {
            assert_eq!(number(CPUS, Some(off), 2, 256), None, "{off:?}");
        }
        assert_eq!(number(CPUS, Some(" 12 "), 2, 256), Some(12));
        for bad in ["1", "257", "-4", "twelve"] {
            assert_eq!(number(CPUS, Some(bad), 2, 256), None, "{bad:?}");
        }
        assert_eq!(number(RAM_MB, Some("16259"), 4096, 1 << 20), Some(16_259));
    }

    #[test]
    fn a_process_held_to_some_processors_has_only_those() {
        assert_eq!(within(16, Some((0xFFF, 0xFFFF))), 12);
        assert_eq!(within(16, Some((0xFFFF, 0xFFFF))), 16);
        assert_eq!(within(12, Some((0xFFFF, 0xFFFF))), 12, "a simulated figure stands");
        assert_eq!(within(6, Some((0xFFF, 0xFFFF))), 6);
        assert_eq!(within(96, Some((usize::MAX, usize::MAX))), 96, "more than one group");
        assert_eq!(within(96, Some((0, 0))), 96);
        assert_eq!(within(16, None), 16);
        assert!(usable_processors(1) >= 1);
    }

    #[test]
    fn a_test_figure_only_lowers_the_real_one() {
        assert_eq!(lowered(32 << 30, None), 32 << 30);
        assert_eq!(lowered(32 << 30, Some(16 << 30)), 16 << 30);
        assert_eq!(lowered(8 << 30, Some(16 << 30)), 8 << 30);
        assert_eq!(lowered(0, Some(16 << 30)), 0, "unknown stays unknown");
    }
}
