// NEAT by clemthohere - https://github.com/clemthohere/NEAT-Xbox-compatibility-layer
// Copyright (C) 2026 clemthohere. GPL-3.0-or-later, with the attribution term in NOTICE.md (GPLv3 section 7b). Keep this notice.
// (The row of big buffers and the thread that carries them follow its `copies.rs`; changed here.)
//! Big buffers go to the card beside the engine's threads (`XIAOHU_NATIVE_PC_PORTER=1`; off until it is measured).
//!
//! When the engine is through with writing a buffer it seldom says which part it wrote, so all of it is copied, on the thread that unlocked it: one that
//! records the frame. NOTICE#27 counted 36 MiB in some 150 buffers a frame, 2.4 to 3.2 ms, most of it in a few big ones. Those are left to a thread
//! of ours here.
//!
//! On the console the card reads the very memory the engine wrote, so the engine leaves it as it is until the card has read it, and a copy only has to be
//! there before the card gets the next lists. Three rules keep that:
//!
//! 1. Before lists go to the card, and before a word is written that it waits for, everything that was left here so far is copied ([`everything`]).
//! 2. Before other bytes go to the same place, and before that memory goes back, what is left of it here is copied ([`nothing_in`]).
//!    So it is before the processor reads the card's copy, or asks whether it has changed ([`Space::read`], [`Space::stamp`]).
//! 3. Of two copies that share a byte the later one begins when the earlier one is over ([`Row::next`]).
//!
//! **Who waits, works.** A copy is cut into pieces ([`PIECE`]) that anybody can take: whoever has to see a copy done takes the pieces that nobody has yet, and
//! never stands while there are any. Where our thread gets no processor the work is done where it was done before, a little later.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};

use super::slow::{self, On};
use super::space::Space;
use crate::engine::parts::PORTER;

/// From so many bytes on a buffer is left to the thread: one of these takes some ten times as long as waking it.
const BIG: u64 = 256 << 10;
const PIECE: u64 = 256 << 10;

/// One buffer's bytes, at the same address for the engine and in the card's space.
struct Load {
    number: u64,
    at: u64,
    len: u64,
    space: Arc<Space>,
    /// Bytes that somebody took, and bytes that are there.
    taken: u64,
    there: u64,
}

fn share(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.0 + b.1 && b.0 < a.0 + a.1
}

/// A piece somebody copies.
struct Piece {
    number: u64,
    at: u64,
    len: u64,
    space: Arc<Space>,
}

/// What is not there yet, in the order it was left.
struct Row {
    loads: VecDeque<Load>,
    last: u64,
}

impl Row {
    fn add(&mut self, at: u64, len: u64, space: Arc<Space>) {
        self.last += 1;
        self.loads.push_back(Load { number: self.last, at, len, space, taken: 0, there: 0 });
    }

    /// A piece to copy now, of a load that `wanted` names.
    fn next(&mut self, wanted: impl Fn(&Load) -> bool) -> Option<Piece> {
        let n = (0..self.loads.len()).find(|&n| {
            let load = &self.loads[n];
            load.taken < load.len && wanted(load) && !self.loads.range(..n).any(|before| share((before.at, before.len), (load.at, load.len)))
        })?;
        let load = &mut self.loads[n];
        let len = PIECE.min(load.len - load.taken);
        let piece = Piece { number: load.number, at: load.at + load.taken, len, space: load.space.clone() };
        load.taken += len;
        Some(piece)
    }

    /// A piece is there. Whether that was the last one of its load.
    fn there(&mut self, piece: &Piece) -> bool {
        let Some(n) = self.loads.iter().position(|load| load.number == piece.number) else { return false };
        self.loads[n].there += piece.len;
        let all = self.loads[n].there == self.loads[n].len;
        if all {
            self.loads.remove(n);
        }
        all
    }
}

static ROW: Mutex<Row> = Mutex::new(Row { loads: VecDeque::new(), last: 0 });
/// A load came, or one is over.
static CHANGED: Condvar = Condvar::new();
/// How many loads there are.
static LEFT: AtomicUsize = AtomicUsize::new(0);

/// Since the start: loads and their bytes, pieces copied by the thread and by who needed them, microseconds somebody saw to it that they are there, and
/// pieces that did not get there.
static LOADS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static PIECES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static SEEN_TO: AtomicU64 = AtomicU64::new(0);
static LOST: AtomicU64 = AtomicU64::new(0);

fn row() -> MutexGuard<'static, Row> {
    ROW.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wait(row: MutexGuard<'static, Row>) -> MutexGuard<'static, Row> {
    CHANGED.wait(row).unwrap_or_else(PoisonError::into_inner)
}

/// The thread is there from now on, if it is wanted.
pub(super) fn start() -> std::io::Result<()> {
    if PORTER.wanted() {
        begin()?;
        PORTER.is_there("big buffers go to the card beside its threads");
    }
    Ok(())
}

fn begin() -> std::io::Result<()> {
    static BEGUN: Mutex<bool> = Mutex::new(false);
    let mut begun = BEGUN.lock().unwrap_or_else(PoisonError::into_inner);
    if !*begun {
        std::thread::Builder::new().name("pc-porter".into()).spawn(|| {
            crate::system::cores::prefer_slow();
            if !xiaohu_native_core::few::twelve_or_fewer() {
                // SAFETY: this thread's own.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            }
            let mut row = row();
            loop {
                row = match row.next(|_| true) {
                    Some(piece) => carries(row, piece, 0),
                    None => wait(row),
                };
            }
        })?;
        *begun = true;
    }
    Ok(())
}

/// Copies a piece, and lets the row go meanwhile. `who`: for the count.
fn carries(row_now: MutexGuard<'static, Row>, piece: Piece, who: usize) -> MutexGuard<'static, Row> {
    drop(row_now);
    // SAFETY: bytes of the engine's that stay readable until `nothing_in` was asked for them ([`takes`]).
    if let Err(why) = unsafe { piece.space.write(piece.at, piece.at as *const u8, piece.len) }
        && LOST.fetch_add(1, Relaxed) == 0
    {
        tracing::warn!(why, "PC renderer: a big buffer the card does not get (counted from here on)");
    }
    PIECES[who].fetch_add(1, Relaxed);
    let mut row = row();
    if row.there(&piece) {
        LEFT.fetch_sub(1, Release);
        CHANGED.notify_all();
    }
    row
}

/// These bytes of the engine's memory are left to the thread. `false`: they are not, and the caller copies them.
///
/// # Safety
/// The bytes stay readable until [`nothing_in`] was asked for them, and nobody writes there before the card has read them, or says so with another copy.
pub(super) unsafe fn takes(space: &Arc<Space>, at: u64, len: u64) -> bool {
    if len < BIG || !PORTER.is_in_place() || !PORTER.works() {
        return false;
    }
    leaves(space, at, len);
    true
}

fn leaves(space: &Arc<Space>, at: u64, len: u64) {
    let mut row = row();
    row.add(at, len, space.clone());
    LEFT.fetch_add(1, Release);
    drop(row);
    LOADS.fetch_add(1, Relaxed);
    BYTES.fetch_add(len, Relaxed);
    CHANGED.notify_all();
}

/// Everything that was left here by now is on the card when this is over.
pub(super) fn everything() {
    if LEFT.load(Acquire) != 0 {
        let row = row();
        let last = row.last;
        until_gone(row, |load| load.number <= last);
    }
}

/// Nothing of these bytes is left here when this is over, and nobody reads them any more.
pub(super) fn nothing_in(at: u64, len: u64) {
    if LEFT.load(Acquire) != 0 && len != 0 {
        until_gone(row(), |load| share((load.at, load.len), (at, len)));
    }
}

fn until_gone(mut row: MutexGuard<'static, Row>, these: impl Fn(&Load) -> bool) {
    let mut since = None;
    while row.loads.iter().any(&these) {
        since.get_or_insert_with(Instant::now);
        // (One of these may have to wait for an earlier one that is not: that one first.)
        row = match row.next(&these).or_else(|| row.next(|_| true)) {
            Some(piece) => carries(row, piece, 1),
            None => wait(row),
        };
    }
    drop(row);
    if let Some(since) = since {
        SEEN_TO.fetch_add(since.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Buffers, since.elapsed());
    }
}

pub(super) fn line() -> String {
    let n = |v: &AtomicU64| v.load(Relaxed);
    if !PORTER.is_in_place() {
        return "big ones copied by who unlocks them".into();
    }
    format!(
        "{} big ones left to a thread ({} MiB, {} pieces by it and {} by who needed them, {} lost), {:.1} ms seen to",
        n(&LOADS),
        n(&BYTES) >> 20,
        n(&PIECES[0]),
        n(&PIECES[1]),
        n(&LOST),
        n(&SEEN_TO) as f64 / 1000.0
    )
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::Gpu;
    use super::*;

    /// A row with loads, each given as where and how long (in pieces), and what is taken out of it.
    fn numbers(row: &mut Row, wanted: impl Fn(&Load) -> bool + Copy) -> Vec<(u64, u64)> {
        std::iter::from_fn(|| row.next(wanted)).map(|piece| (piece.number, piece.at / PIECE)).collect()
    }

    #[test]
    fn a_later_copy_of_the_same_bytes_comes_later() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let mut row = Row { loads: VecDeque::new(), last: 0 };
        for (at, len) in [(10, 2), (20, 1), (11, 3), (30, 1)] {
            row.add(at * PIECE, len * PIECE, space.clone());
        }
        let first = row.next(|_| true).unwrap();
        assert_eq!((first.number, first.at / PIECE), (1, 10));
        // The third shares a piece with the first: it waits, and the others do not.
        assert_eq!(numbers(&mut row, |_| true), [(1, 11), (2, 20), (4, 30)]);
        assert!(!row.there(&first));
        assert!(numbers(&mut row, |_| true).is_empty());
        assert!(row.there(&Piece { number: 1, at: 11 * PIECE, len: PIECE, space: space.clone() }), "all of the first");
        assert!(numbers(&mut row, |load| load.number == 4).is_empty());
        assert_eq!(numbers(&mut row, |_| true), [(3, 11), (3, 12), (3, 13)]);
        assert_eq!(row.loads.len(), 3);
    }

    /// With the thread and with whoever needs the bytes, both at once: they are there when they are asked for, the last ones written, and the memory they
    /// come from may go.
    #[test]
    fn what_is_asked_for_is_there_and_its_memory_may_go() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let Some(gpu) = Gpu::get() else { return };
        const AT: usize = 0x9_5800_0000;
        const BYTES: usize = 3 << 20;
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let memory = || {
            // SAFETY: memory of the test's own, at a place nobody has.
            let at = unsafe { VirtualAlloc(Some(AT as *const _), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
            assert_eq!(at, AT, "the place is free");
        };
        let put = |place: usize, word: u32| {
            // SAFETY: inside that memory, while it is there.
            unsafe { ((AT + place) as *mut u32).write(word) }
        };
        memory();
        space.hold(AT as u64, BYTES as u64).expect("memory of the card's");
        begin().unwrap();
        for n in 1..=60u32 {
            for place in [0, BYTES / 2, BYTES - 4] {
                put(place, n);
            }
            leaves(&space, AT as u64, BYTES as u64);
            // The same bytes again, before anybody asked for the first copy.
            leaves(&space, (AT + BYTES / 2) as u64, BIG);
            if n % 2 == 0 { everything() } else { nothing_in(AT as u64, BYTES as u64) }
            assert_eq!([0, BYTES / 2, BYTES - 4].map(|place| gpu.word_at(&space, (AT + place) as u64)), [n; 3]);
        }
        leaves(&space, AT as u64, BYTES as u64);
        nothing_in((AT + BYTES - 1) as u64, 1);
        // SAFETY: nobody reads it any more.
        unsafe { VirtualFree(AT as *mut _, BYTES, MEM_DECOMMIT).expect("the pages go") };
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(LOST.load(Relaxed), 0);
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn neighbours_do_not_share() {
        assert!(share((10, 5), (14, 1)) && share((14, 1), (10, 5)) && share((0, 9), (3, 1)));
        assert!(!share((10, 5), (15, 5)) && !share((15, 5), (10, 5)));
    }
}
