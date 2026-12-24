//! `XIAOHU_MIP_RELEASE_APART`: the textures the title gives back are let go by
//! a thread of ours.
//!
//! When the title drops detail or leaves a district it gives back up to
//! hundreds of streamed textures in one frame. Each goes through the handles'
//! lock, the registry's, a look at the kept side's ceiling and at times the
//! last release of an older texture, on the title's own thread.
//!
//! With the switch on that thread only writes the handle down. The next
//! submission wakes `xiaohu-mip-release`, which lets them go [`TOGETHER`] at a
//! time, each group under one hold of the lock, and steps aside for a moment
//! when it meets somebody at that lock ([`MOST_ASIDE`] at most for a round).
//!
//! **What may come between.** A handle names its record until it is let go,
//! and its number is never another's before that (`super::free`), so nothing
//! the title makes meanwhile can be taken for it. Its texture lives longer,
//! never shorter. A texture given back and asked for again before its turn is
//! found among those shown, as one that another handle shows. The title asks
//! nothing of a handle it gave back.
//!
//! What it costs the title is counted and said once a minute, also with the
//! switch off: the longest of one frame is the number that decides.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SWITCH: &str = "XIAOHU_MIP_RELEASE_APART";
const ALIAS: &str = "VICTORY_MIP_RELEASE_APART";

/// Handles let go under one hold of the lock.
const TOGETHER: usize = 8;
/// So many wait for no submission: a loading screen may send none for long.
const MOST_LEFT: usize = 4096;
/// The longest a round stands aside, all together.
const MOST_ASIDE: Duration = Duration::from_millis(100);
const ASIDE: Duration = Duration::from_millis(1);
const SAID_EVERY_MS: u64 = 60_000;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either(SWITCH, ALIAS);
        if on {
            tracing::info!("mips: textures the title gives back are let go by a thread of ours ({SWITCH})");
        }
        on
    })
}

/// Handles given back and not let go yet, oldest first.
static LEFT: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// How many are in [`LEFT`]: a look without its lock, once a submission.
static LEFT_NOW: AtomicU64 = AtomicU64::new(0);

fn leave(handle: u64) -> usize {
    let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
    left.push(handle);
    LEFT_NOW.store(left.len() as u64, Relaxed);
    left.len()
}

fn take_left() -> Vec<u64> {
    let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
    LEFT_NOW.store(0, Relaxed);
    std::mem::take(&mut *left)
}

/// The title gives `handle` back: let go here ([`super::release`]) or, with
/// the switch on, by our thread soon after.
pub fn given_back(handle: u64) {
    let began = Instant::now();
    if !on() {
        super::release(handle);
    } else if leave(handle) >= MOST_LEFT {
        wake();
    }
    COST.spent(crate::frame::current(), began.elapsed().as_nanos() as u64);
}

/// Once a submission: what the title gave back since the last one goes.
pub(super) fn submission() {
    if LEFT_NOW.load(Relaxed) != 0 {
        wake();
    }
    COST.say();
}

fn wake() {
    let woken = waker().is_some_and(|wake| !matches!(wake.try_send(()), Err(TrySendError::Disconnected(()))));
    if !woken {
        // No thread: here, as without the switch.
        let_go(&take_left());
    }
}

fn waker() -> Option<&'static SyncSender<()>> {
    static WAKER: OnceLock<Option<SyncSender<()>>> = OnceLock::new();
    WAKER
        .get_or_init(|| {
            // Room for one: a wake that finds one waiting is that one.
            let (wake, woken) = std::sync::mpsc::sync_channel::<()>(1);
            // At normal priority: it holds what the frame's threads wait for.
            let made = std::thread::Builder::new().name("xiaohu-mip-release".into()).spawn(move || {
                xiaohu_tracy::thread_name("xiaohu-mip-release");
                while woken.recv().is_ok() {
                    let_go(&take_left());
                }
            });
            match made {
                Ok(_) => Some(wake),
                Err(error) => {
                    tracing::warn!(%error, "mips: no thread to let textures go; the submission does it ({SWITCH})");
                    None
                }
            }
        })
        .as_ref()
}

fn let_go(handles: &[u64]) {
    let mut aside = Duration::ZERO;
    for some in handles.chunks(TOGETHER) {
        while aside < MOST_ASIDE && super::busy() {
            std::thread::sleep(ASIDE);
            aside += ASIDE;
        }
        super::release_together(some);
    }
}

/// What the title's threads spent on giving textures back.
struct Cost {
    given: AtomicU64,
    ns: AtomicU64,
    /// The frame the last one was given back in, and what that frame spent.
    frame: AtomicU64,
    frame_ns: AtomicU64,
    longest_ns: AtomicU64,
}

static COST: Cost = Cost::new();

impl Cost {
    const fn new() -> Self {
        Self {
            given: AtomicU64::new(0),
            ns: AtomicU64::new(0),
            frame: AtomicU64::new(0),
            frame_ns: AtomicU64::new(0),
            longest_ns: AtomicU64::new(0),
        }
    }

    /// One given back in `frame` for `ns`. (Two threads at the turn of a frame
    /// may count a few into the other one: a figure for a log line.)
    fn spent(&self, frame: u64, ns: u64) {
        self.given.fetch_add(1, Relaxed);
        self.ns.fetch_add(ns, Relaxed);
        if self.frame.swap(frame, Relaxed) != frame {
            self.frame_ns.store(0, Relaxed);
        }
        let so_far = self.frame_ns.fetch_add(ns, Relaxed) + ns;
        self.longest_ns.fetch_max(so_far, Relaxed);
    }

    /// How many, their ns in all, and the most of one frame, since the last call.
    fn take(&self) -> [u64; 3] {
        [&self.given, &self.ns, &self.longest_ns].map(|n| n.swap(0, Relaxed))
    }

    fn say(&self) {
        static LAST_MS: AtomicU64 = AtomicU64::new(0);
        let (now, last) = (crate::host::now_ms(), LAST_MS.load(Relaxed));
        if now.saturating_sub(last) < SAID_EVERY_MS
            || LAST_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err()
        {
            return;
        }
        let [given, ns, longest] = self.take();
        if given > 0 {
            tracing::info!(
                given,
                title_ms = format_args!("{:.2}", ns as f64 / 1e6),
                longest_frame_us = longest / 1000,
                apart = on(),
                "mips: textures the title gave back, and what that took its threads ({SWITCH})"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_frame_spent_is_summed_and_the_longest_frame_kept() {
        let cost = Cost::new();
        for (frame, ns) in [(1, 10), (1, 20), (2, 25), (3, 5), (3, 5)] {
            cost.spent(frame, ns);
        }
        assert_eq!(cost.take(), [5, 65, 30]);
        assert_eq!(cost.take(), [0; 3]);
        // The frame goes on after a line was said: its sum is not begun anew.
        cost.spent(3, 5);
        assert_eq!(cost.take(), [1, 5, 15]);
    }

    /// The only test that uses the list.
    #[test]
    fn handles_left_come_back_in_order_and_once() {
        assert_eq!([leave(5), leave(3), leave(9)], [1, 2, 3]);
        assert_eq!(LEFT_NOW.load(Relaxed), 3);
        assert_eq!(take_left(), [5, 3, 9]);
        assert_eq!(LEFT_NOW.load(Relaxed), 0);
        assert!(take_left().is_empty());
    }
}
