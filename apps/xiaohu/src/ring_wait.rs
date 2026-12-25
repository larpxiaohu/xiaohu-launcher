//! A pause in the title's wait for a free place among its storage batches
//! (`XIAOHU_STREAM_RING_WAIT`, off by default).
//!
//! The title gives its storage requests in 16 batches at most (`+0x54df0`, build 1.0.2.1). One
//! that must have a batch takes the batches' lock, looks which have ended, and if none is free lets
//! the lock go and starts again at once:
//!
//! - lock taken by another: `Sleep(1)`, then again (`+0x54e48`);
//! - all batches in use (or 512 MB asked for): again with no pause (`+0x54e46`).
//!
//! On the console the reads need no processor. Here our storage threads do them, below normal
//! priority: on a PC with few processors the thread that waits takes the time of those it waits
//! for, and asks our storage queue whether a batch has ended without end.
//!
//! The hook stands in for the call that lets the lock go at that place. It lets it go as before and
//! then naps about half a millisecond with no lock held (`waits::load_poll`). The title asks the
//! same question after it.
//!
//! `XIAOHU_STREAM_RING_WAIT=count` naps never and only counts how often the batches were all in use.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The call of [`UNLOCK`] on the way back round with every batch in use, with its bytes.
const SITE: (usize, [u8; 5]) = (0x5_4E41, [0xE8, 0x6A, 0x8C, 0xD4, 0x04]);
/// What follows it: `jmp +0x54e1f` (the lock again), then the pause of the other way round.
const AFTER: (usize, [u8; 7]) = (0x5_4E46, [0xEB, 0xD7, 0xB9, 0x01, 0x00, 0x00, 0x00]);
/// The title's function that lets a lock go: the lock.
const UNLOCK: usize = 0x4D9_DAB0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    Count,
    Nap,
}

fn parse(raw: Option<&str>) -> Mode {
    match raw.map(|v| v.trim().trim_matches('"').trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Mode::Nap,
        Some("count") => Mode::Count,
        _ => Mode::Off,
    }
}

static NAPS: AtomicBool = AtomicBool::new(false);
static UNLOCK_AT: AtomicUsize = AtomicUsize::new(0);
/// Times round with every batch in use, and the time napped.
static ROUNDS: AtomicU64 = AtomicU64::new(0);
static NAPPED_US: AtomicU64 = AtomicU64::new(0);

extern "system" fn unlock_and_wait(lock: usize) {
    // SAFETY: the function this call named, with its one argument; `install` set the address
    // before the title ran.
    let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(UNLOCK_AT.load(Relaxed)) };
    unlock(lock);
    let rounds = ROUNDS.fetch_add(1, Relaxed) + 1;
    if NAPS.load(Relaxed) {
        let began = Instant::now();
        xiaohu_hle::modules::waits::load_poll(1, true);
        NAPPED_US.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    } else if !rounds.is_multiple_of(1024) && rounds != 1 {
        // Counting only, the title goes round without a pause: the clock not every time.
        return;
    }
    report(Instant::now());
}

/// The sums so far: at the first, then at most every two seconds while the title waits.
fn report(now: Instant) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else { return };
    if last.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(2)) {
        return;
    }
    *last = Some(now);
    drop(last);
    tracing::info!(
        rounds = ROUNDS.load(Relaxed),
        napped_ms = NAPPED_US.load(Relaxed) / 1000,
        "storage batches: all 16 in use, the title waits for one (since the start; XIAOHU_STREAM_RING_WAIT)"
    );
}

/// Places the pause in the image at `base`. Call before the title runs.
pub fn install(hash: &str, base: usize) {
    static MODE: OnceLock<Mode> = OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        let set = |name| std::env::var(name).ok().filter(|v: &String| !v.trim().is_empty());
        parse(set("XIAOHU_STREAM_RING_WAIT").or_else(|| set("VICTORY_STREAM_RING_WAIT")).as_deref())
    });
    if mode == Mode::Off {
        return;
    }
    if !hash.eq_ignore_ascii_case(crate::hooks::RETAIL_BUILD) {
        tracing::info!("storage batches (XIAOHU_STREAM_RING_WAIT): the place is not known for this build");
        return;
    }
    let (after, expected) = AFTER;
    // SAFETY: title code of this exact image, mapped at `base`.
    let found = unsafe { std::slice::from_raw_parts((base + after) as *const u8, expected.len()) };
    if found != expected {
        tracing::warn!("storage batches (XIAOHU_STREAM_RING_WAIT): title+{after:#x} is not the code expected; left as it is");
        return;
    }
    NAPS.store(mode == Mode::Nap, Relaxed);
    UNLOCK_AT.store(base + UNLOCK, Relaxed);
    let (rva, bytes) = SITE;
    // SAFETY: a direct call of `UNLOCK` in this exact image, checked by its bytes, and no title code
    // runs yet; the hook takes the same one argument, and what follows reads no result.
    match unsafe { xiaohu_loader::call_site(base + rva, &bytes, unlock_and_wait as *const () as usize) } {
        Ok(()) => tracing::info!(?mode, "storage batches: the wait for a free one (XIAOHU_STREAM_RING_WAIT)"),
        Err(e) => tracing::warn!("storage batches: title+{rva:#x} left as it is: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_unless_asked_for() {
        for raw in [None, Some(""), Some("0"), Some("off"), Some("maybe")] {
            assert_eq!(parse(raw), Mode::Off, "{raw:?}");
        }
        for raw in ["1", " on ", "\"TRUE\"", "yes"] {
            assert_eq!(parse(Some(raw)), Mode::Nap, "{raw:?}");
        }
        assert_eq!(parse(Some("Count")), Mode::Count);
    }

    #[test]
    fn the_site_lets_the_lock_go_and_goes_round_with_no_pause() {
        let (rva, bytes) = SITE;
        assert_eq!(bytes[0], 0xE8);
        let to = i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        assert_eq!((rva as i64 + 5 + i64::from(to)) as usize, UNLOCK);
        // The jump right behind it goes back to where the lock is asked for.
        let (after, code) = AFTER;
        assert_eq!(after, rva + 5);
        assert_eq!(code[0], 0xEB);
        assert_eq!((after as i64 + 2 + i64::from(code[1] as i8)) as usize, 0x5_4E1F);
    }

    #[test]
    fn counting_calls_the_title_and_never_naps() {
        static LET_GO: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn unlock(lock: usize) {
            LET_GO.fetch_add(lock, Relaxed);
        }
        UNLOCK_AT.store(unlock as *const () as usize, Relaxed);
        let before = ROUNDS.load(Relaxed);
        unlock_and_wait(7);
        unlock_and_wait(7);
        assert_eq!(LET_GO.load(Relaxed), 14);
        assert_eq!(ROUNDS.load(Relaxed), before + 2);
        assert_eq!(NAPPED_US.load(Relaxed), 0);
    }
}
