//! Shorter naps in the title's own loading polls (`XIAOHU_LOAD_POLLS`, on by default: 0.75 s off a start
//! that takes 48 s, 23 Dec 2026).
//!
//! While a save loads, the title hands work from thread to thread by asking, sleeping
//! `Sleep(1)` or `Sleep(2)` and asking again. On Windows those sleeps take about 2 and 3 ms
//! even with the 1 ms timer, and recordings of the load show the whole process idle in them:
//!
//! - the blocking streaming flush (`+0x1c82b20`, `+0x1e10090`) on the update thread;
//! - a streamed file loaded and waited for on the spot (`+0x3a15850`);
//! - the update thread waiting for the render thread to take its frame while a loading screen
//!   is up (`+0x23cf6a0`), and the render thread sleeping in that screen's 60 Hz pacer
//!   (`+0x120530`), which has to return before it looks for the update thread's frame.
//!
//! Each of those call sites gets a nap of about half a millisecond instead. Every loop still
//! asks the same question before it goes on; it only asks more often. The pacer goes by the
//! clock, so the loading screen keeps its rate. No other `Sleep` of the title is touched, and
//! without a loading screen or a blocking load none of these sites runs.
//!
//! `XIAOHU_LOAD_POLLS=count` leaves the sleeps as they are and only counts them.
//!
//! **The first look** (`XIAOHU_LOAD_POLLS_FIRST=1`, off by default). The wait `+0x1e10090` copies
//! the counters of the open requests, sleeps, and only then looks at its copy: with nothing open
//! it returns one nap late with an answer it had before; else it reads the counters again, and
//! naps in its loop. The two sleeps before the first look (`+0x1e1011a`, `+0x1e101d2`) are passed
//! once a call, in no loop, and none of the places that call it asks it over and over without a
//! sleep of its own. With the switch they are left out. What could hang on them: a thread of the
//! title that has counted its request down and is not quite done with it.
//! The other sleeps stay: `+0x1c82b20` does a step of streaming before each, and `+0x3a15850`
//! looks before it sleeps.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What waits at a site.
#[derive(Clone, Copy)]
#[repr(usize)]
enum Poll {
    Flush = 0,
    File = 1,
    Frame = 2,
    Pacer = 3,
    /// A flush's sleep before its first look, passed once a call.
    First = 4,
}

const NAMES: [&str; 5] = ["flush", "file", "frame", "pacer", "first looks"];

/// The title's `Sleep` thunk: `jmp [Sleep]`.
#[cfg(test)]
const SLEEP: usize = 0x92_ECA0;

/// The calls of [`SLEEP`] that change, with their bytes.
const SITES: [(usize, [u8; 5], Poll); 9] = [
    (0x1C8_2B9E, [0xE8, 0xFD, 0xC0, 0xCA, 0xFE], Poll::Flush),
    (0x1C8_2BFB, [0xE8, 0xA0, 0xC0, 0xCA, 0xFE], Poll::Flush),
    (0x1E1_011A, [0xE8, 0x81, 0xEB, 0xB1, 0xFE], Poll::First),
    (0x1E1_018A, [0xE8, 0x11, 0xEB, 0xB1, 0xFE], Poll::Flush),
    (0x1E1_01D2, [0xE8, 0xC9, 0xEA, 0xB1, 0xFE], Poll::First),
    (0x1E1_0282, [0xE8, 0x19, 0xEA, 0xB1, 0xFE], Poll::Flush),
    (0x3A1_58BA, [0xE8, 0xE1, 0x93, 0xF1, 0xFC], Poll::File),
    (0x23C_F724, [0xE8, 0x77, 0xF5, 0x55, 0xFE], Poll::Frame),
    (0x012_0739, [0xE8, 0x62, 0xE5, 0x80, 0x00], Poll::Pacer),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    Count,
    Short,
}

fn parse(raw: Option<&str>) -> Mode {
    match raw.map(|v| v.trim().trim_matches('"').trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Mode::Short,
        Some("count") => Mode::Count,
        None | Some("") => Mode::Short,
        _ => Mode::Off,
    }
}

static SHORT: AtomicBool = AtomicBool::new(false);
/// `XIAOHU_LOAD_POLLS_FIRST`, with the short naps only.
static LOOK_FIRST: AtomicBool = AtomicBool::new(false);
static CALLS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static WAITED_US: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Whether this sleep of `ms` is left out. (One longer than the polls' 1 and 2 ms is kept, as
/// `waits::load_poll` keeps it.)
fn left_out(kind: usize, ms: u32, look_first: bool) -> bool {
    look_first && kind == Poll::First as usize && ms <= 2
}

extern "system" fn poll<const KIND: usize>(ms: u32) {
    if KIND != Poll::Frame as usize && KIND != Poll::Pacer as usize {
        xiaohu_gpu::title_asks_for_files();
    }
    let began = Instant::now();
    if !left_out(KIND, ms, LOOK_FIRST.load(Relaxed)) {
        xiaohu_hle::modules::waits::load_poll(ms, SHORT.load(Relaxed));
    }
    let ended = Instant::now();
    CALLS[KIND].fetch_add(1, Relaxed);
    WAITED_US[KIND].fetch_add((ended - began).as_micros() as u64, Relaxed);
    report(ended);
}

/// The sums so far, at most every two seconds, and only while the title polls.
fn report(now: Instant) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else { return };
    let since = *last.get_or_insert(now);
    if now.saturating_duration_since(since) < Duration::from_secs(2) {
        return;
    }
    *last = Some(now);
    drop(last);
    // The flush with all its naps, as ever, and last how many of them came before a first look.
    let text = |name: &str, kinds: &[Poll]| {
        let all = |of: &[AtomicU64; 5]| -> u64 {
            kinds.iter().map(|&k| of[k as usize].load(Relaxed)).sum()
        };
        format!("{name} {} naps {} ms", all(&CALLS), all(&WAITED_US) / 1000)
    };
    let sum = |k: Poll| text(NAMES[k as usize], &[k]);
    tracing::info!(
        "loading polls since the start: {}; {}; {}; {}; of the flush: {}",
        text(NAMES[Poll::Flush as usize], &[Poll::Flush, Poll::First]),
        sum(Poll::File),
        sum(Poll::Frame),
        sum(Poll::Pacer),
        sum(Poll::First)
    );
}

fn hook(kind: Poll) -> usize {
    match kind {
        Poll::Flush => poll::<0> as *const () as usize,
        Poll::File => poll::<1> as *const () as usize,
        Poll::Frame => poll::<2> as *const () as usize,
        Poll::Pacer => poll::<3> as *const () as usize,
        Poll::First => poll::<4> as *const () as usize,
    }
}

/// Places the naps in the image at `base`. Call before the title runs.
pub fn install(hash: &str, base: usize) {
    static MODE: OnceLock<Mode> = OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        let set = |name| std::env::var(name).ok().filter(|v: &String| !v.trim().is_empty());
        parse(set("XIAOHU_LOAD_POLLS").or_else(|| set("VICTORY_LOAD_POLLS")).as_deref())
    });
    if mode == Mode::Off {
        return;
    }
    if !hash.eq_ignore_ascii_case(crate::hooks::RETAIL_BUILD) {
        tracing::info!("loading polls (XIAOHU_LOAD_POLLS): none known for this build");
        return;
    }
    SHORT.store(mode == Mode::Short, Relaxed);
    let look_first = mode == Mode::Short
        && xiaohu_core::switch::on_either("XIAOHU_LOAD_POLLS_FIRST", "VICTORY_LOAD_POLLS_FIRST");
    LOOK_FIRST.store(look_first, Relaxed);
    let mut placed = 0;
    for (rva, bytes, kind) in SITES {
        // SAFETY: a direct call of the title's `Sleep` thunk in this exact image, checked by its
        // bytes, and no title code runs yet; the hook takes the same one argument.
        match unsafe { xiaohu_loader::call_site(base + rva, &bytes, hook(kind)) } {
            Ok(()) => placed += 1,
            Err(e) => tracing::warn!("loading poll at title+{rva:#x} left as it is: {e}"),
        }
    }
    tracing::info!(placed, of = SITES.len(), ?mode, look_first, "loading polls (XIAOHU_LOAD_POLLS)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_unless_turned_off() {
        for raw in [None, Some(""), Some(" ")] {
            assert_eq!(parse(raw), Mode::Short, "{raw:?}");
        }
        for raw in [Some("0"), Some("off"), Some("maybe")] {
            assert_eq!(parse(raw), Mode::Off, "{raw:?}");
        }
        for raw in ["1", " on ", "\"TRUE\"", "yes"] {
            assert_eq!(parse(Some(raw)), Mode::Short, "{raw:?}");
        }
        assert_eq!(parse(Some("Count")), Mode::Count);
    }

    #[test]
    fn only_a_flushs_sleep_before_its_first_look_is_left_out() {
        for kind in [Poll::Flush, Poll::File, Poll::Frame, Poll::Pacer, Poll::First] {
            let first = matches!(kind, Poll::First);
            assert_eq!(left_out(kind as usize, 1, true), first, "{}", NAMES[kind as usize]);
            assert!(!left_out(kind as usize, 1, false));
            assert!(!left_out(kind as usize, 5, true));
        }
        let firsts: Vec<usize> =
            SITES.iter().filter(|s| matches!(s.2, Poll::First)).map(|s| s.0).collect();
        assert_eq!(firsts, [0x1E1_011A, 0x1E1_01D2]);
    }

    #[test]
    fn every_site_calls_the_titles_sleep() {
        for (rva, bytes, _) in SITES {
            assert_eq!(bytes[0], 0xE8);
            let to = i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
            assert_eq!((rva as i64 + 5 + i64::from(to)) as usize, SLEEP, "title+{rva:#x}");
        }
    }
}
