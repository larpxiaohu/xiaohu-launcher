//! Title heaps whose pages are committed when they are first touched
//! (`XIAOHU_TITLE_HEAPS_ON_TOUCH`, off by default).
//!
//! Committed memory counts against Windows' limit (RAM plus page file)
//! whether a byte of it was ever used or not. Two kinds of the title's
//! memory are committed and, for a large part, never touched by the
//! processor:
//!
//! - **The write-combined heap's allocations** (level 1). It is a reservation
//!   already, and an allocation's pages are committed as the title's
//!   allocator hands it out (`crate::wcdemand`). But most of what it hands
//!   out are render targets and buffers only the GPU writes, and those live
//!   in the card's memory here: their title memory stays as it came.
//! - **The coherent heaps** (level 2, with the first): the title reserves and
//!   commits each with one call, at the console's size.
//!
//! Here such memory is cut in chunks of 64 KiB ([`CHUNK`]) and a chunk is
//! *waiting* until something touches it. Whoever touches it from user mode
//! faults; the handler ([`install`]) commits the chunk and has the
//! instruction run again. The kernel does not fault into a handler, its
//! call fails: so a range the kernel is about to read or write for us is
//! committed first ([`ensure`]; `crate::watch`'s announcements of writes,
//! `crate::host`'s reads through the kernel). `crate::safecopy`'s handler
//! may see a fault of its own copy before this one does and ends the copy;
//! the copy then asks [`ensure`] and is made again.
//!
//! What a page holds does not change: a page committed late reads as zeros,
//! as one committed early that nobody wrote.
//!
//! What does change: at the commit limit a chunk can be refused when it is
//! touched, where before the whole heap was refused at the start. The
//! handler waits up to about 2 s for memory ([`patiently`]); after that the
//! fault goes on: in the write-combined heap to `crate::wcdemand`'s handler,
//! which tries the one page, else to the crash report, with the refusal
//! recorded.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::atomic::Ordering::Relaxed;

/// What is committed at once, and followed by one bit.
pub(crate) const CHUNK: usize = 64 << 10;
/// An allocation of the write-combined heap below this is committed whole
/// when it is handed out, as without this module: small buffers are written
/// by the processor more often than not, and hold little.
const SMALLEST: usize = 128 << 10;
/// A coherent heap below this stays the title's own commit.
const SMALLEST_HEAP: usize = 64 << 20;
/// Chunks a touch of a coherent heap commits at once (256 KiB): the title's
/// allocators there fill it from one end, so the neighbours are next.
const HEAP_RUN: usize = 4;

/// One heap: its range, the protection its pages are committed with, and a
/// bit a chunk, set while the chunk waits for its first touch.
struct Heap {
    base: usize,
    end: usize,
    protect: u32,
    /// Chunks committed at one touch, those of a group of so many that wait.
    run: usize,
    waiting: Box<[AtomicU64]>,
}

/// How a touch of a chunk ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Touch {
    /// The chunk was not waiting: committed already, or not ours to commit.
    NotWaiting,
    Committed,
    /// The host refused the pages, with this error.
    Refused(i32),
}

impl Heap {
    fn new(base: usize, len: usize, protect: u32, run: usize) -> Option<Self> {
        if !base.is_multiple_of(CHUNK) || len < CHUNK {
            return None;
        }
        let chunks = len / CHUNK;
        Some(Self {
            base,
            end: base.checked_add(chunks * CHUNK)?,
            protect,
            run: run.max(1),
            waiting: (0..chunks.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
        })
    }

    fn chunks(&self) -> usize {
        (self.end - self.base) / CHUNK
    }

    fn holds(&self, at: usize) -> bool {
        self.base <= at && at < self.end
    }

    fn is_waiting(&self, chunk: usize) -> bool {
        // Acquire: pairs with the Release in `settle`, after the pages were
        // committed.
        self.waiting[chunk / 64].load(Ordering::Acquire) & (1 << (chunk % 64)) != 0
    }

    /// The chunks of `[from, to)`, whole ones, wait for their first touch
    /// from now on. How many did not before.
    fn wait_for(&self, from: usize, to: usize) -> u64 {
        let mut fresh = 0;
        for chunk in (from - self.base) / CHUNK..(to - self.base) / CHUNK {
            let bit = 1u64 << (chunk % 64);
            fresh += u64::from(self.waiting[chunk / 64].fetch_or(bit, Ordering::AcqRel) & bit == 0);
        }
        fresh
    }

    /// Chunks `[from, to)` wait no longer. How many did.
    fn settle(&self, from: usize, to: usize) -> u64 {
        let mut were = 0;
        for chunk in from..to {
            let bit = 1u64 << (chunk % 64);
            were += u64::from(self.waiting[chunk / 64].fetch_and(!bit, Ordering::AcqRel) & bit != 0);
        }
        were
    }

    /// A touch of `chunk`: if it waits, it and those of its group that wait
    /// beside it are committed (`commit`, a first byte and a length), then
    /// wait no longer. Two threads may commit the same chunk: committing a
    /// committed page leaves its bytes as they are and gives it the heap's
    /// protection, which nothing changes there (the guards of `crate::watch`
    /// are for views).
    fn touch(&self, chunk: usize, mut commit: impl FnMut(usize, usize) -> Result<(), i32>) -> Touch {
        if !self.is_waiting(chunk) {
            return Touch::NotWaiting;
        }
        let first = chunk - chunk % self.run;
        let last = (first + self.run).min(self.chunks());
        let (mut from, mut to) = (chunk, chunk + 1);
        while from > first && self.is_waiting(from - 1) {
            from -= 1;
        }
        while to < last && self.is_waiting(to) {
            to += 1;
        }
        let address = |chunk: usize| self.base + chunk * CHUNK;
        let mut done = commit(address(from), (to - from) * CHUNK);
        if done.is_err() && to - from > 1 {
            // At the limit the one chunk may still fit.
            (from, to) = (chunk, chunk + 1);
            done = commit(address(chunk), CHUNK);
        }
        match done {
            Ok(()) => {
                let were = self.settle(from, to);
                COUNTS[WAITING].fetch_sub(were, Relaxed);
                Touch::Committed
            }
            Err(code) => Touch::Refused(code),
        }
    }

    /// Commits what waits of `[at, end)`, which lies in the heap, up to the
    /// first chunk the host refuses (each refusal is a wait: the rest is not
    /// asked for). Whether anything was committed, and the refused chunk's
    /// first byte with the error.
    fn ensure(
        &self,
        at: usize,
        end: usize,
        mut commit: impl FnMut(usize, usize) -> Result<(), i32>,
    ) -> (bool, Option<(usize, i32)>) {
        let last = (end - self.base).div_ceil(CHUNK).min(self.chunks());
        let mut chunk = (at - self.base) / CHUNK;
        let mut any = false;
        while chunk < last {
            // The bits of this word from `chunk` on; none set: the next word.
            let word = self.waiting[chunk / 64].load(Ordering::Acquire) >> (chunk % 64);
            if word == 0 {
                chunk = (chunk / 64 + 1) * 64;
                continue;
            }
            chunk += word.trailing_zeros() as usize;
            if chunk >= last {
                break;
            }
            match self.touch(chunk, &mut commit) {
                Touch::Committed => any = true,
                Touch::NotWaiting => {}
                Touch::Refused(code) => return (any, Some((self.base + chunk * CHUNK, code))),
            }
            chunk += 1;
        }
        (any, None)
    }
}

/// The heaps, in the order they were reserved: the title makes one
/// write-combined heap and three coherent ones of [`SMALLEST_HEAP`] or more,
/// and keeps them for the run.
static HEAPS: [OnceLock<Heap>; 8] = [const { OnceLock::new() }; 8];
/// The lowest first byte and the highest end of them; `[MAX, 0]` while there
/// is none, so that a question about any address ends at one comparison.
static SPAN: [AtomicUsize; 2] = [AtomicUsize::new(usize::MAX), AtomicUsize::new(0)];

/// Chunks under this module since the start (an address counts again when it
/// is handed out again), chunks waiting now, faults that committed, ranges
/// committed ahead of the kernel or of a copy made again, nanoseconds in the
/// commits, refusals, and the nanoseconds of the longest commit.
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const TAKEN: usize = 0;
const WAITING: usize = 1;
const FAULTS: usize = 2;
const AHEAD: usize = 3;
const COMMIT_NS: usize = 4;
const REFUSED: usize = 5;
const LONGEST_NS: usize = 6;

/// `XIAOHU_TITLE_HEAPS_ON_TOUCH`: 0 off, 1 the write-combined heap's
/// allocations, 2 the coherent heaps too.
fn parse_level(value: Option<&str>) -> Result<u8, String> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(0);
    };
    match raw.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(0),
        "1" | "on" | "true" | "yes" => Ok(1),
        "2" => Ok(2),
        _ => Err(raw.to_owned()),
    }
}

/// The switch, read once and said once.
fn level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        let said = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let raw = said("XIAOHU_TITLE_HEAPS_ON_TOUCH").or_else(|| said("VICTORY_TITLE_HEAPS_ON_TOUCH"));
        let level = parse_level(raw.as_deref()).unwrap_or_else(|bad| {
            tracing::warn!(value = %bad, "title heaps: XIAOHU_TITLE_HEAPS_ON_TOUCH takes 0, 1 or 2; off");
            0
        });
        tracing::info!(
            level,
            "title heaps: memory committed when it is first touched (XIAOHU_TITLE_HEAPS_ON_TOUCH: 0 off, 1 the \
             write-combined heap's allocations, 2 the coherent heaps too)"
        );
        level
    })
}

fn heap_of(at: usize) -> Option<&'static Heap> {
    if at < SPAN[0].load(Relaxed) || at >= SPAN[1].load(Relaxed) {
        return None;
    }
    HEAPS.iter().map_while(OnceLock::get).find(|h| h.holds(at))
}

/// Takes `heap` in; false if there is no place left (nothing waits then).
fn add(heap: Heap) -> bool {
    let (base, end) = (heap.base, heap.end);
    let mut heap = heap;
    for place in &HEAPS {
        match place.set(heap) {
            Ok(()) => {
                SPAN[0].fetch_min(base, Ordering::AcqRel);
                SPAN[1].fetch_max(end, Ordering::AcqRel);
                install();
                return true;
            }
            Err(back) => heap = back,
        }
    }
    false
}

/// The write-combined heap was reserved at `[base, base + len)`, its pages to
/// be committed with `protect` (`crate::wcdemand::reserved`). Nothing in it
/// waits until an allocation is handed out ([`allocated`]).
pub(crate) fn wc_heap(base: usize, len: usize, protect: u32) {
    if level() >= 1
        && let Some(heap) = Heap::new(base, len, protect, 1)
    {
        add(heap);
    }
}

/// Of an allocation `[at, at + len)` the whole chunks, `None` when it is too
/// small to be worth it.
fn whole_chunks(at: usize, len: usize) -> Option<(usize, usize)> {
    if len < SMALLEST {
        return None;
    }
    let from = at.checked_next_multiple_of(CHUNK)?;
    let to = at.checked_add(len)? / CHUNK * CHUNK;
    (from < to).then_some((from, to))
}

/// The write-combined heap's allocator handed out `[at, at + len)`: the part
/// of it that waits for its first touch now, which the caller does not
/// commit. `None` when all of it is the caller's to commit.
pub(crate) fn allocated(at: usize, len: usize) -> Option<(usize, usize)> {
    let heap = heap_of(at)?;
    let (from, to) = whole_chunks(at, len).filter(|&(_, to)| to <= heap.end)?;
    let fresh = heap.wait_for(from, to);
    COUNTS[TAKEN].fetch_add(((to - from) / CHUNK) as u64, Relaxed);
    COUNTS[WAITING].fetch_add(fresh, Relaxed);
    Some((from, to))
}

/// The allocation `[at, at + len)` is about to be freed and its pages given
/// back: nothing of it waits any longer.
pub(crate) fn freed(at: usize, len: usize) {
    if let Some(heap) = heap_of(at)
        && let Some((from, to)) = whole_chunks(at, len).filter(|&(_, to)| to <= heap.end)
    {
        let were = heap.settle((from - heap.base) / CHUNK, (to - heap.base) / CHUNK);
        COUNTS[WAITING].fetch_sub(were, Relaxed);
    }
}

/// Whether a reservation with these arguments of `XMemVirtualAlloc` is one of
/// the title's coherent heaps and is to be made without its commit. The
/// caller then tells [`reserved`].
pub fn on_demand(kind: u32, flags: u64, protect: u32, len: usize) -> bool {
    len >= SMALLEST_HEAP && crate::regions::is_coherent_heap(kind, flags, protect) && level() >= 2
}

/// A coherent heap was reserved at `[base, base + len)` and not committed:
/// all of it waits. False when it could not be taken in: the caller commits
/// it then.
#[must_use]
pub fn reserved(base: usize, len: usize, protect: u32) -> bool {
    // (A tail shorter than a chunk would never be committed.)
    let Some(heap) = Heap::new(base, len, protect, HEAP_RUN).filter(|h| h.end == base + len) else {
        return false;
    };
    let chunks = heap.wait_for(heap.base, heap.end);
    if !add(heap) {
        return false;
    }
    COUNTS[TAKEN].fetch_add(chunks, Relaxed);
    COUNTS[WAITING].fetch_add(chunks, Relaxed);
    true
}

/// Commits `[at, at + len)`, title memory of one of these heaps, with its
/// protection; the host's error if it refused.
fn commit(protect: u32, at: usize, len: usize) -> Result<(), i32> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, VirtualAlloc};
    let started = std::time::Instant::now();
    // SAFETY: whole pages of a reservation of the title's that this module
    // follows; committing a committed page leaves it as it is.
    let done = unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, protect) };
    // Read before anything else can set the thread's last error. A plain
    // code: this may run in the vectored handler.
    let code = done.is_null().then(|| std::io::Error::last_os_error().raw_os_error().unwrap_or(0));
    let ns = started.elapsed().as_nanos() as u64;
    COUNTS[COMMIT_NS].fetch_add(ns, Relaxed);
    COUNTS[LONGEST_NS].fetch_max(ns, Relaxed);
    code.map_or(Ok(()), Err)
}

/// Looks at the commit limit before a refusal stands: some that give up the
/// processor, then some of 10 ms, in which Windows can grow the page file or
/// another thread give memory back. Few ahead of a call that can fail; many
/// for a touch, where the refusal ends the game and a stutter does not.
const YIELDS: u32 = 3;
const SLEEPS_AHEAD: u32 = 10;
const SLEEPS_TOUCH: u32 = 200;

/// [`commit`], asked again up to `sleeps` times 10 ms while the host refuses
/// at its commit limit. A group of chunks is asked for once only: the one
/// chunk is asked for after it ([`Heap::touch`]).
fn patiently(protect: u32, at: usize, len: usize, sleeps: u32) -> Result<(), i32> {
    let mut result = commit(protect, at, len);
    if len > CHUNK {
        return result;
    }
    for look in 0..YIELDS + sleeps {
        match result {
            Err(code) if xiaohu_core::commit::is_commitment_limit_code(Some(code)) => {}
            _ => break,
        }
        if look < YIELDS {
            std::thread::yield_now();
        } else {
            // SAFETY: takes a plain duration; no lock and no allocation, as
            // the vectored handler needs.
            unsafe { windows_sys::Win32::System::Threading::Sleep(10) };
        }
        result = commit(protect, at, len);
    }
    result
}

/// A chunk the host refused: counted, and kept for the crash report.
fn note_refused(at: usize, code: i32) {
    COUNTS[REFUSED].fetch_add(1, Relaxed);
    xiaohu_core::commit::record_failure(xiaohu_core::commit::Subsystem::TitleHeapFault, at, CHUNK, code);
}

/// Commits what still waits of `[at, at + len)`: before the kernel reads or
/// writes the range for the layer or for the title, and after a copy of ours
/// that a fault ended. Whether anything was committed. One comparison where
/// the switch is off or the range lies elsewhere.
pub fn ensure(at: usize, len: usize) -> bool {
    let end = at.saturating_add(len);
    if len == 0 || end <= SPAN[0].load(Relaxed) || at >= SPAN[1].load(Relaxed) {
        return false;
    }
    let mut any = false;
    for heap in HEAPS.iter().map_while(OnceLock::get) {
        let (from, to) = (at.max(heap.base), end.min(heap.end));
        if from < to {
            let (some, refused) = heap.ensure(from, to, |at, len| patiently(heap.protect, at, len, SLEEPS_AHEAD));
            any |= some;
            if let Some((at, code)) = refused {
                note_refused(at, code);
                break;
            }
        }
    }
    if any {
        COUNTS[AHEAD].fetch_add(1, Relaxed);
    }
    any
}

/// After a copy of ours that a fault in `[at, at + len)` ended: commits what
/// still waits there. Whether the copy is to be made again, which is also so
/// where nothing waits any longer: another thread's touch may have committed
/// the chunk between the fault and this question. False for memory outside
/// these heaps.
pub(crate) fn make_again(at: usize, len: usize) -> bool {
    let end = at.saturating_add(len);
    if len == 0 || end <= SPAN[0].load(Relaxed) || at >= SPAN[1].load(Relaxed) {
        return false;
    }
    ensure(at, len);
    HEAPS.iter().map_while(OnceLock::get).any(|h| at < h.end && h.base < end)
}

/// Whether the page at `at` can be read, or written with `write`, now.
fn usable(at: usize, write: bool) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: asks about our own address space into a value on this stack.
    let known = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
    let access = info.Protect & 0xff;
    known
        && info.State == MEM_COMMIT
        && info.Protect & PAGE_GUARD == 0
        && (access == PAGE_READWRITE || (!write && access == PAGE_READONLY))
}

/// Installs the handler that commits a chunk at its first touch, once.
/// Registered after `crate::wcdemand`'s and so asked before it: what that one
/// takes for an access outside an allocation is a first touch here. The title
/// reserves a coherent heap before the write-combined one, so that handler is
/// installed from here: asked first, it would commit the one page touched and
/// leave the chunk waiting, a fault for each of its 16 pages.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn touched(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // 0 a read, 1 a write (8 would be an attempt to run it).
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        if what > 1 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let Some(heap) = heap_of(at) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        // No lock is taken and nothing is allocated from here on.
        match heap.touch((at - heap.base) / CHUNK, |at, len| patiently(heap.protect, at, len, SLEEPS_TOUCH)) {
            Touch::Committed => {
                COUNTS[FAULTS].fetch_add(1, Relaxed);
                EXCEPTION_CONTINUE_EXECUTION
            }
            // Another thread committed it since this one faulted: run again.
            // Anything else here is another handler's.
            Touch::NotWaiting if usable(at, what == 1) => EXCEPTION_CONTINUE_EXECUTION,
            Touch::NotWaiting => EXCEPTION_CONTINUE_SEARCH,
            Touch::Refused(code) => {
                note_refused(at, code);
                EXCEPTION_CONTINUE_SEARCH
            }
        }
    }
    crate::wcdemand::install();
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a handler that reads the record it is given and commits memory
    // of reservations this module follows.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(touched));
    });
}

/// For the once-a-minute lines; `None` while no heap is followed.
pub(crate) fn line() -> Option<String> {
    HEAPS[0].get()?;
    let n = |i: usize| COUNTS[i].load(Relaxed);
    Some(text(std::array::from_fn(n)))
}

fn text(counts: [u64; 7]) -> String {
    let mb = |chunks: u64| (chunks * CHUNK as u64) >> 20;
    format!(
        "  title heaps committed when touched (XIAOHU_TITLE_HEAPS_ON_TOUCH): {} MB never touched and not committed now; \
         {} MB handed out or reserved so since the start, {} faults, {} ranges committed ahead, {:.1} ms in commits \
         (longest {:.2} ms), {} refused",
        mb(counts[WAITING]),
        mb(counts[TAKEN]),
        counts[FAULTS],
        counts[AHEAD],
        counts[COMMIT_NS] as f64 / 1e6,
        counts[LONGEST_NS] as f64 / 1e6,
        counts[REFUSED],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: usize = 0x1_0000_0000;

    fn heap(chunks: usize, run: usize) -> Heap {
        Heap::new(BASE, chunks * CHUNK, 4, run).expect("a heap on a chunk's border")
    }

    #[test]
    fn the_switch_takes_three_levels_and_nothing_else() {
        for off in [None, Some(""), Some(" "), Some("0"), Some("off"), Some("No")] {
            assert_eq!(parse_level(off), Ok(0), "{off:?}");
        }
        assert_eq!(parse_level(Some("1")), Ok(1));
        assert_eq!(parse_level(Some("ON")), Ok(1));
        assert_eq!(parse_level(Some(" 2 ")), Ok(2));
        assert!(parse_level(Some("3")).is_err());
        assert!(parse_level(Some("all")).is_err());
    }

    #[test]
    fn only_the_whole_chunks_of_a_large_allocation_wait() {
        // Under the least size: all of it is committed at once.
        assert_eq!(whole_chunks(BASE, SMALLEST - 1), None);
        // On a chunk's border: the tail is the caller's.
        assert_eq!(whole_chunks(BASE, 2 * CHUNK + 5), Some((BASE, BASE + 2 * CHUNK)));
        // Off it: head and tail are. A neighbour's bytes in the first chunk
        // are never among what waits.
        assert_eq!(whole_chunks(BASE + 0x10, 3 * CHUNK), Some((BASE + CHUNK, BASE + 3 * CHUNK)));
        assert_eq!(whole_chunks(usize::MAX - CHUNK, 4 * CHUNK), None);
    }

    #[test]
    fn a_touch_commits_the_chunk_once_and_a_free_ends_the_waiting() {
        let h = heap(130, 1);
        assert_eq!(h.wait_for(BASE + 63 * CHUNK, BASE + 66 * CHUNK), 3);
        // Handed out again without a free: not counted twice.
        assert_eq!(h.wait_for(BASE + 63 * CHUNK, BASE + 66 * CHUNK), 0);
        let mut asked = Vec::new();
        assert_eq!(h.touch(62, |_, _| panic!("not waiting")), Touch::NotWaiting);
        let first = h.touch(64, |at, len| {
            asked.push((at, len));
            Ok(())
        });
        assert_eq!(first, Touch::Committed);
        assert_eq!(asked, [(BASE + 64 * CHUNK, CHUNK)]);
        assert_eq!(h.touch(64, |_, _| panic!("committed already")), Touch::NotWaiting);
        assert!(h.is_waiting(63) && h.is_waiting(65));
        assert_eq!(h.settle(63, 66), 2, "the touched one waited no longer");
        assert!((0..130).all(|c| !h.is_waiting(c)));
    }

    #[test]
    fn a_heaps_touch_takes_its_waiting_neighbours_of_the_group() {
        let h = heap(10, 4);
        h.wait_for(BASE, h.end);
        let mut asked = Vec::new();
        let mut commit = |at: usize, len: usize| {
            asked.push(((at - BASE) / CHUNK, len / CHUNK));
            Ok(())
        };
        assert_eq!(h.touch(5, &mut commit), Touch::Committed);
        // The last group is short.
        assert_eq!(h.touch(9, &mut commit), Touch::Committed);
        assert_eq!(asked, [(4, 4), (8, 2)]);
        // A refused group is tried for the one chunk.
        let mut tries = Vec::new();
        let done = h.touch(2, |at, len| {
            tries.push(((at - BASE) / CHUNK, len / CHUNK));
            if len > CHUNK { Err(1455) } else { Ok(()) }
        });
        assert_eq!(done, Touch::Committed);
        assert_eq!(tries, [(0, 4), (2, 1)]);
        assert_eq!((0..10).filter(|&c| h.is_waiting(c)).collect::<Vec<_>>(), [0, 1, 3]);
        assert_eq!(h.touch(0, |_, _| Err(1455)), Touch::Refused(1455));
        assert!(h.is_waiting(0), "a refused chunk still waits");
    }

    #[test]
    fn a_range_is_committed_ahead_only_where_it_waits() {
        let h = heap(300, 1);
        h.wait_for(BASE + 10 * CHUNK, BASE + 12 * CHUNK);
        h.wait_for(BASE + 200 * CHUNK, BASE + 201 * CHUNK);
        let mut asked = Vec::new();
        // Ends inside chunk 10: chunk 11 is not touched.
        let done = h.ensure(BASE + 5, BASE + 10 * CHUNK + 1, |at, _| {
            asked.push((at - BASE) / CHUNK);
            Ok(())
        });
        assert_eq!(done, (true, None));
        assert_eq!(asked, [10]);
        let done = h.ensure(BASE, h.end, |at, _| {
            asked.push((at - BASE) / CHUNK);
            Ok(())
        });
        assert_eq!(done, (true, None));
        assert_eq!(asked, [10, 11, 200]);
        assert_eq!(h.ensure(BASE, h.end, |_, _| panic!("nothing waits")), (false, None));
    }

    /// Each refusal is waited out: a range of many chunks asks for no more
    /// after the first.
    #[test]
    fn a_range_stops_at_the_first_refused_chunk() {
        let h = heap(300, 1);
        h.wait_for(BASE + 10 * CHUNK, BASE + 200 * CHUNK);
        let mut asked = Vec::new();
        let done = h.ensure(BASE, h.end, |at, _| {
            asked.push((at - BASE) / CHUNK);
            if asked.len() < 3 { Ok(()) } else { Err(1455) }
        });
        assert_eq!(done, (true, Some((BASE + 12 * CHUNK, 1455))));
        assert_eq!(asked, [10, 11, 12]);
        assert!(!h.is_waiting(11) && h.is_waiting(12) && h.is_waiting(199));
    }

    /// The whole way with real memory: a reservation that is not committed is
    /// written and read through plain pointers, through the kernel after
    /// [`ensure`], and by the layer's copy, whose own handler sees the fault
    /// first.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_reserved_heap_reads_as_zeros_and_keeps_what_is_written() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualQuery,
        };
        let len = 32 * CHUNK;
        // SAFETY: a reservation of our own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        assert!(reserved(base, len, PAGE_READWRITE));
        let state = |chunk: usize| {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: asks about our own reservation.
            unsafe { VirtualQuery((base + chunk * CHUNK) as *const _, &mut info, size_of_val(&info)) };
            info.State
        };
        // A write commits its group and is made.
        let at = (base + 5 * CHUNK + 100) as *mut u32;
        // SAFETY: the reservation's memory, committed by the handler.
        let read = unsafe {
            at.write_volatile(0xfeed);
            at.read_volatile()
        };
        assert_eq!(read, 0xfeed);
        assert_eq!(state(4), MEM_COMMIT);
        assert_eq!(state(8), MEM_RESERVE);
        // The layer's copy of memory nobody touched: zeros, and whole.
        let mut out = vec![0xaau8; 3 * CHUNK];
        assert!(crate::safecopy::copy_known((base + 9 * CHUNK + 7) as *const u8, out.as_mut_ptr(), out.len()));
        assert!(out.iter().all(|&b| b == 0));
        // Ahead of the kernel.
        assert_eq!(state(20), MEM_RESERVE);
        assert!(ensure(base + 20 * CHUNK + 1, 1));
        assert_eq!(state(20), MEM_COMMIT);
        assert!(!ensure(base + 20 * CHUNK, CHUNK));
        // Committed since a copy's fault, by another thread: nothing is left
        // to commit, and the copy is made again all the same.
        assert!(make_again(base + 20 * CHUNK, CHUNK));
        assert!(!make_again(out.as_ptr() as usize, 0), "nothing was to be copied");
        assert_eq!(state(24), MEM_RESERVE);
        // The process may hand these addresses to another test: nothing of
        // them waits any longer.
        heap_of(base).expect("taken in").settle(0, 32);
        // SAFETY: nothing uses the range after this.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The title reserves a coherent heap first and the write-combined heap
    /// after it: a touch in the second still commits its whole chunk, not the
    /// one page `crate::wcdemand`'s handler commits.
    #[test]
    fn a_write_combined_chunk_is_committed_whole_after_a_coherent_heap_came_first() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualQuery,
        };
        let len = 4 * CHUNK;
        // SAFETY: a reservation of our own.
        let reserve = || (unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_READWRITE) }) as usize;
        let (coherent, wc) = (reserve(), reserve());
        assert!(coherent != 0 && wc != 0);
        assert!(reserved(coherent, len, PAGE_READWRITE));
        crate::wcdemand::reserved(wc, len, PAGE_READWRITE);
        assert!(add(Heap::new(wc, len, PAGE_READWRITE, 1).expect("on a chunk's border")));
        assert_eq!(allocated(wc, 2 * CHUNK), Some((wc, wc + 2 * CHUNK)));
        // SAFETY: the reservation's memory, committed by the handler.
        unsafe { ((wc + 0x3000) as *mut u32).write_volatile(7) };
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: asks about our own reservation.
        unsafe { VirtualQuery(wc as *const _, &mut info, size_of_val(&info)) };
        assert_eq!((info.State, info.RegionSize), (MEM_COMMIT, CHUNK));
        let heap = heap_of(wc).expect("taken in");
        assert!(!heap.is_waiting(0) && heap.is_waiting(1));
        // The addresses may be another test's next.
        crate::wcdemand::forget_for_test();
        heap.settle(0, 4);
        heap_of(coherent).expect("taken in").settle(0, 4);
        // SAFETY: nothing uses the ranges after this.
        unsafe {
            VirtualFree(wc as *mut _, 0, MEM_RELEASE);
            VirtualFree(coherent as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn the_line_tells_what_was_saved() {
        let line = text([800, 640, 12, 3, 2_500_000, 0, 750_000]);
        assert!(line.contains("40 MB never touched and not committed now; 50 MB handed out"), "{line}");
        assert!(line.contains("12 faults, 3 ranges committed ahead, 2.5 ms in commits (longest 0.75 ms), 0 refused"), "{line}");
    }
}
