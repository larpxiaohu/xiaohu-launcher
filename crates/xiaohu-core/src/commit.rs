//! Windows' commit limit: the system-wide sum of committed memory may not
//! pass the physical memory plus the paging files. A commit past it fails
//! with `ERROR_COMMITMENT_LIMIT` (os error 1455), whichever part of the
//! layer asked, and a page that should have been committed then faults on
//! first use.
//!
//! The parts that commit memory say such a refusal here
//! ([`record_failure`]), and the crash report reads the last one back
//! ([`last_failure`]) to tell the player why the process died and what to
//! do. Both work in a vectored exception handler and in an unhandled
//! exception filter: no lock, no allocation, no waiting.
//!
//! The messages ([`format_limit_message`], [`format_crash_note`]) are
//! pure, so every part that says a refusal says it the same way.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering, fence};

/// The Win32 error a commit past the system's commit limit fails with
/// (`ERROR_COMMITMENT_LIMIT`), as `std::io::Error::raw_os_error` gives it.
pub const ERROR_COMMITMENT_LIMIT: i32 = 1455;

#[cfg(windows)]
const _: () = assert!(ERROR_COMMITMENT_LIMIT as u32 == windows_sys::Win32::Foundation::ERROR_COMMITMENT_LIMIT);

/// What the player can do about the commit limit, said with every message
/// about it.
const ADVICE: &str =
    "Close other applications, free disk space on the page file drive, or increase the Windows paging file size, then retry.";

/// The share of the commit limit in use, in percent, from which a crash
/// with no refusal recorded is still said to be likely a commit failure.
const NEAR_LIMIT_PERCENT: u64 = 90;

/// Whether `err` is a refusal for the commit limit.
pub fn is_commitment_limit(err: &std::io::Error) -> bool {
    is_commitment_limit_code(err.raw_os_error())
}

/// Whether the raw OS error `code` is a refusal for the commit limit.
pub fn is_commitment_limit_code(code: Option<i32>) -> bool {
    code == Some(ERROR_COMMITMENT_LIMIT)
}

/// The part of the layer whose commit was refused.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subsystem {
    /// Not known: nothing recorded, or a record cut off mid-write.
    None = 0,
    /// The streamed memory arena's hand-outs (`xiaohu_gpu::pager`).
    Pager,
    /// An allocation of the title's write-combined heap
    /// (`xiaohu_gpu::wcdemand`).
    WriteCombinedHeap,
    /// A page of the write-combined heap committed on first access.
    WriteCombinedFault,
    /// A page of the title's alias pool committed on first access.
    AliasPoolFault,
    /// The title's physical pages (`XMemAllocatePhysicalPages` views).
    PhysicalPages,
    /// A code page within `rel32` reach of the title's image.
    TlsNear,
}

impl Subsystem {
    /// Words for a player: what the memory was for.
    pub const fn label(self) -> &'static str {
        match self {
            Subsystem::None => "an unknown part of xiaohu",
            Subsystem::Pager => "the streamed memory arena",
            Subsystem::WriteCombinedHeap => "the title's write-combined heap",
            Subsystem::WriteCombinedFault => "a write-combined heap page on first access",
            Subsystem::AliasPoolFault => "an alias pool page on first access",
            Subsystem::PhysicalPages => "the title's physical pages",
            Subsystem::TlsNear => "a code page near the title's image",
        }
    }

    /// The subsystem stored as `value`; [`Subsystem::None`] for any other.
    const fn from_u8(value: u8) -> Subsystem {
        match value {
            1 => Subsystem::Pager,
            2 => Subsystem::WriteCombinedHeap,
            3 => Subsystem::WriteCombinedFault,
            4 => Subsystem::AliasPoolFault,
            5 => Subsystem::PhysicalPages,
            6 => Subsystem::TlsNear,
            _ => Subsystem::None,
        }
    }
}

/// The last refused commit, and how many were refused in all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The part of the layer that asked.
    pub subsystem: Subsystem,
    /// The first byte of the refused range.
    pub at: usize,
    /// The refused range's bytes.
    pub len: usize,
    /// The Win32 error the commit failed with.
    pub os_error: i32,
    /// Refusals recorded in this process, this one included.
    pub count: u64,
}

/// The last refused commit, published lock-free.
///
/// One writer at a time owns the details (`writing`); a writer that finds
/// another at work only counts. Readers check a sequence number around
/// their reads (a seqlock: odd while a writer is at work) and retry a few
/// times; they never wait for a writer, which may be the thread that
/// faulted and will not come back.
struct Recorder {
    writing: AtomicBool,
    seq: AtomicU64,
    subsystem: AtomicU8,
    at: AtomicUsize,
    len: AtomicUsize,
    os_error: AtomicI32,
    count: AtomicU64,
}

/// Reads of [`Recorder::last`] before it gives the values it read last,
/// consistent or not.
const READ_TRIES: usize = 8;

impl Recorder {
    const fn new() -> Recorder {
        Recorder {
            writing: AtomicBool::new(false),
            seq: AtomicU64::new(0),
            subsystem: AtomicU8::new(Subsystem::None as u8),
            at: AtomicUsize::new(0),
            len: AtomicUsize::new(0),
            os_error: AtomicI32::new(0),
            count: AtomicU64::new(0),
        }
    }

    fn record(&self, subsystem: Subsystem, at: usize, len: usize, os_error: i32) -> u64 {
        // Relaxed: a statistic; readers take it as it stands.
        let count = self.count.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        // Acquire: pairs with the Release store of `false` by the previous
        // writer, so its field stores come before ours. Never waits: a
        // writer at work keeps its own details.
        if self.writing.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            return count;
        }
        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        // Release: orders the odd sequence above before the field stores
        // below; pairs with the Acquire fence in `last`, so a reader that
        // sees any of these fields sees the odd sequence or a later one.
        fence(Ordering::Release);
        self.subsystem.store(subsystem as u8, Ordering::Relaxed);
        self.at.store(at, Ordering::Relaxed);
        self.len.store(len, Ordering::Relaxed);
        self.os_error.store(os_error, Ordering::Relaxed);
        // Release: pairs with the Acquire load that starts `last`; a reader
        // that sees this even sequence sees the fields above.
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
        // Release: pairs with the next writer's Acquire exchange above.
        self.writing.store(false, Ordering::Release);
        count
    }

    fn last(&self) -> Option<Failure> {
        self.read_last().map(|(failure, _)| failure)
    }

    fn read_last(&self) -> Option<(Failure, bool)> {
        let count = self.count.load(Ordering::Relaxed);
        if count == 0 {
            return None;
        }
        let mut read = Failure { subsystem: Subsystem::None, at: 0, len: 0, os_error: 0, count };
        let mut consistent = false;
        for _ in 0..READ_TRIES {
            // Acquire: pairs with the writer's final Release store of the
            // sequence.
            let before = self.seq.load(Ordering::Acquire);
            read.subsystem = Subsystem::from_u8(self.subsystem.load(Ordering::Relaxed));
            read.at = self.at.load(Ordering::Relaxed);
            read.len = self.len.load(Ordering::Relaxed);
            read.os_error = self.os_error.load(Ordering::Relaxed);
            // Acquire: pairs with the writer's Release fence; a field read
            // from a write that began after `before` makes `after` differ.
            fence(Ordering::Acquire);
            let after = self.seq.load(Ordering::Relaxed);
            if before == after && before != 0 && before.is_multiple_of(2) {
                consistent = true;
                break;
            }
        }
        // If `consistent` is false, either the first writer has not finished
        // publishing yet (seq == 0, fields still zeroed) or a writer was
        // interrupted mid-record.
        Some((read, consistent))
    }
}

static RECORDER: Recorder = Recorder::new();

/// Records that `subsystem`'s commit of `len` bytes at `at` failed with the
/// Win32 error `os_error`, for the crash report ([`last_failure`]). Returns
/// the refusals recorded in this process, this one included. Safe in a
/// vectored exception handler: no lock, no allocation, no wait.
pub fn record_failure(subsystem: Subsystem, at: usize, len: usize, os_error: i32) -> u64 {
    RECORDER.record(subsystem, at, len, os_error)
}

/// The last commit [`record_failure`] was told of, with the count of all of
/// them; `None` if there was none. Safe where [`record_failure`] is.
pub fn last_failure() -> Option<Failure> {
    RECORDER.last()
}

/// The system's committed memory and its commit limit, in MiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemCommitMib {
    /// Committed memory of every process, in MiB.
    pub committed_mib: u64,
    /// The most that can be committed (memory plus paging files), in MiB.
    pub limit_mib: u64,
}

impl SystemCommitMib {
    /// From counts of pages of `page_size` bytes, as the system reports them;
    /// `None` when a product does not fit 64 bits or the page size is 0.
    #[cfg(any(windows, test))]
    fn from_pages(committed_pages: usize, limit_pages: usize, page_size: usize) -> Option<SystemCommitMib> {
        const MIB: u64 = 1 << 20;
        if page_size == 0 {
            return None;
        }
        let bytes = |pages: usize| (pages as u64).checked_mul(page_size as u64);
        Some(SystemCommitMib { committed_mib: bytes(committed_pages)? / MIB, limit_mib: bytes(limit_pages)? / MIB })
    }

    /// Whether the commit in use is within reach of the limit
    /// ([`NEAR_LIMIT_PERCENT`]).
    fn near_limit(self) -> bool {
        self.limit_mib != 0
            && self.committed_mib.saturating_mul(100) >= self.limit_mib.saturating_mul(NEAR_LIMIT_PERCENT)
    }
}

/// The system's commit now, or `None` if Windows does not say.
#[cfg(windows)]
pub fn system_commit_mib() -> Option<SystemCommitMib> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
    let mut info = PERFORMANCE_INFORMATION {
        cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
        ..Default::default()
    };
    // SAFETY: the pointer and size describe `info`, a writable
    // PERFORMANCE_INFORMATION on this stack.
    if unsafe { K32GetPerformanceInfo(&mut info, info.cb) } == 0 {
        return None;
    }
    SystemCommitMib::from_pages(info.CommitTotal, info.CommitLimit, info.PageSize)
}

/// The system's commit now: never known outside Windows.
#[cfg(not(windows))]
pub fn system_commit_mib() -> Option<SystemCommitMib> {
    None
}

fn commit_line(commit: SystemCommitMib) -> String {
    format!("System commit: {} MiB of {} MiB in use.\n", commit.committed_mib, commit.limit_mib)
}

/// The message for a commit of `len` bytes for `subject` refused with
/// `error` at the commit limit, with the system's commit when known and
/// what the player can do. Lines end in `\n`.
pub fn format_limit_message(
    subject: &str,
    len: usize,
    error: &std::io::Error,
    commit: Option<SystemCommitMib>,
) -> String {
    let mut message =
        format!("xiaohu: Windows commit limit reached while committing {len} bytes for {subject}: {error}.\n");
    if let Some(commit) = commit {
        message.push_str(&commit_line(commit));
    }
    message.push_str(ADVICE);
    message.push('\n');
    message
}

/// The crash report's note on commit, for a crash a refused commit may
/// explain: the last refusal recorded (`failure`) and the system's commit.
/// With no refusal recorded, a note only while the commit is near its limit
/// ([`NEAR_LIMIT_PERCENT`]); `None` otherwise. Lines end in `\n`.
pub fn format_crash_note(failure: Option<Failure>, commit: Option<SystemCommitMib>) -> Option<String> {
    let near = commit.is_some_and(SystemCommitMib::near_limit);
    let mut note = match failure {
        Some(f) => {
            let times = if f.count == 1 { "time" } else { "times" };
            if f.subsystem == Subsystem::None && f.os_error == 0 && f.at == 0 && f.len == 0 {
                format!("xiaohu: Windows refused to commit memory {} {times} in this run.\n", f.count)
            } else {
                let reason = if f.os_error == ERROR_COMMITMENT_LIMIT { ", the commit limit" } else { "" };
                format!(
                    "xiaohu: Windows refused to commit memory {} {times} in this run; the last: {} bytes at {:#x} for \
                     {} (os error {}{reason}).\n",
                    f.count,
                    f.len,
                    f.at,
                    f.subsystem.label(),
                    f.os_error,
                )
            }
        }
        None if near => {
            "xiaohu: no refused commit was recorded, but the system's commit is near its limit, which can cause \
             this crash.\n"
                .to_owned()
        }
        None => return None,
    };
    if let Some(commit) = commit {
        note.push_str(&commit_line(commit));
    }
    if near || failure.is_some_and(|f| f.os_error == ERROR_COMMITMENT_LIMIT) {
        note.push_str(ADVICE);
        note.push('\n');
    }
    Some(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Subsystem; 7] = [
        Subsystem::None,
        Subsystem::Pager,
        Subsystem::WriteCombinedHeap,
        Subsystem::WriteCombinedFault,
        Subsystem::AliasPoolFault,
        Subsystem::PhysicalPages,
        Subsystem::TlsNear,
    ];

    #[test]
    fn only_error_1455_is_the_commit_limit() {
        // ERROR_COMMITMENT_LIMIT is 1455 (winerror.h); 8 is
        // ERROR_NOT_ENOUGH_MEMORY and 487 ERROR_INVALID_ADDRESS, decoys.
        assert!(is_commitment_limit_code(Some(1455)));
        for decoy in [None, Some(0), Some(8), Some(487), Some(1454), Some(1456)] {
            assert!(!is_commitment_limit_code(decoy), "{decoy:?}");
        }
        assert!(is_commitment_limit(&std::io::Error::from_raw_os_error(1455)));
        assert!(!is_commitment_limit(&std::io::Error::from_raw_os_error(8)));
        assert!(!is_commitment_limit(&std::io::Error::other("not an OS error")));
    }

    #[test]
    fn every_subsystem_round_trips_through_its_stored_byte_and_has_its_own_label() {
        for s in ALL {
            assert_eq!(Subsystem::from_u8(s as u8), s);
            assert!(!s.label().is_empty());
        }
        let mut labels: Vec<&str> = ALL.iter().map(|s| s.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), ALL.len(), "labels are distinct");
        // A byte no subsystem is stored as reads as unknown.
        assert_eq!(Subsystem::from_u8(7), Subsystem::None);
        assert_eq!(Subsystem::from_u8(u8::MAX), Subsystem::None);
    }

    #[test]
    fn a_recorder_gives_back_the_last_refusal_and_counts_all_of_them() {
        let r = Recorder::new();
        assert_eq!(r.last(), None, "nothing recorded");
        assert_eq!(r.record(Subsystem::Pager, 0x1000, 0x2000, 1455), 1);
        assert_eq!(
            r.last(),
            Some(Failure { subsystem: Subsystem::Pager, at: 0x1000, len: 0x2000, os_error: 1455, count: 1 })
        );
        assert_eq!(r.record(Subsystem::TlsNear, 0x7000, 0x1000, 8), 2);
        assert_eq!(
            r.last(),
            Some(Failure { subsystem: Subsystem::TlsNear, at: 0x7000, len: 0x1000, os_error: 8, count: 2 })
        );
    }

    #[test]
    fn a_writer_at_work_is_counted_past_and_never_waited_for() {
        let r = Recorder::new();
        r.record(Subsystem::Pager, 0x1000, 0x10, 1455);
        // A writer that stopped mid-record (its thread faulted): the
        // sequence stays odd and the writer flag set.
        r.writing.store(true, Ordering::Relaxed);
        r.seq.fetch_add(1, Ordering::Relaxed);
        // A second writer counts and leaves the details alone.
        assert_eq!(r.record(Subsystem::PhysicalPages, 0x9000, 0x20, 1455), 2);
        // The reader gives up retrying and returns what is there.
        let last = r.last().expect("refusals were recorded");
        assert_eq!((last.subsystem, last.at, last.len, last.count), (Subsystem::Pager, 0x1000, 0x10, 2));
    }

    #[test]
    fn concurrent_writers_leave_one_whole_record() {
        // Each writer stores fields derived from one value, so a record
        // mixed from two writers is told by its fields disagreeing.
        let r = Recorder::new();
        const WRITERS: usize = 4;
        const EACH: usize = 50;
        std::thread::scope(|s| {
            for w in 1..=WRITERS {
                let r = &r;
                s.spawn(move || {
                    for k in 0..EACH {
                        let v = w * 1000 + k;
                        r.record(Subsystem::from_u8(w as u8), v, v * 2, v as i32);
                    }
                });
            }
            let r = &r;
            s.spawn(move || {
                for _ in 0..EACH {
                    if let Some((f, consistent)) = r.read_last() {
                        assert!(f.count >= 1);
                        if consistent {
                            assert_eq!(f.len, f.at * 2, "{f:?}");
                            assert_eq!(f.os_error as usize, f.at, "{f:?}");
                            assert_eq!(f.subsystem as usize, f.at / 1000, "{f:?}");
                        }
                    }
                }
            });
        });
        let last = r.last().expect("refusals were recorded");
        assert_eq!(last.count, (WRITERS * EACH) as u64);
        // After every writer stopped, the record is one writer's whole.
        assert_eq!(last.len, last.at * 2, "{last:?}");
        assert_eq!(last.os_error as usize, last.at, "{last:?}");
        assert_eq!(last.subsystem as usize, last.at / 1000, "{last:?}");
    }

    #[test]
    fn commit_figures_come_from_page_counts_and_refuse_overflow() {
        // 4 KiB pages: 256 to a MiB.
        assert_eq!(
            SystemCommitMib::from_pages(256 * 30_000, 256 * 32_000, 4096),
            Some(SystemCommitMib { committed_mib: 30_000, limit_mib: 32_000 })
        );
        assert_eq!(SystemCommitMib::from_pages(1, 1, 0), None);
        assert_eq!(SystemCommitMib::from_pages(usize::MAX, 1, 4096), None);
        assert_eq!(SystemCommitMib::from_pages(1, usize::MAX, 4096), None);
    }

    #[test]
    fn near_limit_starts_at_ninety_percent() {
        let at = |committed_mib, limit_mib| SystemCommitMib { committed_mib, limit_mib }.near_limit();
        assert!(at(9_000, 10_000));
        assert!(at(10_000, 10_000));
        assert!(!at(8_999, 10_000));
        assert!(!at(0, 0), "an unknown limit is never near");
        assert!(at(u64::MAX, u64::MAX), "saturates, never panics");
    }

    #[test]
    fn the_limit_message_names_the_subject_the_size_the_figures_and_the_fix() {
        let error = std::io::Error::from_raw_os_error(1455);
        let commit = SystemCommitMib { committed_mib: 31_900, limit_mib: 32_000 };
        let message = format_limit_message("physical pages", 65_536, &error, Some(commit));
        assert!(message.starts_with("xiaohu: Windows commit limit reached while committing 65536 bytes for physical pages: "));
        assert!(message.contains("(os error 1455)"), "{message}");
        assert!(message.contains("System commit: 31900 MiB of 32000 MiB in use.\n"), "{message}");
        assert!(message.ends_with(&format!("{ADVICE}\n")), "{message}");
        // Without figures, no figures line, the fix still said.
        let bare = format_limit_message("a code page", 4096, &error, None);
        assert!(!bare.contains("System commit"), "{bare}");
        assert!(bare.contains(ADVICE), "{bare}");
    }

    #[test]
    fn the_crash_note_says_the_last_refusal_and_the_fix() {
        let failure = Failure { subsystem: Subsystem::WriteCombinedFault, at: 0x2_0000, len: 4096, os_error: 1455, count: 3 };
        let commit = SystemCommitMib { committed_mib: 20_000, limit_mib: 32_000 };
        let note = format_crash_note(Some(failure), Some(commit)).expect("a refusal is always said");
        assert!(note.contains("refused to commit memory 3 times"), "{note}");
        assert!(note.contains("4096 bytes at 0x20000 for a write-combined heap page on first access"), "{note}");
        assert!(note.contains("(os error 1455, the commit limit)"), "{note}");
        assert!(note.contains("System commit: 20000 MiB of 32000 MiB in use.\n"), "{note}");
        assert!(note.contains(ADVICE), "{note}");
        // One refusal reads in the singular.
        let once = format_crash_note(Some(Failure { count: 1, ..failure }), None).unwrap();
        assert!(once.contains("1 time in this run"), "{once}");
        assert!(!once.contains("System commit"), "{once}");
    }

    #[test]
    fn the_crash_note_gives_no_commit_advice_for_another_error() {
        let failure = Failure { subsystem: Subsystem::Pager, at: 0x1000, len: 0x1_0000, os_error: 487, count: 1 };
        let far = SystemCommitMib { committed_mib: 1_000, limit_mib: 32_000 };
        let note = format_crash_note(Some(failure), Some(far)).unwrap();
        assert!(note.contains("(os error 487)"), "{note}");
        assert!(!note.contains("the commit limit"), "{note}");
        assert!(!note.contains(ADVICE), "{note}");
    }

    #[test]
    fn with_no_refusal_the_crash_note_needs_commit_near_its_limit() {
        let near = SystemCommitMib { committed_mib: 31_000, limit_mib: 32_000 };
        let far = SystemCommitMib { committed_mib: 1_000, limit_mib: 32_000 };
        let note = format_crash_note(None, Some(near)).expect("near the limit is said");
        assert!(note.contains("near its limit"), "{note}");
        assert!(note.contains("System commit: 31000 MiB of 32000 MiB in use.\n"), "{note}");
        assert!(note.contains(ADVICE), "{note}");
        assert_eq!(format_crash_note(None, Some(far)), None);
        assert_eq!(format_crash_note(None, None), None);
    }
}
