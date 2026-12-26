//! Textures of the alias pool let go inside one `ExecuteCommandLists` call
//! (`XIAOHU_LET_GO_JOINED`, default off).
//!
//! The title lets a pooled texture go (its layout to UNDEFINED) with
//! `SyncAfter = NONE`. D3D12 reads that as: nothing behind this barrier in the
//! same `ExecuteCommandLists` call touches the memory. A later list of the
//! submission that takes memory the texture shares would break it, so
//! [`super::scope_cut_with_spans`] starts a new call there: some 24 a frame on
//! a card that shares the pool, each of which ends with the card run dry.
//!
//! With the switch such an entry is recorded with `SyncAfter = ALL`, its access
//! NO_ACCESS and its layout UNDEFINED as before: the form the enhanced barriers
//! specification gives for memory that goes from one resource to another within
//! a call. What takes the memory waits for everything ahead of it
//! ([`super::pooled_entry_fixup`]), so the pair is in order without the end of
//! a call between them. A texture that shares no memory keeps NONE.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use super::{LAYOUT_UNDEFINED, SYNC_ALL};
use crate::poolheap::PoolSpan;

static JOINED: crate::twin_late::Live = crate::twin_late::Live::new();
/// The switch was thrown while the game ran: both forms are counted.
static ASKED: AtomicBool = AtomicBool::new(false);

/// Once, when the host device is made.
pub(crate) fn init() {
    JOINED.init(
        "XIAOHU_LET_GO_JOINED",
        "VICTORY_LET_GO_JOINED",
        "textures of the shared alias pool let go without a new call for the lists behind",
    );
}

/// `XIAOHU_AT` (`crate::frameplan`), `let_go_joined`: 0 or 1. Each entry carries
/// its sync and what it says about the call's scope together, so lists
/// recorded either way may stand in one submission.
pub(crate) fn ask(value: &str) -> bool {
    let Ok(on @ 0..=1) = value.parse::<u8>() else { return false };
    ASKED.store(true, Relaxed);
    JOINED.ask(on == 1);
    true
}

/// `XIAOHU_LET_GO_JOINED` decides again (`crate::live_words`).
pub(crate) fn as_set() {
    JOINED.as_set();
}

/// Read once a barrier call.
#[inline]
pub(super) fn on() -> bool {
    JOINED.on()
}

/// The sync behind a title texture entry to `layout`, and whether it ends the
/// texture's use in the call (`terminal`): `sync` and `terminal` as they are but
/// for the let-go of a texture whose memory others share.
#[inline]
pub(super) fn after(layout: u32, span: Option<PoolSpan>, sync: u32, terminal: bool) -> (u32, bool) {
    if terminal && layout == LAYOUT_UNDEFINED && span.is_some_and(|s| s.has_overlap) {
        crate::live_words::small_did();
        (SYNC_ALL, false)
    } else {
        (sync, terminal)
    }
}

/// Frames of each form (off, on) after which its calls are said.
const SAID_AT: u64 = 512;

/// A submission of the title's sent, with `cuts` calls begun anew for the rule
/// of one execution scope. Said once for each form: with the switch on the
/// calls a frame must be far fewer. Nothing is counted while it is off.
pub(crate) fn sent(cuts: usize) {
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    static FRAMES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    static CUTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let on = JOINED.on();
    if !on && !ASKED.load(Relaxed) {
        return;
    }
    let form = usize::from(on);
    let cuts = CUTS[form].fetch_add(cuts as u64, Relaxed) + cuts as u64;
    let frame = crate::frame::current();
    if LAST.swap(frame, Relaxed) != frame && FRAMES[form].fetch_add(1, Relaxed) + 1 == SAID_AT {
        tracing::info!(
            joined = on,
            frames = SAID_AT,
            calls_a_frame = cuts as f64 / SAID_AT as f64,
            "alias pool: ExecuteCommandLists calls begun anew within submissions (XIAOHU_LET_GO_JOINED)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::{LAYOUT_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, SYNC_NONE, scope_cut_with_spans};
    use super::*;

    fn span(offset: u64, has_overlap: bool) -> PoolSpan {
        PoolSpan { pool_id: 1, heap: 0, offset, size: 4 << 20, has_overlap }
    }

    #[test]
    fn only_the_let_go_of_shared_memory_changes() {
        let shared = Some(span(0, true));
        assert_eq!(after(LAYOUT_UNDEFINED, shared, SYNC_NONE, true), (SYNC_ALL, false));
        for (layout, span, sync, terminal) in [
            (LAYOUT_UNDEFINED, Some(span(0, false)), SYNC_NONE, true),
            (LAYOUT_UNDEFINED, None, SYNC_NONE, true),
            // A defined layout's last barrier in a list keeps its end of the scope.
            (LAYOUT_SHADER_RESOURCE, shared, SYNC_ALL, true),
            (LAYOUT_UNDEFINED, shared, SYNC_COMPUTE_SHADING, false),
        ] {
            assert_eq!(after(layout, span, sync, terminal), (sync, terminal));
        }
    }

    /// One texture let go in a list, and the next list taking its memory.
    #[test]
    fn a_joined_let_go_needs_no_new_call_and_the_other_ends_still_do() {
        type Use = (usize, bool, bool, Option<PoolSpan>);
        let cuts = |first: Use, second: Use| {
            let (mut scope, mut spans) = (std::collections::HashMap::<usize, bool>::new(), Vec::new());
            assert!(!scope_cut_with_spans(&mut scope, &mut spans, [first]));
            scope_cut_with_spans(&mut scope, &mut spans, [second])
        };
        let let_go = |joined: bool, span| -> Use {
            let ends = !joined || after(LAYOUT_UNDEFINED, Some(span), SYNC_NONE, true).1;
            (1, false, ends, Some(span))
        };
        let (a, b) = (span(0, true), span(2 << 20, true));
        assert!(cuts(let_go(false, a), (2, false, false, Some(b))));
        assert!(!cuts(let_go(true, a), (2, false, false, Some(b))));
        // The texture itself taken again.
        assert!(cuts(let_go(false, a), (1, false, false, Some(a))));
        assert!(!cuts(let_go(true, a), (1, false, false, Some(a))));
        // What begins with NONE still begins a call: a copy back out of no layout.
        assert!(cuts(let_go(true, a), (2, true, false, Some(b))));
        assert!(cuts(let_go(true, a), (1, true, false, Some(a))));
        // Memory of its own: the end of the scope stands.
        let own = span(16 << 20, false);
        assert!(cuts(let_go(true, own), (1, false, false, Some(own))));
    }

    #[test]
    fn the_word_takes_nought_and_one() {
        for bad in ["", "2", "on", "-1"] {
            assert!(!ask(bad), "{bad}");
        }
    }
}
