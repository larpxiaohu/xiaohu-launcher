//! `XIAOHU_FEED_RECORD_AHEAD` (alias `VICTORY_FEED_RECORD_AHEAD`, default
//! OFF): the fed graphics heap's copies of a submission recorded on a helper
//! thread while the submitting thread prepares the submission's lists.
//!
//! Without it, `Host::small_and_heap_send` takes every fed-heap copy queued so
//! far (`crate::heapfeed::take_for_send`: lane drain, waits for title threads
//! still writing their upload pieces), plans the copy queue's runs and records
//! some 700 `CopyBufferRegion`s a submission (about 5,700 a frame in the
//! parking bench) on the title's submitting thread, inside its
//! `ExecuteCommandLists`.
//!
//! With it, `Host::submit` hands the take and the recording to the helper as
//! soon as the submission's number is known ([`start`]), under the submission
//! lock the submitting thread keeps holding. The helper closes the list and
//! sends nothing. At the place the copies were sent before, the submitting
//! thread joins the helper ([`join`]) and sends, in ONE `ExecuteCommandLists`
//! on the copy queue: the pieces' and owned buffers' copies taken there (as
//! before), the helper's list, and the fed-heap copies announced between the
//! helper's take and that place, each list after the first beginning with a
//! global COPY -> COPY barrier (enhanced barriers order against all earlier
//! work of the queue). So the copy queue writes every fed-heap byte in the
//! order of its announcements as before, the last announcement last; the
//! other copies go to buffers of their own (no two destinations alias), and
//! the copy fence is signalled behind all of them at the same place as before
//! (`Host::signal_copies`), which the submission's lists wait for
//! (`Host::behind_copies`). Staging pieces are taken for the same submission
//! number, so they are kept until it has finished, as before.
//!
//! Only with copy batching on (`XIAOHU_OPT_COPY_BATCH`), copy-queue global
//! barriers allowed (`Host::copy_enhanced_barrier`, off on native AMD) and
//! `XIAOHU_COPY_PRE_SEND` not taking the feed first.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{COPY_CLASSES, CopyRef, Host, Small};

/// What the helper made of one submission's fed-heap copies.
pub(super) struct Ahead {
    /// The copies' sources and destination, kept until they are sent.
    pub(super) taken: crate::heapfeed::TakenFeed,
    /// The closed copy list with them, beginning with a global barrier
    /// (`None` when the take held no bytes to copy).
    pub(super) list: Option<Small>,
    /// Per [`super::CopyClass`]: copy commands and bytes recorded.
    pub(super) local: [u64; 2 * COPY_CLASSES],
    /// Fed-heap copies taken (before the runs' joins).
    pub(super) copies: u64,
    /// Highest global `seq` in `taken` (`0` when TLS lanes are off or empty).
    pub(super) max_seq: u64,
    /// Microseconds the helper spent (take, plan, record, close).
    pub(super) record_us: u64,
}

type Reply = Result<Option<Ahead>, String>;

struct Job {
    host: &'static Host,
    number: u64,
    reply: mpsc::Sender<Reply>,
}

/// A helper's job under way for one submission: joined at [`join`].
#[must_use]
pub(super) struct Pending {
    reply: mpsc::Receiver<Reply>,
}

fn helper() -> Option<&'static Mutex<mpsc::Sender<Job>>> {
    static HELPER: OnceLock<Option<Mutex<mpsc::Sender<Job>>>> = OnceLock::new();
    HELPER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            let spawned = std::thread::Builder::new()
                .name("xiaohu-feedrec".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let reply = record(job.host, job.number);
                        let _ = job.reply.send(reply);
                    }
                });
            match spawned {
                Ok(_) => {
                    tracing::info!(
                        "feed record ahead (XIAOHU_FEED_RECORD_AHEAD): helper thread started; fed-heap copies are recorded off the submitting thread"
                    );
                    Some(Mutex::new(tx))
                }
                Err(e) => {
                    tracing::warn!(error = %e, "feed record ahead: no helper thread; copies stay on the submitting thread");
                    None
                }
            }
        })
        .as_ref()
}

/// Whether `host` may hand its fed-heap copies to the helper.
pub(super) fn usable(host: &Host, copy_pre_sent: bool) -> bool {
    !copy_pre_sent
        && crate::perf_flags::feed_record_ahead()
        && crate::perf_flags::opt_copy_batch()
        && host.copy_enhanced_barrier
}

/// Under the submission lock, with submission `number` counted started:
/// the helper takes and records the fed-heap copies queued so far. `None`
/// when nothing is queued or no helper runs (the submitting thread then
/// does all of it at its usual place).
pub(super) fn start(host: &Host, number: u64) -> Option<Pending> {
    if !crate::heapfeed::queued() {
        COUNTS[NOTHING].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // The process's host is the one submitting (never a test's own).
    let global = super::host_if_initialized().filter(|h| std::ptr::eq(*h, host))?;
    let sender = helper()?;
    let (reply, rx) = mpsc::channel();
    let sent = sender
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .send(Job { host: global, number, reply });
    if sent.is_err() {
        return None;
    }
    Some(Pending { reply: rx })
}

/// The helper's result for the submission [`start`] gave `pending` for,
/// waited for if it is not done.
pub(super) fn join(pending: Pending) -> Option<Ahead> {
    let waited = Instant::now();
    let reply = pending.reply.recv();
    let wait_us = waited.elapsed().as_micros() as u64;
    match reply {
        Ok(Ok(ahead)) => {
            COUNTS[SUBMISSIONS].fetch_add(1, Ordering::Relaxed);
            COUNTS[WAIT_US].fetch_add(wait_us, Ordering::Relaxed);
            if let Some(a) = &ahead {
                COUNTS[AHEAD_COPIES].fetch_add(a.copies, Ordering::Relaxed);
                COUNTS[RECORD_US].fetch_add(a.record_us, Ordering::Relaxed);
            }
            ahead
        }
        Ok(Err(e)) => super::fail(format_args!("feed record ahead: the helper could not record the copies ({e})")),
        Err(_) => super::fail(format_args!("feed record ahead: the helper thread is gone")),
    }
}

/// The helper's work for submission `number` ([`Ahead`]).
fn record(host: &Host, number: u64) -> Reply {
    let started = Instant::now();
    let Some(taken) = crate::heapfeed::take_for_send(number) else {
        return Ok(None);
    };
    let max_seq = taken.max_seq();
    let mut copies: Vec<CopyRef<'_>> = Vec::with_capacity(taken.queued.len());
    crate::heapfeed::append_copies(&mut copies, &taken);
    let count = copies.len() as u64;
    crate::record_stats::requested(copies.len());
    let mut local = [0u64; 2 * COPY_CLASSES];
    let list = if copies.is_empty() {
        None
    } else {
        let Some((lease, list)) = host.copy_list() else {
            return Err("no list for the copy queue".into());
        };
        let list7 = list.cast::<ID3D12GraphicsCommandList7>().map_err(|e| e.to_string())?;
        // SAFETY: `list` is open on this thread's copy allocator; the
        // buffers are held by `taken` until the submitting thread has sent
        // the list and retired them behind the submission.
        unsafe {
            record_global(&list, &list7, &copies, true, &mut local);
            list.Close().map_err(|e| e.to_string())?;
        }
        lease.closed();
        Some((lease, list))
    };
    drop(copies);
    Ok(Some(Ahead { taken, list, local, copies: count, max_seq, record_us: started.elapsed().as_micros() as u64 }))
}

/// Whether a second fed-heap take (`rest_min_seq`) contains an announcement
/// whose global `seq` precedes one already taken by the helper
/// (`ahead_max_seq`). When true, running the helper's list before `rest` could
/// let an older TLS-lane write overwrite a newer write; the caller discards
/// the helper's list and merges both takes in `seq` order.
#[inline]
pub(super) const fn seq_inverted(ahead_max_seq: u64, rest_min_seq: u64) -> bool {
    ahead_max_seq > 0 && rest_min_seq < ahead_max_seq
}

/// Records `copies` into the open copy list `list` as the copy queue's runs
/// ([`super::prepare_copy_runs`], the planning of `Host::copy_send_refs`),
/// a global COPY -> COPY barrier between runs and, with `leading`, before
/// the first, so that they run behind everything the queue ran before them.
/// Counts go to `local`.
///
/// # Safety
/// `list` is open on this thread; every buffer of `copies` stays alive
/// until the list has run.
pub(super) unsafe fn record_global(
    list: &ID3D12GraphicsCommandList,
    list7: &ID3D12GraphicsCommandList7,
    copies: &[CopyRef<'_>],
    leading: bool,
    local: &mut [u64; 2 * COPY_CLASSES],
) -> usize {
    let opt = crate::perf_flags::opt_copy_batch();
    let mut runs = super::prepare_copy_runs(copies, opt);
    let global = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_DEST,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global },
    };
    let count = runs.len();
    for k in 0..count {
        if k > 0 || leading {
            // SAFETY: an open list (the caller's).
            unsafe { list7.Barrier(&[group]) };
        }
        runs.emit(k, |i| super::copy_info(copies, i), opt, |i, len| {
            let c = &copies[i];
            // SAFETY: as the caller states; emission joins only contiguous
            // ranges of the same pair of buffers.
            unsafe { list.CopyBufferRegion(c.to, c.at, c.from, c.offset, len) };
            local[2 * c.class as usize] += 1;
            local[2 * c.class as usize + 1] += len;
        });
    }
    count
}

/// Counts for the periodic line ([`report`]).
const SUBMISSIONS: usize = 0;
const AHEAD_COPIES: usize = 1;
const REST_COPIES: usize = 2;
const RECORD_US: usize = 3;
const WAIT_US: usize = 4;
const LISTS: usize = 5;
const NOTHING: usize = 6;
const REORDERED: usize = 7;
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// A submission's second take had a TLS-lane entry older than the helper's
/// take, so the submitting thread merged both takes by `seq`.
pub(super) fn reordered() {
    COUNTS[REORDERED].fetch_add(1, Ordering::Relaxed);
}

/// The submitting thread sent one submission's copies with the helper's
/// list: `rest` fed-heap copies it took itself after the helper's take, in
/// `lists` copy lists (one `ExecuteCommandLists`).
pub(super) fn sent(rest: u64, lists: u64) {
    COUNTS[REST_COPIES].fetch_add(rest, Ordering::Relaxed);
    COUNTS[LISTS].fetch_add(lists, Ordering::Relaxed);
    report();
}

/// One INFO line about every 10 s while the switch is on: the fed-heap
/// copies the submitting thread recorded before (all of them) and after
/// (only those announced after the helper's take), the helper's time and
/// the submitting thread's wait for it.
fn report() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            Some(t) if now.duration_since(t).as_secs() < 10 => return,
            None => {
                *last = Some(now);
                return;
            }
            _ => *last = Some(now),
        }
    }
    let c: [u64; 8] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    let subs = c[SUBMISSIONS].max(1) as f64;
    let before = c[AHEAD_COPIES] + c[REST_COPIES];
    let saved_us = c[RECORD_US].saturating_sub(c[WAIT_US]);
    tracing::info!(
        "feed record ahead (XIAOHU_FEED_RECORD_AHEAD) over {} submissions (+{} with nothing queued, {} seq-merged): fed-heap copies recorded on the submitting thread before {} ({:.1} a submission), after {} ({:.1}); on the helper {}; helper {:.1} us a submission, the submitting thread waited for it {:.1} us (about {:.1} us a submission off the submitting thread); copy lists sent {:.2} a submission in one ExecuteCommandLists",
        c[SUBMISSIONS],
        c[NOTHING],
        c[REORDERED],
        before,
        before as f64 / subs,
        c[REST_COPIES],
        c[REST_COPIES] as f64 / subs,
        c[AHEAD_COPIES],
        c[RECORD_US] as f64 / subs,
        c[WAIT_US] as f64 / subs,
        saved_us as f64 / subs,
        c[LISTS] as f64 / subs,
    );
}

#[cfg(test)]
mod tests {
    use super::seq_inverted;

    #[test]
    fn switch_is_off_by_default_and_needs_batching_and_global_barriers() {
        crate::perf_flags::set_feed_record_ahead_for_test(None);
        if std::env::var_os("XIAOHU_FEED_RECORD_AHEAD").is_none()
            && std::env::var_os("VICTORY_FEED_RECORD_AHEAD").is_none()
        {
            assert!(!crate::perf_flags::feed_record_ahead());
        }
        crate::perf_flags::set_feed_record_ahead_for_test(Some(true));
        assert!(crate::perf_flags::feed_record_ahead());
        crate::perf_flags::set_feed_record_ahead_for_test(None);
    }

    #[test]
    fn seq_inverted_detects_older_tls_lane_entry_in_second_take() {
        // TLS lanes off (all seq == 0) or empty takes never trigger fallback.
        assert!(!seq_inverted(0, 0));
        assert!(!seq_inverted(0, u64::MAX));
        assert!(!seq_inverted(100, u64::MAX));
        // Monotonic takes keep the helper's pre-recorded list.
        assert!(!seq_inverted(100, 100));
        assert!(!seq_inverted(100, 101));
        // An older seq in the second take triggers seq-ordered merge fallback.
        assert!(seq_inverted(101, 100));
        assert!(seq_inverted(101, 1));
    }
}
