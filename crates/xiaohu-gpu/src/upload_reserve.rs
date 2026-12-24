//! Upload memory kept from the start of the run for bytes that find none.
//!
//! The title announces bytes once, and the lists it submits next read them. If
//! the system refuses upload memory, the bytes are owed (`crate::heapfeed`,
//! `crate::shadow`, `crate::pieces`). A submission that goes to the card
//! without them has its shaders read what lay there before: batch records whose
//! view numbers name any view of the heap, triangle numbers of another mesh.
//! That can hang the card, where waiting only makes a frame longer.
//!
//! So what is still owed once a submission's other copies are on the copy queue
//! goes through this buffer: it is filled, its copies are sent, the copy queue
//! is waited for, and it is filled again, until nothing is left. Any number of
//! bytes goes through it, no memory is asked for, and only the copy queue is
//! waited for, not the card's other work.
//!
//! Which bytes: those owed when the submission took its copies ("due"). What
//! another thread fails to send after that is left to the next submission: a
//! copy of the same bytes queued before it may be waiting for that one, and
//! would put older bytes over newer ones.
//!
//! With memory to spare nothing is ever due, and the buffer lies unused.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::CopyUp;

/// Bytes of the reserve.
const RESERVE: u64 = 8 << 20;

struct Reserve {
    buffer: ID3D12Resource,
    data: *mut u8,
}
// SAFETY: D3D12 objects are free-threaded; the mapping is written only by the
// holder of [`KEPT`].
unsafe impl Send for Reserve {}

static KEPT: Mutex<Option<Reserve>> = Mutex::new(None);
/// Whether [`KEPT`] holds the reserve; once true, true for the run.
static READY: AtomicBool = AtomicBool::new(false);

/// Whether owed bytes can go through the reserve (`XIAOHU_UPLOAD_RESERVE`, and
/// it is made).
#[inline]
pub(crate) fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Makes the reserve with `make` (bytes) if there is none: at the first
/// submission, or as soon after it as the system gives the memory. Never in the
/// unit tests: their submissions go to devices that make nothing and count each
/// call they do not know, and one test's buffer would serve the next one's device.
#[inline]
pub(crate) fn keep(make: impl FnOnce(u64) -> Option<(ID3D12Resource, *mut u8)>) {
    if !cfg!(test) && !is_ready() &&crate::perf_flags::upload_reserve() {
        keep_slow(make);
    }
}

#[cold]
fn keep_slow(make: impl FnOnce(u64) -> Option<(ID3D12Resource, *mut u8)>) {
    static ASKING: crate::texevents::Asking = crate::texevents::Asking::new();
    let now = crate::host::now_ms();
    if !ASKING.due(now) {
        return;
    }
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if kept.is_some() {
        return;
    }
    match make(RESERVE) {
        Some((buffer, data)) => {
            *kept = Some(Reserve { buffer, data });
            READY.store(true, Ordering::Release);
        }
        None => ASKING.refused(now),
    }
}

/// Room in the reserve for some bytes.
pub(crate) struct Room {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) data: *mut u8,
    /// At least 1, at most what was asked for.
    pub(crate) len: usize,
}

/// The reserve while owed bytes go through it, one filling after the other.
pub(crate) struct Rounds<'a> {
    buffer: ID3D12Resource,
    data: *mut u8,
    len: u64,
    used: u64,
    copies: Vec<CopyUp>,
    /// Sends the copies and returns once the card has made them.
    send: &'a mut dyn FnMut(Vec<CopyUp>),
    bytes: u64,
    rounds: u64,
}

impl<'a> Rounds<'a> {
    pub(crate) fn new(
        buffer: ID3D12Resource,
        data: *mut u8,
        len: u64,
        send: &'a mut dyn FnMut(Vec<CopyUp>),
    ) -> Self {
        Self { buffer, data, len, used: 0, copies: Vec::new(), send, bytes: 0, rounds: 0 }
    }

    /// Room for up to `want` bytes. Where none is left the filling is sent and
    /// waited for: called with no lock held that the sending takes.
    pub(crate) fn room(&mut self, want: usize) -> Room {
        let mut offset = self.used.next_multiple_of(16);
        if offset >= self.len {
            self.flush();
            offset = 0;
        }
        let len = (want.max(1) as u64).min(self.len - offset);
        self.used = offset + len;
        Room {
            buffer: self.buffer.clone(),
            offset,
            // SAFETY: inside the mapping (`self.len` bytes).
            data: unsafe { self.data.add(offset as usize) },
            len: len as usize,
        }
    }

    /// A copy out of the last [`Rounds::room`].
    pub(crate) fn push(&mut self, copy: CopyUp) {
        self.bytes += copy.len;
        self.copies.push(copy);
    }

    pub(crate) fn flush(&mut self) {
        if !self.copies.is_empty() {
            (self.send)(std::mem::take(&mut self.copies));
            self.rounds += 1;
        }
        self.used = 0;
    }
}

/// Lets `payers` put what is due through the reserve; all of it is on the card
/// at the return. `send`: [`Rounds`]. `None` without a reserve.
pub(crate) fn pay<R>(
    send: &mut dyn FnMut(Vec<CopyUp>),
    payers: impl FnOnce(&mut Rounds<'_>) -> R,
) -> Option<R> {
    let began = std::time::Instant::now();
    let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let reserve = kept.as_ref()?;
    let mut rounds = Rounds::new(reserve.buffer.clone(), reserve.data, RESERVE, send);
    let result = payers(&mut rounds);
    rounds.flush();
    let us = began.elapsed().as_micros() as u64;
    let (bytes, rounds) = (rounds.bytes, rounds.rounds);
    let times = PAID[0].fetch_add(1, Ordering::Relaxed) + 1;
    PAID[1].fetch_add(bytes, Ordering::Relaxed);
    PAID[2].fetch_max(us, Ordering::Relaxed);
    if times.is_power_of_two() {
        tracing::warn!(
            times,
            bytes,
            rounds,
            us,
            total_mb = PAID[1].load(Ordering::Relaxed) >> 20,
            longest_us = PAID[2].load(Ordering::Relaxed),
            "upload memory refused: a submission's bytes went up through the reserve before its lists \
             (XIAOHU_UPLOAD_RESERVE)"
        );
    }
    Some(result)
}

/// Submissions that sent bytes through the reserve, those bytes, the longest
/// time (us).
static PAID: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Submissions sent while bytes were owed and there was no reserve, and the
/// last one's number.
static WITHOUT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Submission `number` goes to the card while bytes are owed.
pub(crate) fn went_without(number: u64) {
    WITHOUT[1].store(number, Ordering::Relaxed);
    let times = WITHOUT[0].fetch_add(1, Ordering::Relaxed) + 1;
    if times.is_power_of_two() {
        tracing::warn!(
            times,
            number,
            "upload memory refused: a submission goes to the card without bytes its lists may read; it can draw wrong \
             or hang the card"
        );
    }
}

/// At a device removal: whether bytes were missing on the card before it.
/// Nothing on a run that never lacked upload memory.
pub(crate) fn at_removal() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let [paid, bytes, longest_us] = PAID.each_ref().map(|n| n.load(Ordering::Relaxed));
    let [without, last_without] = WITHOUT.each_ref().map(|n| n.load(Ordering::Relaxed));
    if paid + without == 0 {
        return;
    }
    ONCE.call_once(|| {
        tracing::error!(
            without,
            last_without,
            paid,
            bytes,
            longest_us,
            "upload memory was refused before the device removal: submissions sent without bytes their lists may read \
             (the last one's number), and those whose bytes went through the reserve"
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::CopyClass;
    use crate::host::pix_test_support::mock_resource;

    /// Sends numbered bytes, in `pieces` of so many, through a reserve of
    /// `size`: the bytes, what the "card" holds after the copies, and how many
    /// bytes each filling carried.
    fn through(size: usize, pieces: &[usize]) -> (Vec<u8>, Vec<u8>, Vec<usize>) {
        let total: usize = pieces.iter().sum();
        let title: Vec<u8> = (0..total).map(|i| (i * 7 + i / 251) as u8).collect();
        let mut card = vec![0u8; total];
        let mut fillings: Vec<usize> = Vec::new();
        let mut memory = vec![0u8; size];
        let data = memory.as_mut_ptr();
        let to = mock_resource();
        let mut send = |copies: Vec<CopyUp>| {
            fillings.push(copies.iter().map(|c| c.len as usize).sum::<usize>());
            for c in copies {
                assert!(c.offset + c.len <= size as u64);
                // SAFETY: the reserve's memory, `c.len` bytes from `c.offset`.
                let up = unsafe { std::slice::from_raw_parts(data.add(c.offset as usize), c.len as usize) };
                card[c.at as usize..(c.at + c.len) as usize].copy_from_slice(up);
            }
            // The next filling writes over it: nothing sent may need it any more.
            // SAFETY: the reserve's memory, all of it.
            unsafe { std::ptr::write_bytes(data, 0xEE, size) };
        };
        let mut rounds = Rounds::new(mock_resource(), data, size as u64, &mut send);
        let mut at = 0;
        for &piece in pieces {
            let end = at + piece;
            while at < end {
                let room = rounds.room(end - at);
                assert!(room.len >= 1 && room.len <= end - at);
                // SAFETY: `room.len` bytes of the reserve.
                unsafe { std::ptr::copy_nonoverlapping(title[at..].as_ptr(), room.data, room.len) };
                rounds.push(CopyUp {
                    class: CopyClass::Heap,
                    to: to.clone(),
                    from: room.buffer,
                    offset: room.offset,
                    at: at as u64,
                    len: room.len as u64,
                });
                at += room.len;
            }
        }
        rounds.flush();
        let (bytes, count) = (rounds.bytes, rounds.rounds);
        drop(rounds);
        assert_eq!(bytes, total as u64);
        assert_eq!(count, fillings.len() as u64);
        (title, card, fillings)
    }

    #[test]
    fn any_number_of_bytes_goes_through_the_reserve() {
        // Far more than it holds, in pieces that do not fit its end.
        let (title, card, fillings) = through(256, &[92, 92, 92, 1000, 1, 5000, 3]);
        assert_eq!(card, title);
        assert!(fillings.len() > 20 && fillings.iter().all(|&n| n <= 256));
        // What fits goes in one.
        let (title, card, fillings) = through(256, &[92, 92, 16]);
        assert_eq!(card, title);
        assert_eq!(fillings, [200]);
        // Nothing owed: nothing sent, nothing waited for.
        assert!(through(256, &[]).2.is_empty());
    }
}
