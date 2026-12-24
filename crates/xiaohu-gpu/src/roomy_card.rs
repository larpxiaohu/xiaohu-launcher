//! Speed switches that are on by themselves on an NVIDIA card with room: one whose budget at the start is 10 GB or more
//! ([`BUDGET_LEAST`]), under Windows. Each of [`ROWS`] is a switch of its own that is off elsewhere.
//!
//! - A switch the player set, to `1` or `0`, is as they set it. This rule only fills in what nobody said.
//! - `XIAOHU_ROOMY_CARD` (or `VICTORY_ROOMY_CARD`) unset: the rows marked `proven`. `1`: all rows. `0`: none.
//! - **No row is `proven` yet**, so today nothing changes unless `XIAOHU_ROOMY_CARD=1`. A row's word turns to `true` when
//!   its numbers and its picture check are in.
//!
//! Decided once while the host device is made: before any structure's size is asked, any pass of ours is made or any
//! list is recorded, and never again. The budget moves while the game runs, and a structure's size and its build must go
//! by the same flags.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use windows::Win32::Graphics::Dxgi::{DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3};

/// The least budget, in bytes: a 12 GB card has 11,242 MB at the start, a 10 GB card about 9,200 MB.
const BUDGET_LEAST: u64 = 10 << 30;

/// What a row turns on; its value is its bit in [`ON`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Item {
    TexArena = 1,
    GiFill = 2,
    RtBarriers = 4,
    RtTopFastBuild = 8,
    SeparateCount = 16,
}

struct Row {
    item: Item,
    /// The row's own switch and its alias.
    names: [&'static str; 2],
    /// On without being asked for.
    proven: bool,
}

const fn row(item: Item, names: [&'static str; 2], proven: bool) -> Row {
    Row { item, names, proven }
}

const ROWS: [Row; 5] = [
    row(Item::TexArena, ["XIAOHU_TEX_ARENA_ON_CARD", "VICTORY_TEX_ARENA_ON_CARD"], false),
    row(Item::GiFill, ["XIAOHU_GI_FILL_FAST", "VICTORY_GI_FILL_FAST"], false),
    row(Item::RtBarriers, ["XIAOHU_RT_FAST_BARRIERS", "VICTORY_RT_FAST_BARRIERS"], false),
    row(Item::RtTopFastBuild, ["XIAOHU_RT_TLAS_FAST_BUILD", "VICTORY_RT_TLAS_FAST_BUILD"], false),
    row(Item::SeparateCount, ["XIAOHU_INDIRECT_SEPARATE_COUNT", "VICTORY_INDIRECT_SEPARATE_COUNT"], false),
];

/// The items this rule turned on. 0 until [`resolve`].
static ON: AtomicU8 = AtomicU8::new(0);

/// Whether this rule turned `item` on. The item's own switch is asked beside it.
#[inline]
pub(crate) fn on(item: Item) -> bool {
    ON.load(Relaxed) & item as u8 != 0
}

/// Whether the card is one of those the rule is for.
fn roomy(vendor_id: u32, is_software: bool, on_wine: bool, budget: Option<u64>) -> bool {
    vendor_id == crate::hwrt_policy::NVIDIA_VENDOR_ID
        && !is_software
        && !on_wine
        && budget.is_some_and(|b| b >= BUDGET_LEAST)
}

/// The items to turn on. `asked`: `XIAOHU_ROOMY_CARD`; `given`: whether the player set this switch themselves.
fn decide(rows: &[Row], roomy: bool, asked: Option<bool>, given: impl Fn(&str) -> bool) -> u8 {
    if !roomy || asked == Some(false) {
        return 0;
    }
    rows.iter()
        .filter(|r| r.proven || asked == Some(true))
        .filter(|r| !r.names.iter().any(|&name| given(name)))
        .fold(0, |bits, r| bits | r.item as u8)
}

/// The budget of the card's own memory as the system gives it now, or the lower one a launch or a test asked for.
fn budget(adapter: &IDXGIAdapter3) -> Option<u64> {
    let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: a plain query that fills our structure.
    unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own) }.ok()?;
    let system = crate::dxgi::cap_dxgi_budget_bytes(own.Budget);
    Some(crate::cardmem::asked_budget_mb().map_or(system, |mb| system.min(mb << 20)))
}

/// Decides once, while the host device is made, and says so. (Not in this crate's own tests: they compare the plain ways
/// with the quick ones and name each themselves.)
pub(crate) fn resolve(vendor_id: u32, is_software: bool, adapter: Option<&IDXGIAdapter3>) {
    static DONE: OnceLock<()> = OnceLock::new();
    if cfg!(test) {
        return;
    }
    DONE.get_or_init(|| {
        let budget = adapter.and_then(budget);
        let roomy = roomy(vendor_id, is_software, crate::host::on_wine(), budget);
        let asked = xiaohu_core::switch::asked("XIAOHU_ROOMY_CARD")
            .or_else(|| xiaohu_core::switch::asked("VICTORY_ROOMY_CARD"));
        let given = |name: &str| std::env::var_os(name).is_some_and(|v| !v.to_string_lossy().trim().is_empty());
        let bits = decide(&ROWS, roomy, asked, given);
        ON.store(bits, Relaxed);
        let names: Vec<&str> = ROWS.iter().filter(|r| bits & r.item as u8 != 0).map(|r| r.names[0]).collect();
        tracing::info!(
            budget_mb = budget.map_or(0, |b| b >> 20),
            roomy,
            asked = ?asked,
            on = ?names,
            "host device: speed switches for NVIDIA cards with a budget of 10 GB or more (XIAOHU_ROOMY_CARD)"
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const NVIDIA: u32 = 0x10de;
    const MIB: u64 = 1 << 20;
    const ALL: u8 = 31;

    fn nobody(_: &str) -> bool {
        false
    }

    #[test]
    fn only_a_real_nvidia_card_with_the_room_is_one() {
        assert!(roomy(NVIDIA, false, false, Some(11_242 * MIB)));
        assert!(roomy(NVIDIA, false, false, Some(10_240 * MIB)));
        assert!(!roomy(NVIDIA, false, false, Some(10_239 * MIB)));
        assert!(!roomy(NVIDIA, false, false, Some(7_200 * MIB)));
        assert!(!roomy(NVIDIA, false, false, None));
        assert!(!roomy(NVIDIA, true, false, Some(11_242 * MIB)));
        assert!(!roomy(NVIDIA, false, true, Some(11_242 * MIB)));
        for other in [0x1002, 0x8086, 0x1414, 0] {
            assert!(!roomy(other, false, false, Some(15_000 * MIB)), "{other:#x}");
        }
    }

    #[test]
    fn unset_turns_on_the_proven_rows_only() {
        let rows = [row(Item::TexArena, ["A", "B"], true), row(Item::GiFill, ["C", "D"], false)];
        assert_eq!(decide(&rows, true, None, nobody), Item::TexArena as u8);
        assert_eq!(decide(&rows, true, Some(true), nobody), Item::TexArena as u8 | Item::GiFill as u8);
        assert_eq!(decide(&rows, true, Some(false), nobody), 0);
        assert_eq!(decide(&rows, false, None, nobody), 0);
        assert_eq!(decide(&rows, false, Some(true), nobody), 0);
    }

    #[test]
    fn a_switch_the_player_set_is_left_alone_by_either_name() {
        assert_eq!(decide(&ROWS, true, Some(true), nobody), ALL);
        for r in &ROWS {
            for own in r.names {
                assert_eq!(decide(&ROWS, true, Some(true), |name| name == own), ALL & !(r.item as u8), "{own}");
            }
        }
    }

    #[test]
    fn nothing_is_on_before_the_device_is_made() {
        for r in &ROWS {
            assert!(!on(r.item));
        }
    }
}
