//! The bare keys left to a script-hook mod.
//!
//! The trainers for a script-hook plugin host open their menu with F7 and
//! have F8 for something of their own. Here F7 is the first-person view and
//! F8 the vehicle camera, both saved: one press did both. With such a host
//! loaded the two keys are the mod's; the two settings stay in the F1 menu.
//! F11 (the analog trigger keys) has no row there and stays ours.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// A script-hook plugin host was loaded.
static HOST: AtomicBool = AtomicBool::new(false);

/// `XIAOHU_MOD_KEYS=ours` (alias `VICTORY_MOD_KEYS`): F7 and F8 stay ours.
fn ours() -> bool {
    static OURS: OnceLock<bool> = OnceLock::new();
    *OURS.get_or_init(|| {
        ["XIAOHU_MOD_KEYS", "VICTORY_MOD_KEYS"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
            .is_some_and(|v| says_ours(&v))
    })
}

fn says_ours(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("ours")
}

/// Told by the mod loader once a script-hook plugin host is loaded.
pub fn host_loaded() {
    if HOST.swap(true, Ordering::Relaxed) {
        return;
    }
    if ours() {
        tracing::info!(
            "keys: F7 and F8 work here and in the loaded script-hook mods (XIAOHU_MOD_KEYS=ours)"
        );
    } else {
        tracing::info!(
            "keys: F7 and F8 are left to the loaded script-hook mods; first-person view and vehicle camera are in the F1 menu (XIAOHU_MOD_KEYS=ours: both)"
        );
    }
}

/// Whether F7 and F8 are a mod's.
pub(super) fn theirs() -> bool {
    #[cfg(test)]
    if let Some(theirs) = tests::THEIRS.get() {
        return theirs;
    }
    HOST.load(Ordering::Relaxed) && !ours()
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::Cell;

    thread_local! {
        /// What [`super::theirs`] says on this thread; `None`: the real thing.
        pub(in super::super) static THEIRS: Cell<Option<bool>> = const { Cell::new(None) };
    }

    #[test]
    fn only_the_one_word_keeps_the_keys() {
        for value in ["ours", " OURS "] {
            assert!(super::says_ours(value));
        }
        for value in ["1", "0", "theirs", ""] {
            assert!(!super::says_ours(value));
        }
        assert!(!super::theirs(), "no host loaded");
    }
}
