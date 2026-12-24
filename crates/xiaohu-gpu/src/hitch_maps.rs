//! The hitch explainer's line on the title's changes of its own memory's
//! mapping (`XIAOHU_HITCH_EXPLAIN`): how many a long frame had, the bytes
//! they took away and mapped again, their time, and the thread with the
//! longest single one. The title makes them under a lock that other workers
//! of its own spin on, so a worker that looks busy may stand here.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

struct Changes {
    calls: AtomicU64,
    bytes: AtomicU64,
    waited_us: AtomicU64,
    under_way_us: AtomicU64,
    /// Microseconds of the longest call above its thread's id.
    longest: AtomicU64,
}

#[derive(Debug, PartialEq, Eq)]
struct Frame {
    calls: u64,
    bytes: u64,
    waited_us: u64,
    under_way_us: u64,
    longest_us: u64,
    longest_tid: u32,
}

impl Changes {
    const fn new() -> Self {
        Self {
            calls: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            waited_us: AtomicU64::new(0),
            under_way_us: AtomicU64::new(0),
            longest: AtomicU64::new(0),
        }
    }

    fn note(&self, waited: Duration, under_way: Duration, len: usize, tid: u32) {
        let waited = waited.as_micros() as u64;
        let under_way = under_way.as_micros() as u64;
        self.calls.fetch_add(1, Relaxed);
        self.bytes.fetch_add(len as u64, Relaxed);
        self.waited_us.fetch_add(waited, Relaxed);
        self.under_way_us.fetch_add(under_way, Relaxed);
        let us = (waited + under_way).min(u64::from(u32::MAX));
        self.longest.fetch_max((us << 32) | u64::from(tid), Relaxed);
    }

    fn take(&self) -> Frame {
        let longest = self.longest.swap(0, Relaxed);
        Frame {
            calls: self.calls.swap(0, Relaxed),
            bytes: self.bytes.swap(0, Relaxed),
            waited_us: self.waited_us.swap(0, Relaxed),
            under_way_us: self.under_way_us.swap(0, Relaxed),
            longest_us: longest >> 32,
            longest_tid: longest as u32,
        }
    }
}

static CHANGES: Changes = Changes::new();

/// One change of mapping ended: it waited `waited` for reads in place, then
/// took `under_way` for `len` bytes.
pub(crate) fn note(waited: Duration, under_way: Duration, len: usize) {
    if !crate::hitch::enabled() {
        return;
    }
    // SAFETY: the calling thread's own id.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    CHANGES.note(waited, under_way, len, tid);
}

/// At the title's present: a line if the frame was a long one.
pub(crate) fn present(frame: u64, hitch: Option<Duration>) {
    let f = CHANGES.take();
    let Some(elapsed) = hitch else {
        return;
    };
    tracing::info!(
        frame,
        frame_us = elapsed.as_micros() as u64,
        calls = f.calls,
        kb = f.bytes / 1024,
        waited_us = f.waited_us,
        under_way_us = f.under_way_us,
        longest_us = f.longest_us,
        longest_tid = f.longest_tid,
        "hitch explainer maps: the title's changes of its memory's mapping"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_of_mapping_changes_adds_up_and_starts_again() {
        let c = Changes::new();
        c.note(Duration::from_micros(5), Duration::from_micros(100), 65_536, 7);
        c.note(Duration::ZERO, Duration::from_micros(300), 131_072, 9);
        let f = c.take();
        assert_eq!((f.calls, f.bytes, f.waited_us, f.under_way_us), (2, 196_608, 5, 400));
        assert_eq!((f.longest_us, f.longest_tid), (300, 9));
        assert_eq!(c.take(), Changes::new().take());
    }
}
