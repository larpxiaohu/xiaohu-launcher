//! What of ours is kept over a loading screen for the world behind it, and
//! the moment at which what it needs is made ahead.
//!
//! The title presents 760 to 1,860 frames a second while it loads a save or
//! travels (308 loads in the logs of 24 and 25 Dec 2026, dark for 2.1 s in the
//! middle). A rest told in frames of play is over at once there: 240 frames,
//! meant as four seconds, took 0.2 s. The textures of our passes went in
//! nearly every such load and were made again on a recording thread, in the
//! first frame of the next world. They rest by the clock too now
//! ([`rest_ms`]).
//!
//! Counts that keep something until the lists in flight have run stay in
//! frames: those are about frames, however long one takes.
//!
//! **Ahead of the first world** ([`world_loads`]). The title maps its pool of
//! render targets 9 s or more before the first world shows. What the layer makes
//! ahead hung on the pool's layout on the host, and there is one only where
//! the host copies share memory: on cards under 12 GB. On a larger one nothing
//! was made ahead, and the sharpening was compiled in the world's first frame
//! (a median of 263 ms in 11 logs). The first resource the title places in the
//! pool says the same on every card.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Longer than any of those loads (the longest: 10.6 s). A cutscene or a map
/// that is looked at for longer gives the textures back.
const REST_MS: u64 = 30_000;

/// `XIAOHU_KEEP_OVER_LOADS` (alias `VICTORY_KEEP_OVER_LOADS`, default ON).
fn keeps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_KEEP_OVER_LOADS",
        "VICTORY_KEEP_OVER_LOADS",
        "textures of our own passes are kept over a loading screen",
    )
}

/// How long the textures of a pass stay with no pass that takes them, past
/// the frames its module counts. 0 (the frames alone, as before) with the
/// switch off and while the card is short of memory: the next world needs
/// the room more than it needs them ready. May ask the system for the
/// card's figures: call with no lock held.
pub(crate) fn rest_ms() -> u64 {
    rest_ms_for(keeps(), card_is_short)
}

fn rest_ms_for(keep: bool, short: impl FnOnce() -> bool) -> u64 {
    if keep && !short() { REST_MS } else { 0 }
}

/// Less than 1 GiB left under the card's target, over it, or no figures.
fn card_is_short() -> bool {
    crate::cardmem::figures().is_none_or(|f| f.over_target())
        || crate::cardmem::low_reserve_raw()
        || crate::vram_stock::should_pause_pregrow()
}

/// `XIAOHU_AHEAD_ON_EVERY_CARD` (alias `VICTORY_AHEAD_ON_EVERY_CARD`, default ON).
fn on_every_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_AHEAD_ON_EVERY_CARD",
        "VICTORY_AHEAD_ON_EVERY_CARD",
        "what is made while the first world loads is made on cards of 12 GB and more too",
    )
}

/// The first world is on its way: a resource of the title's was placed in its
/// pool, or (`laid_out`) the pool was laid out on the host. Once a run, has
/// made on threads of ours what the switches of each ask for. Called with no
/// lock of the layer's held, at every resource placed.
pub(crate) fn world_loads(laid_out: bool) {
    static BEGUN: AtomicBool = AtomicBool::new(false);
    if !begins(&BEGUN, laid_out, on_every_card) {
        return;
    }
    // (Each does nothing with its own switch off.)
    crate::alloc_bg::enqueue_scratch_prewarm_once();
    crate::alloc_bg::enqueue_cmd_prewarm_once();
    crate::alloc_bg::enqueue_helper_prewarm_once();
    crate::upscaler_prewarm::behind_loading();
    if early_stock(crate::perf_flags::upload_stock_early(), crate::perf_flags::upload_heap_stock()) {
        crate::alloc_bg::enqueue_entry_ahead();
    }
}

// The entry job is also used later without upload stock.
fn early_stock(early: bool, stock: bool) -> bool {
    early && stock
}

fn begins(begun: &AtomicBool, laid_out: bool, on_every_card: impl FnOnce() -> bool) -> bool {
    !begun.load(Relaxed) && (laid_out || on_every_card()) && !begun.swap(true, Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_enabled_upload_stock_can_move_the_entry_job_earlier() {
        assert!(!early_stock(true, false));
        assert!(!early_stock(false, true));
        assert!(early_stock(true, true));
    }

    #[test]
    fn the_first_world_is_told_once_and_on_large_cards_too() {
        let small = AtomicBool::new(false);
        assert!(!begins(&small, false, || false), "switched off: not before the layout");
        assert!(begins(&small, true, || false));
        assert!(!begins(&small, true, || false), "once");
        let large = AtomicBool::new(false);
        assert!(begins(&large, false, || true), "no layout there");
        assert!(!begins(&large, true, || panic!("not asked again")));
    }

    #[test]
    fn a_rest_is_the_clocks_only_with_room_on_the_card() {
        assert_eq!(rest_ms_for(true, || false), REST_MS);
        assert_eq!(rest_ms_for(true, || true), 0, "short of memory: by frames alone, as before");
        assert_eq!(rest_ms_for(false, || panic!("not asked with the switch off")), 0);
    }
}
