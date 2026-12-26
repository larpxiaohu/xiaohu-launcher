//! Host copies of title buffers (decision 0007, step 3 and "Copies of title
//! memory"). Title buffers are title memory, which the host GPU cannot
//! read, so a buffer a draw uses gets a persistent host buffer of its size
//! on first use (system memory shaders may also write), and the ranges each
//! submission reads (vertex, index and constant data, buffer views) are
//! brought up to date from title memory before it runs: the 64 KiB pages
//! the title wrote since they were last copied ([`crate::watch`]: write
//! watching, or read-only guards on physical-page views), all of it where
//! neither works. A title GPU address inside the buffer is the same offset
//! in its copy. Ranges shaders write go back to title memory after the
//! submission ([`Shadow::gpu_writes`]).
//!
//! Root views of the engine's size are taken exactly that far, whole
//! (`crate::rootsize`, `Shadow::take_exact`).
//! The rules about ranges shaders write are the same there.
//!
//! The copy-back of what shaders wrote runs on a thread of its own (the
//! relay), beside the submitting thread and outside the submission lock;
//! `crate::host::late` says what it does (it is off in the timing run;
//! what follows is not). So a copy keeps:
//!
//! - the ranges shaders may be writing are counted per submission
//!   ([`Flights`]): a range two flights declared stays closed to refreshes
//!   until both have been copied back;
//! - the merge of what the card wrote never stores into memory the card
//!   may be writing ([`merge_piece`]): what it learns goes into title
//!   memory and into the copy's reference (the snapshot, or the CPU's side
//!   of a copy in the card's memory), under that reference's lock. Into
//!   title memory it stores only the bytes the card changed: the title's
//!   threads may be writing the bytes between them ([`store_runs`]);
//! - what goes up to a copy in the card's memory is numbered
//!   ([`card_dirty`]), so that a merge can tell the title's bytes the card
//!   had not received from bytes the card wrote.
//!
//! The table of title buffers' lock, and the lock of the uploads waiting
//! ([`first_sends`]), protect what they hold; a host call that makes memory
//! is made with no such lock held, since the frame's threads wait for
//! them, and its result is stored under the lock with the entry looked up
//! again ([`lookup`], [`owned_upload`], `crate::staging`).
//!
//! shortcut: only the ranges draws are known to read are brought up to
//! date (vertex and index buffer views, constant buffers in tables, root
//! descriptors, buffer views in tables); buffers read through directly
//! indexed heaps keep what their first use copied.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{HostList, host};
use crate::watch::PAGE;

/// A title buffer's host copy.
pub(crate) struct Shadow {
    pub(crate) buffer: ID3D12Resource,
    /// `buffer`'s bytes and creation flags, asked of the host once
    /// ([`Shadow::host_shape`]).
    host_shape: std::sync::OnceLock<(u64, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS)>,
    data: *mut u8,
    gpu: u64,
    /// Where the title buffer starts and how long it is.
    start: u64,
    len: u64,
    /// Per page of title memory from `start`'s on: the write-watch asking
    /// after which it was last copied (0: never).
    copied: Mutex<Vec<u64>>,
    /// Whether the memory is write-watched: unknown, yes, no.
    watched: AtomicU8,
    /// Ranges shaders of a submission not yet copied back may be writing:
    /// title memory there is older than the copy.
    pending: Mutex<Pending>,
    /// How many submissions not yet copied back declared each range of `pending` ([`Flights`]). Locked inside `pending`'s
    /// lock.
    flights: Mutex<Flights>,
    /// The copy's bytes before the submission ran, for the ranges its
    /// shaders write (`pending`), each at its offset in the copy: what the
    /// GPU wrote differs. Room for the whole copy; only those ranges' bytes
    /// are set (and read).
    before: Mutex<Option<Vec<u8>>>,
    /// When the copy was last asked for (`crate::host::moment`): a window
    /// outside buffers nothing asked for in a while, and nothing holds, is
    /// let go ([`let_go_idle`]).
    used: AtomicU64,
    /// The lowest and highest title address asked for in the copy (a
    /// window is 4 MiB whatever was asked: measured for the memory line).
    asked: [AtomicU64; 2],
    /// Asks for the copy that gave no length (root views: they read from
    /// their address to the copy's end, whatever lies there).
    unsized_asks: AtomicU64,
    /// A number no other copy has had. Its address is no name for a copy:
    /// one let go and another made may share it.
    id: u64,
    /// Frame stamp (`frame + 1`) when an unwatched copy was last refreshed
    /// whole by `draw::State::heap_buffers`; `0` means never refreshed
    /// ([`Shadow::whole_due`], [`advance_whole_stamp`]).
    whole_at: AtomicU64,
    /// With [`cards`], for a big title buffer: `buffer` is in the card's
    /// own memory, and this is the rest of the copy.
    card: Option<Card>,
    /// The frame a title buffer's copy was last asked for in (for the
    /// count of small copies asked for per frame, [`SMALL`]).
    seen: AtomicU64,
    /// A window of title memory outside buffers, not a title buffer's copy.
    window: bool,
    /// `buffer` is in the card's memory and `data` maps it there
    /// (write-combined, over the bus): the CPU writes it and must not read
    /// it ([`WINDOW_MAPPED_MOST`]).
    mapped: bool,
    /// The memory is the GPU's
    /// ([`Shadow::owned`]). `buffer` is in the card's memory and the only
    /// holder of the bytes; `data` is null and nothing is copied either way.
    owned: bool,
    /// For loose windows that do not themselves cover a taken ask: skip any
    /// `Owner::Taken` sub-ranges during [`Shadow::copy`] so later-taken buffers
    /// inside an existing window never cause stale reads.
    skip_taken: bool,
    /// Of such a copy: a buffer of the write-combined heap the GPU owns from
    /// its creation to its release (`crate::wcheap`), not the alias pool.
    taken: bool,
    /// Of such a copy: a buffer of pieces (`crate::pieces`), over the
    /// pieces' addresses of its slots, not a title buffer's.
    pieces: bool,
    /// Of such a copy: the title's graphics heap fed in the card's memory
    /// (`crate::heapfeed`, [`Shadow::fed_copy`]). Shaped as the copy of
    /// memory the GPU owns, but its truth is title memory, whose bytes go
    /// up to it at its making and at each range the title announces
    /// written; what shaders write stays in it.
    fed: bool,
    /// When `XIAOHU_FED_MAPPED=1` succeeds on a `GPU_UPLOAD` heap, the persistent
    /// CPU write-combined pointer into `buffer` (null otherwise; kept separate
    /// from `Shadow::data` / `Shadow::mapped` so window-refresh paths never touch it).
    fed_mapped: *mut u8,
    /// Of the fed heap: the host heap `buffer` is placed over, for buffers
    /// of the same bytes on another element grid ([`Shadow::on_element`]).
    lines: Option<Lines>,
    /// Of such a copy: a buffer object the CPU writes and the GPU only
    /// reads (`crate::bufobj`). Shaped as the copy of memory the GPU owns,
    /// but its truth is title memory, whose bytes go up to it at its first
    /// use and at each close of a write lock on it.
    uploaded: Option<Arc<crate::bufobj::Object>>,
    /// Of a taken buffer's copy: a readback object (`crate::copyback`),
    /// whose ranges the lists declare written are copied back into title
    /// memory behind their submission.
    readback: Option<Arc<crate::copyback::readbacks::Readback>>,
    // Positive proof only for owned_copy buffers outside the alias pool.
    exclusive_readback: bool,
    aliased_pool: bool,
    /// What the copy holds of final ranges (streamed chunks, the
    /// write-combined heap's buffers), and at which generation
    /// (`crate::finals`).
    held: crate::finals::Held,
    /// Its place in a heap shared with other copies (`crate::ownedslab`).
    slab: Option<crate::ownedslab::Placed>,
    /// The bytes of `buffer` where it is packed with other small copies
    /// (`crate::smallpack`); 0 for one on 64 KiB ([`Shadow::host_bytes`]).
    packed: u32,
    /// Placed in a reused (non-fresh) pooled card heap block: bytes beyond
    /// `len` up to the 64 KiB host buffer width (and the whole buffer on
    /// staging OOM) must be zeroed on the copy queue on first upload.
    needs_zero: bool,
    /// Partial uploads require a queued full baseline, even for zeroed copies.
    /// Every load and store runs under `OWNED_SENDS`, using Release/Acquire so
    /// invalidation in `no_upload()` and `read_upload()` is published to later closes.
    upload_ready: AtomicBool,
}

/// Whether making a buffer view can succeed later on the same copy.
pub(crate) enum BufferFailure {
    /// The requested view is incompatible with this copy.
    Refused,
    /// The host could not create a required resource this time.
    Retry,
}

/// The host heap a copy's buffer is placed in, from [`LEAD`] to its end,
/// and the buffers placed in it from another 64 KiB line on
/// ([`Shadow::on_element`]).
struct Lines {
    heap: windows::Win32::Graphics::Direct3D12::ID3D12Heap,
    /// The copy's buffer's bytes; the heap has [`LEAD`] more below them.
    bytes: u64,
    /// By the heap byte it starts at: the buffer from there to the heap's
    /// end. Made at the first view that needs it and kept while the copy
    /// stands.
    made: Mutex<Vec<(u64, ID3D12Resource)>>,
}

/// Bytes of a fed heap's host heap below its copy's buffer: two 64 KiB
/// lines, from which buffers start before the copy, for typed views in
/// its first lines off the copy's element grid (12-byte elements move
/// 4 bytes a line, so two lines below reach every dword) ([`grid_start`]).
const LEAD: u64 = 2 << 16;

/// For a view `offset` bytes into a copy placed `lead` bytes into its host
/// heap, with elements of `element` bytes: the heap byte, on a 64 KiB line
/// and not the copy's own first byte, from which a buffer has the view's
/// first byte a whole number of elements in. Lines above the copy's start
/// are tried before those below it, nearest first. `None` if no line up to
/// the view's byte has it, or `element` is 0.
fn grid_start(offset: u64, element: u64, lead: u64) -> Option<u64> {
    const LINE: u64 = 1 << 16;
    if element == 0 {
        return None;
    }
    let at = lead.checked_add(offset)?;
    // The grid repeats within `element` lines either way.
    let above = (1..element).map(|k| lead + k * LINE);
    let below = (1..element).filter_map(|k| lead.checked_sub(k * LINE));
    above.chain(below).find(|&from| from <= at && (at - from).is_multiple_of(element))
}

/// What a copy in the card's memory ([`cards`]) has beside the buffer
/// shaders see.
struct Card {
    /// The CPU's side, in the PC's memory: what `data` maps. Title memory
    /// is copied into it as into any copy, and what changed in it goes to
    /// the card's side before the next submission.
    staging: ID3D12Resource,
    /// The card side's bytes as they were when the submission's shaders
    /// started, in the card's memory too: made when shader writes are
    /// first declared for the copy, and compared with the card's side, on
    /// the card, after each submission that declares some.
    before: Mutex<Option<ID3D12Resource>>,
    /// Offsets of the copy whose bytes changed on the CPU's side and have
    /// not gone to the card's side yet.
    dirty: Mutex<Vec<(usize, usize)>>,
    /// Lock-free hint: true whenever `dirty` may be non-empty.
    has_dirty: AtomicBool,
    /// The offsets that went from `dirty` to the card's side, each with the number of the send that took it
    /// ([`card_dirty`]), kept until a fetch sent after it has been merged.
    /// Locked inside `dirty`'s lock.
    sent: Mutex<Vec<(usize, usize, u64)>>,
    /// Lock-free hint: true whenever `sent` is non-empty (tracked in [`CARD_ACTIVE_SENT`]).
    has_sent: AtomicBool,
    /// True once when a reused pooled `Kind::Card` slice needs its unwritten
    /// complement zeroed from `Host::zero_card_buffer` before first shader use.
    needs_zero: AtomicBool,
    /// The buffers' bytes (the title buffer's, rounded up to 64 KiB).
    size: u64,
}

impl Drop for Card {
    fn drop(&mut self) {
        if *self.has_sent.get_mut() {
            CARD_ACTIVE_SENT.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Small title buffers' copies (under [`CARD_LEAST`]), alive
/// (they stay in the PC's memory). Then, since the frame-rate line that
/// last logged them (it takes them): 1/2 copies asked for (bound, or brought
/// up to date) in the card's memory and in the PC's only.
pub(crate) static SMALL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Since the last frame line, why `Shadow::merge_under_writes` asked for
/// a settle: the copy not write-watched, the journal could not say what
/// the title wrote, no snapshot, more changed runs than a submission
/// takes for copies in the card's memory.
pub(crate) static MERGE_SETTLES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The host copies of big title buffers are in the card's own memory
/// (since one run showed it holds: the BVH skinning list went from 50.5 to
/// 4.5 ms on the card).
///
/// Every host copy was a buffer in the PC's memory that the card reads
/// and writes over the bus, so that our code can fill it and compare it.
/// The title's shaders read almost all their buffer data from a few big
/// title buffers (in the gameplay frame of one run, 190-330 MB of distinct
/// ranges of the 174 MB heap per list against 0-13 MB elsewhere), and a
/// skinning dispatch of ONE group of 32 threads took 1.8 ms on the card:
/// the time of some 170 loads one after the other, not of the
/// arithmetic.
///
/// A title buffer of [`CARD_LEAST`] bytes or more has two
/// sides. Shaders see `Shadow::buffer`, in the card's memory. The CPU's
/// side (`Card::staging`, what `Shadow::data` maps) takes title memory as
/// before, and the ranges that changed in it are copied to the card's side
/// before each submission (`Host::card_before`). What shaders wrote is
/// found on the card: after the submission's lists a compute pass of ours
/// compares each declared range, by 64 KiB piece, with the card side's
/// bytes from before (`Card::before`), and only the pieces that differ are
/// fetched and merged into title memory, byte by byte as
/// [`Shadow::copy_back_with`] does (`Host::card_back`, [`Shadow::card_merge`]).
/// No snapshot is taken and nothing is compared on the CPU for such a copy.
///
/// What it assumes: shaders write a copy only in
/// ranges declared as written. A write outside them is seen by later
/// shaders, as before, and goes back to the title the next time a declared
/// range holds its piece (before: never).
///
/// The smallest title buffer whose copy goes to the card's memory, in
/// bytes. One run's gameplay has ten title buffers of 16 MiB or more, 494
/// MB, and 1,650 MB of the card's budget free. From 1 MiB up and 1,024 MB
/// in all ([`CARD_MOST`]; it was 16 and 512): the shader writes of the
/// smaller buffers are then found by the card's hashes too, and with that
/// the first room's walls were drawn in every run.
const CARD_LEAST: u64 = 1 << 20;
/// The most bytes of copies in the card's memory on `>= 20 GiB` RAM (their
/// "before" twins not counted: a copy shaders write takes its size twice).
const CARD_MOST: u64 = 1024 << 20;

/// Total host physical RAM in bytes (queried once via `GlobalMemoryStatusEx`).
fn total_physical_ram() -> u64 {
    static TOTAL: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TOTAL.get_or_init(|| {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data filled by the Win32 call.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: sized structure.
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            xiaohu_core::sim_pc::total_ram(m.ullTotalPhys)
        } else {
            0
        }
    })
}

/// Physical-RAM- and VRAM-budget-scaled cap on card copies:
/// - system RAM `< 20 GiB` -> `384 MiB` (otherwise [`CARD_MOST`] = `1024 MiB`),
/// - VRAM budget `<= 6.5 GiB` -> `256 MiB`, `<= 9 GiB` -> `384 MiB` (leaving
///   12 GB+ cards untouched at [`CARD_MOST`]),
/// taking the lower of both caps.
fn card_most_for(total_phys: u64, vram_budget: Option<u64>) -> u64 {
    const GIB: u64 = 1 << 30;
    const LOW_RAM: u64 = 20 << 30;
    const VRAM_6_5_GIB: u64 = (6 << 30) + (512 << 20);
    const VRAM_9_GIB: u64 = 9 * GIB;
    const LOW_CARD_MOST: u64 = 384 << 20;
    const TINY_VRAM_MOST: u64 = 256 << 20;

    let ram_cap = if total_phys != 0 && total_phys < LOW_RAM { LOW_CARD_MOST } else { CARD_MOST };
    let vram_cap = match vram_budget {
        Some(b) if b > 0 && b <= VRAM_6_5_GIB => TINY_VRAM_MOST,
        Some(b) if b > 0 && b <= VRAM_9_GIB => LOW_CARD_MOST,
        _ => CARD_MOST,
    };
    ram_cap.min(vram_cap)
}

/// Bytes alive of copies' card sides, and of their "before" twins.
static CARD_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The copies in the card's memory.
static CARDED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());
/// Lock-free fast-path hints for [`card_dirty`]: avoids locking `CARDED` and
/// every card's `dirty`/`sent` mutexes on submissions where no carded copy
/// changed and none holds unmerged sent ranges.
static CARD_ANY_DIRTY: AtomicBool = AtomicBool::new(false);
static CARD_ACTIVE_SENT: AtomicUsize = AtomicUsize::new(0);

type WatchPiece = (usize, usize, (usize, usize));

/// One write-watch query per run of adjacent or shared pages within a
/// single gap. Keep the parent gap on each piece instead of repacking.
fn watch_groups(pieces: &[WatchPiece]) -> impl Iterator<Item = &[WatchPiece]> {
    pieces.chunk_by(|a, b| a.2 == b.2 && b.0 / PAGE <= (a.1 - 1) / PAGE + 1)
}

/// Maximum retained backing bytes per thread-local scratch list (`XIAOHU_SHADOW_TLS`).
const SHADOW_TLS_KEEP_BYTES: usize = 256 << 10;

static SHADOW_TLS_REUSES: AtomicU64 = AtomicU64::new(0);
static SHADOW_TLS_TRIMMED: AtomicU64 = AtomicU64::new(0);
static SHADOW_TLS_PAGE_REUSES: AtomicU64 = AtomicU64::new(0);
static SHADOW_TLS_LOGGED: AtomicBool = AtomicBool::new(false);

type WatchWrites = Vec<(usize, u64)>;

thread_local! {
    /// Reusable write-watch results, with no borrow held during a refresh.
    static WATCH_SCRATCH: std::cell::Cell<WatchWrites> = const { std::cell::Cell::new(Vec::new()) };
    /// Re-entry-safe, capacity-bounded TLS scratch slots (`XIAOHU_SHADOW_TLS=1`).
    static WATCH_TLS: std::cell::Cell<Vec<(usize, u64)>> = const { std::cell::Cell::new(Vec::new()) };
    static BUSY_TLS: std::cell::Cell<Vec<(usize, usize)>> = const { std::cell::Cell::new(Vec::new()) };
    static GAPS_TLS: std::cell::Cell<Vec<(usize, usize)>> = const { std::cell::Cell::new(Vec::new()) };
    static STALE_PAGES_TLS: std::cell::Cell<Vec<usize>> = const { std::cell::Cell::new(Vec::new()) };
    static STALE_MARKS_TLS: std::cell::Cell<Vec<Option<bool>>> = const { std::cell::Cell::new(Vec::new()) };
    static TITLE_PAGE_TLS: std::cell::Cell<Option<Box<[u8; PAGE]>>> = const { std::cell::Cell::new(None) };
}

fn with_watch_scratch<T>(f: impl FnOnce(&mut WatchWrites) -> T) -> T {
    struct Scratch<'a> {
        home: &'a std::cell::Cell<WatchWrites>,
        writes: WatchWrites,
    }

    impl Drop for Scratch<'_> {
        fn drop(&mut self) {
            use crate::host::Reuse as _;
            self.writes.reuse();
            self.home.set(std::mem::take(&mut self.writes));
        }
    }

    WATCH_SCRATCH.with(|home| {
        // Nesting gets a separate buffer; Drop returns this one empty and
        // does not retain capacity above the shared scratch budget.
        let mut scratch = Scratch { home, writes: home.take() };
        f(&mut scratch.writes)
    })
}

#[cfg(test)]
mod watch_scratch_tests {
    use super::*;

    #[test]
    fn nested_and_unwinding_refreshes_leave_empty_scratch() {
        let marker = (17, 42);
        with_watch_scratch(|outer| {
            outer.push(marker);
            with_watch_scratch(|inner| {
                assert!(inner.is_empty());
                inner.push((23, 99));
            });
            assert_eq!(outer.as_slice(), &[marker]);
        });
        with_watch_scratch(|writes| {
            assert!(writes.is_empty());
            assert!(writes.capacity() >= 1);
        });
        let result = std::panic::catch_unwind(|| {
            with_watch_scratch(|writes| {
                writes.push(marker);
                panic!("exercise scratch cleanup");
            });
        });
        assert!(result.is_err());
        with_watch_scratch(|writes| assert!(writes.is_empty()));
    }

    #[test]
    fn an_exceptionally_large_refresh_releases_its_scratch_capacity() {
        let limit = crate::host::KEEP_BYTES;
        let entries = limit / std::mem::size_of::<(usize, u64)>() + 1;
        with_watch_scratch(|writes| {
            writes.reserve_exact(entries);
            assert!(writes.capacity() * std::mem::size_of::<(usize, u64)>() > limit);
        });
        with_watch_scratch(|writes| assert_eq!(writes.capacity(), 0));
    }
}

/// Re-entry-safe, unwind-safe, bounded thread-local `Vec<T>` scratch guard
/// (`XIAOHU_SHADOW_TLS`). Taking moves the buffer out of TLS so nested calls
/// allocate an independent `Vec` instead of panicking on a `RefCell` borrow.
struct TlsScratch<T: 'static> {
    buf: Vec<T>,
    home: &'static std::thread::LocalKey<std::cell::Cell<Vec<T>>>,
}

impl<T: 'static> TlsScratch<T> {
    fn take(home: &'static std::thread::LocalKey<std::cell::Cell<Vec<T>>>) -> Self {
        let buf = home.try_with(std::cell::Cell::take).unwrap_or_default();
        if buf.capacity() > 0 {
            SHADOW_TLS_REUSES.fetch_add(1, Ordering::Relaxed);
        }
        debug_assert!(buf.is_empty());
        Self { buf, home }
    }
}

impl<T: 'static> std::ops::Deref for TlsScratch<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Self::Target {
        &self.buf
    }
}

impl<T: 'static> std::ops::DerefMut for TlsScratch<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.buf
    }
}

impl<T: 'static> Drop for TlsScratch<T> {
    fn drop(&mut self) {
        let mut buf = std::mem::take(&mut self.buf);
        buf.clear();
        if buf.capacity().saturating_mul(std::mem::size_of::<T>()) > SHADOW_TLS_KEEP_BYTES {
            SHADOW_TLS_TRIMMED.fetch_add(1, Ordering::Relaxed);
            buf = Vec::new();
        }
        let _ = self.home.try_with(|home| {
            if buf.capacity() > 0 {
                home.set(buf);
            }
        });
    }
}

/// Re-entry-safe reusable 64 KiB page buffer for `Shadow::merge_under_writes`
/// (`XIAOHU_SHADOW_TLS`). Avoids a 64 KiB heap alloc/zero/free on every merge.
struct TitlePageScratch {
    buf: Option<Box<[u8; PAGE]>>,
}

impl TitlePageScratch {
    fn take() -> Self {
        let existing = TITLE_PAGE_TLS.try_with(std::cell::Cell::take).ok().flatten();
        let buf = match existing {
            Some(b) => {
                SHADOW_TLS_PAGE_REUSES.fetch_add(1, Ordering::Relaxed);
                b
            }
            None => {
                // SAFETY: `[u8; PAGE]` is plain integer data; allocate directly
                // on the heap without placing a 64 KiB array on the stack.
                unsafe { Box::<[u8; PAGE]>::new_zeroed().assume_init() }
            }
        };
        Self { buf: Some(buf) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        self.buf.as_deref_mut().expect("TitlePageScratch live until Drop")
    }
}

impl Drop for TitlePageScratch {
    fn drop(&mut self) {
        if let Some(buf) = self.buf.take() {
            let _ = TITLE_PAGE_TLS.try_with(|home| {
                let prev = home.replace(Some(buf));
                drop(prev);
            });
        }
    }
}

/// Once-per-run INFO summary proving `XIAOHU_SHADOW_TLS=1` ran with counts.
pub(crate) fn tls_summary_line() {
    if !crate::perf_flags::shadow_tls() {
        return;
    }
    let vec_reuses = SHADOW_TLS_REUSES.load(Ordering::Relaxed);
    let page_reuses = SHADOW_TLS_PAGE_REUSES.load(Ordering::Relaxed);
    if vec_reuses == 0 && page_reuses == 0 {
        return;
    }
    if !SHADOW_TLS_LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            vec_reuses,
            page_reuses,
            trimmed_over_256k = SHADOW_TLS_TRIMMED.load(Ordering::Relaxed),
            "shadow (XIAOHU_SHADOW_TLS): re-entry-safe bounded TLS scratch and FastMap/FastSet active"
        );
    }
}

/// Since the last frame line: bytes copied to card sides and the ranges
/// they were; pieces compared on the card, pieces fetched and their
/// bytes; the waits for the card the fetches added and their microseconds.
pub(crate) static CARD_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Card-before copy coalescing fallbacks since the last periodic report.
#[cfg(feature = "diagnostics")]
pub(crate) static CARD_COPY_MERGE_FALLBACKS: AtomicU64 = AtomicU64::new(0);

/// [`CARD_STATS`], taken; then the copies in the card's memory, their
/// bytes and their "before" twins' bytes.
pub(crate) fn card_stats() -> [u64; 10] {
    let mut out = [0u64; 10];
    for (i, stat) in CARD_STATS.iter().enumerate() {
        out[i] = stat.swap(0, Ordering::Relaxed);
    }
    out[7] = CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|w| w.strong_count() > 0).count() as u64;
    out[8] = CARD_BYTES[0].load(Ordering::Relaxed);
    out[9] = CARD_BYTES[1].load(Ordering::Relaxed);
    out
}

/// The bytes of the hashes kept on the card for a copy of `size` bytes: 16
/// for each 64 KiB piece (a copy that does not start on a piece boundary
/// has one piece more).
pub(crate) fn card_hash_bytes(size: u64) -> u64 {
    (size / PIECE as u64 + 2) * 16
}

fn card_most_for_profile(total_phys: u64, vram_budget: Option<u64>, card12: bool) -> u64 {
    const LOW_CARD_MOST: u64 = 384 << 20;
    let base = card_most_for(total_phys, vram_budget);
    if card12 { base.min(LOW_CARD_MOST) } else { base }
}

/// Optional environment override (`XIAOHU_CARD_COPIES_MB` /
/// `VICTORY_CARD_COPIES_MB`, in MiB) for the card-side buffer copies cap.
fn card_most_override() -> Option<u64> {
    static OVERRIDE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let mb = std::env::var("XIAOHU_CARD_COPIES_MB")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_CARD_COPIES_MB")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .and_then(|v| v.trim().parse::<u64>().ok())?;
        let bytes = mb.min(4_096) << 20;
        tracing::info!(
            "shadow: card-side buffer copy cap {} MiB (XIAOHU_CARD_COPIES_MB / VICTORY_CARD_COPIES_MB)",
            bytes >> 20
        );
        Some(bytes)
    })
}

/// Whether card-side buffer copies are enabled for this run (not suppressed by
/// a compute-type host queue or `XIAOHU_CARD_COPIES_MB=0`).
pub(crate) fn card_copies_enabled() -> bool {
    !crate::queues::compute_typed() && card_most_override() != Some(0)
}

/// A buffer of `size` bytes in the card's memory for a title buffer's
/// copy, if the copy is to be there: the size is at least [`CARD_LEAST`]
/// and below 1 GiB (the compare counts in 32 bits), and the
/// host has what it takes (`Host::card_ready`).
/// Returns `(buffer, needs_zero)`: `needs_zero` is `true` iff the buffer came
/// from a reused pooled card heap slice under `XIAOHU_BUF_COMMIT_POOL=1` and
/// its unwritten bytes must be zeroed from `Host::zero_card_buffer` before
/// first shader use.
fn card_for(size: u64) -> Option<(ID3D12Resource, bool)> {
    // None with a compute-type host queue (`crate::queues::compute_typed`):
    // the compare of these copies is a direct list of its own, which a
    // submission to that queue could not take.
    if crate::queues::compute_typed() {
        return None;
    }
    let vram_budget = crate::cardmem::figures().map(|f| f.budget);
    let most = card_most_override()
        .unwrap_or_else(|| card_most_for_profile(total_physical_ram(), vram_budget, crate::cardmem::card12_profile()));
    let least = CARD_LEAST;
    if size < least || size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    // Below the host RAM floor a new card copy is not made either: the
    // copy stays on the host. Uploads that return host memory are never
    // gated on this.
    if !crate::host::host_ram_ok() {
        return None;
    }
    // Only while the card has room by the layer's budget
    // (`crate::cardmem::reserve_committed_card`), and [`CARD_MOST`] at most.
    let reservation = crate::cardmem::reserve_committed_card(size)?;
    if CARD_BYTES[0].fetch_add(size, Ordering::Relaxed) + size > most {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    let made = if crate::perf_flags::buf_commit_pool() {
        crate::heaps::prewarm_buf_commit_once(&host.device, host.gpu_upload_supported());
        match crate::heaps::buffer_tracked(
            &host.device,
            crate::heaps::Kind::Card,
            crate::hostmem::Pool::Copies,
            size,
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ) {
            Some((buffer, true)) => {
                drop(reservation);
                Some((buffer, false))
            }
            Some((buffer, false)) if host.zero_card_buffer().is_some() => {
                drop(reservation);
                Some((buffer, true))
            }
            Some((buffer, false)) => {
                drop(buffer);
                host.uav_buffer_with_reservation(crate::hostmem::Pool::Copies, size, reservation)
                    .map(|b| (b, false))
            }
            None => host
                .uav_buffer_with_reservation(crate::hostmem::Pool::Copies, size, reservation)
                .map(|b| (b, false)),
        }
    } else {
        host.uav_buffer_with_reservation(crate::hostmem::Pool::Copies, size, reservation)
            .map(|b| (b, false))
    };
    if made.is_none() {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
    }
    made
}

/// The most bytes of windows outside buffers whose copies are buffers in
/// the card's memory that the CPU maps (a GPU upload heap: write-combined
/// over the large BAR): 4,096 MB.
///
/// Windows hold what draws and dispatches read from the title's own
/// allocator (root views, vertices, indices, views of memory): one run had
/// 1,452 of them alive, 5,976 MB, every one in the PC's memory, so every
/// such read crossed the bus (the walks' page directory, in that memory,
/// cost the walks 71 ms a frame against 12 in the card's). A mapped window
/// is one buffer: the refresh copies title memory into it as before, the
/// stores going over the bus as the card's copies do now ("sent up"), and
/// shaders read it in the card's memory. Nothing is staged, hashed or sent.
///
/// What it needs is that the CPU never reads the copy: the refresh writes
/// it, and the paths that read a copy are those for shader writes (the
/// snapshot before a submission, the compare and copy-back after), which
/// windows do not take (that run: "0.0 MB compared in 0 ranges of windows outside
/// buffers"; counted on the memory line if one does: it works, slowly),
/// and diagnostics.
///
/// A window is mapped while the bytes are under this number (scaled by VRAM
/// budget via [`window_mapped_most`]) and the card has room by the layer's
/// budget, as for title buffers (`card_for`).
const WINDOW_MAPPED_MOST: u64 = 4096 << 20;

/// Optional environment override (`VICTORY_WINDOWS_BAR_MB` /
/// `XIAOHU_WINDOWS_BAR_MB`, in MiB) for the mapped-window BAR cap.
fn window_mapped_override() -> Option<u64> {
    static OVERRIDE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let mb = std::env::var("XIAOHU_WINDOWS_BAR_MB")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_WINDOWS_BAR_MB")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .and_then(|v| v.trim().parse::<u64>().ok())?;
        let bytes = mb.min(16_384) << 20;
        tracing::info!("shadow: mapped window cap {} MiB (VICTORY_WINDOWS_BAR_MB / XIAOHU_WINDOWS_BAR_MB)", bytes >> 20);
        Some(bytes)
    })
}

/// VRAM-budget-scaled cap on mapped windows in card memory:
/// `<= 9 GiB -> 256 MiB`, `<= 13 GiB -> 1,024 MiB`, `<= 18 GiB -> 1,536 MiB`,
/// `> 18 GiB -> 4,096 MiB`.
fn window_mapped_most_for(budget: Option<u64>) -> u64 {
    const GIB: u64 = 1 << 30;
    match budget {
        Some(b) if b <= 9 * GIB => 256 << 20,
        Some(b) if b <= 13 * GIB => 1024 << 20,
        Some(b) if b <= 18 * GIB => 1536 << 20,
        Some(_) => WINDOW_MAPPED_MOST,
        None => 1024 << 20,
    }
}

fn window_mapped_most_for_profile(budget: Option<u64>, card12: bool) -> u64 {
    let base = window_mapped_most_for(budget);
    if card12 { base.min(256 << 20) } else { base }
}

fn window_mapped_most() -> u64 {
    window_mapped_override().unwrap_or_else(|| {
        window_mapped_most_for_profile(
            crate::cardmem::figures().map(|f| f.budget),
            crate::cardmem::card12_profile(),
        )
    })
}

/// Mapped windows ([`WINDOW_MAPPED_MOST`]): bytes alive, windows made,
/// windows left in the PC's memory for room, and declarations of shader
/// writes to them (each makes the CPU read the copy over the bus).
pub(crate) static MAPPED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Bytes the CPU read from copies mapped in the card's memory (`data` of a
/// copy with `mapped`, write-combined over the bus) since the last
/// frame-rate line, by caller: a snapshot of a declared range (0), the
/// compare of the relay's landing and of a waited-for submission (1,
/// `find_all`), unused (2), the relay's merge (3), diagnostics (4:
/// `cpu_side`).
pub(crate) static MAPPED_READ: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Counts `bytes` read by the CPU from a mapped copy, for `caller` of
/// [`MAPPED_READ`].
fn mapped_read(caller: usize, bytes: usize) {
    MAPPED_READ[caller].fetch_add(bytes as u64, Ordering::Relaxed);
}

/// What can lose or spoil bytes shaders wrote between their submission
/// and its landing, counted since the last frame-rate line (each also said
/// in a warning, the first few times):
///
/// 0. a declared range released (no longer closed to refreshes, its
///    snapshot free to be given back or taken again) by a landing flight
///    while another flight still in the air declared it too
///    (`crate::host`'s landing);
/// 1. a range a landing flight would have released twice, once as a range
///    its shaders write and once as a range its card copies write (it is
///    released once);
/// 2. a snapshot given back with parts still noted for
///    [`take_snapshots`] (they would be copied into memory handed to
///    another copy, and the range compared with nothing);
/// 3. unused;
/// 4. a landing's compare or merge of a declared range of a copy in the
///    PC's memory that found no snapshot: what shaders wrote there is not
///    put back;
/// 5. pieces a landing's merge left because title memory was not there
///    (for a copy in the card's memory: its CPU side took the card's bytes
///    and title memory did not);
/// 6. snapshot parts taken by [`take_snapshots`] (for scale);
/// 7. 4 KiB pieces of our writes into title memory
///    (`crate::host::write_mapped`) that failed: a page not there, or one
///    guarded again between its opening and the write
///    (`crate::watch::our_write`).
pub(crate) static RACE: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Counts one of [`RACE`]'s kinds and, the first eight times of each,
/// says it with `what`.
pub(crate) fn race(kind: usize, what: impl FnOnce() -> String) {
    let n = RACE[kind].fetch_add(1, Ordering::Relaxed);
    static SAID: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
    if kind != 6 && SAID[kind].fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::warn!(kind, count = n + 1, "shader-written bytes at risk: {}", what());
    }
}

/// A buffer of `size` bytes in the card's memory that the CPU maps, for a
/// window, if it is to be there ([`WINDOW_MAPPED_MOST`]).
fn window_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let host = host()?;
    let Some(reservation) = crate::cardmem::reserve_committed_card(size) else {
        MAPPED[2].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let limit = window_mapped_most();
    if MAPPED[0].fetch_add(size, Ordering::Relaxed) + size > limit {
        MAPPED[0].fetch_sub(size, Ordering::Relaxed);
        drop(reservation);
        MAPPED[2].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let made = host.card_mapped_buffer_as_with_reservation(crate::hostmem::Pool::Copies, size, true, reservation);
    if made.is_none() {
        MAPPED[0].fetch_sub(size, Ordering::Relaxed);
    } else {
        MAPPED[1].fetch_add(1, Ordering::Relaxed);
    }
    made
}

/// The copies in the card's memory whose CPU side changed since they were
/// last asked: each with the changed offsets, in order and joined where
/// they touch. The ranges are taken: the caller copies them to the card's
/// side (`Host::card_before`).
///
/// `sent_as` is the number of the send that takes them
/// (`crate::host`'s order of the queue): each range is noted with it, in
/// the same lock that took it, so that a merge of pieces fetched before
/// that send knows the card did not hold these bytes yet
/// ([`Shadow::card_merge_relay`]). Notes of sends that every fetch still to
/// be merged came after are dropped.
/// Drains one card's `dirty` ranges into `sent`, prunes `sent` entries up to
/// `fetched`, and updates the lock-free `has_dirty` / `has_sent` / `active_sent`
/// hints. Caller must serialize per-card calls (e.g. under `CARDED`).
fn take_card_dirty(
    dirty: &Mutex<Vec<(usize, usize)>>,
    has_dirty: &AtomicBool,
    sent: &Mutex<Vec<(usize, usize, u64)>>,
    has_sent: &AtomicBool,
    active_sent: &AtomicUsize,
    fetched: u64,
    sent_as: u64,
) -> Vec<(usize, usize)> {
    let dirty_hint = has_dirty.load(Ordering::Acquire);
    let sent_hint = has_sent.load(Ordering::Acquire);
    if !dirty_hint && !sent_hint {
        return Vec::new();
    }
    let mut dirty_guard = dirty.lock().unwrap_or_else(|e| e.into_inner());
    has_dirty.store(false, Ordering::Release);
    let ranges = std::mem::take(&mut *dirty_guard);
    let mut sent_guard = sent.lock().unwrap_or_else(|e| e.into_inner());
    sent_guard.retain(|s| s.2 > fetched);
    sent_guard.extend(ranges.iter().map(|&(a, b)| (a, b, sent_as)));
    let now_sent = !sent_guard.is_empty();
    if now_sent != sent_hint {
        has_sent.store(now_sent, Ordering::Release);
        if now_sent {
            active_sent.fetch_add(1, Ordering::AcqRel);
        } else {
            active_sent.fetch_sub(1, Ordering::AcqRel);
        }
    }
    ranges
}

/// Registers `shadow` in `carded` while pruning any previously dropped entries.
fn note_carded_in<T>(carded: &Mutex<Vec<std::sync::Weak<T>>>, shadow: &Arc<T>) {
    let mut carded = carded.lock().unwrap_or_else(|e| e.into_inner());
    carded.retain(|weak| weak.strong_count() > 0);
    carded.push(Arc::downgrade(shadow));
}

#[cfg(test)]
fn card_dirty_from<T>(
    carded: &Mutex<Vec<std::sync::Weak<T>>>,
    mut take_dirty: impl FnMut(&T) -> Vec<(usize, usize)>,
) -> Vec<(Arc<T>, Vec<(usize, usize)>)> {
    let mut out = Vec::new();
    let mut carded = carded.lock().unwrap_or_else(|e| e.into_inner());
    carded.retain(|weak| {
        let Some(shadow) = weak.upgrade() else {
            return false;
        };
        let ranges = take_dirty(&shadow);
        if !ranges.is_empty() {
            out.push((shadow, joined(ranges)));
        }
        true
    });
    out
}

/// Notes `[from, to)` in a card's `dirty` (joined with the last range where
/// they touch), then sets the card's and the global lock-free hints, both
/// under `dirty`'s lock: a sweep that clears `any_dirty` before this store
/// finds it set again at the next one ([`card_sweep_due`]).
fn mark_card_dirty(
    dirty: &Mutex<Vec<(usize, usize)>>,
    has_dirty: &AtomicBool,
    any_dirty: &AtomicBool,
    from: usize,
    to: usize,
) {
    let mut dirty = dirty.lock().unwrap_or_else(|e| e.into_inner());
    match dirty.last_mut() {
        Some(last) if from <= last.1 && to >= last.0 => *last = (last.0.min(from), last.1.max(to)),
        _ => dirty.push((from, to)),
    }
    has_dirty.store(true, Ordering::Release);
    any_dirty.store(true, Ordering::Release);
}

/// Whether a [`card_dirty`] sweep may find anything: a range marked, or
/// sent ranges not yet merged. `any_dirty` is cleared before the sweep: a
/// range marked after this is either taken by the sweep or sets the hint
/// again for the next one.
fn card_sweep_due(any_dirty: &AtomicBool, active_sent: &AtomicUsize) -> bool {
    if !any_dirty.load(Ordering::Acquire) && active_sent.load(Ordering::Acquire) == 0 {
        return false;
    }
    any_dirty.swap(false, Ordering::AcqRel);
    true
}

pub(crate) fn card_dirty(sent_as: u64) -> Vec<(Arc<Shadow>, Vec<(usize, usize)>, bool)> {
    let fast = crate::perf_flags::opt_card_dirty_fast();
    if fast && !card_sweep_due(&CARD_ANY_DIRTY, &CARD_ACTIVE_SENT) {
        return Vec::new();
    }
    let fetched = RELAY_FETCHED.load(Ordering::Acquire);
    let mut out = Vec::new();
    let mut carded = CARDED.lock().unwrap_or_else(|e| e.into_inner());
    carded.retain(|weak| {
        let Some(shadow) = weak.upgrade() else {
            return false;
        };
        let (ranges, zero_unwritten) = shadow
            .card
            .as_ref()
            .map(|c| {
                let zero = c.needs_zero.swap(false, Ordering::AcqRel);
                let ranges = if fast {
                    take_card_dirty(
                        &c.dirty,
                        &c.has_dirty,
                        &c.sent,
                        &c.has_sent,
                        &CARD_ACTIVE_SENT,
                        fetched,
                        sent_as,
                    )
                } else {
                    let mut dirty = c.dirty.lock().unwrap_or_else(|e| e.into_inner());
                    let ranges = std::mem::take(&mut *dirty);
                    let mut sent = c.sent.lock().unwrap_or_else(|e| e.into_inner());
                    sent.retain(|s| s.2 > fetched);
                    sent.extend(ranges.iter().map(|&(a, b)| (a, b, sent_as)));
                    ranges
                };
                (ranges, zero)
            })
            .unwrap_or_default();
        if !ranges.is_empty() || zero_unwritten {
            out.push((shadow, joined(ranges), zero_unwritten));
        }
        true
    });
    out
}

/// Returns the sorted, disjoint `(offset, len)` sub-ranges of `[0, total)` not
/// covered by sorted, disjoint `covered` `(from, to)` ranges.
pub(crate) fn complement_ranges(total: u64, covered: &[(usize, usize)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut cursor = 0u64;
    for &(from, to) in covered {
        let a = (from as u64).min(total);
        let b = (to as u64).min(total);
        if a > cursor {
            out.push((cursor, a - cursor));
        }
        if b > cursor {
            cursor = b;
        }
    }
    if cursor < total {
        out.push((cursor, total - cursor));
    }
    out
}

/// Ranges in order, those that overlap or touch as one.
pub(crate) fn joined<T: Copy + Ord>(mut ranges: Vec<(T, T)>) -> Vec<(T, T)> {
    ranges.sort_unstable();
    let mut write = 0;
    for read in 0..ranges.len() {
        let (start, end) = ranges[read];
        if write > 0 && start <= ranges[write - 1].1 {
            ranges[write - 1].1 = ranges[write - 1].1.max(end);
        } else {
            ranges[write] = (start, end);
            write += 1;
        }
    }
    ranges.truncate(write);
    ranges
}

/// A declared range of a copy in the card's memory, as the compare on the
/// card takes it: its offsets in the copy, its first 64 KiB piece (pieces
/// are cut at multiples of 64 KiB of title memory; piece 0 holds offset
/// 0), how many pieces hold it, and where the copy starts in piece 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CardSpan {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) first: u32,
    pub(crate) pieces: u32,
    pub(crate) skew: u32,
}

/// [`CardSpan`] for offsets `[from, to)` (`from < to`) of a copy of title
/// memory from `start` on.
fn card_span_of(start: usize, from: usize, to: usize) -> CardSpan {
    let pieces = pieces_of(start, from, to);
    CardSpan {
        from: from as u32,
        to: to as u32,
        first: pieces.start as u32,
        pieces: pieces.len() as u32,
        skew: (start % PIECE) as u32,
    }
}

/// The offsets of piece `i` of `span` that lie in the span, for a copy of
/// `len` bytes of title memory from `start` on: what is fetched and merged
/// of a piece the compare found differing.
fn card_piece_of(start: usize, len: usize, span: &CardSpan, i: u32) -> (usize, usize) {
    let (lo, hi) = piece_at(start, len, (span.first + i) as usize);
    (lo.max(span.from as usize), hi.min(span.to as usize))
}

/// The submission being prepared (its number among those started): what
/// [`Shadow::writing`] counts a declared range for ([`Flights`]).
static PREPARED: AtomicU64 = AtomicU64::new(0);

/// A submission's preparing begins (`crate::host`, under the submission
/// lock).
pub(crate) fn preparing(number: u64) {
    PREPARED.store(number, Ordering::Relaxed);
}

/// The number of the last send of changed ranges to the
/// card (`crate::host`'s order of the queue) that every fetch still to be
/// merged came after. Notes of sends up to it are of no use any more.
static RELAY_FETCHED: AtomicU64 = AtomicU64::new(0);

/// A fetch sent after send `number` is the oldest one that may still be
/// merged ([`RELAY_FETCHED`]).
pub(crate) fn relay_fetched(number: u64) {
    RELAY_FETCHED.fetch_max(number, Ordering::AcqRel);
}

/// How many submissions that are not copied back yet declared each range shaders may be writing (range, count, the last
/// submission that declared it).
///
/// Without it a range declared by two flights was one entry, and the end
/// of the first flight's copy-back removed it while the second was still
/// writing: the next refresh would have put title bytes over what the
/// second flight's shaders were writing.
///
/// A map by range (one run: a list searched from the start at each of the
/// 6,900 declarations a frame, with every flight in the air holding its
/// ranges once the settles were gone).
/// A copy's ranges shaders may be writing ([`Shadow::writing`]), in the
/// order declared, with a set of them: whether a range is there already is
/// asked at every declaration (6,900 a frame in that run), and a list of the
/// ranges of every flight in the air was searched from the start each
/// time.
///
/// `closed` holds the ranges declared only by [`Shadow::closing`]: closed
/// to refreshes and with no snapshot (nothing of them is put back).
#[derive(Default)]
struct Pending {
    list: Vec<(usize, usize)>,
    set: crate::host::FastSet<(usize, usize)>,
    closed: crate::host::FastSet<(usize, usize)>,
}

impl Pending {
    fn contains(&self, range: &(usize, usize)) -> bool {
        self.set.contains(range)
    }

    fn push(&mut self, range: (usize, usize)) {
        if self.set.insert(range) {
            self.list.push(range);
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&(usize, usize)) -> bool) {
        let (set, closed) = (&mut self.set, &mut self.closed);
        self.list.retain(|r| {
            let kept = keep(r);
            if !kept {
                set.remove(r);
                closed.remove(r);
            }
            kept
        });
    }

    /// Whether `range` is declared only as closed ([`Shadow::closing`]).
    fn closed(&self, range: &(usize, usize)) -> bool {
        !self.closed.is_empty() && self.closed.contains(range)
    }

    /// Pending shader-write ranges overlapping `[from, to)`, clamped to `[from, to)`,
    /// sorted and coalesced into disjoint intervals for [`visit_exact_free`].
    fn overlaps_clamped(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        joined(
            self.list
                .iter()
                .filter(|&&(a, e)| a < to && e > from)
                .map(|&(a, e)| (a.max(from), e.min(to)))
                .collect(),
        )
    }
}

impl std::ops::Deref for Pending {
    type Target = [(usize, usize)];
    fn deref(&self) -> &[(usize, usize)] {
        &self.list
    }
}

#[derive(Default)]
struct Flights(crate::host::FastMap<(usize, usize), (u32, u64)>);

impl Flights {
    /// Submission `number` declares `range`: counted once for it, however
    /// often it declares it.
    fn declare(&mut self, range: (usize, usize), number: u64) {
        let f = self.0.entry(range).or_insert((0, 0));
        if f.0 == 0 || f.1 != number {
            f.0 += 1;
            f.1 = number;
        }
    }

    /// One submission that declared `ranges` (each once) is copied back:
    /// the ranges no other submission still holds.
    fn done(&mut self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut free = Vec::new();
        for range in ranges {
            match self.0.get_mut(range) {
                Some(f) => {
                    f.0 = f.0.saturating_sub(1);
                    if f.0 == 0 {
                        self.0.remove(range);
                        free.push(*range);
                    }
                }
                // Not counted (declared before anything counted): free.
                None => free.push(*range),
            }
        }
        free
    }
}

/// The merge of what the card wrote in a stretch of a copy. `now` is what
/// the card's memory holds there, read once; `was` is the copy's reference
/// for the stretch (its snapshot, or the CPU's side of a copy in the card's
/// memory): what the card's memory held when it was last looked at;
/// `title` is title memory as just read. Every byte the card changed
/// (`now` differs from `was`) goes into `title`; every other byte of
/// `title` keeps what was read, so a byte the title wrote and the card did
/// not keeps the title's value. The runs of changed bytes that title memory
/// did not already hold are added to `runs`, as (offset in the stretch plus
/// `at`, bytes): those, and only those, are stored into title memory
/// ([`store_runs`]). A byte between them is not stored, not even with the
/// value just read: a title thread may write it between the read and the
/// store, and nothing excludes it (title writes to write-watched memory
/// fault nowhere), so the store would undo the title's write.
///
/// Nothing is stored into `now`'s source here, and the relay's callers
/// store nothing there: the card may be writing it for a later flight at
/// this moment, and a store there, even of the value just read, could undo
/// that write. Each caller sets the reference itself. (The merge of a
/// waited-for submission stores the merged stretch back into the copy.)
fn merge_piece(now: &[u8], was: &[u8], title: &mut [u8], at: usize, runs: &mut Vec<(usize, usize)>) {
    // If the title already has the whole piece, no run would be stored.
    if title == now {
        return;
    }
    for_each_change(now, was, |a, n| {
        let (card, title) = (&now[a..a + n], &mut title[a..a + n]);
        if title != card {
            title.copy_from_slice(card);
            runs.push((at + a, n));
        }
    });
}

/// Stores the runs of a merge ([`merge_piece`]) into title memory: `runs`
/// are (offset, bytes) in `bytes`, whose offset 0 is title address `start`,
/// in order. One [`crate::watch::our_write`] over the runs' cover, from the
/// first run's first byte to the last run's last: the notices of a layer
/// write (final ranges, buffer objects, the title's textures, the fed heap)
/// and the opening of the guarded blocks are made once for the cover, under
/// one hold of the guards' lock, and the runs are written one by one
/// inside it. The notices over the cover are more than was stored, never
/// less: each only makes its consumer take title memory again. The bytes
/// between runs are not written, so the kernel's write watch marks only
/// the pages of runs; a title write between them marks its own.
///
/// What it costs: one kernel write (`crate::host::write_mapped`) per run,
/// all of them inside the one hold of the guards' lock, which a title
/// write to a guarded block anywhere waits for. A stretch of values the
/// card changed in some bytes and not others (floats whose high byte
/// stays) is a run every few bytes ([`STORED`] counts them). The bytes
/// stored; the runs not wholly stored (title memory not writable there,
/// `crate::host::write_mapped`) are added to `failed`, in order.
fn store_runs(start: usize, bytes: &[u8], runs: &[(usize, usize)], failed: &mut Vec<(usize, usize)>) -> usize {
    let (Some(&(first, _)), Some(&(last, n))) = (runs.first(), runs.last()) else {
        return 0;
    };
    let mut stored = 0;
    crate::watch::our_write(start + first, last + n - first, || {
        for &(a, n) in runs {
            if crate::host::write_mapped((start + a) as *mut u8, bytes[a..a + n].as_ptr(), n) {
                stored += n;
            } else {
                failed.push((a, n));
            }
        }
    });
    #[cfg(feature = "diagnostics")]
    for (count, v) in STORED.iter().zip([1, runs.len(), last + n - first, stored]) {
        count.fetch_add(v as u64, Ordering::Relaxed);
    }
    stored
}

/// A relay's reference (`held`, the stretch of the copy's reference that
/// starts at offset `from` of the merged stretch) takes what the card wrote
/// (`now`), except where a run of the merge could not be stored (`failed`,
/// offsets in the merged stretch, in order): there it keeps what it held,
/// so the card's bytes still differ from it and the next merge that looks
/// at the piece (a later flight's relay while a flight declares the range,
/// or a card copy's landing) stores them again. Once the range is done
/// with, a PC copy's snapshot goes, and bytes still not stored are lost.
///
/// The cost where title memory stays unwritable (decommitted under us):
/// every later relay of the range stores those runs again, each through
/// the store's 64 KiB and then 4 KiB pieces, for as long as the range is
/// relayed. The refusal is logged for its first few occurrences and
/// counted after (`race`).
fn take_stored(held: &mut [u8], now: &[u8], from: usize, failed: &[(usize, usize)]) {
    let end = from + held.len();
    let mut at = from;
    for &(a, n) in failed {
        let (a, b) = (a.max(from), (a + n).min(end));
        if a >= b {
            continue;
        }
        if at < a {
            held[at - from..a - from].copy_from_slice(&now[at - from..a - from]);
        }
        at = at.max(b);
    }
    if at < end {
        held[at - from..].copy_from_slice(&now[at - from..]);
    }
}

/// Diagnostics, since the last frame-rate line, of [`store_runs`]: stores,
/// their runs, the bytes from each store's first run to its last, and the
/// bytes stored ([`back_line`] says them).
#[cfg(feature = "diagnostics")]
static STORED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `[from, to)` without the ranges of `skip`, in order.
pub(crate) fn outside(from: usize, to: usize, mut skip: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    skip.sort_unstable();
    let mut out = Vec::new();
    let mut at = from;
    for (a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

/// Visit joined exact reads minus the sorted, disjoint intervals from
/// Pending::overlaps_clamped. A writer may cover several separate reads,
/// so consume it only once its end is behind the cursor.
fn visit_exact_free(
    ranges: &[(usize, usize)],
    busy: &[(usize, usize)],
    mut visit: impl FnMut(usize, usize),
) -> usize {
    let mut skipped = 0;
    let mut i = 0;
    for &(mut at, end) in ranges {
        while let Some(&(lo, hi)) = busy.get(i) {
            if hi <= at {
                i += 1;
                continue;
            }
            if lo >= end {
                break;
            }
            if at < lo {
                visit(at, lo);
                at = lo;
            }
            skipped += hi.min(end) - at;
            at = hi;
            if at >= end {
                break;
            }
        }
        if at < end {
            visit(at, end);
        }
    }
    skipped
}

/// The pieces a shadow copy may read, if taken ranges must be excluded.
#[inline]
fn copy_parts(
    from: usize,
    to: usize,
    window: bool,
    owned: bool,
    skip_taken: bool,
    taken: impl FnOnce() -> Vec<(usize, usize)>,
) -> Option<Vec<(usize, usize)>> {
    if !window || owned || !skip_taken {
        return None;
    }
    let taken = taken();
    (!taken.is_empty()).then(|| outside(from, to, taken))
}

/// Copies only the unowned parts while each ownership guard is held.
#[inline]
fn copy_guarded_parts<G>(
    parts: impl IntoIterator<Item = (usize, usize)>,
    mut guard: impl FnMut(usize, usize) -> Option<G>,
    mut copy: impl FnMut(usize, usize) -> usize,
    mut changed: impl FnMut(usize, usize),
) -> usize {
    let mut copied = 0;
    for (lo, hi) in parts {
        let Some(ownership) = guard(lo, hi - lo) else {
            continue;
        };
        copied += copy(lo, hi);
        drop(ownership);
        changed(lo, hi);
    }
    copied
}

/// Snapshot memory kept for reuse (already touched, so no page faults).
static POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// An empty buffer with room for `n` bytes, from the pool if it has one
/// of about that size: a small copy's snapshot took the 174 MB buffer kept
/// for the big heap's, which then got another, until eight of them were
/// reserved (1.4 GB in one run).
fn pooled(n: usize) -> Vec<u8> {
    if n > SNAPSHOT_POOL_KEPT {
        return Vec::with_capacity(n);
    }
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let most = n.saturating_mul(4).max(1 << 20);
    let fit = pool
        .iter()
        .enumerate()
        .filter(|(_, v)| v.capacity() >= n && v.capacity() <= most)
        .min_by_key(|(_, v)| v.capacity())
        .map(|(i, _)| i);
    let taken = fit.map(|i| pool.swap_remove(i));
    drop(pool);
    let mut v = taken.unwrap_or_else(|| Vec::with_capacity(n));
    v.clear();
    v
}

/// Maximum total capacity (64 MiB) and single-buffer ceiling retained in [`POOL`].
const SNAPSHOT_POOL_KEPT: usize = 64 << 20;

/// Returns a snapshot buffer to the pool: refuses zero-capacity buffers and
/// single buffers larger than [`SNAPSHOT_POOL_KEPT`], keeps at most 8 buffers
/// totaling at most [`SNAPSHOT_POOL_KEPT`] bytes, and drops evictions outside
/// [`POOL`]'s lock.
fn give_back(v: Vec<u8>) {
    return_snapshot(&POOL, v);
}

fn return_snapshot(buffers: &Mutex<Vec<Vec<u8>>>, v: Vec<u8>) {
    if v.capacity() == 0 || v.capacity() > SNAPSHOT_POOL_KEPT {
        return;
    }
    // At most nine candidates, and the largest always fits on its own.
    // Declare before the guard so evictions are freed after unlocking.
    let mut dropped = [const { Vec::new() }; 8];
    {
        let mut pool = buffers.lock().unwrap_or_else(|e| e.into_inner());
        // A full pool is still sorted: taking a buffer reduces its length.
        // Stable sorting would discard the newcomer on an equal capacity.
        if pool.len() == 8 && pool[7].capacity() >= v.capacity() {
            return;
        }
        pool.push(v);
        pool.sort_by_key(|v| std::cmp::Reverse(v.capacity()));
        let mut count = 0;
        if pool.len() > 8 {
            dropped[count] = pool.remove(8);
            count += 1;
        }
        let mut total = 0usize;
        let mut i = 0;
        while i < pool.len() {
            let next = total.saturating_add(pool[i].capacity());
            if next <= SNAPSHOT_POOL_KEPT {
                total = next;
                i += 1;
            } else {
                dropped[count] = pool.remove(i);
                count += 1;
            }
        }
    }
}

const NOT_WATCHED: u8 = 2;

// Fixed-size equality compiles to two SIMD comparisons on Windows x64.
// Only the first or last unequal chunk needs a byte-wise search.
const DIFF_CHUNK: usize = 32;

/// Where `a` and `b` first differ within their common length.
fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    let (offset, a, b) = match a_chunks.iter().zip(b_chunks).position(|(x, y)| x != y) {
        Some(i) => (i * DIFF_CHUNK, &a_chunks[i][..], &b_chunks[i][..]),
        None => (len - a_tail.len(), a_tail, b_tail),
    };
    a.iter().zip(b).position(|(x, y)| x != y).map(|i| offset + i)
}

/// Where `a` and `b` last differ within their common length.
fn last_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    if let Some(i) = a_tail.iter().zip(b_tail).rposition(|(x, y)| x != y) {
        return Some(len - a_tail.len() + i);
    }
    let chunk = a_chunks.iter().zip(b_chunks).rposition(|(x, y)| x != y)?;
    a_chunks[chunk]
        .iter()
        .zip(&b_chunks[chunk])
        .rposition(|(x, y)| x != y)
        .map(|i| chunk * DIFF_CHUNK + i)
}

/// The unit shader writes are looked for and put back in.
const PIECE: usize = 64 << 10;

// The snapshots of a submission's shader-written ranges, and the compare
// that finds what the shaders wrote, run on several threads across ranges.
//
// Both ran range by range on the submitting thread, a range on several
// threads only if it was 16 MiB or more. The ranges left on the CPU's side
// since the big buffers went to the card are small and many: in one run,
// 7,024 declared ranges a frame, 375 MB of them compared after the card
// ran in 563 pieces of work, none of 16 MiB: 51 ms a frame of snapshots
// and 35 ms of comparing, one thread, bound by one core's memory speed.
//
// So a submission's snapshots are noted as it is prepared
// and taken together when its refreshes are done, just before it goes to
// the card ([`take_snapshots`]), and the compares of everything declared
// run together after the card ([`find_all`]), both cut into pieces of
// work of about 1 MiB for a few threads that are kept ([`wide`]). The
// bytes taken and the bytes compared are the same ones: a range's bytes
// cannot change between the moment it is declared and the end of the
// preparing (a declared range is left alone by every refresh, the title's
// own copies write title memory and not the copy, and the card runs the
// lists only afterwards).

type Job = Box<dyn FnOnce() + Send>;

/// Threads kept for [`wide`]: what they are to do, a batch to each call
/// of it, and the word that there is something.
struct Workers {
    jobs: Mutex<Vec<WideBatch>>,
    more: std::sync::Condvar,
    count: usize,
}

/// Reusable lock-free completion barrier for [`wide`]: workers decrement
/// `remaining` atomically without taking a mutex, and the caller spins
/// briefly before parking on `done` using a SeqCst Dekker handoff.
struct WideSync {
    remaining: std::sync::atomic::AtomicUsize,
    parked: std::sync::atomic::AtomicBool,
    spin_us: u64,
    lock: Mutex<()>,
    done: std::sync::Condvar,
}

impl WideSync {
    fn new() -> Self {
        static SPIN_US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        Self {
            spin_us: *SPIN_US.get_or_init(|| {
                if std::env::var("XIAOHU_SHORT_WIDE_SPIN").as_deref() == Ok("1") {
                    5
                } else {
                    50
                }
            }),
            remaining: std::sync::atomic::AtomicUsize::new(0),
            parked: std::sync::atomic::AtomicBool::new(false),
            lock: Mutex::new(()),
            done: std::sync::Condvar::new(),
        }
    }

    #[inline]
    fn finish_one(&self) {
        if self.remaining.fetch_sub(1, Ordering::SeqCst) == 1
            && self.parked.load(Ordering::SeqCst)
        {
            let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            self.done.notify_all();
        }
    }

    fn wait(&self) {
        if self.remaining.load(Ordering::Acquire) == 0 {
            return;
        }
        let spin_start = std::time::Instant::now();
        let mut spins = 0u32;
        loop {
            if self.remaining.load(Ordering::Acquire) == 0 {
                return;
            }
            spins += 1;
            if spins & 63 == 0 && spin_start.elapsed().as_micros() >= u128::from(self.spin_us) {
                break;
            }
            std::hint::spin_loop();
        }
        let mut guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.parked.store(true, Ordering::SeqCst);
        let _noted = crate::stall::doing(
            crate::stall::Doing::WideWait,
            self.remaining.load(Ordering::Relaxed) as u64,
        );
        while self.remaining.load(Ordering::SeqCst) > 0 {
            guard = self.done.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        self.parked.store(false, Ordering::Release);
    }
}

/// RAII guard that guarantees [`WideSync::finish_one`] runs even if a job
/// unwinds, preventing [`WideSync::wait`] from hanging permanently.
struct WideFinishGuard(Option<Arc<WideSync>>);

impl Drop for WideFinishGuard {
    fn drop(&mut self) {
        if let Some(sync) = self.0.take() {
            sync.finish_one();
        }
    }
}

/// The jobs of one call of [`wide`] not yet taken: the call's number, its
/// shared atomic completion barrier, and the jobs (stored directly without
/// per-job wrapper allocations).
struct WideBatch {
    id: u64,
    sync: Arc<WideSync>,
    jobs: std::collections::VecDeque<Job>,
}

thread_local! {
    /// This thread's calls of [`wide`] are counted apart ([`wide_behind`]).
    static WIDE_BEHIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Per-thread reusable [`WideSync`] pool so [`wide`] allocates no
    /// synchronization barrier in steady state.
    static WIDE_SYNC_POOL: std::cell::RefCell<Vec<Arc<WideSync>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn take_wide_sync(count: usize) -> Arc<WideSync> {
    let sync = WIDE_SYNC_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        // Only reuse an entry whose previous workers have dropped their Arc,
        // ensuring zero late `finish_one` touches on a reused barrier.
        if let Some(pos) = pool.iter().position(|s| Arc::strong_count(s) == 1) {
            pool.swap_remove(pos)
        } else {
            Arc::new(WideSync::new())
        }
    });
    sync.parked.store(false, Ordering::Relaxed);
    sync.remaining.store(count, Ordering::Release);
    sync
}

fn return_wide_sync(sync: Arc<WideSync>) {
    WIDE_SYNC_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.len() < 4 {
            pool.push(sync);
        }
    });
}

/// The calling thread's calls of [`wide`] are counted apart from the
/// submitting side's ([`WIDE_POOL`]: the thread that lands flights).
pub(crate) fn wide_behind() {
    WIDE_BEHIND.with(|b| b.set(true));
}

/// Since the last frame-rate line, of [`wide`] calls of more than one job:
/// calls of the submitting side and their wall time (microseconds), the
/// time those callers waited for the kept threads after their own jobs;
/// the same for calls from behind ([`wide_behind`]); jobs of another call
/// run by a caller.
static WIDE_POOL: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// How long submissions stood for the kept threads behind their own jobs, in
/// microseconds: since the start, or in a diagnostics build since the last
/// frame-rate line (for `crate::long_frames`).
pub(crate) fn helpers_waited_us() -> u64 {
    WIDE_POOL[2].load(Ordering::Relaxed)
}

/// [`WIDE_POOL`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn wide_stats() -> [u64; 7] {
    std::array::from_fn(|i| WIDE_POOL[i].swap(0, Ordering::Relaxed))
}

/// The next job: the first batch's; empty batches are let go.
fn next_job(batches: &mut Vec<WideBatch>) -> Option<(Job, Arc<WideSync>)> {
    let pick = batches.iter().position(|b| !b.jobs.is_empty())?;
    let job = batches[pick].jobs.pop_front()?;
    let sync = batches[pick].sync.clone();
    batches.retain(|b| !b.jobs.is_empty());
    Some((job, sync))
}

/// Computes the `xiaohu-wide-*` worker count: `logical / 4` clamped to `2..=6`,
/// capped to `(fast_cores - 1).max(1)` on hybrid CPUs so P-cores are never
/// oversubscribed.
fn wide_worker_count(logical: usize, hybrid_fast_cores: Option<usize>) -> usize {
    let base = (logical / 4).clamp(2, 6);
    match hybrid_fast_cores {
        Some(fast) => base.min(fast.saturating_sub(1).max(1)),
        None => base,
    }
}

fn workers() -> &'static Workers {
    static WORKERS: std::sync::OnceLock<Workers> = std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let workers = WORKERS.get_or_init(|| {
        let logical = xiaohu_core::sim_pc::logical_processors(16);
        let count = wide_worker_count(logical, xiaohu_core::threads::hybrid_fast_cores());
        Workers {
            jobs: Mutex::new(Vec::new()),
            more: std::sync::Condvar::new(),
            count,
        }
    });
    STARTED.call_once(|| {
        for i in 0..workers.count {
            let _ = std::thread::Builder::new().name(format!("xiaohu-wide-{i}")).spawn(move || {
                xiaohu_tracy::thread_name(&format!("xiaohu-wide-{i}"));
                crate::host::frame_thread();
                let workers = WORKERS.get().expect("made above");
                loop {
                    let (job, sync) = {
                        let mut jobs = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
                        let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                        loop {
                            if let Some(item) = next_job(&mut jobs) {
                                break item;
                            }
                            jobs = workers.more.wait(jobs).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let _zone = xiaohu_tracy::zone!("refresh job");
                    let _finish = WideFinishGuard(Some(sync));
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                        tracing::error!(worker = i, "shadow: xiaohu-wide worker job panicked");
                    }
                }
            });
        }
    });
    workers
}

/// Runs `jobs` on the kept threads and on this one, and returns when all
/// of them are done. The jobs copy and compare memory; they do not panic.
fn wide(jobs: Vec<Job>) {
    let _zone = xiaohu_tracy::zone!("refreshes spread over threads");
    let count = jobs.len();
    if count < 2 {
        for job in jobs {
            job();
        }
        return;
    }
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let id = CALLS.fetch_add(1, Ordering::Relaxed);
    let behind = WIDE_BEHIND.with(|b| b.get());
    let started = std::time::Instant::now();
    let workers = workers();
    let sync = take_wide_sync(count);
    {
        let mut queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
        queue.push(WideBatch {
            id,
            sync: sync.clone(),
            jobs: std::collections::VecDeque::from(jobs),
        });
    }
    let wake = (count - 1).min(workers.count);
    if wake >= workers.count {
        workers.more.notify_all();
    } else {
        for _ in 0..wake {
            workers.more.notify_one();
        }
    }
    loop {
        let item = {
            let mut queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
            // Whatever is at the head of the line.
            let foreign = queue.iter().position(|b| !b.jobs.is_empty()).is_some_and(|i| queue[i].id != id);
            let item = next_job(&mut queue);
            if foreign && item.is_some() {
                WIDE_POOL[6].fetch_add(1, Ordering::Relaxed);
            }
            item
        };
        match item {
            Some((job, item_sync)) => {
                let _zone = xiaohu_tracy::zone!("refresh job");
                let _finish = WideFinishGuard(Some(item_sync));
                job();
            }
            None => break,
        }
    }
    let ran = started.elapsed();
    sync.wait();
    return_wide_sync(sync);
    let at = if behind { 3 } else { 0 };
    WIDE_POOL[at].fetch_add(1, Ordering::Relaxed);
    WIDE_POOL[at + 1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    WIDE_POOL[at + 2].fetch_add(started.elapsed().saturating_sub(ran).as_micros() as u64, Ordering::Relaxed);
}

/// [`wide`], for the host's own work on host copies (a submission's
/// refreshes, the merge of what shaders wrote to card copies).
pub(crate) fn wide_run(jobs: Vec<Box<dyn FnOnce() + Send>>) {
    wide(jobs);
}

/// About this many bytes to a piece of work for [`wide`].
const WIDE_JOB: usize = 1 << 20;

/// The snapshots noted while a submission is prepared
/// (from, to, bytes), taken by [`take_snapshots`].
static SNAPS: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

/// When a submission's refreshes are done and before its lists go to the
/// card: takes the snapshots [`Shadow::writing`] noted.
pub(crate) fn take_snapshots() {
    let _zone = xiaohu_tracy::zone!("snapshots of ranges shaders may write");
    let snaps = std::mem::take(&mut *SNAPS.lock().unwrap_or_else(|e| e.into_inner()));
    if snaps.is_empty() {
        return;
    }
    RACE[6].fetch_add(snaps.len() as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    let _timed = crate::copystat::deep_checks().then(|| Timed(std::time::Instant::now(), 9));
    #[cfg(feature = "diagnostics")]
    SNAP_STATS[8].fetch_add(1, Ordering::Relaxed);
    copy_snapshots(snaps);
}

/// Off-submit-thread variant of [`take_snapshots`] for
/// `XIAOHU_UPLOAD_PREP_OFFTHREAD`: dispatches snapshot copy jobs to
/// `xiaohu-upload-prep-*` workers and returns a [`crate::upload_prep::PrepHandle`]
/// so copying overlaps with `texture_send`, `small_and_heap_send`, and
/// `card_before` before joining ahead of `ExecuteCommandLists`.
pub(crate) fn take_snapshots_offthread() -> Option<crate::upload_prep::PrepHandle> {
    let _zone = xiaohu_tracy::zone!("snapshots of ranges shaders may write (off-thread)");
    let snaps = std::mem::take(&mut *SNAPS.lock().unwrap_or_else(|e| e.into_inner()));
    if snaps.is_empty() {
        return None;
    }
    RACE[6].fetch_add(snaps.len() as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    SNAP_STATS[8].fetch_add(1, Ordering::Relaxed);
    crate::upload_prep::spawn_batch(
        crate::upload_prep::Kind::ShadowSnapshot,
        copy_jobs(snaps),
    )
}

/// Diagnostics, since the last frame-rate line: refreshes around declared
/// ranges ([`Shadow::update`]) and the gaps they refreshed.
#[cfg(feature = "diagnostics")]
static GAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`GAPS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn gaps_stats() -> [u64; 2] {
    std::array::from_fn(|i| GAPS[i].swap(0, Ordering::Relaxed))
}

/// Diagnostics, since the last frame-rate line, of [`Shadow::writing`]:
/// calls (0), declared ranges they found in the copy (1), microseconds
/// waiting for the lock of `pending` (2), of the flights' counts (3), of
/// `before` (4), (5 unused); snapshot buffers made (6) and
/// the microseconds that took (7); [`take_snapshots`] calls (8) and their
/// microseconds (9); bytes noted for snapshots (10); flights' counted
/// ranges the calls found (11); calls that found the snapshot's memory
/// without `before`'s lock (12).
#[cfg(feature = "diagnostics")]
static SNAP_STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// [`SNAP_STATS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn snap_stats() -> [u64; 13] {
    std::array::from_fn(|i| SNAP_STATS[i].swap(0, Ordering::Relaxed))
}

/// Diagnostics: adds the microseconds since its start to [`SNAP_STATS`]'s
/// slot when dropped.
#[cfg(feature = "diagnostics")]
struct Timed(std::time::Instant, usize);

#[cfg(feature = "diagnostics")]
impl Drop for Timed {
    fn drop(&mut self) {
        SNAP_STATS[self.1].fetch_add(self.0.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// `m` locked; with diagnostics, the time spent waiting for it (only when
/// it was held) counted in [`SNAP_STATS`]'s slot `slot`.
fn locked<T>(m: &Mutex<T>, slot: usize) -> std::sync::MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            #[cfg(feature = "diagnostics")]
            let waiting = crate::copystat::deep_checks().then(std::time::Instant::now);
            let g = m.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "diagnostics")]
            if let Some(waiting) = waiting {
                SNAP_STATS[slot].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = slot;
            g
        }
    }
}

/// Copy one `(src, dst, len)` snapshot range.
#[inline]
fn copy_snapshot_part((src, dst, len): (usize, usize, usize)) {
    if len != 0 {
        // SAFETY: writing_many carves disjoint snapshot destinations
        // separate from the source mappings. Both stay live until
        // copy_back_done, after this submission's copies have finished.
        unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len) };
    }
}

/// Copy the ranges noted by [`Shadow::writing_many`] before submission.
/// A batch fitting in one job already runs on the caller in [`wide`].
fn copy_snapshots(copies: Vec<(usize, usize, usize)>) {
    if copies.iter().try_fold(WIDE_JOB, |room, &(_, _, len)| room.checked_sub(len)).is_some() {
        copies.into_iter().for_each(copy_snapshot_part);
        return;
    }
    wide(copy_jobs(copies));
}

/// `copies` (from, to, bytes) as pieces of work of about [`WIDE_JOB`]
/// bytes each: long ones cut, short ones together.
fn copy_jobs(copies: Vec<(usize, usize, usize)>) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<(usize, usize, usize)> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<(usize, usize, usize)>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if !group.is_empty() {
            jobs.push(Box::new(move || group.into_iter().for_each(copy_snapshot_part)));
        }
    };
    for (src, dst, len) in copies {
        let mut at = 0;
        while at < len {
            let n = (WIDE_JOB - bytes).min(len - at);
            // A whole job from one range needs no group allocation.
            if n == WIDE_JOB {
                let part = (src + at, dst + at, n);
                jobs.push(Box::new(move || copy_snapshot_part(part)));
                at += n;
                continue;
            }
            group.push((src + at, dst + at, n));
            at += n;
            bytes += n;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    jobs
}

/// For each of `work` (a copy not in the card's memory
/// and a range `[address, end)` its shaders may have written, declared and
/// not yet done), the 64 KiB pieces that differ from the snapshot, as
/// [`Shadow::copy_back_with`] takes them; found on several threads.
pub(crate) fn find_all(work: &[(Arc<Shadow>, usize, usize)]) -> Vec<Vec<(usize, usize)>> {
    let _zone = xiaohu_tracy::zone!("what shaders wrote: find changed pieces");
    let scans = work
        .iter()
        .map(|(shadow, address, end)| {
            let (from, to) = shadow.inside(*address, end.saturating_sub(*address));
            if shadow.mapped {
                mapped_read(1, to.saturating_sub(from));
            }
            // The snapshot's memory stays until the range is done with
            // (`copy_back_done`), which comes after this.
            match shadow.before.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                Some(before) => (shadow.data as usize, before.as_ptr() as usize, shadow.start as usize, from, to),
                None => {
                    if from < to {
                        let id = shadow.id;
                        race(4, || format!("copy {id}: compare of {address:#x}..{end:#x} found no snapshot"));
                    }
                    (0, 0, 0, 0, 0)
                }
            }
        })
        .collect();
    find_pieces(scans)
}

/// For each of `scans` (where a copy's bytes are, where its snapshot's
/// are, the title address the copy starts at, offsets from and to): the
/// 64 KiB pieces (cut at multiples of 64 KiB of title memory, as
/// [`Shadow::differing`] cuts them) of `[from, to)` whose bytes differ, as
/// (offset, bytes) in order. On several threads ([`wide`]), in pieces of
/// work of about [`WIDE_JOB`] bytes that hold whole pieces.
fn find_pieces(scans: Vec<(usize, usize, usize, usize, usize)>) -> Vec<Vec<(usize, usize)>> {
    let compare = |(data, before, start, from, to): (usize, usize, usize, usize, usize)| {
        let mut pieces = Vec::new();
        let mut at = from;
        while at < to {
            let n = (PIECE - (start + at) % PIECE).min(to - at);
            // SAFETY: inside the copy's mapping and its snapshot
            // (which holds the copy's bytes at the copy's offsets);
            // nothing writes either while a submission's results
            // are compared.
            let (now, old) = unsafe {
                (
                    std::slice::from_raw_parts((data + at) as *const u8, n),
                    std::slice::from_raw_parts((before + at) as *const u8, n),
                )
            };
            if now != old {
                pieces.push((at, n));
            }
            at += n;
        }
        pieces
    };

    // A single job already runs on the caller in `wide`. Keep that path
    // local and produce each scan's result directly, including empty scans.
    let fits = scans.iter().try_fold(WIDE_JOB, |room, &(_, _, _, from, to)| {
        room.checked_sub(to.saturating_sub(from))
    });
    if fits.is_some() {
        return scans.into_iter().map(compare).collect();
    }

    // What a job finds: (which scan, its place among that scan's jobs, the
    // pieces).
    type Found = Vec<(usize, usize, Vec<(usize, usize)>)>;
    // A job's part of a scan: the scan, then which and place.
    type Part = (usize, usize, usize, usize, usize, usize, usize);
    let found: Arc<Mutex<Found>> = Arc::default();
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<Part> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<Part>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if group.is_empty() {
            return;
        }
        let found = found.clone();
        jobs.push(Box::new(move || {
            let mut mine: Found = Vec::with_capacity(group.len());
            for (data, before, start, from, to, which, place) in group {
                let pieces = compare((data, before, start, from, to));
                mine.push((which, place, pieces));
            }
            found.lock().unwrap_or_else(|e| e.into_inner()).extend(mine);
        }));
    };
    let count = scans.len();
    for (which, (data, before, start, from, to)) in scans.into_iter().enumerate() {
        let (mut at, mut place) = (from, 0);
        while at < to {
            // Cut where pieces end, so that every job sees whole pieces.
            let room = (WIDE_JOB - bytes).max(PIECE);
            let mut next = (at + room).min(to);
            if next < to {
                next -= (start + next) % PIECE;
                if next <= at {
                    next = (at + PIECE - (start + at) % PIECE).min(to);
                }
            }
            group.push((data, before, start, at, next, which, place));
            bytes += next - at;
            place += 1;
            at = next;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    wide(jobs);
    let mut found = std::mem::take(&mut *found.lock().unwrap_or_else(|e| e.into_inner()));
    found.sort_unstable_by_key(|f| (f.0, f.1));
    let mut out = vec![Vec::new(); count];
    for (which, _, pieces) in found {
        if out[which].is_empty() {
            out[which] = pieces;
        } else {
            out[which].extend(pieces);
        }
    }
    out
}

/// Since the last frame-rate line, of the shader-written ranges looked for
/// on the CPU (copies not in the card's memory): bytes snapshotted in
/// windows outside buffers and in title buffers' copies; bytes compared in
/// windows, in buffers' copies, and of those in copies of 1 MiB or more;
/// ranges compared in windows and in buffers' copies.
static BACK_CLASS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// For the frame-rate line: where the CPU's search for shader writes goes
/// (per frame). A copy of a title buffer can go to the card's memory,
/// where the card does the search ([`CARD_LEAST`]); a
/// window outside buffers cannot as the code stands.
pub(crate) fn back_line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let s = STORED.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
        if s[0] > 0.0 {
            tracing::debug!(
                "what the card changed, stored into title memory per frame: {:.1} stores of {:.1} runs, {:.1} KB stored \
                 of {:.1} KB from each store's first run to its last",
                s[0],
                s[1],
                s[3] / 1024.0,
                s[2] / 1024.0,
            );
        }
    }
    let c: Vec<f64> = BACK_CLASS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if c.iter().all(|&v| v == 0.0) {
        return;
    }
    let mb = |v: f64| v / (1 << 20) as f64;
    tracing::debug!(
        "shader writes looked for on the CPU per frame: {:.1} MB compared in {:.0} ranges of windows outside buffers ({:.1} MB \
         snapshotted), {:.1} MB in {:.0} ranges of title buffers' copies ({:.1} MB snapshotted), of them {:.1} MB in copies \
         of 1 MiB or more (the card would look there)",
        mb(c[2]),
        c[5],
        mb(c[0]),
        mb(c[3]),
        c[6],
        mb(c[1]),
        mb(c[4]),
    );
}

/// What [`Shadow::copy_back_with`] does with a piece that differs from the
/// snapshot: `host` is the copy's bytes there, `old` the snapshot's. From
/// the first byte that differs to the last, title memory is read into
/// `title` (scratch, sized to that stretch) by `read` (the stretch's offset
/// in the piece, where to), the GPU's bytes are put in ([`merge_piece`])
/// and `host` takes the result. The stretch's offset in the piece, with
/// `runs` (scratch) holding the runs to store, as offsets in the stretch
/// (the bytes are `title`'s); none if nothing differs or title memory is
/// not there.
fn back_piece(
    host: &mut [u8],
    old: &[u8],
    title: &mut Vec<u8>,
    runs: &mut Vec<(usize, usize)>,
    read: impl FnOnce(usize, &mut [u8]) -> bool,
) -> Option<usize> {
    // From the first byte that differs to the last: title memory is read
    // there only (a shader that sets a few words of a piece cost a read, a
    // walk and a write of all 64 KiB of it).
    let first = first_difference(host, old)?;
    let last = last_difference(host, old).unwrap_or(first);
    let n = last + 1 - first;
    let (host, old) = (&mut host[first..=last], &old[first..=last]);
    title.clear();
    title.resize(n, 0);
    if !read(first, title) {
        return None;
    }
    // Title memory with the GPU's bytes put in; the copy takes the title's
    // bytes in turn (a title write after the read marks its page written,
    // and the copy's next refresh takes it).
    runs.clear();
    merge_piece(host, old, title, 0, runs);
    host.copy_from_slice(title);
    (!runs.is_empty()).then_some(first)
}

/// Since the last frame-rate line, of [`Shadow::merge_under_writes`]: pages
/// compared, changed runs put in, and their bytes.
static MERGED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// [`MERGED`], taken.
pub(crate) fn merged_stats() -> [u64; 3] {
    [0, 1, 2].map(|i| MERGED[i].swap(0, Ordering::Relaxed))
}

/// Visits the runs of bytes where `now` differs from `was` (of one length), as
/// (offset, bytes) in order: every differing byte is in a run and no equal
/// byte is. Dispatches to an AVX2 fast path when supported at runtime, else
/// (any other x86_64 CPU, 16 bytes or more) to SSE2, which every x86_64 CPU has.
fn for_each_change(now: &[u8], was: &[u8], emit: impl FnMut(usize, usize)) {
    #[cfg(target_arch = "x86_64")]
    {
        let n = now.len().min(was.len());
        if n >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-verified AVX2 support above.
            return unsafe { for_each_change_avx2(now, was, emit) };
        }
        if n >= 16 {
            // SAFETY: SSE2 is part of the x86_64 baseline.
            return unsafe { for_each_change_sse2(now, was, emit) };
        }
    }
    for_each_change_scalar(now, was, emit)
}

/// Callers that update an input slice need the complete list before writing.
fn changed_runs(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    for_each_change(now, was, |a, n| runs.push((a, n)));
    runs
}

/// # Safety
/// The caller must ensure the processor supports SSE2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn for_each_change_sse2(now: &[u8], was: &[u8], mut emit: impl FnMut(usize, usize)) {
    use std::arch::x86_64::{__m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8};

    let n = now.len().min(was.len());
    let now_ptr = now.as_ptr();
    let was_ptr = was.as_ptr();
    let mut i = 0;
    while i < n {
        // Skip equal bytes 16 at a time using SSE2 unaligned loads.
        while i + 16 <= n {
            // SAFETY: i + 16 <= n <= now.len(), was.len(), and _mm_loadu_si128
            // permits arbitrary byte alignment.
            let eq = unsafe {
                let a = _mm_loadu_si128(now_ptr.add(i) as *const __m128i);
                let b = _mm_loadu_si128(was_ptr.add(i) as *const __m128i);
                _mm_movemask_epi8(_mm_cmpeq_epi8(a, b)) as u16
            };
            if eq == u16::MAX {
                i += 16;
            } else {
                i += (!eq).trailing_zeros() as usize;
                break;
            }
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        // Skip differing bytes 16 at a time using SSE2 unaligned loads.
        while i + 16 <= n {
            // SAFETY: i + 16 <= n <= now.len(), was.len().
            let eq = unsafe {
                let a = _mm_loadu_si128(now_ptr.add(i) as *const __m128i);
                let b = _mm_loadu_si128(was_ptr.add(i) as *const __m128i);
                _mm_movemask_epi8(_mm_cmpeq_epi8(a, b)) as u16
            };
            if eq == 0 {
                i += 16;
            } else {
                i += eq.trailing_zeros() as usize;
                break;
            }
        }
        while i < n && now[i] != was[i] {
            i += 1;
        }
        emit(first, i - first);
    }
}

fn for_each_change_scalar(now: &[u8], was: &[u8], mut emit: impl FnMut(usize, usize)) {
    let n = now.len().min(was.len());
    let mut i = 0;
    while i < n {
        // Equal bytes, eight at a time while they last.
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i < n && now[i] != was[i] {
            i += 1;
        }
        emit(first, i - first);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn equal_mask_avx2(a: *const u8, b: *const u8, at: usize) -> u32 {
    use std::arch::x86_64::{__m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8};
    // SAFETY: caller guarantees AVX2 and `at + 32` is within both slices.
    unsafe {
        let x = _mm256_loadu_si256(a.add(at).cast::<__m256i>());
        let y = _mm256_loadu_si256(b.add(at).cast::<__m256i>());
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(x, y)) as u32
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn common_prefix_avx2(a: &[u8], b: &[u8]) -> usize {
    use std::arch::x86_64::{
        __m256i, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
    };
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut at = 0usize;
    while at + 128 <= n {
        // SAFETY: `at + 128 <= n <= a.len().min(b.len())`.
        let all_eq = unsafe {
            let c0 = _mm256_cmpeq_epi8(
                _mm256_loadu_si256(pa.add(at).cast::<__m256i>()),
                _mm256_loadu_si256(pb.add(at).cast::<__m256i>()),
            );
            let c1 = _mm256_cmpeq_epi8(
                _mm256_loadu_si256(pa.add(at + 32).cast::<__m256i>()),
                _mm256_loadu_si256(pb.add(at + 32).cast::<__m256i>()),
            );
            let c2 = _mm256_cmpeq_epi8(
                _mm256_loadu_si256(pa.add(at + 64).cast::<__m256i>()),
                _mm256_loadu_si256(pb.add(at + 64).cast::<__m256i>()),
            );
            let c3 = _mm256_cmpeq_epi8(
                _mm256_loadu_si256(pa.add(at + 96).cast::<__m256i>()),
                _mm256_loadu_si256(pb.add(at + 96).cast::<__m256i>()),
            );
            let combined = _mm256_and_si256(_mm256_and_si256(c0, c1), _mm256_and_si256(c2, c3));
            _mm256_movemask_epi8(combined) as u32
        };
        if all_eq != u32::MAX {
            break;
        }
        at += 128;
    }
    while at + 32 <= n {
        // SAFETY: `at + 32 <= n` and AVX2 is enabled.
        let eq_mask = unsafe { equal_mask_avx2(pa, pb, at) };
        if eq_mask != u32::MAX {
            return at + (!eq_mask).trailing_zeros() as usize;
        }
        at += 32;
    }
    while at < n && a[at] == b[at] {
        at += 1;
    }
    at
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn differing_prefix_avx2(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut at = 0usize;
    while at + 32 <= n {
        // SAFETY: `at + 32 <= n` and AVX2 is enabled.
        let eq_mask = unsafe { equal_mask_avx2(pa, pb, at) };
        if eq_mask != 0 {
            return at + eq_mask.trailing_zeros() as usize;
        }
        at += 32;
    }
    while at < n && a[at] != b[at] {
        at += 1;
    }
    at
}

/// # Safety
/// The caller must ensure the processor supports AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn for_each_change_avx2(now: &[u8], was: &[u8], mut emit: impl FnMut(usize, usize)) {
    let n = now.len().min(was.len());
    let mut i = 0usize;
    while i < n {
        // SAFETY: AVX2 is enabled on this function.
        i += unsafe { common_prefix_avx2(&now[i..n], &was[i..n]) };
        if i >= n {
            break;
        }
        let first = i;
        // SAFETY: AVX2 is enabled on this function.
        i += unsafe { differing_prefix_avx2(&now[i..n], &was[i..n]) };
        emit(first, i - first);
    }
}

/// Host copies alive (also those only a list, a descriptor pass or a
/// snapshot still holds) and the bytes of title memory they copy.
pub(crate) static LIVE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Of them, copies of memory the GPU owns ([`Shadow::owned`]): how many,
/// their buffers' bytes in the card's memory, and how many are windows
/// outside buffers.
static OWNED_LIVE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the reservations' lines: [`OWNED_LIVE`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn owned_copies() -> [u64; 3] {
    std::array::from_fn(|i| OWNED_LIVE[i].load(Ordering::Relaxed))
}

/// For the alias pool's line (`crate::regions::log_pool`): the copies of
/// memory the GPU owns that start in `[from, to)` and are not taken
/// buffers' ([`Shadow::owned`]), each once: its title memory (start,
/// length) and whether it is a window outside buffers. Read only.
#[cfg(feature = "diagnostics")]
pub(crate) fn owned_in(from: u64, to: u64) -> Vec<(u64, u64, bool)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut add = |s: &Arc<Shadow>| {
        if s.owned && !s.taken && !s.fed && !s.pieces && s.uploaded.is_none() && seen.insert(Arc::as_ptr(s) as usize) {
            out.push((s.start, s.len, s.window));
        }
    };
    for entry in buffers().range((from, 0)..(to, 0)) {
        if let Some(s) = &entry.1.shadow {
            add(s);
        }
    }
    for s in LOOSE.lock().unwrap_or_else(|e| e.into_inner()).range((from, 0)..(to, 0)) {
        add(s.1);
    }
    out
}

/// Of them, copies of taken buffers of the write-combined heap
/// ([`Shadow::taken`]): how many, and their buffers' bytes in the card's
/// memory.
static TAKEN_LIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the write-combined heap's lines: [`TAKEN_LIVE`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn taken_copies() -> [u64; 2] {
    std::array::from_fn(|i| TAKEN_LIVE[i].load(Ordering::Relaxed))
}

/// Copies of buffer objects of `crate::bufobj` ([`Shadow::uploaded_copy`]): how
/// many, and their buffers' bytes in the card's memory. Not among
/// [`OWNED_LIVE`].
static UPLOADED_LIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the buffer objects' lines: [`UPLOADED_LIVE`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn uploaded_copies() -> [u64; 2] {
    std::array::from_fn(|i| UPLOADED_LIVE[i].load(Ordering::Relaxed))
}

impl Drop for Shadow {
    fn drop(&mut self) {
        // Never counted (`Shadow::pieces`).
        if self.pieces {
            return;
        }
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(self.len, Ordering::Relaxed);
        let window = self.window;
        if self.mapped {
            MAPPED[0].fetch_sub(self.len, Ordering::Relaxed);
        }
        if self.uploaded.is_some() {
            UPLOADED_LIVE[0].fetch_sub(1, Ordering::Relaxed);
            UPLOADED_LIVE[1].fetch_sub(self.host_bytes(), Ordering::Relaxed);
        } else if self.fed {
            // Not among the copies of memory the GPU owns.
        } else if self.owned {
            OWNED_LIVE[0].fetch_sub(1, Ordering::Relaxed);
            OWNED_LIVE[1].fetch_sub(self.host_bytes(), Ordering::Relaxed);
            if window {
                OWNED_LIVE[2].fetch_sub(1, Ordering::Relaxed);
            }
            if self.taken {
                TAKEN_LIVE[0].fetch_sub(1, Ordering::Relaxed);
                TAKEN_LIVE[1].fetch_sub(self.host_bytes(), Ordering::Relaxed);
            }
        } else if self.card.is_none() && !window && !self.mapped && self.len.next_multiple_of(1 << 16) < CARD_LEAST {
            SMALL[0].fetch_sub(1, Ordering::Relaxed);
        }
        if let Some(card) = &mut self.card {
            CARD_BYTES[0].fetch_sub(card.size, Ordering::Relaxed);
            if card.before.get_mut().unwrap_or_else(|e| e.into_inner()).is_some() {
                CARD_BYTES[1].fetch_sub(card_hash_bytes(card.size), Ordering::Relaxed);
            }
        }
    }
}

/// The 64 KiB pieces, cut at multiples of 64 KiB of title memory, that
/// hold offsets `[from, to)` of a copy of memory from `start` on
/// (`from < to`); piece 0 holds offset 0.
fn pieces_of(start: usize, from: usize, to: usize) -> std::ops::Range<usize> {
    let first = start / PIECE;
    (start + from) / PIECE - first..(start + to - 1) / PIECE - first + 1
}

/// The offsets that piece `piece` holds of a copy of `len` bytes of memory
/// from `start` on.
fn piece_at(start: usize, len: usize, piece: usize) -> (usize, usize) {
    let first = start / PIECE;
    let lo = ((first + piece) * PIECE).saturating_sub(start);
    let hi = ((first + piece + 1) * PIECE - start).min(len);
    (lo, hi)
}

/// Copies of windows outside buffers let go since the start, and their
/// bytes.
static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the memory line: the windows let go since the start and their
/// bytes, and of the bytes of the windows alive, how many lie between the
/// lowest and the highest address ever asked for in each.
#[cfg(feature = "diagnostics")]
pub(crate) fn windows() -> [u64; 3] {
    let asked: u64 = {
        let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
        loose
            .values()
            .map(|s| {
                let low = s.asked[0].load(Ordering::Relaxed);
                let high = s.asked[1].load(Ordering::Relaxed);
                high.saturating_sub(low)
            })
            .sum()
    };
    [LET_GO[0].load(Ordering::Relaxed), LET_GO[1].load(Ordering::Relaxed), asked]
}

/// For the memory line, of the windows alive: the bytes of their pages
/// ever copied from title memory (the rest of each window is memory the
/// host zeroed and nothing read: what a window made no bigger than what is
/// read would not hold); the windows a descriptor slot shows and their
/// bytes (they stay until the title writes the slot again); the windows a
/// list or a pass over the heap holds and their bytes; and the windows
/// asked for without a length (root views) and their bytes.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_use() -> [u64; 7] {
    let mut out = [0u64; 7];
    let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
    for s in loose.values() {
        let copied = s.copied.lock().unwrap_or_else(|e| e.into_inner());
        let pages = copied.iter().filter(|&&at| at != 0).count() as u64;
        out[0] += (pages * PAGE as u64).min(s.len);
        if crate::host::references(&s.buffer) > 1 {
            out[1] += 1;
            out[2] += s.len;
        }
        if Arc::strong_count(s) > 1 {
            out[3] += 1;
            out[4] += s.len;
        }
        if s.unsized_asks.load(Ordering::Relaxed) > 0 {
            out[5] += 1;
            out[6] += s.len;
        }
    }
    out
}

/// Lets go of the copies of windows outside buffers that nothing names any
/// more. They were never freed, and the world's streaming keeps asking for
/// new ones: 648 windows (2.8 GB) when the cutscene began, 974 (4.3 GB)
/// eight minutes later. A window goes when
/// - only the table of windows holds its copy: no list not yet reset reads
///   or writes it, no pass over the heap keeps its range, no submission is
///   comparing it;
/// - only the copy holds its host buffer: no descriptor slot views it (a
///   slot keeps the buffer it views, `HostHeap::kept`), so no draw can read
///   it through a slot made earlier;
/// - nothing asked for it for `IDLE_MS` and `IDLE_FRAMES` frames.
///
/// The next read of that memory makes a new copy and copies the window
/// again. Called before a submission starts, by the thread that submits.
/// Per-sweep loose-window eviction cap: `32` normally, raised to `128` when
/// available physical RAM drops below `2 GiB`.
fn eviction_cap_for(avail_phys: Option<u64>) -> usize {
    const MAX_EVICTIONS_PER_SWEEP: usize = 32;
    const MAX_EVICTIONS_LOW_RAM: usize = 128;
    const LOW_AVAIL_RAM: u64 = 2 << 30;
    if avail_phys.is_some_and(|b| b < LOW_AVAIL_RAM) {
        MAX_EVICTIONS_LOW_RAM
    } else {
        MAX_EVICTIONS_PER_SWEEP
    }
}

/// Maximum loose-shadow map entries inspected per budgeted sweep slice
/// (`XIAOHU_SWEEP_BUDGET`) before carrying the rest to the next frame.
const SHADOW_SWEEP_SLICE_ITEMS: usize = 256;

static IDLE_SWEEP_CURSOR: Mutex<Option<(u64, u64)>> = Mutex::new(None);
static IDLE_SWEEP_BACKLOG: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether a budgeted `shadow::let_go_idle` scan has remaining entries carried
/// to the next frame.
#[inline]
pub(crate) fn has_idle_sweep_backlog() -> bool {
    IDLE_SWEEP_BACKLOG.load(Ordering::Relaxed)
}

/// Budgeted, resumable variant of [`let_go_idle`] for `XIAOHU_SWEEP_BUDGET`.
/// Inspects at most [`SHADOW_SWEEP_SLICE_ITEMS`] entries per slice (or until
/// `budget_us` elapses from `start`, unless `force_finish` is set) and carries
/// the remaining `LOOSE` range to the next frame via an ordered key cursor.
/// Uses the exact same eviction predicate as [`let_go_idle`], so nothing is
/// ever freed earlier than today — only later.
/// Returns `true` if more entries remain for a later slice.
pub(crate) fn let_go_idle_budgeted(
    start: std::time::Instant,
    budget_us: u64,
    force_finish: bool,
) -> bool {
    let _zone = xiaohu_tracy::zone!("shadow: let_go_idle_budgeted");
    let mut cursor = IDLE_SWEEP_CURSOR.lock().unwrap_or_else(|e| e.into_inner());
    let max_items = if force_finish { usize::MAX } else { SHADOW_SWEEP_SLICE_ITEMS };
    let more = let_go_idle_budgeted_from(
        &LOOSE,
        &CARDED,
        &mut cursor,
        max_items,
        || !force_finish && start.elapsed().as_micros() as u64 >= budget_us,
        idle_window_test,
        retire_idle,
    );
    IDLE_SWEEP_BACKLOG.store(more, Ordering::Relaxed);
    more
}

fn let_go_idle_budgeted_from<T, F: Fn(&T) -> bool>(
    loose: &Mutex<BTreeMap<(u64, u64), Arc<T>>>,
    carded: &Mutex<Vec<std::sync::Weak<T>>>,
    cursor: &mut Option<(u64, u64)>,
    max_items: usize,
    mut budget_expired: impl FnMut() -> bool,
    prepare: impl FnOnce() -> F,
    retire: impl FnOnce(Vec<Arc<T>>),
) -> bool {
    // Skip memory queries on an empty map and keep them outside the map lock.
    if loose.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        *cursor = None;
        return false;
    }
    let idle = prepare();
    let (gone, next_cursor) = {
        let mut map = loose.lock().unwrap_or_else(|e| e.into_inner());
        let mut to_remove = Vec::new();
        let mut scanned = 0usize;
        let mut last_key = None;
        let mut stopped_early = false;
        let bounds = match *cursor {
            Some(c) => (std::ops::Bound::Excluded(c), std::ops::Bound::Unbounded),
            None => (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded),
        };
        for (&k, s) in map.range(bounds) {
            if scanned > 0
                && (scanned >= max_items || (scanned & 31 == 0 && budget_expired()))
            {
                stopped_early = true;
                break;
            }
            if Arc::strong_count(s) == 1 && idle(s) {
                to_remove.push(k);
            }
            last_key = Some(k);
            scanned += 1;
        }
        let mut gone = Vec::with_capacity(to_remove.len());
        for k in to_remove {
            if let Some(s) = map.remove(&k) {
                gone.push(s);
            }
        }
        let next = if stopped_early { last_key } else { None };
        (gone, next)
    };
    *cursor = next_cursor;
    if !gone.is_empty() {
        retire(gone);
    }
    if next_cursor.is_none()
        && let Ok(mut carded) = carded.try_lock()
    {
        carded.retain(|weak| weak.strong_count() > 0);
    }
    next_cursor.is_some()
}

pub(crate) fn let_go_idle() {
    let _zone = xiaohu_tracy::zone!("shadow: let_go_idle");
    let_go_idle_from(&LOOSE, &CARDED, idle_window_test, retire_idle);
}

fn idle_window_test() -> impl Fn(&Shadow) -> bool {
    const IDLE_FRAMES: u64 = 4;
    let avail_ram = crate::host::available_physical_ram();
    let idle_ms = crate::host::ram_idle_ms(avail_ram);
    let remaining = std::cell::Cell::new(eviction_cap_for(avail_ram));
    // With the card's memory at its target, a window whose copy is in
    // it goes after the shortest wait, whatever the PC's memory says.
    let vram_tight = crate::cardmem::figures().is_some_and(|f| f.used + f.reserve() >= f.target());
    let vram_idle_ms = if vram_tight { idle_ms.min(2_000) } else { idle_ms };
    move |s| {
        if remaining.get() == 0 {
            return false;
        }
        let limit_ms = if s.mapped || s.card.is_some() { vram_idle_ms } else { idle_ms };
        let hit = !s.owned
            && crate::host::long_ago(s.used.load(Ordering::Relaxed), limit_ms, IDLE_FRAMES)
            && crate::host::references(&s.buffer) == 1;
        if hit {
            remaining.set(remaining.get() - 1);
        }
        hit
    }
}

fn let_go_idle_from<T, F: Fn(&T) -> bool>(
    loose: &Mutex<BTreeMap<(u64, u64), Arc<T>>>,
    carded: &Mutex<Vec<std::sync::Weak<T>>>,
    prepare: impl FnOnce() -> F,
    retire: impl FnOnce(Vec<Arc<T>>),
) {
    // Skip memory queries on an empty sweep and keep them outside the map lock.
    if loose.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        return;
    }
    let idle = prepare();
    let gone: Vec<_> = {
        // Held from the look to the removal: `loose` hands a copy out
        // under the same lock, so none is handed out in between.
        let mut map = loose.lock().unwrap_or_else(|e| e.into_inner());
        map.extract_if(.., |_, s| Arc::strong_count(s) == 1 && idle(s))
            .map(|(_, s)| s)
            .collect()
    };
    if !gone.is_empty() {
        retire(gone);
    }
    // Even a sweep with no evictions may find dead entries skipped by card_dirty.
    if let Ok(mut carded) = carded.try_lock() {
        carded.retain(|weak| weak.strong_count() > 0);
    }
}

/// Lets a copy the tables gave up go once the submissions running now have
/// finished. Its drop takes back counts and releases host objects, nothing a
/// thread waits for, so the reaper does it; charged whole, whoever else holds
/// the copy.
fn retire_copy(shadow: Arc<Shadow>) {
    crate::host::retire_release(retained_bytes(&shadow) as usize, shadow);
}

fn retained_bytes(shadow: &Shadow) -> u64 {
    if let Some(lines) = &shadow.lines {
        // All shifted views share this heap.
        return lines.bytes.saturating_add(LEAD);
    }
    if let Some(card) = &shadow.card {
        // Charge staging and device buffers plus room for the optional hashes.
        // Another owner can still create them before the last reference goes.
        return card.size.saturating_mul(2).saturating_add(card_hash_bytes(card.size));
    }
    if shadow.window && !shadow.owned {
        return shadow.len;
    }
    if shadow.packed != 0 {
        return shadow.host_bytes();
    }
    shadow.len.checked_next_multiple_of(1 << 16).unwrap_or(u64::MAX)
}

fn retire_idle(gone: Vec<Arc<Shadow>>) {
    let (went, bytes) = (gone.len(), gone.iter().map(|s| s.len).sum::<u64>());
    crate::host::trail(|| {
        format!("sweep: {went} host copies of windows of title memory let go ({} KiB), held by no list and no slot", bytes >> 10)
    });
    LET_GO[0].fetch_add(went as u64, Ordering::Relaxed);
    LET_GO[1].fetch_add(bytes, Ordering::Relaxed);
    batch_shadow_chunks(gone, |s| retained_bytes(s), |bytes, batch| {
        crate::host::retire_release_many(batch.len(), bytes, batch);
    });
}

const IDLE_SHADOW_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// Keep oversized windows intact in their own batch.
fn batch_shadow_chunks<T>(items: Vec<T>, len_of: impl Fn(&T) -> u64, mut emit: impl FnMut(usize, Vec<T>)) {
    let mut batch = Vec::new();
    let mut bytes = 0usize;
    for item in items {
        let len = usize::try_from(len_of(&item)).unwrap_or(usize::MAX);
        if !batch.is_empty() && bytes.saturating_add(len) > IDLE_SHADOW_BATCH_BYTES {
            emit(bytes, std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes = bytes.saturating_add(len);
        batch.push(item);
    }
    if !batch.is_empty() {
        emit(bytes, batch);
    }
}

/// Of windows outside buffers, each given as its copy (the `Arc`'s
/// address), its bytes, the holders of the `Arc` and the references on its
/// host buffer, each copy once: how many there are and their bytes; those
/// something holds beside their table (a list not yet reset, a pass over
/// the heap, a numbering of `crate::memory`) and their bytes; those a view
/// slot shows (a slot keeps the buffer it views) and their bytes. The last
/// two are what [`let_go_idle`] leaves however long nothing asked for them.
fn windows_held(windows: impl Iterator<Item = (usize, u64, usize, u32)>) -> [u64; 6] {
    if crate::perf_flags::shadow_tls() {
        let mut seen = crate::host::FastSet::default();
        let mut out = [0u64; 6];
        for (copy, bytes, holders, references) in windows {
            if !seen.insert(copy) {
                continue;
            }
            out[0] += 1;
            out[1] += bytes;
            if holders > 1 {
                out[2] += 1;
                out[3] += bytes;
            }
            if references > 1 {
                out[4] += 1;
                out[5] += bytes;
            }
        }
        return out;
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = [0u64; 6];
    for (copy, bytes, holders, references) in windows {
        if !seen.insert(copy) {
            continue;
        }
        out[0] += 1;
        out[1] += bytes;
        if holders > 1 {
            out[2] += 1;
            out[3] += bytes;
        }
        if references > 1 {
            out[4] += 1;
            out[5] += bytes;
        }
    }
    out
}

/// Every build's memory line, once a minute and at the first report: the
/// process's memory beside what of the layer's grows with the time played
/// and what keeps it (a run whose memory grows for hours says here which of
/// these grew with it). On the presenting thread, so nothing in it may wait
/// for a lock that is held for long; with `XIAOHU_MEM_DIAG=1` on the background
/// `xiaohu-memory-report` thread, which then also walks the working set and
/// asks for the disk's and the owners' figures.
pub(crate) fn memory_line() {
    crate::indirect_prof::report();
    const EVERY_MS: u64 = 60_000;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let next = NEXT.load(Ordering::Relaxed);
    if now < next || NEXT.compare_exchange(next, now + EVERY_MS, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    if crate::memdiag::enabled() {
        crate::memdiag::schedule(|| emit_memory_line(true));
    } else {
        emit_memory_line(false);
    }
}

/// The memory lines' words for [`FIRST_WAITS`].
fn first_waits_text([count, us, longest]: [u64; 3]) -> String {
    format!(
        "  first uses of buffers that waited for another buffer's upload with the table of buffers locked, \
         since the last line: {count}, {:.1} ms in all, the longest {:.2} ms",
        us as f64 / 1e3,
        longest as f64 / 1e3,
    )
}

fn emit_memory_line(with_memdiag: bool) {
    let windows = {
        let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
        windows_held(loose.values().map(|s| {
            (Arc::as_ptr(s) as usize, s.len, Arc::strong_count(s), crate::host::references(&s.buffer))
        }))
    };
    let kept: u64 = POOL.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|v| v.capacity() as u64).sum();
    let numbered = crate::memory::held();
    let (started, finished) = crate::host::submissions();
    let waiting = crate::host::retired_waiting();
    let proc_mem = crate::host::process_memory();
    tracing::info!(
        "memory: process {}; host copies of title memory {} alive {} MB; placed textures kept \
         {}; snapshot buffers kept {} MB; submissions started and not finished {}; objects waiting for one to finish {}{}; free memory {} MB",
        crate::host::resident_field(proc_mem.private_resident),
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed) >> 20,
        crate::resource::placed_textures(),
        kept >> 20,
        started.saturating_sub(finished),
        waiting,
        crate::host::commit_fields(proc_mem.private_commit, crate::host::system_commit()),
        crate::alloc_bg::free_ram().map_or_else(|| "?".into(), |b| (b >> 20).to_string()),
    );
    tracing::info!(
        "  windows of title memory outside buffers {} alive {} MB ({} MB mapped in the card's memory), {} of them {} MB \
         held beside their table, {} of them {} MB shown by a view slot, {} let go so far {} MB",
        windows[0],
        windows[1] >> 20,
        MAPPED[0].load(Ordering::Relaxed) >> 20,
        windows[2],
        windows[3] >> 20,
        windows[4],
        windows[5] >> 20,
        LET_GO[0].load(Ordering::Relaxed),
        LET_GO[1].load(Ordering::Relaxed) >> 20,
    );
    tracing::info!(
        "  copies numbered for shaders that read title memory by address {} alive {} MB, {} of them {} MB named by \
         none lately, {} held by nothing else let go so far {} MB",
        numbered[0],
        numbered[1] >> 20,
        numbered[2],
        numbered[3] >> 20,
        numbered[4],
        numbered[5] >> 20,
    );
    let waits = FIRST_WAITS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if waits[0] != 0 {
        tracing::info!("{}", first_waits_text(waits));
    }
    crate::longrun::line();
    crate::smallpack::line();
    crate::ngxmem::line();
    crate::resource::twins_line();
    if with_memdiag {
        crate::memdiag::log_after_memory_line(proc_mem);
    }
}

/// For the memory line: host copies alive and their bytes, of them the
/// windows of memory outside buffers and their bytes, and the snapshot
/// buffers kept for reuse and the bytes they reserve.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 6] {
    let (windows, window_bytes) = {
        let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
        // Each copy once: a window may stand under several keys.
        let mut seen = std::collections::HashSet::new();
        let bytes: u64 = loose
            .values()
            .filter(|s| seen.insert(Arc::as_ptr(s) as usize))
            .map(|s| s.len)
            .sum();
        (seen.len() as u64, bytes)
    };
    let (kept, kept_bytes) = {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        (pool.len() as u64, pool.iter().map(|v| v.capacity() as u64).sum::<u64>())
    };
    [
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed),
        windows,
        window_bytes,
        kept,
        kept_bytes,
    ]
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistent mapping
// written only on the submitting thread.
unsafe impl Send for Shadow {}
// SAFETY: as above.
unsafe impl Sync for Shadow {}

/// Advances a monotonic frame gate where `0` means never run and `frame + 1`
/// stamps `frame`, admitting only strictly newer frames even under
/// out-of-order concurrent arrivals (e.g. `11, 10, 11`).
/// `saturating_add(1)` gives both `u64::MAX - 1` and `u64::MAX` the stamp
/// `u64::MAX`, which is admitted once.
fn advance_whole_stamp(whole_at: &AtomicU64, frame: u64) -> bool {
    let stamp = frame.saturating_add(1);
    whole_at.fetch_max(stamp, Ordering::Relaxed) < stamp
}

/// Offset in a logical buffer, excluding any padding of its allocation.
pub(crate) fn logical_offset((start, len): (u64, u64), address: u64) -> Option<u64> {
    address.checked_sub(start).filter(|&at| at < len)
}

impl Shadow {
    /// The host GPU address of a title address inside the buffer.
    #[inline(always)]
    pub(crate) fn gpu(&self, address: u64) -> u64 {
        self.gpu + (address - self.start)
    }

    /// The host GPU base virtual address of `self.buffer` (cached at creation
    /// from `buffer.GetGPUVirtualAddress()`).
    #[inline(always)]
    pub(crate) fn gpu_base(&self) -> u64 {
        self.gpu
    }

    /// The title memory the copy is of: its start and length.
    pub(crate) fn span(&self) -> (u64, u64) {
        (self.start, self.len)
    }

    /// The offset of a title address in the copy, if it lies in it.
    pub(crate) fn offset_in(&self, address: u64) -> Option<u64> {
        logical_offset(self.span(), address)
    }

    /// Bytes from a title address to the buffer's end.
    pub(crate) fn left(&self, address: u64) -> u64 {
        (self.start + self.len).saturating_sub(address)
    }

    /// The bytes of the host buffer of a copy in the card's memory: the
    /// copy's on 64 KiB, or what it was packed with (`crate::smallpack`).
    fn host_bytes(&self) -> u64 {
        if self.packed != 0 { u64::from(self.packed) } else { self.len.next_multiple_of(1 << 16) }
    }

    /// The bytes the copy's first upload has to zero ([`first_zero_range_in`]).
    fn first_zero_range(&self, uploaded: bool) -> (u64, u64) {
        first_zero_range_in(self.len, self.host_bytes(), self.needs_zero, uploaded)
    }

    /// Bytes from a title address to the end of the host buffer: a copy in
    /// the card's memory is made on 64 KiB ([`Shadow::owned_copy`],
    /// [`Shadow::uploaded_copy`]) or with 4 KiB to spare
    /// (`crate::smallpack`), so a view the host wants on 256 bytes has room
    /// past the title's last byte.
    pub(crate) fn room(&self, address: u64) -> u64 {
        let width = if self.owned { self.host_bytes() } else { self.len };
        (self.start + width).saturating_sub(address)
    }

    /// Whether the memory behind the copy turned out not to be write-watched:
    /// every refresh then copies its whole range.
    pub(crate) fn unwatched(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == NOT_WATCHED
    }

    /// Whether this unwatched copy is due for its once-per-frame whole refresh
    /// at `frame`, atomically advancing its monotonic stamp when admitted.
    /// Reserving `0` for "never refreshed" admits frame `0` once while
    /// rejecting stale and duplicate frames.
    pub(crate) fn whole_due(&self, frame: u64) -> bool {
        advance_whole_stamp(&self.whole_at, frame)
    }

    /// The copy's own number (see the field).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// An answer of [`find`] the bind path kept (`crate::draw`) is used again: a window's use is noted
    /// as [`loose`] notes each ask, so that [`let_go_idle`] lets it go only
    /// after the idle time from its last use.
    pub(crate) fn used_again(&self) {
        if self.window {
            crate::host::note_used(&self.used);
        }
    }

    /// A use by `list` of `len` bytes at `address` of a copy it asked for
    /// already ([`Shadow::refresh`]) with nothing emptied since
    /// (`HostList::refresh_key`): the list holds the copy and brings it up
    /// to date, so what is left of the ask is the window's use noted
    /// ([`Shadow::used_again`]) and, for a buffer object's copy, the list's
    /// use of it while a write lock on it is open (a lock may open between
    /// two uses).
    pub(crate) fn used_by(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        self.used_again();
        if let Some(object) = &self.uploaded
            && object.lock_open()
            && list.note_open_use(object)
        {
            #[cfg(feature = "diagnostics")]
            crate::bufobj::rings::used(object, address, len, len.min(self.start + self.len - address), ask.who_words());
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = (address, len, ask);
    }

    /// Whether the copy is a window of memory in no known buffer.
    pub(crate) fn window(&self) -> bool {
        self.window
    }

    /// Offset of a title address from the buffer's start.
    pub(crate) fn offset(&self, address: u64) -> u64 {
        address - self.start
    }

    /// Brings `len` bytes at `address` up to date when `list` is submitted,
    /// and keeps the copy alive until the list is reset. `ask`: who asks,
    /// and what the title declared (diagnostics, `crate::askwhy`).
    pub(crate) fn refresh(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        let _zone = xiaohu_tracy::zone_fine!("mirror: refresh asked");
        let Some(offset) = self.offset_in(address) else { return };
        // The layer's card buffer: only held.
        if self.owned {
            self.owned_refresh(list, address, len, ask);
            return;
        }
        let len = len.min(self.len - offset);
        list.defer_refresh(self, address as usize, len as usize, ask);
    }

    /// [`Shadow::refresh`] for a closed list that is about to run
    /// (`HostList::refresh_rebound`). Such a hold ends with the list's next
    /// submission, not with its reset, and the list's number stays: it is made
    /// anew each time and never answered from [`REFRESH_CACHE`], which knows a
    /// hold by that number.
    pub(crate) fn refresh_for_run(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        if !self.owned {
            self.refresh(list, address, len, ask);
        } else if self.offset_in(address).is_some() {
            self.owned_use(list, address, len, ask);
        }
    }

    /// Whether this shadow is an uploaded buffer object with an open write lock.
    #[inline]
    pub(crate) fn has_open_upload_lock(&self) -> bool {
        self.uploaded.as_ref().is_some_and(|o| o.lock_open())
    }

    #[inline]
    fn owned_refresh(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        use crate::perf_flags::SwitchMode;
        let mode = crate::perf_flags::fast_refresh();
        // (The guard of the lanes wants every range, not the first use alone.)
        if mode == SwitchMode::Off || cfg!(feature = "diagnostics") || crate::lane_guard::notes() {
            self.owned_use(list, address, len, ask);
            return;
        }
        let ptr = Arc::as_ptr(self) as usize;
        // Fast inline path: check `HostList::held_lately` first with ZERO TLS overhead.
        // Only fall back to the 64-entry TLS `REFRESH_CACHE` on a `held_lately` collision miss.
        if !self.has_open_upload_lock() {
            if list.held_lately_hit(ptr) {
                if mode == SwitchMode::On {
                    return;
                }
                let held_ok = list.holds_copy_ptr(ptr);
                let first = self.owned_use(list, address, len, ask);
                if held_ok && !first {
                    crate::indirect_prof::note_ok(crate::indirect_prof::VerifySwitch::FastRefresh);
                } else {
                    crate::indirect_prof::note_diff(
                        crate::indirect_prof::VerifySwitch::FastRefresh,
                        format_args!("lately hit mismatch: held_ok={held_ok} first={first}"),
                    );
                }
                return;
            }
            let list_id = list.id();
            if list_id != 0 {
                let hit = if self.fed {
                    REFRESH_CACHE.with_borrow(|c| c.fed_hit(list_id, ptr))
                } else {
                    REFRESH_CACHE.with_borrow(|c| c.held_hit(list_id, ptr))
                };
                if hit {
                    if mode == SwitchMode::On {
                        return;
                    }
                    let held_ok = list.holds_copy_ptr(ptr);
                    let first = self.owned_use(list, address, len, ask);
                    if held_ok && !first {
                        crate::indirect_prof::note_ok(crate::indirect_prof::VerifySwitch::FastRefresh);
                    } else {
                        crate::indirect_prof::note_diff(
                            crate::indirect_prof::VerifySwitch::FastRefresh,
                            format_args!("tls hit mismatch: fed={} list_id={list_id} held_ok={held_ok} first={first}", self.fed),
                        );
                    }
                    return;
                }
                self.owned_use(list, address, len, ask);
                REFRESH_CACHE.with_borrow_mut(|c| {
                    if self.fed {
                        c.record_fed(list_id, ptr);
                    } else {
                        c.record_held(list_id, ptr);
                    }
                });
                return;
            }
        }
        self.owned_use(list, address, len, ask);
    }

    /// Diagnostics (the bind path's repeat check, `crate::draw`): whether
    /// [`Shadow::refresh`] of `len` bytes at `address` in `list` would push
    /// nothing now: the list asked it since its refreshes were last emptied,
    /// or holds this copy whose card buffer is the layer's.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn refresh_asked(self: &Arc<Self>, list: &HostList, address: u64, len: u64) -> bool {
        let Some(offset) = self.offset_in(address) else { return false };
        if self.owned {
            return list.holds_copy(self);
        }
        let len = len.min(self.len - offset);
        list.refresh_asked(self, address as usize, len as usize)
    }

    /// Whether the copy's card buffer is the layer's own (memory the GPU
    /// owns, a buffer of pieces, and unlike [`Shadow::owned`] also a buffer
    /// object's copy and the fed heap): what a list needs of it is only
    /// that the list holds it ([`Shadow::owned_use`]).
    pub(crate) fn only_held(&self) -> bool {
        self.owned
    }

    /// An ask of `list` for `asked` bytes at `address` (by `ask`) of a copy
    /// whose card buffer is the layer's ([`Shadow::only_held`]): nothing to
    /// bring up to date; the copy, and with it its buffer, lives until the
    /// list is reset, and the submission's plan counts it as read by the
    /// list (`HostList::hold_copy`, once per list). Whether this was the
    /// list's first hold of it. A buffer object's copy also notes the use
    /// if a write lock on the object is open now: a list's read of it under
    /// an open lock is asked here, or follows an ask in the same list made
    /// while that lock was open (`crate::bufobj::opened`).
    pub(crate) fn owned_use(self: &Arc<Self>, list: &HostList, address: u64, asked: u64, ask: crate::askwhy::Ask) -> bool {
        let len = asked.min(self.start + self.len - address);
        list.lane_seen.note(address, len, false);
        let first = list.hold_copy(self);
        // A buffer object's copy: its truth is title memory, which is not
        // the GPU's. A list that uses it while a write lock on it is open is
        // noted (the open-lock count), and the first use of each list said
        // to the open-lock diagnostic of the two watched rings.
        if let Some(object) = &self.uploaded {
            if object.lock_open() && list.note_open_use(object) {
                #[cfg(feature = "diagnostics")]
                crate::bufobj::rings::used(object, address, asked, len, ask.who_words());
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = (address, len, asked, ask);
            return first;
        }
        // The fed heap: its truth is title memory, not the GPU's. With the
        // feed's check the list notes the read, for its submission.
        if self.fed {
            #[cfg(feature = "diagnostics")]
            if crate::heapfeed::check_on() {
                list.fed_read(address, len, ask);
            }
            return first;
        }
        #[cfg(feature = "diagnostics")]
        crate::regions::kept(address as usize, len as usize);
        #[cfg(not(feature = "diagnostics"))]
        let _ = (address, len);
        first
    }

    /// Brings exactly `len` bytes at `address` up to date when `list` is
    /// submitted, copied whole from title memory with nothing asked of the
    /// guards or the write watch ([`Shadow::take_exact`]): a root view read
    /// by the engine's size (`crate::rootsize`). Keeps the copy alive until
    /// the list is reset.
    pub(crate) fn refresh_exact(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        let _zone = xiaohu_tracy::zone_fine!("mirror: exact refresh asked");
        if self.owned {
            self.owned_refresh(list, address, len, ask);
            return;
        }
        let len = len.min(self.start + self.len - address);
        list.defer_exact(self, address as usize, len as usize, ask);
    }

    /// The host buffer's bytes and its creation flags: what every buffer
    /// view made on it is bounded and typed by. Asked of the host once, a
    /// call into it otherwise at every view.
    pub(crate) fn host_shape(&self) -> (u64, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS) {
        *self.host_shape.get_or_init(|| {
            // SAFETY: a live buffer.
            let d = unsafe { self.buffer.GetDesc() };
            (d.Width, d.Flags)
        })
    }

    fn new(buffer: ID3D12Resource, data: *mut u8, gpu: u64, start: u64, len: u64) -> Shadow {
        let pages = (start + len).div_ceil(PAGE as u64) - start / PAGE as u64;
        LIVE[0].fetch_add(1, Ordering::Relaxed);
        LIVE[1].fetch_add(len, Ordering::Relaxed);
        Shadow {
            buffer,
            host_shape: std::sync::OnceLock::new(),
            data,
            gpu,
            start,
            len,
            copied: Mutex::new(vec![0; pages as usize]),
            watched: AtomicU8::new(0),
            pending: Mutex::default(),
            flights: Mutex::default(),
            before: Mutex::default(),
            used: AtomicU64::new(crate::host::moment()),
            asked: [AtomicU64::new(u64::MAX), AtomicU64::new(0)],
            unsized_asks: AtomicU64::new(0),
            id: {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                NEXT.fetch_add(1, Ordering::Relaxed)
            },
            whole_at: AtomicU64::new(0),
            card: None,
            seen: AtomicU64::new(u64::MAX),
            window: false,
            mapped: false,
            owned: false,
            skip_taken: true,
            taken: false,
            pieces: false,
            fed: false,
            fed_mapped: std::ptr::null_mut(),
            lines: None,
            uploaded: None,
            readback: None,
            exclusive_readback: false,
            aliased_pool: false,
            held: Default::default(),
            slab: None,
            packed: 0,
            needs_zero: false,
            upload_ready: AtomicBool::new(false),
        }
    }

    /// The host copy object of a buffer of pieces (`crate::pieces`):
    /// `buffer` holds the pieces at addresses `[start, start + len)` (`start`
    /// on 64 KiB), and the copy is memory the GPU owns, as
    /// [`Shadow::owned_copy`]'s, with no page of it noted and not counted
    /// with the copies.
    pub(crate) fn pieces(buffer: ID3D12Resource, start: u64, len: u64) -> Shadow {
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        Shadow::pieces_at(buffer, gpu, start, len)
    }

    /// [`Shadow::pieces`] of a buffer whose address on the card is `gpu`.
    pub(crate) fn pieces_at(buffer: ID3D12Resource, gpu: u64, start: u64, len: u64) -> Shadow {
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, 0);
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        shadow.len = len;
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.pieces = true;
        shadow
    }

    /// Whether this is a buffer of pieces (`crate::pieces`).
    pub(crate) fn pieces_buffer(&self) -> bool {
        self.pieces
    }

    /// The host copy of `[start, start + len)`, memory the GPU owns
    /// (`crate::regions::owned`): a buffer in the card's memory of the
    /// copy's size on 64 KiB, made zeroed, that no CPU maps. Shaped as a
    /// copy so that everything that binds, views or keeps one works on it
    /// unchanged; what copies does nothing ([`Shadow::refresh`],
    /// [`Shadow::gpu_writes`], [`Shadow::update`]).
    ///
    /// A buffer of the title's alias pool is placed in the pool's heap
    /// where its host copies share memory (`crate::poolheap`): its bytes
    /// are then another resource's outside its own passes, as on the
    /// console, and it is not zeroed. Another copy of 1 MiB or less is
    /// placed in a heap shared with other such copies, in a range never
    /// placed before (`crate::ownedslab`), so it is still zeroed, unless
    /// `crate::copyheaps::wants(size)` routes small copies (`<= 192 KiB`)
    /// to 256 KiB packed heaps when `cardmem::pack_copies()` is active.
    fn owned_copy(start: u64, len: u64, window: bool) -> Option<Shadow> {
        let size = len.next_multiple_of(1 << 16);
        let pooled = if window { None } else { crate::poolheap::buffer(start as usize, size) }.and_then(|(heap, offset, pool_id)| {
            let buffer = host()?
                .owned_title_buffer(size, Some((&heap, offset)))
                .filter(|buffer| crate::poolheap::hold_in_pool(buffer, &heap, pool_id));
            if buffer.is_none() {
                crate::poolheap::refused();
            }
            buffer
        });
        // Else placed with other copies (`crate::ownedslab`), zeroed as a
        // committed buffer is.
        let mut slab = None;
        let exclusive = pooled.is_none();
        let taken = !window && crate::regions::in_taken(start as usize, len as usize);
        // Of a buffer the GPU writes, with `XIAOHU_SMALL_COPY_PACK`: beside
        // others on 512 bytes, in a place never used before, so zeroed too.
        let mut packed = 0u32;
        let pooled = pooled.or_else(|| {
            if !taken {
                return None;
            }
            let small = crate::smallpack::taken(len)?;
            packed = small.width as u32;
            Some(small.buffer)
        });
        let size = if packed != 0 { u64::from(packed) } else { size };
        let pooled = pooled.or_else(|| {
            if crate::copyheaps::wants(size) {
                return None;
            }
            let (heap, offset, placed) = crate::ownedslab::place(size)?;
            let buffer = host()?
                .owned_title_buffer(size, Some((&heap, offset)))
                .filter(|buffer| crate::poolheap::hold(buffer, &heap))?;
            slab = Some(placed);
            Some(buffer)
        });
        let buffer = match pooled {
            Some(buffer) => buffer,
            None => crate::copyheaps::buffer(size, |heap, offset| host()?.owned_title_buffer(size, Some((heap, offset))))
                .or_else(|| host()?.owned_title_buffer(size, None))?,
        };
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}, the GPU's"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, len);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.window = window;
        shadow.owned = true;
        shadow.aliased_pool = !exclusive;
        shadow.slab = slab;
        shadow.packed = packed;
        shadow.taken = taken;
        OWNED_LIVE[0].fetch_add(1, Ordering::Relaxed);
        OWNED_LIVE[1].fetch_add(size, Ordering::Relaxed);
        if window {
            OWNED_LIVE[2].fetch_add(1, Ordering::Relaxed);
        }
        if shadow.taken {
            TAKEN_LIVE[0].fetch_add(1, Ordering::Relaxed);
            TAKEN_LIVE[1].fetch_add(size, Ordering::Relaxed);
            // Slab and packed placements are never reused, committed buffers
            // have their own storage. Pool placements can have other writers.
            shadow.exclusive_readback = exclusive;
            shadow.readback = crate::copyback::readbacks::of(start as usize, len as usize);
        }
        tracing::trace!(
            start = format_args!("{start:#x}"),
            len,
            window,
            "host copy: of memory the GPU owns, made in the card's memory"
        );
        Some(shadow)
    }

    /// Only pool placements can alias. Slabs also pin their heap through private data.
    pub(crate) fn aliased_pool(&self) -> bool {
        self.aliased_pool
    }

    /// Whether this copy occupies a never-reused slab range, a packed one of
    /// `crate::smallpack`'s included (a buffer object's is used again).
    pub(crate) fn in_slab(&self) -> bool {
        self.slab.is_some() || (self.packed != 0 && self.uploaded.is_none())
    }

    /// Whether the memory is the GPU's (`crate::regions::owned`): the
    /// copy is the only holder of its bytes, in the card's memory. Not a
    /// buffer object's copy ([`Shadow::uploaded_copy`]) nor the fed heap
    /// ([`Shadow::fed_copy`]): they have that shape, but title memory holds
    /// their bytes too, and the layer's readers read them there.
    pub(crate) fn owned(&self) -> bool {
        self.owned && self.uploaded.is_none() && !self.fed
    }

    /// Whether this backing was created for a GPU take of the title range.
    pub(crate) fn taken(&self) -> bool {
        self.taken
    }

    #[cfg(test)]
    pub(crate) fn test_fed(bytes: &'static [u8]) -> Arc<Shadow> {
        Arc::new(Self::fed_copy(bytes.as_ptr() as u64, bytes.len() as u64).unwrap())
    }

    /// The copy of a buffer object, without a device.
    #[cfg(test)]
    pub(crate) fn test_uploaded(object: Arc<crate::bufobj::Object>) -> Arc<Shadow> {
        let (start, len) = (object.start as u64, object.len as u64);
        let mut copy = Shadow::new(crate::host::pix_test_support::mock_resource(), std::ptr::null_mut(), 0, start, len);
        *copy.watched.get_mut() = NOT_WATCHED;
        copy.owned = true;
        copy.uploaded = Some(object);
        // (Its drop takes these back.)
        UPLOADED_LIVE[0].fetch_add(1, Ordering::Relaxed);
        UPLOADED_LIVE[1].fetch_add(len.next_multiple_of(1 << 16), Ordering::Relaxed);
        Arc::new(copy)
    }

    /// Give an isolated descriptor test a registered copy with real alias grids.
    #[cfg(test)]
    pub(crate) fn register_test_fed(bytes: &'static [u8]) -> Arc<Shadow> {
        let copy = Self::test_fed(bytes);
        register(1, copy.start, bytes.len() as u64);
        buffers_mut().get_mut(&(copy.start, 1)).unwrap().shadow = Some(copy.clone());
        copy
    }

    /// The title's graphics heap fed (`crate::heapfeed`): a buffer in the
    /// card's memory of the heap's title buffer's size on 64 KiB, made
    /// zeroed, that no CPU maps, placed over a host heap of its own
    /// ([`Shadow::on_element`] places more in it). Shaped as [`Shadow::owned_copy`]'s, so that
    /// everything that binds, views or keeps a copy works on it unchanged:
    /// nothing refreshes it, guards it, compares it or copies it back
    /// ([`Shadow::refresh`], [`Shadow::gpu_writes`], [`Shadow::update`]);
    /// its bytes go up from title memory through the feed. Not counted with
    /// the copies of memory the GPU owns.
    fn fed_copy(start: u64, len: u64) -> Option<Shadow> {
        let size = len.next_multiple_of(1 << 16);
        let mapped = if crate::perf_flags::fed_mapped() {
            host()?.uav_buffer_in_heap_mapped(crate::hostmem::Pool::FedHeap, size, LEAD)
        } else {
            None
        };
        let (buffer, heap, fed_mapped) = match mapped {
            Some((buffer, heap, ptr)) => (buffer, heap, ptr),
            None => {
                let (buffer, heap) = host()?.uav_buffer_in_heap(crate::hostmem::Pool::FedHeap, size, LEAD)?;
                (buffer, heap, std::ptr::null_mut())
            }
        };
        crate::host::name(&buffer, || format!("the title's graphics heap {start:#x}+{len:#x}, fed in the card's memory"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, len);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.fed = true;
        shadow.fed_mapped = fed_mapped;
        shadow.lines = Some(Lines { heap, bytes: size, made: Mutex::new(Vec::new()) });
        Some(shadow)
    }

    /// Persistent write-combined BAR pointer for `XIAOHU_FED_MAPPED=1`, if active.
    pub(crate) fn fed_mapped_ptr(&self) -> Option<*mut u8> {
        (!self.fed_mapped.is_null()).then_some(self.fed_mapped)
    }

    /// Whether the copy's bytes can be had in a buffer on another element
    /// grid ([`Shadow::on_element`]): the fed heap.
    pub(crate) fn has_grids(&self) -> bool {
        self.lines.is_some()
    }

    /// A host buffer showing the copy's bytes in which title address
    /// `address` lies a whole number of `element`s from the buffer's first
    /// byte: the buffer, the offset of `address` in it, and its bytes.
    /// A missing grid is permanent. Failure to place its buffer is retryable.
    ///
    /// A host typed buffer view begins a whole number of elements into its
    /// buffer (`FirstElement`); the console's begins at any address on 4
    /// bytes. The title's views of 12-byte elements (R32G32B32: the entity
    /// boxes `CS_ShadowTileClassify` reads, which the title puts on a
    /// transient page on 16 bytes each frame) are so on an element of the
    /// copy's buffer one time in three, and the other two the view read
    /// nothing. A buffer placed in the same host heap 64 KiB further moves
    /// the grid by 65,536 mod 12 = 4 bytes, so a buffer from the heap's 0th,
    /// 1st or 2nd line has such a view on an element.
    ///
    /// The fed heap's copy is placed in a heap of the layer's for this
    /// ([`Shadow::fed_copy`]), [`LEAD`] bytes up: the buffers from its other
    /// lines take no memory and show the copy's bytes, which
    /// reach the card through the copy's own buffer alone (the feed's
    /// copies, in submissions of their own ahead of the lists'; shaders'
    /// writes). No aliasing barrier is recorded between a list's write
    /// through the copy's buffer and its read of the same bytes through
    /// one of these, which D3D12 asks for of overlapping placed resources
    /// within one submission: the host is taken to read a buffer's bytes
    /// where they lie.
    ///
    /// A view in the copy's first lines has no line above the copy's start
    /// below it: its buffer starts in the [`LEAD`] lines below the copy,
    /// whose bytes no view reads (a view begins in the copy). Every other
    /// copy is a buffer of its own with no heap to place in: its views off
    /// its elements are left null. Unordered views off an element are not
    /// made here at all (`crate::descriptor::host` `buffer_uav`).
    pub(crate) fn on_element(&self, address: u64, element: u64) -> Result<(ID3D12Resource, u64, u64), BufferFailure> {
        let lines = self.lines.as_ref().ok_or(BufferFailure::Refused)?;
        let offset = address.checked_sub(self.start).ok_or(BufferFailure::Refused)?;
        let from = grid_start(offset, element, LEAD).ok_or(BufferFailure::Refused)?;
        let end = LEAD + lines.bytes;
        if from >= end {
            return Err(BufferFailure::Refused);
        }
        let bytes = end - from;
        let at = LEAD + offset - from;
        let mut made = lines.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(buffer) = made.iter().find(|m| m.0 == from) {
            return Ok((buffer.1.clone(), at, bytes));
        }
        let buffer = host().and_then(|h| h.uav_buffer_from(&lines.heap, from, bytes)).ok_or(BufferFailure::Retry)?;
        crate::host::name(&buffer, || {
            format!("the title's graphics heap fed in the card's memory from {from:#x}, for typed views on an element")
        });
        tracing::debug!(
            "fed graphics heap: a buffer of {} MB placed at {from:#x} of its host heap of {} MB for typed buffer views of \
             {element}-byte elements on its element grid",
            bytes >> 20,
            end >> 20
        );
        made.push((from, buffer.clone()));
        Ok((buffer, at, bytes))
    }

    /// Whether this is the fed heap ([`Shadow::fed_copy`]).
    pub(crate) fn fed(&self) -> bool {
        self.fed
    }

    /// Whether what shaders write stays in the host buffer with nothing to
    /// declare, compare or copy back: the fed heap (its card buffer holds
    /// the card's writes alone).
    pub(crate) fn writes_stay(&self) -> bool {
        self.fed
    }

    /// Whether a readback write identifies an unaliased host buffer.
    pub(crate) fn exclusive_readback(&self) -> bool {
        self.exclusive_readback && self.readback.is_some()
    }

    /// The readback object this is the copy of (`crate::copyback`).
    pub(crate) fn readback(&self) -> Option<&Arc<crate::copyback::readbacks::Readback>> {
        self.readback.as_ref()
    }

    /// Whether this is the copy of a buffer object of `crate::bufobj`'s
    /// class ([`Shadow::uploaded_copy`]).
    pub(crate) fn uploaded(&self) -> bool {
        self.uploaded.is_some()
    }

    pub(crate) fn uploaded_object(&self) -> Option<&Arc<crate::bufobj::Object>> {
        self.uploaded.as_ref()
    }

    #[inline]
    pub(crate) fn clamp_len(&self, address: u64, len: u64) -> u64 {
        len.min(self.start + self.len - address)
    }

    /// Diagnostics (the bind path's repeat check, `crate::draw`): the buffer
    /// object this is the copy of.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn object(&self) -> Option<&Arc<crate::bufobj::Object>> {
        self.uploaded.as_ref()
    }

    /// The copy of the buffer object `object` (`crate::bufobj`): as
    /// [`Shadow::owned_copy`]'s, a buffer in the card's memory of the
    /// object's size on 64 KiB, made zeroed, that no CPU maps; counted
    /// apart from the copies of memory the GPU owns.
    fn uploaded_copy(object: Arc<crate::bufobj::Object>) -> Option<Shadow> {
        let (start, len) = (object.start as u64, object.len as u64);
        let size = len.next_multiple_of(1 << 16);
        let host = host()?;
        // Placed in a pooled card heap (up to 32 MiB) so streaming bursts of
        // buffer objects avoid per-buffer CreateCommittedResource kernel stalls.
        // Fresh heap slices are already zeroed by D3D12; reused slices zero the
        // exposed tail [len, size) (or all of [0, size) on staging OOM) on the
        // copy queue via `Host::zero_card_buffer` before any shader reads them.
        let zero_on = crate::perf_flags::opt_pooled_copy_zero();
        // With `XIAOHU_SMALL_COPY_PACK`: beside others on 512 bytes. A place
        // used before is zeroed whatever `XIAOHU_POOLED_COPY_ZERO` says.
        let small = crate::smallpack::uploaded(len).filter(|small| small.fresh || host.zero_card_buffer().is_some());
        let packed = small.as_ref().map_or(0, |small| small.width as u32);
        let size = if packed != 0 { u64::from(packed) } else { size };
        let make_unpooled = || {
            crate::copyheaps::buffer(size, |heap, offset| host.uav_buffer_from(heap, offset, size))
                .or_else(|| host.uav_buffer(crate::hostmem::Pool::Copies, size))
        };
        let (buffer, needs_zero) = if let Some(small) = small {
            (small.buffer, !small.fresh)
        } else if crate::perf_flags::opt_uploaded_copy_pooled() {
            match crate::heaps::buffer_tracked(
                &host.device,
                crate::heaps::Kind::Card,
                crate::hostmem::Pool::Copies,
                size,
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ) {
                Some((buffer, fresh)) => {
                    if !fresh && zero_on && host.zero_card_buffer().is_none() {
                        drop(buffer);
                        (make_unpooled()?, false)
                    } else {
                        (buffer, !fresh && zero_on)
                    }
                }
                None => (make_unpooled()?, false),
            }
        } else {
            (make_unpooled()?, false)
        };
        crate::host::name(&buffer, || format!("buffer object {start:#x}+{len:#x}, uploaded"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, len);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.uploaded = Some(object);
        shadow.packed = packed;
        shadow.needs_zero = needs_zero;
        UPLOADED_LIVE[0].fetch_add(1, Ordering::Relaxed);
        UPLOADED_LIVE[1].fetch_add(size, Ordering::Relaxed);
        Some(shadow)
    }

    /// `[address, address + len)` cut to the buffer, as offsets in the copy.
    fn inside(&self, address: usize, len: usize) -> (usize, usize) {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let from = address.clamp(start, end);
        (from - start, (address + len).clamp(from, end) - start)
    }

    /// Shaders of `list` may write `[address, address + len)` of the copy
    /// (unordered access): after the list's submission has run, the range
    /// is copied back into title memory, where the title reads it; until
    /// then no refresh copies title memory over it. Call after the
    /// [`Shadow::refresh`] that gives the shaders the title's data.
    ///
    /// shortcut: what shaders wrote is found by keeping the range's bytes
    /// before the submission (a copy per declared range and submission);
    /// a GPU-side dirty mask would save that if big ranges make it slow.
    #[track_caller]
    pub(crate) fn gpu_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        list.invalidate_reads();
        let _zone = xiaohu_tracy::zone_fine!("mirror: shader writes declared");
        // The fed heap: what shaders write stays in its card buffer, and
        // nothing comes back (the title's CPU reads none of it). The list
        // holds it, as any copy it uses.
        if self.fed {
            list.lane_seen.note(address, len.min(self.left(address)), true);
            list.hold_copy(self);
            return;
        }
        let len = len.min(self.left(address));
        if self.owned {
            list.lane_seen.note(address, len, true);
        }
        // UAV paths evict before resolving the copy. This fallback protects
        // later lookups if an uploaded copy still reaches a shader store.
        // It cannot redirect stores already targeting this copy.
        if let Some(object) = &self.uploaded {
            object.leave(crate::bufobj::Leave::ShaderWrites);
            list.hold_copy(self);
            return;
        }
        // Memory the GPU owns: what shaders write stays in the copy; of a
        // readback object it is copied back behind the submission.
        if self.owned {
            if self.pieces {
                crate::pieces::gpu_written(address, len);
            }
            list.hold_copy(self);
            if self.readback.is_some() {
                list.note_readback(self, address as usize, len as usize);
            }
            #[cfg(feature = "diagnostics")]
            crate::regions::unbacked(address as usize, len as usize);
            return;
        }
        list.defer_gpu_write(self, address as usize, len as usize);
    }

    /// At submission: a card copy of a flight writes `[address, address +
    /// len)` of this copy from another copy's bytes (`crate::host`'s
    /// refreshes done on the card, its `Closed` ranges). As [`Shadow::writing`]
    /// for refreshes (they leave the range alone until the flight lands)
    /// and for the flights' counts, but with no snapshot: nothing of such a
    /// range is put back into title memory, and the title's bytes are not
    /// put in beside it either ([`Shadow::merge_under_writes`]: the card
    /// copy would write over them).
    ///
    /// Five runs: these ranges were declared with `writing`, and in
    /// windows mapped in the card's memory ([`WINDOW_MAPPED_MOST`]) its
    /// snapshot read them over the bus, write-combined:
    /// under 1 MB a frame took the snapshots from 2.3 ms (a run that had no
    /// such ranges) to 26-120 ms, 62% of the submitting thread (a run's
    /// profile: `copy_jobs` in `take_snapshots`, the loads of the copy).
    pub(crate) fn closing(&self, address: usize, len: usize) {
        if self.owned {
            return;
        }
        let range = (address, address + len);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        self.flights.lock().unwrap_or_else(|e| e.into_inner()).declare(range, PREPARED.load(Ordering::Relaxed));
        if pending.contains(&range) {
            return;
        }
        pending.push(range);
        pending.closed.insert(range);
    }

    /// At submission, after the range's refresh: a submitted list's shaders
    /// write this range. Its bytes are kept to tell later what the GPU wrote:
    /// one snapshot per copy and submission, each byte taken once, when the
    /// first range holding it is declared (the world declares overlapping
    /// views of its 174 MB heap dozens of times, from different offsets: a
    /// snapshot grown to cover each was copied whole every time), in reused
    /// memory (fresh snapshots cost ~2.3 million page faults per world
    /// frame).
    pub(crate) fn writing(&self, address: usize, len: usize) {
        if self.owned {
            return;
        }
        if self.mapped {
            MAPPED[3].fetch_add(1, Ordering::Relaxed);
        }
        let range = (address, address + len);
        let mut pending = locked(&self.pending, 2);
        #[cfg(feature = "diagnostics")]
        {
            SNAP_STATS[0].fetch_add(1, Ordering::Relaxed);
            SNAP_STATS[1].fetch_add(pending.len() as u64, Ordering::Relaxed);
        }
        // Counted for this submission (once), whether or not an earlier one
        // still holds the range (the copy-back runs on its own thread).
        {
            let mut flights = locked(&self.flights, 3);
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[11].fetch_add(flights.0.len() as u64, Ordering::Relaxed);
            flights.declare(range, PREPARED.load(Ordering::Relaxed));
        }
        // Dispatches declare the same ranges thousands of times. A range
        // declared closed only (`closing`) has no snapshot yet: it gets one
        // now, as a range shaders write.
        if pending.contains(&range) {
            if !pending.closed(&range) || self.card.is_some() {
                return;
            }
            pending.closed.remove(&range);
        }
        // In the card's memory: no snapshot. What shaders wrote is found on
        // the card (`Host::card_before` reads the declared ranges from the
        // lists).
        if self.card.is_some() {
            pending.push(range);
            return;
        }
        // The parts no declared range holds yet: their bytes are taken now,
        // just after the range's refresh (a part declared earlier has not
        // been refreshed since, and keeps the bytes taken then).
        let mut parts = vec![self.inside(address, len)];
        for &(a, e) in pending.iter() {
            // (Most declared ranges lie elsewhere in the copy. A closed
            // range has no bytes in the snapshot.)
            if e <= address || a >= address + len || (a, e) == range || pending.closed(&(a, e)) {
                continue;
            }
            let (a, e) = self.inside(a, e - a);
            let mut rest = Vec::with_capacity(parts.len() + 1);
            for (from, to) in parts {
                if e <= from || a >= to {
                    rest.push((from, to));
                    continue;
                }
                if from < a {
                    rest.push((from, a));
                }
                if e < to {
                    rest.push((e, to));
                }
            }
            parts = rest;
        }
        pending.push(range);
        let taken: usize = parts.iter().map(|&(from, to)| to.saturating_sub(from)).sum();
        BACK_CLASS[usize::from(!self.window)].fetch_add(taken as u64, Ordering::Relaxed);
        if self.mapped {
            mapped_read(0, taken);
        }
        let total = self.len as usize;
        let mut before = locked(&self.before, 4);
        #[cfg(feature = "diagnostics")]
        let made = std::time::Instant::now();
        let snapshot = before.get_or_insert_with(|| {
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[6].fetch_add(1, Ordering::Relaxed);
            pooled(total)
        });
        #[cfg(feature = "diagnostics")]
        SNAP_STATS[7].fetch_add(made.elapsed().as_micros() as u64, Ordering::Relaxed);
        let at = snapshot.as_mut_ptr() as usize;
        // Noted, and taken with the submission's other snapshots when its
        // refreshes are done (`take_snapshots`): the range is declared from
        // here on, so nothing changes its bytes before then. The snapshot's
        // memory stays where it is until the range is done with
        // (`copy_back_done`).
        #[cfg(feature = "diagnostics")]
        SNAP_STATS[10].fetch_add(taken as u64, Ordering::Relaxed);
        let mut snaps = SNAPS.lock().unwrap_or_else(|e| e.into_inner());
        let data = self.data as usize;
        snaps.extend(parts.into_iter().filter(|&(from, to)| from < to).map(|(from, to)| (data + from, at + from, to - from)));
    }

    /// After the submission ran: copies the bytes its shaders wrote back
    /// into title memory (unmapped pages left alone), and only those: the
    /// title's threads write the same buffers while the GPU runs (its
    /// command memory shares the big GPU heap with what shaders write), and
    /// putting back the copy's older bytes there broke the title's own
    /// records (a fence list read as -1, title+0x4e9b54a). So not the
    /// title's bytes either, as they were read a moment before: only the
    /// runs of bytes the GPU changed are stored ([`merge_piece`],
    /// [`store_runs`]). Returns the bytes
    /// written. The range must lie in ranges declared with
    /// [`Shadow::writing`] and not yet done: `Host::execute` passes the
    /// union of a submission's ranges, each byte once, then calls
    /// [`Shadow::copy_back_done`]. `found` is the pieces of the range that
    /// differ from the snapshot, found beforehand ([`find_all`]).
    pub(crate) fn copy_back_with(&self, address: usize, len: usize, found: Vec<(usize, usize)>) -> usize {
        let _zone = xiaohu_tracy::zone!("what shaders wrote: copy back");
        // (Memory the GPU owns has no declared ranges to put back.)
        if self.owned {
            return 0;
        }
        let snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let mut written = 0;
        let (from, to) = self.inside(address, len);
        let start = self.start as usize;
        self.compared(from, to);
        if let Some(before) = &*snapshot
            && from < to
        {
            // SAFETY: `writing` set the snapshot's bytes of every declared
            // range, at the copy's offsets.
            let before = unsafe { std::slice::from_raw_parts(before.as_ptr().add(from), to - from) };
            // By 64 KiB piece: title memory read only where the GPU wrote.
            let differing = found;
            #[cfg(feature = "diagnostics")]
            let syncing = {
                use crate::copystat::{C, add};
                add(C::BackDiffer, differing.len() as u64);
                std::time::Instant::now()
            };
            // The pieces' guards opened together.
            self.opening(differing.iter().copied());
            // Sized to each stretch read (`back_piece`): a zeroed 64 KiB per
            // range, most of whose ranges differ nowhere, was most of the
            // work for small ranges.
            let (mut title, mut runs) = (Vec::new(), Vec::new());
            for (at, n) in differing {
                // SAFETY: inside the mapping; only the submitting thread
                // writes it.
                let host = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), n) };
                let old = &before[at - from..at - from + n];
                let read = |first: usize, title: &mut [u8]| crate::host::read_into((start + at + first) as *const u8, title);
                let Some(first) = back_piece(host, old, &mut title, &mut runs, read) else {
                    continue;
                };
                // Only the runs the GPU changed ([`merge_piece`]). The last
                // landing of the range: a run not stored stays in the copy
                // alone, as where title memory is not there to read.
                written += store_runs(start + at + first, &title, &runs, &mut Vec::new());
            }
            // Our write shows as a title write at the copy's next refresh,
            // which copies those pages once more (some dozens of MB a
            // frame). Asking about the whole range here, to note them
            // current, cost more: 19-31 askings a frame over 110-174 MB of
            // view memory, each a walk of its guards.
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::BackSyncUs, syncing.elapsed().as_micros() as u64);
        }
        written
    }

    /// Offsets `[from, to)` of the copy are compared with the snapshot: for
    /// the frame line's counts.
    fn compared(&self, from: usize, to: usize) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackCompared, (to - from) as u64);
        let (bytes, ranges) = if self.window { (2, 5) } else { (3, 6) };
        BACK_CLASS[bytes].fetch_add((to - from) as u64, Ordering::Relaxed);
        BACK_CLASS[ranges].fetch_add(1, Ordering::Relaxed);
        if !self.window && self.len >= 1 << 20 {
            BACK_CLASS[4].fetch_add((to - from) as u64, Ordering::Relaxed);
        }
    }

    /// The relay: the declared range `[address, address + len)` of a copy
    /// in the PC's memory is about to be looked through
    /// (`crate::shadow::find_all`) by the thread that settles: counted as
    /// [`Shadow::copy_back_with`] counts it.
    pub(crate) fn relay_compared(&self, address: usize, len: usize) {
        let (from, to) = self.inside(address, len);
        self.compared(from, to);
    }

    /// The relay, for a copy in the PC's memory: offsets `[at, at + n)`
    /// are a 64 KiB piece of a declared range that differed from the
    /// snapshot when it was looked through. What the card wrote there
    /// since the snapshot was last brought up goes into title memory, those
    /// bytes only ([`merge_piece`]), and the stretch from the first to the
    /// last of them into the snapshot, so that the next flight's merge
    /// finds only what the card writes from now on.
    /// The copy is read once and never written: a later flight's shaders
    /// may be writing it at this moment. Under the snapshot's lock, which
    /// [`Shadow::merge_under_writes`] holds while it reads title memory
    /// and puts the title's bytes into the copy and the snapshot: the two
    /// never see each other half done. `now` and `title` are scratch
    /// memory. Returns the bytes written to title memory.
    pub(crate) fn relay_merge(&self, at: usize, n: usize, now: &mut Vec<u8>, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_some() || self.owned || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let mut snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let Some(before) = snapshot.as_mut() else {
            let (id, start) = (self.id, self.start as usize);
            race(4, || format!("copy {id}: merge of {:#x}+{n:#x} found no snapshot", start + at));
            return 0;
        };
        if self.mapped {
            mapped_read(3, n);
        }
        now.clear();
        now.reserve(n);
        // SAFETY: inside the copy's mapping (checked above), read into
        // room just reserved; the card may write the mapping meanwhile, and
        // each byte read is one it held at some moment.
        unsafe {
            std::ptr::copy_nonoverlapping(self.data.add(at), now.as_mut_ptr(), n);
            now.set_len(n);
        }
        // SAFETY: the snapshot's allocation holds the copy's length
        // (`writing`), and these offsets are in a range declared and not
        // done with, whose bytes it holds; nothing else touches them
        // without the lock held here.
        let held = unsafe { std::slice::from_raw_parts_mut(before.as_mut_ptr().add(at), n) };
        let Some(first) = first_difference(now, held) else {
            return 0;
        };
        let last = last_difference(now, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (now, held) = (&now[first..=last], &mut held[first..=last]);
        title.clear();
        title.resize(n, 0);
        // Title memory not there: looked at again when the next flight
        // that declared the range lands (the snapshot stays as it is).
        if !crate::host::read_into((start + at) as *const u8, title) {
            let id = self.id;
            race(5, || format!("copy {id}: merge of {:#x}+{n:#x} left, title memory not there", start + at));
            return 0;
        }
        let mut runs = Vec::new();
        merge_piece(now, held, title, 0, &mut runs);
        // The snapshot takes the card's bytes only where they reached title
        // memory ([`take_stored`]), as it does not where it could not be read.
        let mut failed = Vec::new();
        let stored = store_runs(start + at, title, &runs, &mut failed);
        take_stored(held, now, 0, &failed);
        stored
    }

    /// After [`Shadow::copy_back_with`] of a submission's ranges: every submitted
    /// step that declared one of `ranges` (`(address, end)`, as declared) is
    /// done with it (one submission runs at a time), and the snapshot with
    /// the last range.
    ///
    /// Several submissions may hold a range: `ranges` are
    /// those of one of them (each once), and a range is done with when the
    /// last submission that declared it is ([`Flights`]).
    pub(crate) fn copy_back_done(&self, ranges: &[(usize, usize)]) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let free = self.flights.lock().unwrap_or_else(|e| e.into_inner()).done(ranges);
        if !free.is_empty() {
            if free.len() <= 8 {
                pending.retain(|r| !free.contains(r));
            } else {
                let free: crate::host::FastSet<(usize, usize)> = free.into_iter().collect();
                pending.retain(|r| !free.contains(r));
            }
        }
        if !pending.is_empty() || self.card.is_some() {
            return;
        }
        let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(bytes) = before.take() {
            drop(before);
            // Parts noted for the snapshot and not yet taken: none, if
            // nothing declared is released early (the lock order is
            // `pending`, `before`, `SNAPS`, as in `writing`).
            {
                let (lo, hi) = (bytes.as_ptr() as usize, bytes.as_ptr() as usize + bytes.capacity());
                let snaps = SNAPS.lock().unwrap_or_else(|e| e.into_inner());
                let noted = snaps.iter().filter(|&&(_, to, _)| to >= lo && to < hi).count();
                if noted > 0 {
                    let (id, start) = (self.id, self.start);
                    race(2, || format!("copy {id} at {start:#x}: snapshot given back with {noted} parts noted, {} ranges released now", ranges.len()));
                }
            }
            give_back(bytes);
        }
    }

    /// Whether `range` (address, end) is among the ranges shaders may be
    /// writing ([`Shadow::writing`], [`Shadow::closing`]) not yet done.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds(&self, range: (usize, usize)) -> bool {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).contains(&range)
    }

    /// Whether shaders of a submission not yet copied back may be writing
    /// the copy.
    pub(crate) fn writes_pending(&self) -> bool {
        !self.pending.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Whether [`Shadow::update`] of `[address, address + len)` would leave
    /// title bytes behind, and why: a range shaders may be writing holds a
    /// page the title wrote since the copy last took it. The answer comes
    /// from the write-watch journal alone, as the submission's one asking
    /// left it (`crate::watch::asked_any`); where the journal cannot say it is
    /// yes. A page the copy never took whole counts as written if the title
    /// ever wrote it. Why: 0 the memory
    /// is not write-watched, 1 the submission's asking did not cover the
    /// range (view memory that is guarded and not write-watched), 2 the
    /// journal has a page there that the title wrote since the copy took
    /// it (whole 64 KiB pages: the title may have written other bytes of
    /// the page than the declared ones).
    pub(crate) fn stale_why(&self, address: usize, len: usize) -> Option<usize> {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return None;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect();
        if busy.is_empty() {
            return None;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            return Some(0);
        }
        let base = start / PAGE;
        let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        busy.into_iter().find_map(|(a, e)| match crate::watch::asked_any(a, e, |page, write| {
            page >= base && copied.get(page - base).is_none_or(|&at| at == 0 || write > at)
        }) {
            Some(true) => Some(2),
            Some(false) => None,
            None => Some(1),
        })
    }

    /// Where [`Shadow::stale_why`] says yes: puts the bytes the
    /// title changed into the copy, in the ranges shaders may be writing,
    /// and only those bytes, so that what the shaders write beside them
    /// stays (`crate::host::late`). For each page of such a range
    /// that the title wrote since the copy last took it, title memory as
    /// it is now is compared with what the copy held when the range was
    /// given to the shaders: the copy's CPU side for a copy in the card's
    /// memory (the changed runs go up before the next submission, each a
    /// copy of its own bytes, `runs_left` of them at most), the snapshot
    /// for the others (the changed bytes go into the copy and into the
    /// snapshot, so the compare after the card ran takes them for the
    /// title's and not the shaders').
    ///
    /// Whether the caller must still settle the flights: the journal
    /// cannot say what was written, a snapshot is missing, or `runs_left`
    /// ran out. Pages done before that stay done.
    pub(crate) fn merge_under_writes(&self, address: usize, len: usize, runs_left: &mut usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        // Memory the GPU owns: the title's bytes are never put in.
        if from >= to || self.owned {
            return false;
        }
        // Not the closed ranges ([`Shadow::closing`]): a card copy of a
        // flight writes them over whatever is put in now, and the step
        // that reads them is itself done on the card behind it.
        if crate::perf_flags::shadow_tls() {
            return self.merge_under_writes_tls(start, end, from, to, runs_left);
        }
        let busy: Vec<(usize, usize)> = {
            let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending
                .iter()
                .filter(|&&(a, e)| a < to && e > from && !pending.closed(&(a, e)))
                .map(|&(a, e)| (a.max(from), e.min(to)))
                .collect()
        };
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            MERGE_SETTLES[0].fetch_add(1, Ordering::Relaxed);
            return true;
        }
        let base = start / PAGE;
        let mut title = vec![0u8; PAGE];
        for (a, e) in busy {
            // As the refresh itself asks (`update_free`): the journal if
            // the submission's asking covered the range, else the kernel,
            // else the guards. The journal alone said nothing for copies
            // of view memory, which is guarded and not write-watched, and
            // those were all of one run's cases: the flights were settled
            // 4-5 times a frame for "0 pages looked at".
            let Some((now, stale)) = with_watch_scratch(|written| {
                let now = crate::watch::writes_into(a, e, written)?;
                let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                let stale: Vec<usize> = written
                    .iter()
                    .filter(|&&(page, write)| page >= base && copied.get(page - base).is_none_or(|&at| at == 0 || write > at))
                    .map(|&(page, _)| page)
                    .collect();
                Some((now, stale))
            }) else {
                MERGE_SETTLES[1].fetch_add(1, Ordering::Relaxed);
                return true;
            };
            for page in stale {
                let (lo, hi) = ((page * PAGE).max(a), ((page + 1) * PAGE).min(e));
                if lo >= hi {
                    continue;
                }
                let n = hi - lo;
                let title = &mut title[..n];
                // The lock of the copy's reference (the snapshot, or the
                // CPU's side of a copy in the card's memory), from before
                // title memory is read until the title's bytes are in: with
                // the copy-back on its own thread (the module's notes) that thread
                // puts what the card wrote into title memory and into the
                // reference under the same lock, and a page read before
                // such a merge and compared after it would take the card's
                // bytes for the title's.
                let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
                // A page that is not there is left as it is, and looked at
                // again next time.
                if !crate::host::read_into(lo as *const u8, title) {
                    continue;
                }
                MERGED[0].fetch_add(1, Ordering::Relaxed);
                let at = lo - start;
                if self.card.is_some() {
                    // SAFETY: inside the mapping of the copy's CPU side,
                    // which only the submitting thread writes.
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), n) };
                    let runs = changed_runs(title, held);
                    if runs.len() > *runs_left {
                        MERGE_SETTLES[3].fetch_add(1, Ordering::Relaxed);
                        return true;
                    }
                    *runs_left -= runs.len();
                    for (r, m) in runs {
                        held[r..r + m].copy_from_slice(&title[r..r + m]);
                        self.card_changed(at + r, at + r + m);
                        MERGED[1].fetch_add(1, Ordering::Relaxed);
                        MERGED[2].fetch_add(m as u64, Ordering::Relaxed);
                    }
                } else {
                    let Some(snapshot) = before.as_mut() else {
                        MERGE_SETTLES[2].fetch_add(1, Ordering::Relaxed);
                        return true;
                    };
                    // SAFETY: the snapshot's allocation holds the copy's
                    // bytes at the copy's offsets (`writing`), and these
                    // are in a declared range.
                    let held = unsafe { std::slice::from_raw_parts_mut(snapshot.as_mut_ptr().add(at), n) };
                    for (r, m) in changed_runs(title, held) {
                        // SAFETY: inside the copy's mapping. The card may be
                        // writing the copy beside these bytes; they are
                        // written here and nothing around them.
                        unsafe { std::ptr::copy_nonoverlapping(title.as_ptr().add(r), self.data.add(at + r), m) };
                        held[r..r + m].copy_from_slice(&title[r..r + m]);
                        MERGED[1].fetch_add(1, Ordering::Relaxed);
                        MERGED[2].fetch_add(m as u64, Ordering::Relaxed);
                    }
                }
                drop(before);
                // Taken, if the range holds all of the page that is in the
                // copy; else the rest of it is the refresh's, which notes
                // only whole pages, and the page is looked at again.
                if (page * PAGE).max(start) >= a && ((page + 1) * PAGE).min(end) <= e {
                    let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(at) = copied.get_mut(page - base) {
                        *at = now;
                    }
                }
            }
        }
        false
    }

    /// Re-entry-safe TLS-scratch variant of [`Shadow::merge_under_writes`]
    /// (`XIAOHU_SHADOW_TLS=1`): reuses TLS `busy`, `written`, `stale`, and a
    /// 64 KiB page buffer so merges perform zero per-call heap allocations.
    fn merge_under_writes_tls(
        &self,
        start: usize,
        end: usize,
        from: usize,
        to: usize,
        runs_left: &mut usize,
    ) -> bool {
        let mut busy = TlsScratch::take(&BUSY_TLS);
        {
            let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            busy.extend(
                pending
                    .iter()
                    .filter(|&&(a, e)| a < to && e > from && !pending.closed(&(a, e)))
                    .map(|&(a, e)| (a.max(from), e.min(to))),
            );
        }
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            MERGE_SETTLES[0].fetch_add(1, Ordering::Relaxed);
            return true;
        }
        let base = start / PAGE;
        let mut title_page = TitlePageScratch::take();
        let mut written = TlsScratch::take(&WATCH_TLS);
        let mut stale = TlsScratch::take(&STALE_PAGES_TLS);
        for &(a, e) in busy.iter() {
            let Some(now) = crate::watch::writes_into(a, e, &mut written) else {
                MERGE_SETTLES[1].fetch_add(1, Ordering::Relaxed);
                return true;
            };
            stale.clear();
            {
                let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                stale.extend(
                    written
                        .iter()
                        .filter(|&&(page, write)| {
                            page >= base && copied.get(page - base).is_none_or(|&at| at == 0 || write > at)
                        })
                        .map(|&(page, _)| page),
                );
            }
            for &page in stale.iter() {
                let (lo, hi) = ((page * PAGE).max(a), ((page + 1) * PAGE).min(e));
                if lo >= hi {
                    continue;
                }
                let n = hi - lo;
                let title = &mut title_page.as_mut_slice()[..n];
                let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
                if !crate::host::read_into(lo as *const u8, title) {
                    continue;
                }
                MERGED[0].fetch_add(1, Ordering::Relaxed);
                let at = lo - start;
                if self.card.is_some() {
                    // SAFETY: inside the mapping of the copy's CPU side,
                    // which only the submitting thread writes.
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), n) };
                    let runs = changed_runs(title, held);
                    if runs.len() > *runs_left {
                        MERGE_SETTLES[3].fetch_add(1, Ordering::Relaxed);
                        return true;
                    }
                    *runs_left -= runs.len();
                    for (r, m) in runs {
                        held[r..r + m].copy_from_slice(&title[r..r + m]);
                        self.card_changed(at + r, at + r + m);
                        MERGED[1].fetch_add(1, Ordering::Relaxed);
                        MERGED[2].fetch_add(m as u64, Ordering::Relaxed);
                    }
                } else {
                    let Some(snapshot) = before.as_mut() else {
                        MERGE_SETTLES[2].fetch_add(1, Ordering::Relaxed);
                        return true;
                    };
                    // SAFETY: the snapshot's allocation holds the copy's bytes
                    // at the copy's offsets (`writing`), in a declared range.
                    let held = unsafe { std::slice::from_raw_parts_mut(snapshot.as_mut_ptr().add(at), n) };
                    for (r, m) in changed_runs(title, held) {
                        // SAFETY: inside the copy's mapping.
                        unsafe { std::ptr::copy_nonoverlapping(title.as_ptr().add(r), self.data.add(at + r), m) };
                        held[r..r + m].copy_from_slice(&title[r..r + m]);
                        MERGED[1].fetch_add(1, Ordering::Relaxed);
                        MERGED[2].fetch_add(m as u64, Ordering::Relaxed);
                    }
                }
                drop(before);
                if (page * PAGE).max(start) >= a && ((page + 1) * PAGE).min(end) <= e {
                    let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(at) = copied.get_mut(page - base) {
                        *at = now;
                    }
                }
            }
        }
        false
    }

    /// At submission: copies what changed of `[address, address + len)`
    /// since it was last copied (all of it if the memory is not
    /// write-watched). Returns the bytes copied.
    pub(crate) fn update(&self, address: usize, len: usize) -> usize {
        let _zone = xiaohu_tracy::zone_fine!("mirror: bring a range up to date");
        // Memory the GPU owns: the copy holds its bytes.
        if self.owned {
            return 0;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return 0;
        }
        if crate::perf_flags::shadow_tls() {
            let mut busy = TlsScratch::take(&BUSY_TLS);
            {
                let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                if !pending.is_empty() {
                    busy.extend(
                        pending
                            .iter()
                            .copied()
                            .filter(|&(a, e)| a < to && e > from),
                    );
                }
            }
            #[cfg(feature = "diagnostics")]
            if !busy.is_empty() && crate::askwhy::on() {
                let left: usize = outside(from, to, busy.to_vec()).iter().map(|r| r.1 - r.0).sum();
                crate::askwhy::busy(to - from - left);
            }
            #[cfg(feature = "diagnostics")]
            if crate::regions::meets_wc_heap(from, to - from) {
                crate::wcheap::refresh(&self.held, &outside(from, to, busy.to_vec()));
            }
            if crate::finals::touches(from, to) {
                if let Some(bytes) = self.update_final(&outside(from, to, busy.to_vec())) {
                    return bytes;
                }
            }
            if !busy.is_empty() {
                busy.sort_unstable();
                let mut gaps = TlsScratch::take(&GAPS_TLS);
                let mut at = from;
                for &(a, e) in busy.iter() {
                    if a > at {
                        gaps.push((at, a));
                    }
                    at = at.max(e);
                }
                if at < to {
                    gaps.push((at, to));
                }
                drop(busy);
                #[cfg(feature = "diagnostics")]
                {
                    GAPS[0].fetch_add(1, Ordering::Relaxed);
                    GAPS[1].fetch_add(gaps.len() as u64, Ordering::Relaxed);
                }
                return gaps.iter().map(|&(a, e)| self.update_free(a, e)).sum();
            }
            drop(busy);
            return self.update_free(from, to);
        }
        let mut busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .filter(|&(a, e)| a < to && e > from)
            .collect();
        // Diagnostics: the bytes left alone under shader writes
        // (`crate::askwhy`).
        #[cfg(feature = "diagnostics")]
        if !busy.is_empty() && crate::askwhy::on() {
            let left: usize = outside(from, to, busy.clone()).iter().map(|r| r.1 - r.0).sum();
            crate::askwhy::busy(to - from - left);
        }
        // Diagnostics: the write-combined heap's bytes asked about, by
        // class (`crate::wcheap`).
        #[cfg(feature = "diagnostics")]
        if crate::regions::meets_wc_heap(from, to - from) {
            crate::wcheap::refresh(&self.held, &outside(from, to, busy.clone()));
        }
        // Final ranges there (`crate::finals`): taken once per generation,
        // never asked about; the rest as below.
        if crate::finals::touches(from, to) {
            if let Some(bytes) = self.update_final(&outside(from, to, busy.clone())) {
                return bytes;
            }
        }
        if !busy.is_empty() {
            // Around ranges shaders are writing: the gaps, each as below
            // (in the world most submissions have such ranges; copying the
            // gaps whole cost ~1 s per frame).
            busy.sort_unstable();
            let mut gaps = Vec::new();
            let mut at = from;
            for (a, e) in busy {
                if a > at {
                    gaps.push((at, a));
                }
                at = at.max(e);
            }
            if at < to {
                gaps.push((at, to));
            }
            #[cfg(feature = "diagnostics")]
            {
                GAPS[0].fetch_add(1, Ordering::Relaxed);
                GAPS[1].fetch_add(gaps.len() as u64, Ordering::Relaxed);
            }
            return gaps.into_iter().map(|(a, e)| self.update_free(a, e)).sum();
        }
        self.update_free(from, to)
    }

    /// [`Shadow::update`] of `gaps` (in order, apart; where no shader
    /// writes) when final ranges lie there (`crate::finals::refresh`):
    /// their parts the copy does not hold at their generation are copied,
    /// the others left alone with nothing asked, and the rest of each gap
    /// is brought up to date as
    /// [`Shadow::update_free`] does ([`Shadow::update_pieces`]). `None`
    /// (nothing done) if no final range meets a gap.
    fn update_final(&self, gaps: &[(usize, usize)]) -> Option<usize> {
        let mut any = false;
        let mut bytes = 0;
        // The parts outside final ranges, each with its gap.
        let mut pieces: Vec<WatchPiece> = Vec::new();
        for &(from, to) in gaps {
            let once = |a: usize, b: usize| {
                #[cfg(feature = "diagnostics")]
                crate::regions::why(a, b, crate::regions::Why::Final);
                self.copy(a, b)
            };
            match crate::finals::refresh(&self.held, from, to, crate::finals::Path::Refresh, once) {
                Some((plain, copied)) => {
                    any = true;
                    bytes += copied;
                    pieces.extend(plain.into_iter().map(|(a, b)| (a, b, (from, to))));
                }
                None => pieces.push((from, to, (from, to))),
            }
        }
        if !any {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            let all: usize = gaps.iter().map(|g| g.1 - g.0).sum();
            let plain: usize = pieces.iter().map(|p| p.1 - p.0).sum();
            crate::askwhy::finals(all - plain);
        }
        Some(bytes + self.update_pieces(&pieces))
    }

    /// Brings `pieces` (in order, apart; each with the gap of
    /// [`Shadow::update`] it lies in) up to date as [`Shadow::update_free`]
    /// does, where the rest of their gaps is final ranges just brought up
    /// to date. The pieces of a gap whose pages meet are one asking of the
    /// write watch or the guards; a final range that covers a whole page
    /// between two pieces splits them, and its pages are not asked about. A
    /// page is noted copied if its gap holds all of it that is in the copy:
    /// the bytes of it outside the pieces are final and in the copy.
    fn update_pieces(&self, pieces: &[WatchPiece]) -> usize {
        let use_tls = crate::perf_flags::shadow_tls();
        let mut bytes = 0;
        for group in watch_groups(pieces) {
            let span = group[0].2;
            let (first, last) = (group[0].0, group[group.len() - 1].1);
            if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
                #[cfg(feature = "diagnostics")]
                let asking = std::time::Instant::now();
                let copied_opt = if use_tls {
                    let mut written = TlsScratch::take(&WATCH_TLS);
                    crate::watch::writes_into(first, last, &mut written).map(|now| {
                        self.watched.store(1, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        {
                            crate::watch::observe(first, last);
                            let us = asking.elapsed().as_micros() as u64;
                            crate::regions::asked(first, us);
                            crate::askwhy::asked(first, last, us);
                        }
                        self.copy_stale_pieces(group, span, now, &written)
                    })
                } else {
                    with_watch_scratch(|written| {
                        let now = crate::watch::writes_into(first, last, written)?;
                        self.watched.store(1, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        {
                            crate::watch::observe(first, last);
                            let us = asking.elapsed().as_micros() as u64;
                            crate::regions::asked(first, us);
                            crate::askwhy::asked(first, last, us);
                        }
                        let copied = self.copy_stale_pieces(group, span, now, written);
                        Some(copied)
                    })
                };
                if let Some(copied) = copied_opt {
                    #[cfg(feature = "diagnostics")]
                    {
                        use crate::copystat::{C, add};
                        let asked: usize = group.iter().map(|r| r.1 - r.0).sum();
                        add(C::Checked, asked as u64);
                        add(C::Unchanged, asked.saturating_sub(copied) as u64);
                    }
                    bytes += copied;
                    continue;
                }
                self.watched.store(NOT_WATCHED, Ordering::Relaxed);
            }
            // Not watched (or nothing asked): copied whole.
            bytes += group.iter().map(|&(a, b, _)| self.update_free(a, b)).sum::<usize>();
        }
        bytes
    }

    /// [`Shadow::copy_stale`] of the pieces of one asking (in order, apart,
    /// in the gap `span`): which pages are stale is decided for all of
    /// them before any page is noted, so a page two pieces share is copied
    /// in both; a page is noted copied at `now` if `span` holds all of it
    /// that is in the copy.
    fn copy_stale_pieces(&self, pieces: &[WatchPiece], span: (usize, usize), now: u64, written: &[(usize, u64)]) -> usize {
        let base = self.start as usize / PAGE;
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let first = pieces[0].0 / PAGE;
        let last = (pieces[pieces.len() - 1].1 - 1) / PAGE;
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        let mut writes = written.iter().skip_while(|&&(p, _)| p < first).peekable();
        // Per page of the pieces: stale, and why.
        // Avoid allocating page flags under the stamp lock for short runs.
        let count = last + 1 - first;
        let mut local = [None; 64];
        let mut tls_heap;
        let mut heap;
        let stale: &mut [Option<bool>] = if count <= local.len() {
            &mut local[..count]
        } else if crate::perf_flags::shadow_tls() {
            tls_heap = TlsScratch::take(&STALE_MARKS_TLS);
            tls_heap.resize(count, None);
            &mut tls_heap[..count]
        } else {
            heap = vec![None; count];
            heap.as_mut_slice()
        };
        for page in first..=last {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => {
                    writes.next();
                    w
                }
                _ => 0,
            };
            let at = &mut copied[page - base];
            if *at == 0 || write > *at {
                stale[page - first] = Some(*at == 0);
                if (page * PAGE).max(start) >= span.0 && ((page + 1) * PAGE).min(end) <= span.1 {
                    *at = now;
                }
            }
        }
        let mut bytes = 0;
        for &(a, b, _) in pieces {
            let mut run: Option<usize> = None;
            let (lo, hi) = (a / PAGE, (b - 1) / PAGE);
            for page in lo..=hi + 1 {
                let is_stale = page <= hi && stale[page - first].is_some();
                #[cfg(feature = "diagnostics")]
                if let Some(Some(never)) = (page <= hi).then(|| stale[page - first]) {
                    let (x, y) = ((page * PAGE).max(a), ((page + 1) * PAGE).min(b));
                    crate::regions::why(x, y, if never { crate::regions::Why::First } else { crate::regions::Why::Written });
                    crate::askwhy::said(y - x);
                }
                if is_stale {
                    run.get_or_insert(page);
                } else if let Some(r) = run.take() {
                    bytes += self.copy((r * PAGE).max(a), (page * PAGE).min(b));
                }
            }
        }
        bytes
    }

    /// [`Shadow::update`] of `[from, to)` (inside the buffer) where no
    /// shader writes.
    fn update_free(&self, from: usize, to: usize) -> usize {
        if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
            #[cfg(feature = "diagnostics")]
            let asking = std::time::Instant::now();
            let copied_opt = if crate::perf_flags::shadow_tls() {
                let mut written = TlsScratch::take(&WATCH_TLS);
                if let Some(now) = crate::watch::writes_into(from, to, &mut written) {
                    self.watched.store(1, Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    {
                        crate::watch::observe(from, to);
                        let us = asking.elapsed().as_micros() as u64;
                        crate::regions::asked(from, us);
                        crate::askwhy::asked(from, to, us);
                    }
                    Some(self.copy_stale(from, to, now, &written))
                } else {
                    None
                }
            } else {
                with_watch_scratch(|written| {
                    let now = crate::watch::writes_into(from, to, written)?;
                    self.watched.store(1, Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    {
                        crate::watch::observe(from, to);
                        let us = asking.elapsed().as_micros() as u64;
                        crate::regions::asked(from, us);
                        crate::askwhy::asked(from, to, us);
                    }
                    Some(self.copy_stale(from, to, now, written))
                })
            };
            if let Some(copied) = copied_opt {
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    add(C::Checked, (to - from) as u64);
                    add(C::Unchanged, (to - from).saturating_sub(copied) as u64);
                }
                return copied;
            }
            self.watched.store(NOT_WATCHED, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WholeBytes, (to - from) as u64);
        #[cfg(feature = "diagnostics")]
        crate::askwhy::whole(to - from);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::regions::why(from, to, crate::regions::Why::Unwatched);
        self.copy(from, to);
        #[cfg(feature = "diagnostics")]
        crate::copystat::whole(from, to - from, started.elapsed().as_micros() as u64);
        to - from
    }

    /// Copies the pages of `[from, to)` written after their last copy
    /// (`written`: last writes by page, in page order; `now`: this
    /// asking), whole pages within the buffer.
    fn copy_stale(&self, from: usize, to: usize, now: u64, written: &[(usize, u64)]) -> usize {
        let base = self.start as usize / PAGE;
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        let mut writes = written.iter().peekable();
        let (mut bytes, mut run) = (0, None);
        let last = (to - 1) / PAGE;
        for page in from / PAGE..=last {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => {
                    writes.next();
                    w
                }
                _ => 0,
            };
            let at = &mut copied[page - base];
            if *at == 0 || write > *at {
                #[cfg(feature = "diagnostics")]
                {
                    let (x, y) = ((page * PAGE).max(from), ((page + 1) * PAGE).min(to));
                    crate::regions::why(x, y, if *at == 0 { crate::regions::Why::First } else { crate::regions::Why::Written });
                    crate::askwhy::said(y - x);
                }
                // A page only partly in the range is copied in part: it
                // stays stale for the rest.
                let (start, end) = (self.start as usize, (self.start + self.len) as usize);
                if (page * PAGE).max(start) >= from && ((page + 1) * PAGE).min(end) <= to {
                    *at = now;
                }
                run.get_or_insert(page);
            } else if let Some(first) = run.take() {
                bytes += self.copy((first * PAGE).max(from), (page * PAGE).min(to));
            }
        }
        // Cut to the range: next to it shaders may be writing the copy.
        if let Some(first) = run {
            bytes += self.copy((first * PAGE).max(from), ((last + 1) * PAGE).min(to));
        }
        bytes
    }

    /// Copies title memory `[from, to)`, cut to the buffer, into the copy.
    /// For loose windows with `skip_taken`, guards against concurrent takes
    /// and skips any `Owner::Taken` sub-ranges so GPU-owned memory is never
    /// read or overwritten.
    fn copy(&self, from: usize, to: usize) -> usize {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (from.max(start), to.min(end));
        if from >= to {
            return 0;
        }
        // Guard the common no-overlap path without allocating. If it
        // intersects a taken buffer, a snapshot selects gaps and each gap
        // is guarded again for the actual copy.
        if self.window && !self.owned && self.skip_taken {
            // Guard the common no-overlap case directly. If it fails, split
            // around the snapshot's taken ranges and guard each gap again:
            // a racing take either wins before a gap guard or waits for its copy.
            if let Some(ownership) = crate::regions::guard_not_taken(from, to - from) {
                let copied = self.copy_range_unowned(from, to);
                drop(ownership);
                self.card_changed(from - start, to - start);
                return copied;
            }
            let taken = crate::regions::taken_in(from, to);
            if let Some(parts) =
                copy_parts(from, to, self.window, self.owned, self.skip_taken, || taken)
            {
                return copy_guarded_parts(
                    parts,
                    crate::regions::guard_not_taken,
                    |lo, hi| self.copy_range_unowned(lo, hi),
                    |lo, hi| self.card_changed(lo - start, hi - start),
                );
            }
            // Ownership may have been released between the failed full-range
            // guard and the snapshot. Retry the full range under a fresh guard.
            if let Some(ownership) = crate::regions::guard_not_taken(from, to - from) {
                let copied = self.copy_range_unowned(from, to);
                drop(ownership);
                self.card_changed(from - start, to - start);
                return copied;
            }
            return 0;
        }
        self.copy_range(from, to)
    }

    /// Copies a range already clipped to this shadow's title-memory mapping.
    #[inline]
    fn copy_range(&self, from: usize, to: usize) -> usize {
        let start = self.start as usize;
        #[cfg(feature = "diagnostics")]
        crate::regions::read(from, to);
        // SAFETY: callers pass ranges clipped to this shadow's mapping.
        let at = unsafe { self.data.add(from - start) };
        crate::host::copy_mapped(at, from as *const u8, to - from, false);
        self.card_changed(from - start, to - start);
        to - from
    }

    /// Copies a range while the ownership read guard is held by the caller.
    #[inline]
    fn copy_range_unowned(&self, from: usize, to: usize) -> usize {
        let start = self.start as usize;
        #[cfg(feature = "diagnostics")]
        crate::regions::read(from, to);
        // SAFETY: callers pass ranges clipped to this shadow's mapping.
        let at = unsafe { self.data.add(from - start) };
        crate::host::copy_mapped_unowned(at, from as *const u8, to - from);
        to - from
    }

    /// At submission, the ranges of title memory a submission's lists read
    /// through views of the engine's size (`crate::rootsize`), in any
    /// order: each is copied whole ([`Shadow::take_exact`]) but where
    /// shaders of a submission not yet copied back may be writing (those
    /// parts are left as [`Shadow::update`] leaves them), and where final
    /// ranges the copy holds lie (`crate::finals`).
    /// Returns the ranges after joining, the bytes copied and the bytes
    /// left alone under shader writes.
    pub(crate) fn take_exact(&self, ranges: &[(usize, usize)]) -> (usize, usize, usize) {
        if self.owned {
            return (0, 0, 0);
        }
        let ranges = self.cut(ranges);
        let (Some(&(from, _)), Some(&(_, to))) = (ranges.first(), ranges.last()) else {
            return (0, 0, 0);
        };
        let busy = self.busy(from, to);
        let mut copied = 0;
        let skipped = visit_exact_free(&ranges, &busy, |lo, hi| {
            // Final ranges there (`crate::finals`): taken once per
            // generation, then left alone.
            let once = |a: usize, b: usize| {
                #[cfg(feature = "diagnostics")]
                crate::regions::why(a, b, crate::regions::Why::Final);
                self.copy(a, b)
            };
            let by_size = |a, b| {
                #[cfg(feature = "diagnostics")]
                crate::regions::why(a, b, crate::regions::Why::BySize);
                self.copy(a, b)
            };
            match crate::finals::refresh(&self.held, lo, hi, crate::finals::Path::BySize, once) {
                Some((plain, bytes)) => {
                    copied += bytes;
                    for (a, b) in plain {
                        copied += by_size(a, b);
                    }
                }
                None => copied += by_size(lo, hi),
            }
        });
        (ranges.len(), copied, skipped)
    }

    /// `ranges` of title memory cut to the buffer, in order, those that
    /// overlap or touch as one.
    fn cut(&self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        joined(ranges.iter().map(|&(a, b)| (a.max(start), b.min(end))).filter(|r| r.0 < r.1).collect())
    }

    /// The ranges shaders of a submission not yet copied back may be
    /// writing, cut to title memory `[from, to)`, sorted and disjoint: what a
    /// refresh leaves alone, as [`Shadow::update`] does.
    fn busy(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .overlaps_clamped(from, to)
    }

    /// Whether shaders read and write this copy in the card's own memory
    /// ([`cards`]).
    pub(crate) fn carded(&self) -> bool {
        self.card.is_some()
    }

    /// The CPU side's bytes at offsets `[from, to)` changed: they go to the
    /// card's side before the next submission.
    fn card_changed(&self, from: usize, to: usize) {
        let Some(card) = &self.card else {
            return;
        };
        if from >= to {
            return;
        }
        mark_card_dirty(&card.dirty, &card.has_dirty, &CARD_ANY_DIRTY, from, to);
    }

    /// Of a copy in the card's memory: the CPU's side (PC memory), the
    /// card side's bytes from before if made yet, and their size.
    pub(crate) fn card_sides(&self) -> Option<(&ID3D12Resource, Option<ID3D12Resource>, u64)> {
        let card = self.card.as_ref()?;
        let before = card.before.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Some((&card.staging, before, card.size))
    }

    /// Shader writes are declared for a copy in the card's memory: makes
    /// its "before" twin with `make` (bytes to buffer) if it has none.
    /// Whether one was made now: the caller fills it, whole, from the
    /// card's side before the submission's lists run. Without one (no
    /// memory) every piece of a declared range is fetched.
    pub(crate) fn card_make_before(&self, make: impl FnOnce(u64) -> Option<ID3D12Resource>) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        let mut before = card.before.lock().unwrap_or_else(|e| e.into_inner());
        if before.is_some() {
            return false;
        }
        *before = make(card.size);
        if before.is_some() {
            CARD_BYTES[1].fetch_add(card_hash_bytes(card.size), Ordering::Relaxed);
        }
        before.is_some()
    }

    /// The declared range `[address, end)` as the compare on the card
    /// takes it; `None` if none of it lies in the copy.
    pub(crate) fn card_span(&self, address: usize, end: usize) -> Option<CardSpan> {
        let (from, to) = self.inside(address, end.saturating_sub(address));
        (from < to).then(|| card_span_of(self.start as usize, from, to))
    }

    /// The pieces that hold offsets `[from, to)` of the copy (cut to it),
    /// as the card's hashing takes them.
    pub(crate) fn card_run(&self, from: usize, to: usize) -> CardSpan {
        let to = to.min(self.len as usize);
        card_span_of(self.start as usize, from.min(to.saturating_sub(1)), to)
    }

    /// The offsets of piece `i` of `span` that lie in the span.
    pub(crate) fn card_piece(&self, span: &CardSpan, i: u32) -> (usize, usize) {
        card_piece_of(self.start as usize, self.len as usize, span, i)
    }

    /// Before a copy-back puts `pieces` (offset in the copy, bytes) into
    /// title memory: their guards opened together
    /// (`crate::watch::opening`).
    pub(crate) fn opening(&self, pieces: impl Iterator<Item = (usize, usize)>) {
        let start = self.start as usize;
        crate::watch::opening(pieces.map(|(at, n)| (start + at, n)));
    }

    /// After a submission, for a copy in the card's memory: `gpu` is what
    /// the card's side holds at offset `at` on, in a piece the compare
    /// found differing. The bytes shaders wrote (those that differ from the
    /// CPU's side, which is what the card's side held when they started)
    /// go into title memory, those bytes only, as
    /// [`Shadow::copy_back_with`] puts them; the CPU's side takes the
    /// stretch from the first to the last of them merged (the title's
    /// bytes as read between them) and sends it up before the next
    /// submission. `title` is scratch memory.
    /// Returns the bytes written to title memory.
    pub(crate) fn card_merge(&self, at: usize, gpu: &[u8], title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_none() || at + gpu.len() > self.len as usize {
            return 0;
        }
        // SAFETY: inside the mapping (checked above); only the submitting
        // thread writes it.
        let old = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, old) else {
            return 0;
        };
        let last = last_difference(gpu, old).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, old) = (&gpu[first..=last], &mut old[first..=last]);
        title.clear();
        title.resize(n, 0);
        let mut written = 0;
        if crate::host::read_into((start + at) as *const u8, title) {
            // As in `copy_back_with`: the card's byte where it is not what
            // it was before the submission, else the title's as read; the
            // CPU's side takes that, and only the card's runs are stored.
            let mut runs = Vec::new();
            merge_piece(gpu, old, title, 0, &mut runs);
            old.copy_from_slice(title);
            // The last landing: a run not stored stays in the copy alone.
            written = store_runs(start + at, title, &runs, &mut Vec::new());
        } else {
            // Title memory is not mapped there: the copy keeps what the
            // card wrote, as before.
            old.copy_from_slice(gpu);
        }
        // The card's side and its "before" take the result.
        self.card_changed(at, at + n);
        written
    }

    /// The relay, for a copy in the card's memory: `gpu` is what the
    /// card's side held at offset `at` on when a fetch sent after send
    /// `fetched_after` (`crate::host`'s order of the queue) ran, in a piece
    /// the compare found differing. The bytes that differ from the CPU's
    /// side are what shaders wrote; they go into title memory, those bytes
    /// only ([`merge_piece`]), and into the CPU's side. Nothing is sent
    /// up afterwards (the card holds these bytes or newer ones: sending
    /// them up could undo a later flight's write), and the title's other
    /// bytes are left to the refresh.
    ///
    /// Left out: bytes of the CPU's side that hold title bytes the card
    /// had not received when the fetch ran, those still to go up and those
    /// that went up with a later send. There the card's side is the older
    /// one, and taking it for a shader's write would put it over what the
    /// title wrote. Under the CPU side's lock (the snapshot's, which such
    /// a copy has no other use for), as [`Shadow::merge_under_writes`].
    /// `title` is scratch memory. Returns the bytes written to title
    /// memory.
    pub(crate) fn card_merge_relay(&self, at: usize, gpu: &[u8], fetched_after: u64, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        let Some(card) = &self.card else {
            return 0;
        };
        if at + gpu.len() > self.len as usize {
            return 0;
        }
        let _side = self.before.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: inside the mapping (checked above). The offsets are in a
        // range declared and not done with, which no refresh writes; what
        // does write it (the title's bytes put in under shader writes)
        // holds the lock held here.
        let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, held) else {
            return 0;
        };
        let last = last_difference(gpu, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, held) = (&gpu[first..=last], &mut held[first..=last]);
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            dirty
                .iter()
                .copied()
                .chain(sent.iter().filter(|s| s.2 > fetched_after).map(|s| (s.0, s.1)))
                .filter(|&(a, b)| a < at + n && b > at)
                .collect()
        };
        title.clear();
        title.resize(n, 0);
        let mapped = crate::host::read_into((start + at) as *const u8, title);
        let mut runs = Vec::new();
        let parts = outside(at, at + n, skip);
        for &(a, b) in &parts {
            let (a, b) = (a - at, b - at);
            merge_piece(&gpu[a..b], &held[a..b], &mut title[a..b], a, &mut runs);
        }
        if !mapped {
            // Title memory that is not mapped: the CPU's side keeps what
            // the card wrote, as before; `title` is scratch then.
            for &(a, b) in &parts {
                held[a - at..b - at].copy_from_slice(&gpu[a - at..b - at]);
            }
            if !runs.is_empty() {
                let id = self.id;
                race(5, || format!("copy {id} (card): merge of {:#x}+{n:#x} into its CPU side only, title memory not there", start + at));
            }
            return 0;
        }
        // The CPU's side takes the card's bytes only where they reached
        // title memory ([`take_stored`]).
        let mut failed = Vec::new();
        let stored = store_runs(start + at, title, &runs, &mut failed);
        for &(a, b) in &parts {
            let (a, b) = (a - at, b - at);
            take_stored(&mut held[a..b], &gpu[a..b], a, &failed);
        }
        stored
    }
}

/// Diagnostics. Nothing here changes a copy or counts as a use of it.
#[cfg(feature = "diagnostics")]
impl Shadow {
    /// Where shaders find the copy: "card" (a card side), "mapped" (the
    /// card's memory the CPU maps), "fed" (the graphics heap fed in the
    /// card's memory),
    /// "pcw" and "pcb" (a window, a title buffer's copy, in the PC's
    /// memory).
    pub(crate) fn placement(&self) -> &'static str {
        if self.pieces {
            "pieces"
        } else if self.uploaded.is_some() {
            "uploaded"
        } else if self.fed {
            "fed"
        } else if self.owned {
            "owned"
        } else if self.card.is_some() {
            "card"
        } else if self.mapped {
            "mapped"
        } else if self.window {
            "pcw"
        } else {
            "pcb"
        }
    }
}

struct Entry<S = Arc<Shadow>> {
    end: u64,
    shadow: Option<S>,
    /// A buffer of the write-combined heap the GPU owns (`crate::wcheap`):
    /// its copy is made in the card's memory, never from title memory.
    taken: bool,
    /// Of such a buffer: title memory holds bytes the CPU wrote (initial
    /// data, a write lock closed) that go up to the copy once it is made.
    upload: bool,
    /// A buffer object of `crate::bufobj`, in its class or not: while in
    /// the class its copy is [`Shadow::uploaded_copy`], made at its first
    /// use; once it has left the class, a mirrored copy.
    object: Option<Arc<crate::bufobj::Object>>,
}

/// Segment tree over [`Buffers::map`] keys storing the maximum `end` in each
/// subtree so innermost-buffer queries (`holding`) and exact `Kept` span
/// queries (`holding_span`) run in O(log n) with no nesting-depth cap.
struct BufferIndex {
    keys: Vec<(u64, usize)>,
    ends: Vec<u64>,
    size: usize,
}

impl BufferIndex {
    fn of(map: &BTreeMap<(u64, usize), Entry>) -> Self {
        let size = map.len().next_power_of_two().max(1);
        let mut ends = vec![0u64; 2 * size];
        let mut keys = Vec::with_capacity(map.len());
        for (at, (key, entry)) in map.iter().enumerate() {
            keys.push(*key);
            ends[size + at] = entry.end;
        }
        for node in (1..size).rev() {
            ends[node] = ends[2 * node].max(ends[2 * node + 1]);
        }
        Self { keys, ends, size }
    }

    /// Maximum `end` over `keys[l..r]` (0 if `l >= r`).
    fn range_max(&self, mut l: usize, mut r: usize) -> u64 {
        let mut best = 0u64;
        l += self.size;
        r += self.size;
        while l < r {
            if l & 1 == 1 {
                best = best.max(self.ends[l]);
                l += 1;
            }
            if r & 1 == 1 {
                r -= 1;
                best = best.max(self.ends[r]);
            }
            l >>= 1;
            r >>= 1;
        }
        best
    }

    /// Finds `(holder_idx, below)` where `below` is the count of buffers
    /// starting at or below `address`, and `holder_idx < below` is the
    /// rightmost entry whose `end >= end_want`.
    fn find_idx(&self, address: u64, end: u64) -> Option<(usize, usize)> {
        let below = self.keys.partition_point(|key| *key <= (address, usize::MAX));
        let mut node = self.size + below.checked_sub(1)?;
        if self.ends[node] < end {
            loop {
                if node == 1 {
                    return None;
                }
                if node & 1 == 1 && self.ends[node - 1] >= end {
                    node -= 1;
                    break;
                }
                node >>= 1;
            }
            while node < self.size {
                node = if self.ends[2 * node + 1] >= end {
                    2 * node + 1
                } else {
                    2 * node
                };
            }
        }
        let idx = node - self.size;
        (idx < self.keys.len()).then_some((idx, below))
    }

    fn find(&self, address: u64, end: u64) -> Option<(u64, usize)> {
        let (idx, _) = self.find_idx(address, end)?;
        Some(self.keys[idx])
    }

    fn find_span(&self, address: u64, end: u64) -> Option<((u64, usize), u64, u64)> {
        let (idx, below) = self.find_idx(address, end)?;
        let from = self.keys[below - 1].0;
        let passed = self.range_max(idx + 1, below);
        let until = self.keys.get(below).map_or(u64::MAX, |k| k.0);
        Some((self.keys[idx], from.max(passed), until))
    }

    /// All keys `(k_start, k_res)` with `k_start < end` and `entry.end > start`,
    /// visiting only subtrees whose maximum `end` exceeds `start`.
    fn overlapping(&self, start: u64, end: u64) -> Vec<(u64, usize)> {
        let below = self.keys.partition_point(|key| *key < (end, 0));
        let mut out = Vec::new();
        if below == 0 {
            return out;
        }
        self.collect_overlapping(1, 0, self.size, below, start, &mut out);
        out
    }

    fn collect_overlapping(
        &self,
        node: usize,
        lo: usize,
        hi: usize,
        below: usize,
        start: u64,
        out: &mut Vec<(u64, usize)>,
    ) {
        if lo >= below || self.ends[node] <= start {
            return;
        }
        if node >= self.size {
            let idx = node - self.size;
            if idx < self.keys.len() {
                out.push(self.keys[idx]);
            }
            return;
        }
        let mid = lo + (hi - lo) / 2;
        self.collect_overlapping(2 * node, lo, mid, below, start, out);
        self.collect_overlapping(2 * node + 1, mid, hi, below, start, out);
    }
}

const AUG_BLOCK_MAX: usize = 64;

/// Cold per-entry metadata kept beside hot `addrs`/`ends` slices in [`AugBlock`]
/// so binary searches and reverse `ends` scans never touch `Arc<Shadow>` cache lines,
/// while hits resolve directly without a second `BTreeMap::get` (`XIAOHU_SHADOW_AUG_DIRECT`).
struct AugMeta {
    res: usize,
    has_object: bool,
    shadow: Option<Arc<Shadow>>,
}

struct AugBlock {
    addrs: Vec<u64>,
    ends: Vec<u64>,
    meta: Vec<AugMeta>,
}

/// Incremental 2-level sorted-block augmented max-end index over [`Buffers::map`]
/// (`XIAOHU_SHADOW_AUG_TREE` + `XIAOHU_SHADOW_AUG_DIRECT`): updated in O(log n + B)
/// on `insert`/`remove` so streaming buffer registration never drops and rebuilds a
/// full segment tree or stalls recording threads on `OnceLock`, and stores 8-byte
/// `addrs` + `ends` slices with direct `Arc<Shadow>` metadata to bypass `BTreeMap::get`.
struct AugIndex {
    first_addrs: Vec<u64>,
    first_res: Vec<usize>,
    max_ends: Vec<u64>,
    blocks: Vec<AugBlock>,
}

impl AugIndex {
    const fn new() -> Self {
        Self {
            first_addrs: Vec::new(),
            first_res: Vec::new(),
            max_ends: Vec::new(),
            blocks: Vec::new(),
        }
    }

    #[inline]
    fn first_partition_point_le(&self, key: (u64, usize)) -> usize {
        let mut lo = 0usize;
        let mut hi = self.first_addrs.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if (self.first_addrs[mid], self.first_res[mid]) <= key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    #[inline]
    fn block_binary_search(blk: &AugBlock, key: (u64, usize)) -> Result<usize, usize> {
        let mut lo = 0usize;
        let mut hi = blk.addrs.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match (blk.addrs[mid], blk.meta[mid].res).cmp(&key) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    #[cfg(test)]
    fn insert(&mut self, key: (u64, usize), end: u64) {
        self.insert_with(key, end, false, None);
    }

    fn insert_with(&mut self, key: (u64, usize), end: u64, has_object: bool, shadow: Option<Arc<Shadow>>) {
        let meta = AugMeta { res: key.1, has_object, shadow };
        if self.blocks.is_empty() {
            self.first_addrs.push(key.0);
            self.first_res.push(key.1);
            self.max_ends.push(end);
            self.blocks.push(AugBlock {
                addrs: vec![key.0],
                ends: vec![end],
                meta: vec![meta],
            });
            return;
        }
        let bi = self.first_partition_point_le(key).saturating_sub(1);
        let blk = &mut self.blocks[bi];
        match Self::block_binary_search(blk, key) {
            Ok(pos) => {
                let old_end = blk.ends[pos];
                blk.ends[pos] = end;
                blk.meta[pos] = meta;
                if end >= self.max_ends[bi] {
                    self.max_ends[bi] = end;
                } else if old_end == self.max_ends[bi] {
                    self.max_ends[bi] = blk.ends.iter().copied().max().unwrap_or(0);
                }
            }
            Err(pos) => {
                blk.addrs.insert(pos, key.0);
                blk.ends.insert(pos, end);
                blk.meta.insert(pos, meta);
                if pos == 0 {
                    self.first_addrs[bi] = key.0;
                    self.first_res[bi] = key.1;
                }
                if end > self.max_ends[bi] {
                    self.max_ends[bi] = end;
                }
                if blk.addrs.len() > AUG_BLOCK_MAX {
                    let mid = blk.addrs.len() / 2;
                    let r_addrs = blk.addrs.split_off(mid);
                    let r_ends = blk.ends.split_off(mid);
                    let r_meta = blk.meta.split_off(mid);
                    let l_max = blk.ends.iter().copied().max().unwrap_or(0);
                    let r_max = r_ends.iter().copied().max().unwrap_or(0);
                    let r_first_addr = r_addrs[0];
                    let r_first_res = r_meta[0].res;
                    self.max_ends[bi] = l_max;
                    self.first_addrs.insert(bi + 1, r_first_addr);
                    self.first_res.insert(bi + 1, r_first_res);
                    self.max_ends.insert(bi + 1, r_max);
                    self.blocks.insert(
                        bi + 1,
                        AugBlock {
                            addrs: r_addrs,
                            ends: r_ends,
                            meta: r_meta,
                        },
                    );
                }
            }
        }
    }

    fn set_shadow(&mut self, key: &(u64, usize), shadow: Option<Arc<Shadow>>) {
        if self.blocks.is_empty() {
            return;
        }
        let p = self.first_partition_point_le(*key);
        if p == 0 {
            return;
        }
        let blk = &mut self.blocks[p - 1];
        if let Ok(pos) = Self::block_binary_search(blk, *key) {
            blk.meta[pos].shadow = shadow;
        }
    }

    fn remove(&mut self, key: &(u64, usize)) {
        if self.blocks.is_empty() {
            return;
        }
        let p = self.first_partition_point_le(*key);
        if p == 0 {
            return;
        }
        let bi = p - 1;
        let blk = &mut self.blocks[bi];
        let Ok(pos) = Self::block_binary_search(blk, *key) else {
            return;
        };
        blk.addrs.remove(pos);
        let old_end = blk.ends.remove(pos);
        blk.meta.remove(pos);
        if blk.addrs.is_empty() {
            self.blocks.remove(bi);
            self.first_addrs.remove(bi);
            self.first_res.remove(bi);
            self.max_ends.remove(bi);
        } else {
            if pos == 0 {
                self.first_addrs[bi] = blk.addrs[0];
                self.first_res[bi] = blk.meta[0].res;
            }
            if old_end == self.max_ends[bi] {
                self.max_ends[bi] = blk.ends.iter().copied().max().unwrap_or(0);
            }
        }
    }

    fn find(&self, address: u64, end: u64) -> Option<(u64, usize)> {
        let bp = self.first_addrs.partition_point(|&a| a <= address);
        if bp == 0 {
            return None;
        }
        let bi = bp - 1;
        let blk = &self.blocks[bi];
        let pos = blk.addrs.partition_point(|&a| a <= address);
        for i in (0..pos).rev() {
            if blk.ends[i] >= end {
                return Some((blk.addrs[i], blk.meta[i].res));
            }
        }
        for b in (0..bi).rev() {
            if self.max_ends[b] >= end {
                let hblk = &self.blocks[b];
                for i in (0..hblk.ends.len()).rev() {
                    if hblk.ends[i] >= end {
                        return Some((hblk.addrs[i], hblk.meta[i].res));
                    }
                }
            }
        }
        None
    }

    /// Single-pass `find_span` returning `(key, entry_end, from, until, has_object, shadow)`
    /// directly from [`AugIndex`] so callers bypass `BTreeMap::get(&key)`.
    #[inline]
    fn find_span_direct(
        &self,
        address: u64,
        end: u64,
    ) -> Option<((u64, usize), u64, u64, u64, bool, Option<&Arc<Shadow>>)> {
        let bp = self.first_addrs.partition_point(|&a| a <= address);
        if bp == 0 {
            return None;
        }
        let bi = bp - 1;
        let blk = &self.blocks[bi];
        let pos = blk.addrs.partition_point(|&a| a <= address);
        let from = blk.addrs[pos - 1];
        let until = if pos < blk.addrs.len() {
            blk.addrs[pos]
        } else {
            self.first_addrs.get(bi + 1).copied().unwrap_or(u64::MAX)
        };
        let mut passed = 0u64;
        for i in (0..pos).rev() {
            let e = blk.ends[i];
            if e >= end {
                let m = &blk.meta[i];
                return Some(((blk.addrs[i], m.res), e, from.max(passed), until, m.has_object, m.shadow.as_ref()));
            }
            passed = passed.max(e);
        }
        for b in (0..bi).rev() {
            let bm = self.max_ends[b];
            if bm < end {
                passed = passed.max(bm);
                continue;
            }
            let hblk = &self.blocks[b];
            for i in (0..hblk.ends.len()).rev() {
                let e = hblk.ends[i];
                if e >= end {
                    let m = &hblk.meta[i];
                    return Some((
                        (hblk.addrs[i], m.res),
                        e,
                        from.max(passed),
                        until,
                        m.has_object,
                        m.shadow.as_ref(),
                    ));
                }
                passed = passed.max(e);
            }
        }
        None
    }

    fn find_span(&self, address: u64, end: u64) -> Option<((u64, usize), u64, u64)> {
        self.find_span_direct(address, end)
            .map(|(key, _, from, until, _, _)| (key, from, until))
    }

    fn overlapping(&self, start: u64, end: u64) -> Vec<(u64, usize)> {
        let bp = self.first_addrs.partition_point(|&a| a < end);
        let mut out = Vec::new();
        if bp == 0 {
            return out;
        }
        for b in 0..bp {
            if self.max_ends[b] <= start {
                continue;
            }
            let blk = &self.blocks[b];
            if b + 1 < bp {
                for i in 0..blk.addrs.len() {
                    if blk.ends[i] > start {
                        out.push((blk.addrs[i], blk.meta[i].res));
                    }
                }
            } else {
                for i in 0..blk.addrs.len() {
                    if blk.addrs[i] >= end {
                        break;
                    }
                    if blk.ends[i] > start {
                        out.push((blk.addrs[i], blk.meta[i].res));
                    }
                }
            }
        }
        out
    }
    fn any_overlapping_other_than(&self, start: u64, end: u64, only: (u64, usize)) -> bool {
        let bp = self.first_addrs.partition_point(|&a| a < end);
        for b in 0..bp {
            if self.max_ends[b] <= start {
                continue;
            }
            let blk = &self.blocks[b];
            if b + 1 < bp {
                for i in 0..blk.addrs.len() {
                    if blk.ends[i] > start && (blk.addrs[i], blk.meta[i].res) != only {
                        return true;
                    }
                }
            } else {
                for i in 0..blk.addrs.len() {
                    if blk.addrs[i] >= end {
                        break;
                    }
                    if blk.ends[i] > start && (blk.addrs[i], blk.meta[i].res) != only {
                        return true;
                    }
                }
            }
        }
        false
    }
}

struct Buffers {
    map: BTreeMap<(u64, usize), Entry>,
    index: std::sync::OnceLock<BufferIndex>,
    aug: AugIndex,
}

impl Buffers {
    const fn new() -> Self {
        Self {
            map: BTreeMap::new(),
            index: std::sync::OnceLock::new(),
            aug: AugIndex::new(),
        }
    }

    fn index(&self) -> &BufferIndex {
        self.index.get_or_init(|| BufferIndex::of(&self.map))
    }

    fn find(&self, address: u64, end: u64) -> Option<(u64, usize)> {
        if crate::perf_flags::opt_shadow_aug_tree() {
            self.aug.find(address, end)
        } else {
            self.index().find(address, end)
        }
    }

    fn find_span(&self, address: u64, end: u64) -> Option<((u64, usize), u64, u64)> {
        if crate::perf_flags::opt_shadow_aug_tree() {
            self.aug.find_span(address, end)
        } else {
            self.index().find_span(address, end)
        }
    }

    /// All keys whose `[k.0, e.end)` overlaps `[start, end)`: O(k log n) via
    /// [`AugIndex`] (when `XIAOHU_SHADOW_AUG_TREE` is on) or [`BufferIndex`]
    /// when already built, otherwise an exact scan of `..(end, 0)`.
    fn overlapping(&self, start: u64, end: u64) -> Vec<(u64, usize)> {
        if crate::perf_flags::opt_shadow_aug_tree() {
            return self.aug.overlapping(start, end);
        }
        if let Some(idx) = self.index.get() {
            return idx.overlapping(start, end);
        }
        self.map
            .range(..(end, 0))
            .filter(|(_, e)| e.end > start)
            .map(|(k, _)| *k)
            .collect()
    }

    /// Whether any registration other than `only` overlaps `[start, end)`.
    fn has_other_overlap(&self, start: u64, end: u64, only: (u64, usize)) -> bool {
        if crate::perf_flags::opt_shadow_aug_tree() {
            return self.aug.any_overlapping_other_than(start, end, only);
        }
        if let Some(idx) = self.index.get() {
            return idx.overlapping(start, end).into_iter().any(|k| k != only);
        }
        self.map
            .range(..(end, 0))
            .any(|(&k, e)| k != only && k.0 < e.end && e.end > start)
    }

    fn invalidate(&mut self) {
        self.index = std::sync::OnceLock::new();
    }

    fn insert(&mut self, key: (u64, usize), entry: Entry) -> Option<Entry> {
        if crate::perf_flags::opt_shadow_aug_tree() {
            self.aug
                .insert_with(key, entry.end, entry.object.is_some(), entry.shadow.clone());
            if self.index.get().is_some() {
                self.invalidate();
            }
        } else {
            self.invalidate();
        }
        self.map.insert(key, entry)
    }

    fn sync_aug_shadow(&mut self, key: &(u64, usize), shadow: Option<Arc<Shadow>>) {
        if crate::perf_flags::opt_shadow_aug_tree() {
            self.aug.set_shadow(key, shadow);
        }
    }

    fn remove(&mut self, key: &(u64, usize)) -> Option<Entry> {
        if crate::perf_flags::opt_shadow_aug_tree() {
            self.aug.remove(key);
            if self.index.get().is_some() {
                self.invalidate();
            }
        } else {
            self.invalidate();
        }
        self.map.remove(key)
    }

    fn drain_range_if<R, F, V>(&mut self, range: R, mut pred: F, mut visit: V)
    where
        R: std::ops::RangeBounds<(u64, usize)>,
        F: FnMut(&(u64, usize), &mut Entry) -> bool,
        V: FnMut((u64, usize), Entry),
    {
        let aug_on = crate::perf_flags::opt_shadow_aug_tree();
        let mut removed_any = false;
        for (key, entry) in self.map.extract_if(range, |k, e| pred(k, e)) {
            if aug_on {
                self.aug.remove(&key);
            }
            removed_any = true;
            visit(key, entry);
        }
        if removed_any && (!aug_on || self.index.get().is_some()) {
            self.invalidate();
        }
    }

    fn get_mut(&mut self, key: &(u64, usize)) -> Option<&mut Entry> {
        self.map.get_mut(key)
    }

    fn range_mut<R: std::ops::RangeBounds<(u64, usize)>>(
        &mut self,
        range: R,
    ) -> std::collections::btree_map::RangeMut<'_, (u64, usize), Entry> {
        self.map.range_mut(range)
    }
}

impl std::ops::Deref for Buffers {
    type Target = BTreeMap<(u64, usize), Entry>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

/// Title buffers by (start address, resource), with their copy once made.
/// Read by every lookup ([`find`]) of every recording thread; written where
/// an entry is registered, removed or reclassed, or its copy is made or let
/// go.
static BUFFERS: RwLock<Buffers> = RwLock::new(Buffers::new());

fn buffers() -> std::sync::RwLockReadGuard<'static, Buffers> {
    BUFFERS.read().unwrap_or_else(|e| e.into_inner())
}

fn buffers_mut() -> std::sync::RwLockWriteGuard<'static, Buffers> {
    let mut map = BUFFERS.write().unwrap_or_else(|e| e.into_inner());
    // Under the lock, before anything changes: an answer a thread kept
    // ([`Kept`]) is given no more. `Buffers::insert` and `Buffers::remove`
    // already invalidate the lazy [`BufferIndex`] whenever keys or ends
    // change; in-place updates (such as storing `entry.shadow` in `lookup`)
    // leave keys and `entry.end` untouched and keep the index valid.
    if !crate::perf_flags::opt_shadow_aug_tree() && !crate::perf_flags::opt_shadow_index_keep() {
        map.invalidate();
    }
    OPENED.fetch_add(1, Ordering::Release);
    map
}

/// Diagnostics: every buffer of the title for the frame recorder (`crate::framerec`), a line
/// each: its title memory, the resource, and its host copy (the host buffer, its address on
/// the card at the copy's start).
#[cfg(feature = "diagnostics")]
pub(crate) fn frame_record(mut say: impl FnMut(String)) {
    for (&(start, resource), entry) in buffers().iter() {
        let copy = entry.shadow.as_ref().map_or("none".to_owned(), |s| {
            let (at, len) = s.span();
            format!("{:?} va {:#x} of {at:#x}+{len:#x} {}", windows::core::Interface::as_raw(&s.buffer), s.gpu(at), s.placement())
        });
        say(format!("{resource:#x} at {start:#x}+{:#x} host {copy}", entry.end - start));
    }
}

/// How often the table of title buffers was opened for a change
/// ([`buffers_mut`]).
static OPENED: AtomicU64 = AtomicU64::new(0);

/// An answer of [`lookup`] a thread keeps: while the table is as it was
/// (`opened`), every ask `[address, end)` with `from <= address < until` and
/// `end <= self.end` finds the same buffer, whose copy is `copy`, the fed
/// heap's.
///
/// The answer holds the copy (`copy`, counted on this thread alone): an ask
/// it answers takes a count of the thread's and writes nothing another
/// thread reads ([`Found`]). A copy the table has let go stays with the
/// thread until its next ask no answer meets ([`found`]): at most [`KEPT`]
/// copies, with a thread that asks no more.
///
/// Why the span answers alike ([`holding_span`]): the buffer that holds an
/// ask is the first, going down from the ask's address among the buffers
/// that start at or below it, that ends at or past the ask's end. From
/// `from` to `until` the buffers that start at or below the address are the
/// same ones in the same order, and those passed over before the holder end
/// at or below `from`, so they hold no ask that begins there.
const KEPT_FLAG_CHECK_IN_CLASS: u8 = 1 << 0;
const KEPT_FLAG_NOTE_SMALL: u8 = 1 << 1;
const KEPT_FLAG_OWNED_NON_WINDOW: u8 = 1 << 2;

#[inline]
fn needs_note_small(shadow: &Shadow) -> bool {
    !shadow.owned && !shadow.mapped && shadow.len.next_multiple_of(1 << 16) < CARD_LEAST
}

#[inline]
fn kept_flags_for(shadow: &Shadow, check_in_class: bool) -> u8 {
    if check_in_class {
        KEPT_FLAG_CHECK_IN_CLASS
    } else {
        let mut f = 0u8;
        if needs_note_small(shadow) {
            f |= KEPT_FLAG_NOTE_SMALL;
        }
        if shadow.owned && !shadow.window {
            f |= KEPT_FLAG_OWNED_NON_WINDOW;
        }
        f
    }
}

struct Kept {
    opened: u64,
    from: u64,
    until: u64,
    end: u64,
    flags: u8,
    copy: std::rc::Rc<Arc<Shadow>>,
}

/// Answers a thread keeps at a time (legacy `KEPT_ANSWERS`).
const KEPT: usize = 4;

/// Inline slot count for `XIAOHU_SHADOW_KEPT_ALL`.
const KEPT_FAST: usize = 8;

/// Inline thread-local ring cache of stable buffer lookups (`XIAOHU_SHADOW_KEPT_ALL`).
/// Stores one `opened` epoch for the entire table so epoch validation is one integer
/// compare and hits never chase a heap `Vec` pointer.
struct KeptCache {
    opened: u64,
    len: u8,
    next: u8,
    entries: [Option<Kept>; KEPT_FAST],
}

impl KeptCache {
    const fn new() -> Self {
        Self {
            opened: u64::MAX,
            len: 0,
            next: 0,
            entries: [const { None }; KEPT_FAST],
        }
    }

    #[inline]
    fn clear(&mut self) {
        let n = self.len as usize;
        for slot in &mut self.entries[..n] {
            *slot = None;
        }
        self.len = 0;
        self.next = 0;
    }

    #[inline]
    fn find(&mut self, opened: u64, address: u64, end: u64) -> Option<(std::rc::Rc<Arc<Shadow>>, u8, u64, u64, u64)> {
        if self.opened != opened {
            if self.len > 0 {
                self.clear();
            }
            return None;
        }
        let n = self.len as usize;
        for slot in &self.entries[..n] {
            let Some(k) = slot.as_ref() else { continue };
            if k.from <= address && address < k.until && end <= k.end {
                if (k.flags & KEPT_FLAG_CHECK_IN_CLASS) != 0
                    && !k.copy.uploaded.as_ref().is_some_and(|o| o.in_class())
                {
                    return None;
                }
                return Some((std::rc::Rc::clone(&k.copy), k.flags, k.from, k.until, k.end));
            }
        }
        None
    }

    #[inline]
    fn contains_span(&mut self, opened: u64, address: u64, end: u64) -> bool {
        if self.opened != opened {
            if self.len > 0 {
                self.clear();
            }
            return false;
        }
        let n = self.len as usize;
        for slot in &self.entries[..n] {
            let Some(k) = slot.as_ref() else { continue };
            if k.from <= address && address < k.until && end <= k.end {
                return true;
            }
        }
        false
    }

    fn insert(&mut self, answer: Kept) {
        if self.opened != answer.opened {
            if self.len > 0 {
                self.clear();
            }
            self.opened = answer.opened;
        }
        let n = self.len as usize;
        for slot in &mut self.entries[..n] {
            if let Some(k) = slot.as_ref()
                && k.from == answer.from
                && k.until == answer.until
                && k.end == answer.end
            {
                *slot = Some(answer);
                return;
            }
        }
        if n < KEPT_FAST {
            self.entries[n] = Some(answer);
            self.len = (n + 1) as u8;
        } else {
            let at = (self.next as usize) % KEPT_FAST;
            self.entries[at] = Some(answer);
            self.next = ((at + 1) % KEPT_FAST) as u8;
        }
    }
}

/// A copy [`found`] gives. One a thread's kept answer gives ([`Kept`]) is
/// counted on that thread alone: taking it and letting it go write nothing
/// the other recording threads read, where a count on the copy itself is
/// one line of memory all of them write at every view made and every
/// address looked up. [`Found::shared`] takes the copy's own count, for
/// what outlives the ask or leaves the thread.
pub(crate) enum Found {
    Kept(std::rc::Rc<Arc<Shadow>>),
    Shared(Arc<Shadow>),
}

impl std::ops::Deref for Found {
    type Target = Arc<Shadow>;

    fn deref(&self) -> &Arc<Shadow> {
        match self {
            Found::Kept(copy) => copy,
            Found::Shared(copy) => copy,
        }
    }
}

impl Found {
    /// The copy, counted on itself.
    pub(crate) fn shared(self) -> Arc<Shadow> {
        match self {
            Found::Kept(copy) => Arc::clone(&copy),
            Found::Shared(copy) => copy,
        }
    }
}

thread_local! {
    /// The thread's kept answers and the place of the next one (legacy path).
    static KEPT_ANSWERS: std::cell::RefCell<(Vec<Kept>, usize)> = const { std::cell::RefCell::new((Vec::new(), 0)) };
    /// Inline 8-slot thread-local cache (`XIAOHU_SHADOW_KEPT_ALL`).
    static KEPT_FAST_CACHE: std::cell::RefCell<KeptCache> = const { std::cell::RefCell::new(KeptCache::new()) };
}

/// Asks for the fed heap answered by a kept answer, and by the table
/// (diagnostics builds).
#[cfg(feature = "diagnostics")]
static KEPT_ASKS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// [`OPENED`] at the last report.
#[cfg(feature = "diagnostics")]
static OPENED_SEEN: AtomicU64 = AtomicU64::new(0);

/// Diagnostics: mirrored copies placed in shared L0 slabs ([0]) versus copies
/// falling back to `Host::shared_buffer` ([1]) since the last report.
#[cfg(feature = "diagnostics")]
static MIRRORED_SLAB_COUNTS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

#[cfg(any(feature = "diagnostics", test))]
fn note_mirrored_slab_in(counts: &[AtomicU64; 2], placed: bool) {
    counts[usize::from(!placed)].fetch_add(1, Ordering::Relaxed);
}

#[cfg(any(feature = "diagnostics", test))]
fn take_mirrored_slab_in(counts: &[AtomicU64; 2]) -> (u64, u64) {
    (counts[0].swap(0, Ordering::Relaxed), counts[1].swap(0, Ordering::Relaxed))
}

/// The diagnostics report's line of [`KEPT_ASKS`], [`LOST`], and [`MIRRORED_SLAB_COUNTS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn kept_report(frames: f64) {
    let n = |k: usize| KEPT_ASKS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    let opened = OPENED.load(Ordering::Relaxed);
    tracing::debug!(
        "the fed heap's copy found by address per frame: {:.0} by an answer the thread kept, {:.0} by the table \
         of title buffers; the table opened for a change {:.1} times a frame; copies made and let go, another \
         thread's stored first or the buffer changed, {:.2} a frame",
        n(0),
        n(1),
        opened.abs_diff(OPENED_SEEN.swap(opened, Ordering::Relaxed)) as f64 / frames,
        LOST.swap(0, Ordering::Relaxed) as f64 / frames
    );
    let (mirrored_placed, mirrored_fallbacks) = take_mirrored_slab_in(&MIRRORED_SLAB_COUNTS);
    tracing::debug!(
        "mirrored shared-slab copies since the last report: {mirrored_placed} placed, {mirrored_fallbacks} fallbacks ({:.2} placed/frame, {:.2} fallbacks/frame)",
        mirrored_placed as f64 / frames,
        mirrored_fallbacks as f64 / frames,
    );
}

/// `f` of the copy a kept answer of the calling thread gives for `[address,
/// end)`, if one does.
fn kept<R>(address: u64, end: u64, f: impl FnOnce(&std::rc::Rc<Arc<Shadow>>) -> R) -> Option<R> {
    let opened = OPENED.load(Ordering::Acquire);
    if crate::perf_flags::shadow_kept_all() {
        return KEPT_FAST_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            if cache.contains_span(opened, address, end) {
                let n = cache.len as usize;
                for slot in &cache.entries[..n] {
                    if let Some(k) = slot.as_ref()
                        && k.from <= address
                        && address < k.until
                        && end <= k.end
                    {
                        return Some(f(&k.copy));
                    }
                }
            }
            None
        });
    }
    KEPT_ANSWERS.with_borrow(|(kept, _)| {
        kept.iter()
            .find(|k| k.opened == opened && k.from <= address && address < k.until && end <= k.end)
            .map(|k| f(&k.copy))
    })
}

/// The calling thread keeps `answer`, and lets go the answers the table's
/// change has ended, with their copies; with none ended and no place free,
/// in the place of the oldest.
fn keep(answer: Kept) {
    if crate::perf_flags::shadow_kept_all() {
        KEPT_FAST_CACHE.with(|cell| cell.borrow_mut().insert(answer));
        return;
    }
    KEPT_ANSWERS.with_borrow_mut(|(kept, next)| {
        kept.retain(|k| k.opened == answer.opened);
        if kept.len() < KEPT {
            kept.push(answer);
        } else {
            *next %= KEPT;
            kept[*next] = answer;
            *next = (*next + 1) % KEPT;
        }
    });
}

/// How the layer registers a title buffer (`crate::wcheap::registering`).
pub(crate) enum Registered {
    /// Mirrored, as any title memory.
    Mirrored,
    /// A buffer of the write-combined heap the GPU owns (`crate::wcheap`):
    /// with whether it has bytes the CPU wrote (initial data).
    Taken(bool),
    /// A buffer object of `crate::bufobj`.
    Uploaded(Arc<crate::bufobj::Object>),
}

/// A title buffer exists at `start` (`len` bytes). Inside the title's
/// creation of a buffer the write-combined heap gives to the GPU
/// (`crate::wcheap::registering`), it is taken here, before anything can
/// ask for its copy: a copy of another title buffer still registered over
/// its bytes (the buffer that had the address before, kept past its
/// release) is let go first, and windows outside buffers already over it
/// are counted (`crate::regions::Refused::WindowBefore`). Inside the
/// creation of a buffer object of `crate::bufobj` this registration is the
/// object's, and other title buffers still registered over its bytes are
/// let go the same way.
pub(crate) fn register(resource: usize, start: u64, len: u64) {
    let class = crate::wcheap::registering(start as usize, len as usize);
    insert(resource, start, len, class);
}

/// The buffer object `object` (`crate::bufobj`), which no resource of the
/// API registered inside its creation, at the creation's return: with
/// count x stride, under no resource (key 0).
pub(crate) fn register_object(object: Arc<crate::bufobj::Object>) {
    let (start, len) = (object.start as u64, object.len as u64);
    insert(0, start, len, Registered::Uploaded(object));
}

/// Whether a registered title buffer shares a byte with `[start, start +
/// len)`.
pub(crate) fn meets_registered(start: usize, len: usize) -> bool {
    let end = start.saturating_add(len.max(1));
    // An entry starting at the exclusive end cannot be a hit.
    buffers().has_other_overlap(start as u64, end as u64, (end as u64, 0))
}

/// Maximum unconsumed VRAM held by background-prepared `Shadow::uploaded_copy`
/// buffers (`XIAOHU_ALLOC_OFF_FRAME=1`).
const PREPARED_BUDGET_BYTES: u64 = 64 << 20;

/// Largest individual buffer object eligible for background preparation
/// (matches `heaps::MOST`, so every prepared buffer comes from pooled card heaps).
const PREPARED_MAX_OBJECT_BYTES: u64 = 32 << 20;

enum PreparedMap<V> {
    Std(std::collections::HashMap<usize, V>),
    Fast(crate::host::FastMap<usize, V>),
}

impl<V> PreparedMap<V> {
    fn new(fast: bool) -> Self {
        if fast {
            Self::Fast(Default::default())
        } else {
            Self::Std(std::collections::HashMap::new())
        }
    }

    fn contains_key(&self, key: &usize) -> bool {
        match self {
            Self::Std(m) => m.contains_key(key),
            Self::Fast(m) => m.contains_key(key),
        }
    }

    fn insert(&mut self, key: usize, value: V) -> Option<V> {
        match self {
            Self::Std(m) => m.insert(key, value),
            Self::Fast(m) => m.insert(key, value),
        }
    }

    fn get(&self, key: &usize) -> Option<&V> {
        match self {
            Self::Std(m) => m.get(key),
            Self::Fast(m) => m.get(key),
        }
    }

    fn remove(&mut self, key: &usize) -> Option<V> {
        match self {
            Self::Std(m) => m.remove(key),
            Self::Fast(m) => m.remove(key),
        }
    }

    fn list<T>(&self, mut of: impl FnMut(usize, &V) -> T) -> Vec<T> {
        match self {
            Self::Std(m) => m.iter().map(|(&k, v)| of(k, v)).collect(),
            Self::Fast(m) => m.iter().map(|(&k, v)| of(k, v)).collect(),
        }
    }

    #[cfg(test)]
    fn is_fast(&self) -> bool {
        matches!(self, Self::Fast(_))
    }
}

/// Bounded side table holding background-allocated `Shadow::uploaded_copy`
/// buffers until their first use in `lookup()`. Keeping them out of
/// `Entry::shadow` guarantees exact first-use `FirstSend::Upload` semantics
/// (title memory is still read at first bind/use, not at registration).
///
/// A copy holds the object it is of, so the owner here lives as long as its
/// entry does: that it is still wanted is asked of the table ([`waits_for_copy`]),
/// at the parking ([`park_prepared`]) and by the sweep ([`sweep_prepared`]).
struct PreparedStore<O, S> {
    entries: PreparedMap<(std::sync::Weak<O>, S, u64)>,
    bytes: u64,
    cap: u64,
}

impl<O, S> PreparedStore<O, S> {
    fn new(cap: u64) -> Self {
        Self::new_with_mode(cap, crate::perf_flags::shadow_tls())
    }

    fn new_with_mode(cap: u64, fast: bool) -> Self {
        Self { entries: PreparedMap::new(fast), bytes: 0, cap }
    }

    fn can_accept(&self, key: usize, bytes: u64) -> bool {
        !self.entries.contains_key(&key) && self.bytes.saturating_add(bytes) <= self.cap
    }

    fn insert(&mut self, key: usize, owner: std::sync::Weak<O>, value: S, bytes: u64) -> Result<(), S> {
        if !self.can_accept(key, bytes) {
            return Err(value);
        }
        self.entries.insert(key, (owner, value, bytes));
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(())
    }

    /// Removes and returns the prepared value matching `owner`, plus any stale
    /// value found at a colliding pointer so the caller can drop it unlocked.
    fn take(&mut self, key: usize, owner: &Arc<O>) -> (Option<S>, Option<S>) {
        let Some((weak, value, bytes)) = self.entries.remove(&key) else {
            return (None, None);
        };
        self.bytes = self.bytes.saturating_sub(bytes);
        if weak.upgrade().is_some_and(|o| Arc::ptr_eq(&o, owner)) {
            (Some(value), None)
        } else {
            (None, Some(value))
        }
    }

    /// Removes a prepared value if it belongs to `owner` (or its owner is dead),
    /// returning it for unlocked drop.
    fn remove(&mut self, key: usize, owner: &Arc<O>) -> Option<S> {
        let matches_or_dead = match self.entries.get(&key) {
            Some((weak, _, _)) => weak.upgrade().is_none_or(|o| Arc::ptr_eq(&o, owner)),
            None => return None,
        };
        if !matches_or_dead {
            return None;
        }
        let (_, value, bytes) = self.entries.remove(&key)?;
        self.bytes = self.bytes.saturating_sub(bytes);
        Some(value)
    }

    /// The entries' keys and owners.
    fn parked(&self) -> Vec<(usize, std::sync::Weak<O>)> {
        self.entries.list(|key, (weak, _, _)| (key, weak.clone()))
    }

    /// Removes the entry at `key` if it is still the one of `owner`, returning
    /// it for unlocked drop.
    fn forget(&mut self, key: usize, owner: &std::sync::Weak<O>) -> Option<S> {
        if !self.entries.get(&key).is_some_and(|(weak, _, _)| weak.ptr_eq(owner)) {
            return None;
        }
        let (_, value, bytes) = self.entries.remove(&key)?;
        self.bytes = self.bytes.saturating_sub(bytes);
        Some(value)
    }
}

/// Parks `copy` for `owner` until its first use; whether it stayed. `waits`:
/// whether the owner still waits for a copy, asked once the copy is parked and
/// with the store let go. A release takes the owner out of the table and then
/// its copy out of the store ([`drop_prepared`]): one that `waits` does not see
/// comes to the store after this, and one that it sees may have been there
/// before, so the copy is taken back here.
fn park_prepared<O, S>(
    store: &Mutex<Option<PreparedStore<O, S>>>,
    owner: &Arc<O>,
    copy: S,
    bytes: u64,
    waits: impl FnOnce() -> bool,
) -> bool {
    let lock = || store.lock().unwrap_or_else(|e| e.into_inner());
    let key = Arc::as_ptr(owner) as usize;
    let refused = lock()
        .get_or_insert_with(|| PreparedStore::new(PREPARED_BUDGET_BYTES))
        .insert(key, Arc::downgrade(owner), copy, bytes)
        .err();
    if refused.is_some() {
        return false;
    }
    if waits() {
        return true;
    }
    let gone = lock().as_mut().and_then(|store| store.remove(key, owner));
    drop(gone);
    false
}

/// Drops the parked copies whose owner no longer waits for one, with the store
/// let go while `waits` is asked and while they are dropped.
fn sweep_prepared<O, S>(store: &Mutex<Option<PreparedStore<O, S>>>, waits: impl Fn(&Arc<O>) -> bool) {
    let lock = || store.lock().unwrap_or_else(|e| e.into_inner());
    let parked = lock().as_ref().map(PreparedStore::parked).unwrap_or_default();
    for (key, owner) in parked {
        if owner.upgrade().is_some_and(|o| waits(&o)) {
            continue;
        }
        let gone = lock().as_mut().and_then(|store| store.forget(key, &owner));
        drop(gone);
    }
}

static PREPARED_UPLOADED: Mutex<Option<PreparedStore<crate::bufobj::Object, Arc<Shadow>>>> = Mutex::new(None);

#[inline]
fn prepared_key(object: &Arc<crate::bufobj::Object>) -> usize {
    Arc::as_ptr(object) as usize
}

fn take_prepared(object: &Arc<crate::bufobj::Object>) -> Option<Arc<Shadow>> {
    if !crate::perf_flags::alloc_off_frame() {
        return None;
    }
    let key = prepared_key(object);
    let (matched, stale) = {
        let mut guard = PREPARED_UPLOADED.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_mut() {
            Some(store) => store.take(key, object),
            None => (None, None),
        }
    };
    drop(stale);
    matched
}

fn drop_prepared(object: &Arc<crate::bufobj::Object>) {
    if !crate::perf_flags::alloc_off_frame() {
        return;
    }
    let key = prepared_key(object);
    let dropped = {
        let mut guard = PREPARED_UPLOADED.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_mut().and_then(|store| store.remove(key, object))
    };
    drop(dropped);
}

/// Whether `object` is in its class and a title buffer of it still has no copy.
fn waits_for_copy(object: &Arc<crate::bufobj::Object>) -> bool {
    let start = object.start as u64;
    object.in_class()
        && buffers()
            .range((start, 0)..=(start, usize::MAX))
            .any(|(_, e)| e.shadow.is_none() && e.object.as_ref().is_some_and(|o| Arc::ptr_eq(o, object)))
}

/// Drops any prepared `Shadow` whose `bufobj::Object` was released, has its
/// copy from elsewhere or left its uploaded class. Called periodically on the
/// background allocation worker.
pub(crate) fn sweep_dead_prepared() {
    sweep_prepared(&PREPARED_UPLOADED, waits_for_copy);
}

/// Pre-allocates `Shadow::uploaded_copy` for a newly registered buffer object
/// on the background allocation worker (`XIAOHU_ALLOC_OFF_FRAME=1`), storing
/// it in [`PREPARED_UPLOADED`] without publishing `Entry::shadow` or triggering
/// `FirstSend::Upload` early.
pub(crate) fn prepare_uploaded_copy(key: (u64, usize), object: Arc<crate::bufobj::Object>) -> bool {
    if !object.in_class() {
        return false;
    }
    let aligned = (object.len as u64).max(1).next_multiple_of(1 << 16);
    if aligned > PREPARED_MAX_OBJECT_BYTES || !crate::alloc_bg::vram_headroom_allows(aligned) {
        return false;
    }
    let obj_key = prepared_key(&object);
    {
        let map = buffers();
        let live_unmade = map.get(&key).is_some_and(|e| {
            e.shadow.is_none() && e.object.as_ref().is_some_and(|o| Arc::ptr_eq(o, &object))
        });
        if !live_unmade {
            return false;
        }
    }
    {
        let guard = PREPARED_UPLOADED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(store) = guard.as_ref()
            && !store.can_accept(obj_key, aligned)
        {
            return false;
        }
    }
    let Some(copy) = Shadow::uploaded_copy(object.clone()) else {
        return false;
    };
    // The object may have been used or released while this was made.
    park_prepared(&PREPARED_UPLOADED, &object, Arc::new(copy), aligned, || waits_for_copy(&object))
}

/// Exercise the same take and registration as a creation without title hooks.
#[cfg(test)]
pub(crate) fn register_taken_for_test(resource: usize, start: u64, len: u64) {
    assert!(crate::regions::take(start as usize, len as usize));
    insert(resource, start, len, Registered::Taken(false));
}

fn insert(resource: usize, start: u64, len: u64, class: Registered) {
    let end = start + len;
    let take = match class {
        Registered::Taken(data) => Some(data),
        _ => None,
    };
    let uploaded = matches!(class, Registered::Uploaded(_));
    let prep_object = if crate::perf_flags::alloc_off_frame() {
        match &class {
            Registered::Uploaded(object) => Some(Arc::downgrade(object)),
            _ => None,
        }
    } else {
        None
    };
    let mut stale: Vec<Arc<Shadow>> = Vec::new();
    let mut removed_objects: Vec<Arc<crate::bufobj::Object>> = Vec::new();
    // The end of an entry this one replaces under the same key, if longer:
    // its range is told changed too.
    let mut told = end;
    {
        let mut map = buffers_mut();
        // Another buffer registered over a buffer object in its class: its
        // entry is not the object's (counted, must be 0).
        if !uploaded
            && crate::bufobj::any()
            && map
                .range(..(end, 0))
                .rev()
                .take(256)
                .any(|(_, e)| e.end > start && e.object.as_ref().is_some_and(|o| o.in_class()))
        {
            crate::bufobj::registered_over(start as usize, len as usize);
        }
        if take.is_some() || uploaded {
            let over: Vec<(u64, usize)> = map
                .overlapping(start, end)
                .into_iter()
                .filter(|k| k.1 != resource || uploaded)
                .collect();
            for key in over {
                let gone = map.remove(&key);
                if let Some(entry) = &gone {
                    crate::descriptor::stage::changed(key.0, entry.end);
                    if let Some(obj) = &entry.object {
                        removed_objects.push(obj.clone());
                    }
                }
                let gone = gone.and_then(|e| e.shadow);
                if take.is_some() {
                    crate::wcheap::stale_entry(gone.is_some());
                }
                stale.extend(gone);
            }
        }
        let (taken, upload, object) = match class {
            Registered::Mirrored => (false, false, None),
            Registered::Taken(data) => (true, data, None),
            Registered::Uploaded(object) => (false, false, Some(object)),
        };
        insert_entry(
            &mut *map,
            (start, resource),
            Entry { end, shadow: None, taken, upload, object },
            &mut told,
            &mut stale,
        );
        // The buffer answers for its range from now on (and the one it
        // replaced no more for its own). Told under the lock, as every
        // other change is: no find sees the new map with the old count.
        // Only a take changes clamp_outside_taken for adjacent views.
        if taken {
            crate::descriptor::stage::taken_changed(start, told);
        } else {
            crate::descriptor::stage::changed(start, told);
        }
    }
    for obj in &removed_objects {
        drop_prepared(obj);
    }
    for shadow in stale {
        retire_copy(shadow);
    }
    if let Some(weak) = prep_object {
        crate::alloc_bg::enqueue_bufobj((start, resource), weak);
    }
    if take.is_some() {
        let evicted: Vec<Arc<Shadow>> = {
            let mut loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
            take_overlapping_windows(&mut loose, start, end, |s| s.owned)
                .into_iter()
                .map(|((w_start, w_len), shadow)| {
                    crate::descriptor::stage::changed(w_start, w_start.saturating_add(w_len));
                    shadow
                })
                .collect()
        };
        for shadow in evicted {
            crate::host::retire(shadow);
        }
    }
}

/// Removes and returns all loose-window entries `(w_start, w_len)` whose
/// range overlaps `[start, end)` unless `keep(value)` is true.
fn take_overlapping_windows<T>(
    loose: &mut BTreeMap<(u64, u64), T>,
    start: u64,
    end: u64,
    keep: impl Fn(&T) -> bool,
) -> Vec<((u64, u64), T)> {
    let keys: Vec<(u64, u64)> = loose
        .range(..(end, 0))
        .filter(|(k, v)| !keep(v) && k.0.saturating_add(k.1) > start)
        .map(|(k, _)| *k)
        .collect();
    keys.into_iter()
        .filter_map(|k| loose.remove(&k).map(|v| (k, v)))
        .collect()
}

/// The buffer object `object` (`crate::bufobj`) is released, or another
/// creation took its memory: its entries go, however they were registered,
/// with their copies, which the lists and uploads that hold them keep
/// alive.
pub(crate) fn let_go_object(object: &Arc<crate::bufobj::Object>) {
    let start = object.start as u64;
    let gone: Vec<Arc<Shadow>> = {
        let mut map = buffers_mut();
        let keys: Vec<(u64, usize)> = map
            .range((start, 0)..=(start, usize::MAX))
            .filter(|(_, e)| e.object.as_ref().is_some_and(|o| Arc::ptr_eq(o, object)))
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|k| map.remove(&k))
            .filter_map(|e| {
                crate::descriptor::stage::changed(start, e.end);
                e.shadow
            })
            .collect()
    };
    for shadow in gone {
        retire_copy(shadow);
    }
    drop_prepared(object);
}

/// A write lock on the buffer object `object` (`crate::bufobj`) closed:
/// the whole object goes up from title memory to its copy, ordered before
/// the next submission ([`owned_sends`]); before its first use nothing
/// does (that use reads title memory).
pub(crate) fn object_written(object: &Arc<crate::bufobj::Object>) -> crate::bufobj::Closed {
    object_lock_written(object, None)
}

/// A close with an optional observed write window in title memory.
pub(crate) fn object_lock_written(
    object: &Arc<crate::bufobj::Object>,
    window: Option<(usize, usize)>,
) -> crate::bufobj::Closed {
    let start = object.start as u64;
    let shadow = {
        let map = buffers();
        if crate::perf_flags::btree_range_fast() {
            map.range((start, 0)..)
                .take_while(|((s, _), _)| *s == start)
                .find(|(_, e)| e.object.as_ref().is_some_and(|o| Arc::ptr_eq(o, object)))
                .and_then(|(_, e)| e.shadow.clone())
                .filter(|s| s.uploaded.is_some())
        } else {
            map.range((start, 0)..=(start, usize::MAX))
                .find(|(_, e)| e.object.as_ref().is_some_and(|o| Arc::ptr_eq(o, object)))
                .and_then(|(_, e)| e.shadow.clone())
                .filter(|s| s.uploaded.is_some())
        }
    };
    match shadow {
        Some(shadow) => {
            owned_upload(&shadow, Upload::Written, window);
            crate::bufobj::Closed::Sent
        }
        None => crate::bufobj::Closed::BeforeUse,
    }
}

/// The taken buffer at `start` (`crate::wcheap`) closed a write lock: the
/// whole buffer goes up from title memory to its copy, ordered before the
/// next submission ([`owned_sends`]), or when the copy is made if it is not
/// yet. Some(true) if it went up now, Some(false) if it waits for the copy,
/// None if no taken buffer is registered there.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn taken_written(start: u64) -> Option<bool> {
    taken_lock_written(start, None)
}

/// As for buffer objects, an unknown write covers the entire taken copy.
pub(crate) fn taken_lock_written(start: u64, window: Option<(usize, usize)>) -> Option<bool> {
    // Its copy made, as at most closes: found with the table left as it is.
    let made = buffers()
        .range((start, 0)..=(start, usize::MAX))
        .map(|(_, e)| e)
        .find(|e| e.taken)
        .and_then(|e| e.shadow.clone().filter(|s| s.taken));
    if let Some(shadow) = made {
        owned_upload(&shadow, Upload::Written, window);
        return Some(true);
    }
    let shadow = {
        let mut map = buffers_mut();
        let entry = map.range_mut((start, 0)..=(start, usize::MAX)).map(|(_, e)| e).find(|e| e.taken)?;
        match &entry.shadow {
            Some(shadow) if shadow.taken => shadow.clone(),
            _ => {
                entry.upload = true;
                return Some(false);
            }
        }
    };
    owned_upload(&shadow, Upload::Written, window);
    Some(true)
}

/// The readback object at `start` (`crate::copyback`) holds a CPU write
/// found at a lock's close: the whole object goes up from title memory to
/// its copy ahead of the next submission, or when the copy is made if it is
/// not yet. True if it went up now.
pub(crate) fn readback_written(start: u64) -> bool {
    let shadow = {
        let mut map = buffers_mut();
        let Some(entry) = map.range_mut((start, 0)..=(start, usize::MAX)).map(|(_, e)| e).find(|e| e.taken) else {
            return false;
        };
        match &entry.shadow {
            Some(shadow) if shadow.readback.is_some() => shadow.clone(),
            _ => {
                entry.upload = true;
                return false;
            }
        }
    };
    owned_upload(&shadow, Upload::Readback, None);
    true
}

/// Removes the taken copy and tells the heap pass which addresses can be mirrored
/// again. The ownership range can outlive the shadow table entry.
pub(crate) fn let_go_taken(start: u64, released_end: Option<usize>) {
    let gone = {
        let mut map = buffers_mut();
        let mut end = released_end.map_or(start, |end| end as u64);
        let mut gone = Vec::new();
        map.drain_range_if(
            (start, 0)..=(start, usize::MAX),
            |_, e| e.taken,
            |_, entry| {
                end = end.max(entry.end);
                gone.extend(entry.shadow);
            },
        );
        crate::descriptor::stage::taken_changed(start, end);
        gone
    };
    for shadow in gone {
        retire_copy(shadow);
    }
}

/// Why a taken buffer's or a buffer object's bytes go up from title
/// memory.
#[derive(Clone, Copy)]
pub(crate) enum Upload {
    /// Its initial data, or a write lock closed before its copy was made
    /// (a buffer object: its first use).
    First,
    /// A write lock closed.
    Written,
    /// A readback object's CPU write, found at a lock's close
    /// (`crate::copyback`, which counts it).
    Readback,
}

/// An upload of title memory to a copy in the card's memory, waiting for
/// the next submission ([`owned_sends`]): the caller copies `len` bytes
/// from `offset` in `upload` to `at` in `copy` ahead of the
/// submission's lists, and (when `zero_len > 0`) zeroes
/// `[zero_at, zero_at + zero_len)` on the card from `Host::zero_card_buffer`.
pub(crate) struct OwnedSend {
    pub(crate) at: u64,
    // Only the first range from a shared staging cut balances its waiting count.
    first_range: bool,
    pub(crate) copy: Arc<Shadow>,
    pub(crate) upload: Option<ID3D12Resource>,
    pub(crate) offset: u64,
    pub(crate) len: u64,
    pub(crate) zero_at: u64,
    pub(crate) zero_len: u64,
    /// The upload arena it was cut from (`crate::staging::Piece`); none for
    /// a buffer of its own, which the caller retires once it is on the queue.
    pub(crate) arena: Option<usize>,
}

impl OwnedSend {
    /// Dedicated upload bytes charged to the COM reaper for this send.
    pub(crate) fn reaper_bytes(&self) -> usize {
        // Each cut reserves the whole shadow even when only dirty ranges are copied.
        if self.first_range { self.copy.len as usize } else { 0 }
    }

    /// Whether `upload` is a buffer of its own (retired by the caller).
    pub(crate) fn own_buffer(&self) -> bool {
        self.arena.is_none() && self.upload.is_some()
    }
}

/// `XIAOHU_SHADOW_DIRTY_PACK` (alias `VICTORY_SHADOW_DIRTY_PACK`, default OFF):
/// opt-in partial dirty-range upload packing for tracked buffer-object and
/// taken-buffer write closes. When off, write closes continue to snapshot the
/// whole shadow buffer as before.
fn shadow_dirty_pack() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_SHADOW_DIRTY_PACK")
            .or_else(|_| std::env::var("VICTORY_SHADOW_DIRTY_PACK"))
            .ok();
        let on = matches!(
            val.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
            Some("1" | "on" | "true" | "yes")
        );
        if on {
            tracing::info!("shadow dirty-range upload packing (XIAOHU_SHADOW_DIRTY_PACK): on");
        }
        on
    })
}

const MAX_DIRTY: usize = 16;

/// Full snapshots at write closes, including dirty-set overflow.
#[cfg(feature = "diagnostics")]
pub(crate) static FULL_CLOSES: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Dirty {
    spans: [(u64, u64); MAX_DIRTY],
    count: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct DirtyCopy {
    at: u64,
    offset: u64,
    len: u64,
    first_range: bool,
}

impl Dirty {
    fn copies(&self, base: u64) -> impl Iterator<Item = DirtyCopy> + '_ {
        self.spans[..self.count].iter().enumerate().map(move |(i, &(at, end))| {
            let offset = base.checked_add(at).expect("range inside staging cut");
            DirtyCopy { at, offset, len: end - at, first_range: i == 0 }
        })
    }

    fn record(&mut self, span: (u64, u64), len: u64) -> (u64, u64) {
        if self.insert(span) {
            return span;
        }
        #[cfg(feature = "diagnostics")]
        FULL_CLOSES.fetch_add(1, Ordering::Relaxed);
        self.count = 1;
        self.spans[0] = (0, len);
        (0, len)
    }

    // All intervals are half-open. False requests a fresh full snapshot.
    fn insert(&mut self, (mut a, mut b): (u64, u64)) -> bool {
        let spans = &self.spans[..self.count];
        let first = spans.partition_point(|&(_, end)| end < a);
        let last = spans.partition_point(|&(start, _)| start <= b);
        if first == last && self.count == MAX_DIRTY {
            return false;
        }
        if first < last {
            a = a.min(spans[first].0);
            b = b.max(spans[last - 1].1);
        }
        self.spans.copy_within(last..self.count, first + 1);
        self.spans[first] = (a, b);
        self.count = self.count + 1 - (last - first);
        true
    }
}

fn read_upload(ready: &AtomicBool, src: *const u8, into: &mut [u8], full: bool) {
    if !crate::host::read_title(src, into) {
        into.fill(0);
        // Release: pairs with the Acquire load in owned_upload() under OWNED_SENDS.
        ready.store(false, Ordering::Release);
    } else if full {
        // Release: pairs with the Acquire load in owned_upload() under OWNED_SENDS.
        ready.store(true, Ordering::Release);
    }
}

fn partial_window(start: u64, len: u64, ready: bool, window: Option<(usize, usize)>) -> Option<(u64, u64)> {
    let (ptr, size) = window?;
    let at = (ptr as u64).checked_sub(start)?;
    let end = at.checked_add(size as u64)?;
    start.checked_add(len)?;
    (ready && size != 0 && end <= len && size as u64 != len && (at | end).is_multiple_of(4))
        .then_some((at, end))
}

// Consecutive closes share one full-sized reservation. Snapshot immediately:
// a later lock can change title memory before submission. Never read WC memory.
struct PendingRanges {
    send: OwnedSend,
    mapping: usize,
    dirty: Dirty,
}

impl PendingRanges {
    fn snapshot(&mut self, span: (u64, u64)) {
        let shadow = &self.send.copy;
        let (at, end) = self.dirty.record(span, shadow.len);
        let len = end - at;
        // SAFETY: OWNED_SENDS exclusively owns this mapped shadow.len cut until
        // finish_ranges. partial_window checked both bounds and title address.
        let into = unsafe {
            std::slice::from_raw_parts_mut((self.mapping as *mut u8).add(at as usize), len as usize)
        };
        read_upload(&shadow.upload_ready, (shadow.start + at) as *const u8, into, false);
        if let Some(object) = &shadow.uploaded {
            crate::bufobj::sent(object, crate::bufobj::Sent::Close, into);
        } else {
            let i = Upload::Written as usize * 2;
            OWNED_UPLOADS[i].fetch_add(1, Ordering::Relaxed);
            OWNED_UPLOADS[i + 1].fetch_add(len, Ordering::Relaxed);
        }
    }
}

impl Sends {
    /// Queues an upload of a whole copy behind all that was asked for before
    /// it, the ranges not finished yet among them: they hold older bytes.
    fn queue_whole(&mut self, send: OwnedSend) {
        self.finish_ranges();
        if crate::perf_flags::vec_presize_fast() && self.sends.capacity() == 0 {
            self.sends.reserve(64);
        }
        self.sends.push(send);
    }

    fn finish_ranges(&mut self) {
        let Some(p) = self.pending.take() else { return };
        for DirtyCopy { at, offset, len, first_range } in p.dirty.copies(p.send.offset) {
            self.sends.push(OwnedSend {
                copy: p.send.copy.clone(),
                upload: p.send.upload.clone(),
                offset,
                at,
                len,
                zero_at: 0,
                zero_len: 0,
                arena: p.send.arena,
                first_range,
            });
        }
    }
}

/// `XIAOHU_OWNED_UPLOAD_FAST` (or `VICTORY_OWNED_UPLOAD_FAST`, default ON):
/// pure waste removal in `OWNED_SENDS` — skip per-cut arena `ID3D12Resource`
/// COM `AddRef`/`Release` (cloning each referenced arena buffer at most once
/// per submission in `TakenOwnedSends`) and pre-size `sends` outside the lock.
fn owned_upload_fast() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_OWNED_UPLOAD_FAST")
            .or_else(|_| std::env::var("VICTORY_OWNED_UPLOAD_FAST"))
            .ok();
        !matches!(val.as_deref().map(str::trim), Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO"))
    })
}

/// Uploads of fewer bytes are copied with [`OWNED_SENDS`] held: 64 KiB take
/// some microseconds.
const UPLOAD_SLOT_LEAST: usize = 64 << 10;

/// `XIAOHU_OWNED_UPLOAD_SLOTS` (or `VICTORY_OWNED_UPLOAD_SLOTS`, off by default):
/// uploads of this many bytes or more read title memory with [`OWNED_SENDS`]
/// let go, one of 64 slots ([`OWNED_IN_FLIGHT`]) standing for them meanwhile
/// ([`owned_upload_held`]). `None`: all with the lock held.
///
/// Asked with neither that lock nor the table's held: the first ask reads the
/// environment and writes to the log. It asks the other switches that are read
/// under them, for the same reason.
fn owned_upload_slots_threshold() -> Option<usize> {
    static THRESH: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *THRESH.get_or_init(|| {
        owned_upload_fast();
        crate::perf_flags::vec_presize_fast();
        let raw = std::env::var("XIAOHU_OWNED_UPLOAD_SLOTS")
            .or_else(|_| std::env::var("VICTORY_OWNED_UPLOAD_SLOTS"))
            .ok();
        let least = parse_upload_slots(raw.as_deref());
        tracing::info!(
            on = least.is_some(),
            least_bytes = least.unwrap_or(0),
            "buffer uploads: large ones are copied with their queue's lock let go (XIAOHU_OWNED_UPLOAD_SLOTS)"
        );
        least
    })
}

/// An on word selects 64 KiB. An explicit byte count starts at 256.
pub(crate) fn parse_upload_slots(raw: Option<&str>) -> Option<usize> {
    let word = xiaohu_core::switch::unquoted(raw?);
    match xiaohu_core::switch::on_off(word) {
        Some(true) => Some(UPLOAD_SLOT_LEAST),
        Some(false) => None,
        None if word.is_empty() => None,
        None => {
            let least = word.parse::<usize>().ok().filter(|&n| n >= 256);
            if least.is_none() {
                tracing::warn!("XIAOHU_OWNED_UPLOAD_SLOTS: expected a switch or at least 256 bytes, staying off");
            }
            least
        }
    }
}

/// Drained owned-buffer uploads for one submission: arena upload buffers are
/// cloned at most once per arena instead of once per cut.
pub(crate) struct TakenOwnedSends {
    pub(crate) sends: Vec<OwnedSend>,
    pub(crate) arenas: Vec<Option<ID3D12Resource>>,
}

impl TakenOwnedSends {
    pub(crate) fn empty() -> Self {
        Self { sends: Vec::new(), arenas: Vec::new() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.sends.is_empty()
    }
}

/// The uploads waiting, and the upload memory they are cut from.
struct Sends {
    pending: Option<PendingRanges>,
    sends: Vec<OwnedSend>,
    staging: crate::staging::Staging,
    /// Bitmask of [`OWNED_IN_FLIGHT`] slots claimed under `OWNED_SENDS`.
    active_slots: u64,
}

static OWNED_IN_FLIGHT: crate::staging::InFlightTable = crate::staging::InFlightTable::new();

static OWNED_SENDS: Mutex<Sends> = Mutex::new(Sends {
    pending: None,
    sends: Vec::new(),
    staging: crate::staging::Staging::new("upload memory of buffer objects and taken buffers", crate::bufobj::upload_memory),
    active_slots: 0,
});

/// Previous drained `sends` length so `owned_sends` pre-sizes the replacement
/// `Vec` outside `OWNED_SENDS`.
static LAST_OWNED_CAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(32);

pub(crate) fn trim_uploads(finished: u64, now: u64) {
    let released = match OWNED_SENDS.try_lock() {
        Ok(mut sends) => sends.staging.trim(finished, now),
        Err(_) => return,
    };
    if !released.is_empty() {
        tracing::debug!(arenas = released.len(), "buffer objects: released idle upload arenas");
        if crate::perf_flags::defer_empty_drops() {
            // SAFETY: plain desc queries on live upload arena buffers outside `OWNED_SENDS`.
            let bytes: u64 = released.iter().map(|arena| unsafe { arena.GetDesc() }.Width).sum();
            crate::host::release_later(crate::host::DeferredDropKind::UploadArena, released, bytes);
        } else if crate::perf_flags::effective_sweep_budget_us() > 0 {
            crate::host::drop_later(released);
        }
    }
}

/// Whether [`OWNED_SENDS`] may hold any (asked at every submission).
static OWNED_WAITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Uploads of taken buffers' bytes since the start, by [`Upload`]: count
/// and bytes each, then those that found no upload buffer.
pub(crate) static OWNED_UPLOADS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// [`OWNED_SENDS`] taken for a copy's first upload ([`Upload::First`]) by
/// [`lookup`], with the piece of upload memory cut for it: under the table's
/// write lock, before the copy is stored in the table and before that lock
/// is let go. The caller stores the copy, lets the table go and queues the
/// upload ([`owned_upload_held`]). Another thread finds the copy only once
/// the table is let go, so its next submission ([`owned_sends`]) waits for
/// this lock and takes the upload, and a close's upload of the copy
/// ([`object_written`], [`taken_written`], [`readback_written`]) queues
/// behind it, with later bytes. A submission asks first whether any upload
/// waits ([`owned_sends_waiting`]): told so here, before the table is let
/// go.
///
/// The piece is cut here, before anything is stored: `Err` where upload
/// memory must be made first. The caller then stores nothing, lets both
/// locks go, makes it ([`crate::staging::Want::make`]) and tries the store
/// again with it (`made`), so that the copy is never in the table while its
/// first upload is not queued and [`OWNED_SENDS`] is free. What of `made`
/// is not used stays in it, for the caller to drop with no lock held.
///
/// The one place the two locks nest, in this order. Nothing done under
/// [`OWNED_SENDS`] takes the table's lock, waits for a thread that holds
/// it, or makes memory on the host: the cut from upload memory made
/// already, the store of the copy with what goes with it (the buffer
/// object's first use, the readback's note of its copy, the staged views'
/// change: locks of their own, under which nothing else is taken), the
/// read of title memory (it does not wait for a change of the mapping,
/// `crate::safecopy::read`), and the counts' and checks' own locks. Its
/// cost: the table's write lock, which every recording thread's
/// find waits for, is held while this waits for an upload under way on
/// another thread, at a copy's first use only: a cut, and the read of a small
/// buffer (a large one is read with this lock let go, [`owned_upload_held`]).
/// This copy's own bytes are read with the table let go.
fn first_sends(
    len: u64,
    made: &mut Option<crate::staging::Made>,
) -> Result<(std::sync::MutexGuard<'static, Sends>, crate::staging::RawPiece), crate::staging::Want> {
    let mut sends = sends_for_first_use();
    let piece = if owned_upload_fast() {
        sends.staging.cut_from_raw(len, made)?
    } else {
        let p = sends.staging.cut_from(len, made)?;
        crate::staging::RawPiece { own: Some(p.buffer), offset: p.offset, data: p.data, arena: p.arena }
    };
    OWNED_WAITING.store(true, Ordering::Release);
    Ok((sends, piece))
}

/// First uses that had to wait for [`OWNED_SENDS`] with the table's write lock
/// held, since the last memory line: how many, their microseconds together,
/// and those of the longest.
static FIRST_WAITS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// [`OWNED_SENDS`] for a first use, its wait counted ([`FIRST_WAITS`]).
fn sends_for_first_use() -> std::sync::MutexGuard<'static, Sends> {
    match OWNED_SENDS.try_lock() {
        Ok(sends) => return sends,
        Err(std::sync::TryLockError::Poisoned(e)) => return e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {}
    }
    let since = std::time::Instant::now();
    let sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
    let us = since.elapsed().as_micros() as u64;
    FIRST_WAITS[0].fetch_add(1, Ordering::Relaxed);
    FIRST_WAITS[1].fetch_add(us, Ordering::Relaxed);
    FIRST_WAITS[2].fetch_max(us, Ordering::Relaxed);
    sends
}

/// Acquires [`OWNED_SENDS`] under the table's write lock for a refused first
/// upload, including a zero-only send for a reused pooled copy.
fn first_zero_sends() -> std::sync::MutexGuard<'static, Sends> {
    let sends = sends_for_first_use();
    OWNED_WAITING.store(true, Ordering::Release);
    sends
}

/// The bytes of title memory under the copy `shadow` (a taken buffer's, a
/// buffer object's), now, into upload memory that goes to the copy on the
/// card ahead of the next submission's lists ([`owned_sends`];
/// `Host::small_send`). The piece is cut, the bytes read and the upload
/// queued in one section of [`OWNED_SENDS`]: a later upload holds later
/// bytes, whichever threads make them. A large one is queued before its bytes
/// are read, with the lock let go ([`owned_upload_held`]): an upload of the
/// same bytes waits here until they are. Upload memory is made with the lock
/// let go (`crate::staging`): the submitting thread waits for this lock.
fn owned_upload(shadow: &Arc<Shadow>, why: Upload, window: Option<(usize, usize)>) {
    let mut made: Option<crate::staging::Made> = None;
    let fast = owned_upload_fast();
    let least = owned_upload_slots_threshold();
    let dirty_pack = shadow_dirty_pack();
    let from = shadow.start as usize;
    let to = from.saturating_add(shadow.len as usize);
    loop {
        let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        if sends.active_slots != 0 && from < to {
            if let Some((slot_idx, slot_gen)) = OWNED_IN_FLIGHT.reap_and_find_overlap(&mut sends.active_slots, from, to) {
                drop(sends);
                OWNED_IN_FLIGHT.wait_slot(slot_idx, slot_gen);
                continue;
            }
        }
        let window = window.filter(|_| dirty_pack);
        // Deep diagnostics hash the entire object, including untouched bytes.
        #[cfg(feature = "diagnostics")]
        let window = window.filter(|_| !crate::copystat::deep_checks());
        // Acquire: pairs with the Release stores in read_upload() and no_upload().
        let range = partial_window(
            shadow.start,
            shadow.len,
            shadow.upload_ready.load(Ordering::Acquire),
            window,
        );
        if let Some(span) = range
            && let Some(p) = sends.pending.as_mut()
            && Arc::ptr_eq(&p.send.copy, shadow)
        {
            p.snapshot(span);
            return;
        }
        let cut = if fast {
            sends.staging.cut_from_raw(shadow.len, &mut made)
        } else {
            sends
                .staging
                .cut_from(shadow.len, &mut made)
                .map(|p| crate::staging::RawPiece { own: Some(p.buffer), offset: p.offset, data: p.data, arena: p.arena })
        };
        match cut {
            Ok(piece) => {
                if let Some(span) = range {
                    sends.finish_ranges();
                    let crate::staging::RawPiece { own: upload, offset, data, arena } = piece;
                    let mut p = PendingRanges {
                        send: OwnedSend {
                            at: 0,
                            first_range: true,
                            copy: shadow.clone(),
                            upload,
                            offset,
                            len: shadow.len,
                            zero_at: 0,
                            zero_len: 0,
                            arena,
                        },
                        mapping: data as usize,
                        dirty: Dirty::default(),
                    };
                    p.snapshot(span);
                    sends.pending = Some(p);
                    // Release publishes the pending cut to owned_sends_waiting.
                    OWNED_WAITING.store(true, Ordering::Release);
                    drop(sends);
                    drop(made);
                    return;
                }
                owned_upload_held(sends, piece, shadow, why, least);
                // (Made for another length: dropped unlocked.)
                drop(made);
                return;
            }
            Err(want) => {
                match unlock_for_upload_alloc(shadow, sends, made.take(), || want.make_or_owe()) {
                    Some(m) => made = Some(m),
                    None => {
                        owe_upload(shadow);
                        return;
                    }
                }
            }
        }
    }
}

/// Invalidates `shadow.upload_ready` while still holding [`OWNED_SENDS`],
/// then releases the lock and any previous allocation before making upload
/// memory unlocked so a concurrent close cannot queue a partial snapshot
/// that omits this uncommitted span if allocation fails.
fn unlock_for_upload_alloc<T>(
    shadow: &Shadow,
    sends: std::sync::MutexGuard<'static, Sends>,
    old_made: Option<crate::staging::Made>,
    make: impl FnOnce() -> Option<T>,
) -> Option<T> {
    // Release: pairs with the Acquire load in owned_upload() under OWNED_SENDS.
    shadow.upload_ready.store(false, Ordering::Release);
    drop(sends);
    drop(old_made);
    make()
}

/// No upload memory could be made for the copy `shadow`'s upload: its bytes
/// did not go up (counted; said once).
fn no_upload(shadow: &Shadow) {
    {
        let _sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        // Release: pairs with the Acquire load in owned_upload() under OWNED_SENDS.
        shadow.upload_ready.store(false, Ordering::Release);
    }
    note_no_upload(shadow);
}

fn note_no_upload(shadow: &Shadow) {
    if shadow.uploaded.is_some() {
        crate::bufobj::no_upload();
    } else if OWNED_UPLOADS[4].fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!(
            start = format_args!("{:#x}", shadow.start),
            len = shadow.len,
            "taken buffer: its bytes could not go up to its copy, no upload buffer"
        );
    }
}

/// Copies whose bytes found no upload memory. A close's upload is made once:
/// given up, the copy keeps what it held until the title happens to write the
/// object again. So the next submission makes it anew ([`owned_sends`]), with
/// the bytes as they are then, and so on until there is memory.
struct Owed<T> {
    any: AtomicBool,
    copies: Mutex<Vec<std::sync::Weak<T>>>,
}

static OWED: Owed<Shadow> = Owed::new();
/// What was still owed when a submission took the uploads ([`owned_sends`]): it
/// goes through the reserve behind them ([`pay_from_reserve`]).
static DUE: Owed<Shadow> = Owed::new();

impl<T> Owed<T> {
    const fn new() -> Self {
        Self { any: AtomicBool::new(false), copies: Mutex::new(Vec::new()) }
    }

    fn is_any(&self) -> bool {
        self.any.load(Ordering::Acquire)
    }

    /// Keeps `copy` (once), without keeping it alive.
    fn add(&self, copy: &Arc<T>) {
        let copy = Arc::downgrade(copy);
        let mut copies = self.copies.lock().unwrap_or_else(|e| e.into_inner());
        if !copies.iter().any(|c| c.ptr_eq(&copy)) {
            copies.push(copy);
        }
        self.any.store(true, Ordering::Release);
    }

    /// What is kept and still there, no longer kept here.
    fn take_all(&self) -> Vec<Arc<T>> {
        let copies = {
            let mut copies = self.copies.lock().unwrap_or_else(|e| e.into_inner());
            self.any.store(false, Ordering::Release);
            std::mem::take(&mut *copies)
        };
        copies.iter().filter_map(std::sync::Weak::upgrade).collect()
    }

    /// Hands what is kept and still there to `upload`, with no lock held, the
    /// smallest first (`len`). What is refused again comes back by
    /// [`Owed::add`], and with it all that are left, unasked: each ask is an
    /// allocation the host refuses, made under the submission lock.
    fn pay(&self, len: impl Fn(&T) -> u64, mut upload: impl FnMut(&Arc<T>)) {
        if !self.is_any() {
            return;
        }
        let mut due = self.take_all();
        due.sort_by_key(|copy| len(copy));
        for copy in &due {
            if self.is_any() {
                self.add(copy);
            } else {
                upload(copy);
            }
        }
    }
}

/// No upload memory for the copy `shadow` now ([`no_upload`]): it is owed. Not
/// a readback object's, which the card writes as well: a submission later, the
/// title's bytes could go over newer ones of the card.
fn owe_upload(shadow: &Arc<Shadow>) {
    no_upload(shadow);
    if shadow.readback.is_none() {
        OWED.add(shadow);
    }
}

/// Whether uploads are owed now, those due included.
pub(crate) fn owes() -> bool {
    OWED.is_any() || DUE.is_any()
}

/// Whether [`pay_from_reserve`] has something to send.
pub(crate) fn is_due() -> bool {
    DUE.is_any()
}

/// Sends what is due through the reserve (`crate::upload_reserve`), under the
/// submission lock and behind the uploads the submission took. The copies
/// written, for the caller to retire. `upload_ready` stays false: the next close
/// sends the whole object, as after any upload that was refused.
pub(crate) fn pay_from_reserve(rounds: &mut crate::upload_reserve::Rounds<'_>) -> Vec<Arc<Shadow>> {
    let due = DUE.take_all();
    for shadow in &due {
        let class = if shadow.uploaded() { crate::host::CopyClass::Object } else { crate::host::CopyClass::Taken };
        let mut at = 0;
        while at < shadow.len {
            let room = rounds.room((shadow.len - at) as usize);
            // SAFETY: the reserve's memory, `room.len` bytes.
            let into = unsafe { std::slice::from_raw_parts_mut(room.data, room.len) };
            if !crate::host::read_title((shadow.start + at) as *const u8, into) {
                into.fill(0);
            }
            rounds.push(crate::host::CopyUp {
                class,
                to: shadow.buffer.clone(),
                from: room.buffer,
                offset: room.offset,
                at,
                len: room.len as u64,
            });
            at += room.len as u64;
        }
        // (The check hashes what went up.)
        #[cfg(feature = "diagnostics")]
        if let Some(object) = &shadow.uploaded {
            let mut beside = vec![0u8; shadow.len as usize];
            if crate::host::read_title(shadow.start as *const u8, &mut beside) {
                crate::bufobj::sent(object, crate::bufobj::Sent::Close, &beside);
            }
        }
    }
    due
}

/// Makes the uploads owed anew; whether some of them still found no upload
/// memory.
pub(crate) fn pay_owed() -> bool {
    OWED.pay(|shadow| shadow.len, |shadow| owned_upload(shadow, Upload::Written, None));
    OWED.is_any()
}

/// Byte range `(zero_at, zero_len)` of a copy that must be zero-filled on the
/// card during its first upload:
/// - When `!needs_zero` (committed buffer, fresh never-allocated heap block, or
///   `XIAOHU_POOLED_COPY_ZERO=0`): `(0, 0)`.
/// - When `needs_zero && uploaded`: the full exposed tail `[len, host_width)`
///   past the uploaded title bytes, up to the 64 KiB host buffer width
///   (`(0, 0)` if `len` is already 64 KiB-aligned).
/// - When `needs_zero && !uploaded` (staging OOM): the entire exposed buffer
///   `[0, host_width)`.
#[cfg(test)]
pub(crate) fn first_zero_range_for(len: u64, needs_zero: bool, uploaded: bool) -> (u64, u64) {
    first_zero_range_in(len, len.next_multiple_of(1 << 16), needs_zero, uploaded)
}

/// As [`first_zero_range_for`], of a copy whose host buffer has `host_width`
/// bytes: a packed one's (`crate::smallpack`) are not on 64 KiB, and past them
/// lies another copy.
fn first_zero_range_in(len: u64, host_width: u64, needs_zero: bool, uploaded: bool) -> (u64, u64) {
    if !needs_zero {
        return (0, 0);
    }
    let host_width = host_width.max(1);
    if uploaded {
        let tail = host_width.saturating_sub(len);
        if tail > 0 { (len, tail) } else { (0, 0) }
    } else {
        (0, host_width)
    }
}

#[cfg(test)]
thread_local! {
    /// Run with a copy's address by a thread about to read its bytes with
    /// [`OWNED_SENDS`] let go ([`owned_upload_held`]).
    static ON_SLOT_COPY: std::cell::RefCell<Option<Box<dyn FnMut(u64)>>> = const { std::cell::RefCell::new(None) };
}

/// [`owned_upload`] with [`OWNED_SENDS`] held already (`sends`) and the
/// piece of upload memory cut in that same section (`piece`, of
/// `shadow.len` bytes at least).
///
/// A large copy (`least`: [`owned_upload_slots_threshold`]) is queued at once, takes a
/// slot of [`OWNED_IN_FLIGHT`] in the same section, and its bytes are read with
/// the lock let go: a frame's closes send up some 20 MB, and a first use of any
/// buffer waits for this lock with the table's write lock held
/// ([`first_sends`]), every recording thread and the submission behind it.
/// Until the slot is given back, on a panic too, the submission that took the
/// upload waits before it uses it ([`owned_sends`]), and an upload of the same
/// bytes before it is queued ([`owned_upload`]), so that a later upload still
/// holds later bytes. Whoever waits for a slot holds neither this lock nor the
/// table's; the thread that has one takes neither.
fn owned_upload_held(
    mut sends: std::sync::MutexGuard<'static, Sends>,
    piece: crate::staging::RawPiece,
    shadow: &Arc<Shadow>,
    why: Upload,
    least: Option<usize>,
) {
    let copy_len = shadow.len;
    let (zero_at, zero_len) = if matches!(why, Upload::First) {
        shadow.first_zero_range(true)
    } else {
        (0, 0)
    };
    let crate::staging::RawPiece { own: upload, offset, data, arena } = piece;
    // SAFETY: the upload memory's mapping, `copy_len` bytes at least.
    let into = unsafe { std::slice::from_raw_parts_mut(data, copy_len as usize) };
    let from = shadow.start as usize;
    let to = from.saturating_add(copy_len as usize);
    // (Not a readback object's: its bytes are the layer's snapshot, few.)
    if let Some(least) = least
        && !cfg!(feature = "diagnostics")
        && shadow.readback.is_none()
        && copy_len >= least as u64
        && from < to
        && let Some(_slot) = OWNED_IN_FLIGHT.claim_guard(&mut sends.active_slots, from, to)
    {
        sends.queue_whole(OwnedSend {
            at: 0,
            first_range: true,
            copy: shadow.clone(),
            upload,
            offset,
            len: copy_len,
            zero_at,
            zero_len,
            arena,
        });
        OWNED_WAITING.store(true, Ordering::Release);
        // Said under the lock, before the bytes are there: a close of this
        // copy waits for the slot before it asks, and one that then finds no
        // memory takes the word back after this.
        shadow.upload_ready.store(true, Ordering::Release);
        drop(sends);
        #[cfg(test)]
        ON_SLOT_COPY.with_borrow_mut(|probe| {
            if let Some(probe) = probe {
                probe(shadow.start);
            }
        });
        if !crate::host::read_title(shadow.start as *const u8, into) {
            into.fill(0);
            // Before the slot is given back, so that the next close sees it.
            shadow.upload_ready.store(false, Ordering::Release);
        }
        if let Some(object) = &shadow.uploaded {
            let why = match why {
                Upload::First => crate::bufobj::Sent::First,
                Upload::Written | Upload::Readback => crate::bufobj::Sent::Close,
            };
            crate::bufobj::sent(object, why, into);
        } else if !matches!(why, Upload::Readback) {
            let i = why as usize * 2;
            OWNED_UPLOADS[i].fetch_add(1, Ordering::Relaxed);
            OWNED_UPLOADS[i + 1].fetch_add(copy_len, Ordering::Relaxed);
        }
        return;
    }
    match &shadow.uploaded {
        Some(object) => {
            let why = match why {
                Upload::First => crate::bufobj::Sent::First,
                Upload::Written | Upload::Readback => crate::bufobj::Sent::Close,
            };
            // Diagnostics builds' check hashes what goes up: read beside,
            // not from the upload memory (write-combined).
            #[cfg(feature = "diagnostics")]
            {
                let mut beside = vec![0u8; copy_len as usize];
                read_upload(&shadow.upload_ready, shadow.start as *const u8, &mut beside, true);
                into.copy_from_slice(&beside);
                crate::bufobj::sent(object, why, &beside);
            }
            #[cfg(not(feature = "diagnostics"))]
            {
                read_upload(&shadow.upload_ready, shadow.start as *const u8, into, true);
                crate::bufobj::sent(object, why, into);
            }
        }
        None => {
            // A readback object: what goes up is what the layer left on the
            // card, hashed beside (the upload memory is write-combined).
            if let Some(rb) = &shadow.readback {
                let mut beside = vec![0u8; copy_len as usize];
                crate::copyback::readbacks::upload_snapshot(rb, &mut beside);
                into.copy_from_slice(&beside);
            } else {
                read_upload(&shadow.upload_ready, shadow.start as *const u8, into, true);
            }
            if !matches!(why, Upload::Readback) {
                let i = why as usize * 2;
                OWNED_UPLOADS[i].fetch_add(1, Ordering::Relaxed);
                OWNED_UPLOADS[i + 1].fetch_add(copy_len, Ordering::Relaxed);
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    if matches!(why, Upload::Written) {
        FULL_CLOSES.fetch_add(1, Ordering::Relaxed);
    }
    sends.finish_ranges();
    if crate::perf_flags::vec_presize_fast() && sends.sends.capacity() == 0 {
        sends.sends.reserve(64);
    }
    sends.sends.push(OwnedSend {
        at: 0,
        first_range: true,
        copy: shadow.clone(),
        upload,
        offset,
        len: copy_len,
        zero_at,
        zero_len,
        arena,
    });
    OWNED_WAITING.store(true, Ordering::Release);
}

/// Before the table publishes the copy, queue any zero and record the
/// refused first upload together. The next bind must see the debt too.
fn first_refused(shadow: &Arc<Shadow>) {
    let mut sends = first_zero_sends();
    let (zero_at, zero_len) = shadow.first_zero_range(false);
    if zero_len > 0 {
        sends.finish_ranges();
        if crate::perf_flags::vec_presize_fast() && sends.sends.capacity() == 0 {
            sends.sends.reserve(64);
        }
        sends.sends.push(OwnedSend {
            at: 0,
            first_range: true,
            copy: shadow.clone(),
            upload: None,
            offset: 0,
            len: 0,
            zero_at,
            zero_len,
            arena: None,
        });
        OWNED_WAITING.store(true, Ordering::Release);
    }
    shadow.upload_ready.store(false, Ordering::Release);
    if shadow.readback.is_none() {
        OWED.add(shadow);
    }
}

/// Whether uploads of taken buffers or buffer objects wait for a
/// submission ([`owned_sends`]).
pub(crate) fn owned_sends_waiting() -> bool {
    OWNED_WAITING.load(Ordering::Acquire) || OWED.is_any()
}

/// Within an uninterrupted run of full-buffer uploads to one destination, only
/// the final snapshot is observable. A missing key ends the run.
fn keep_latest_upload<T, K: Eq>(sends: &mut Vec<T>, key: impl Fn(&T) -> Option<K>) {
    sends.dedup_by(|later, earlier| {
        if let Some(destination) = key(earlier)
            && key(later) == Some(destination)
        {
            // dedup_by drops its first argument. Keep the later staging cut.
            std::mem::swap(earlier, later);
            true
        } else {
            false
        }
    });
}

/// The uploads waiting, in the order they were made, taken by submission
/// `number`: the caller copies each ahead of the submission's lists and
/// retires the upload buffers of their own once they are on the queue. The
/// arenas they were cut from are used again once that submission has
/// finished.
pub(crate) fn owned_sends(number: u64) -> TakenOwnedSends {
    // Refused again: through the reserve, behind the uploads taken below. What
    // is refused after this is the next submission's: an older upload of the
    // same copy may then be waiting for that one.
    if pay_owed() && crate::upload_reserve::is_ready() {
        for copy in OWED.take_all() {
            DUE.add(&copy);
        }
    }
    let mut slot_wait = [(0usize, 0u64); crate::staging::IN_FLIGHT_SLOTS];
    let fast = owned_upload_fast();
    let fresh = if fast {
        Vec::with_capacity(LAST_OWNED_CAP.load(Ordering::Relaxed).clamp(16, 1024))
    } else {
        Vec::new()
    };
    let (mut sends, arenas, active_n) = {
        let mut s = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        OWNED_WAITING.store(false, Ordering::Release);
        s.finish_ranges();
        if s.sends.is_empty() {
            return TakenOwnedSends::empty();
        }
        let sends = std::mem::replace(&mut s.sends, fresh);
        if fast {
            LAST_OWNED_CAP.store(sends.len().next_power_of_two().clamp(16, 1024), Ordering::Relaxed);
        }
        let mut arenas: Vec<Option<ID3D12Resource>> = vec![None; s.staging.arena_slots()];
        for send in &sends {
            if let Some(i) = send.arena {
                if send.upload.is_none() && send.len > 0 && arenas[i].is_none() {
                    arenas[i] = Some(s.staging.arena_buffer(i).clone());
                }
                if send.first_range {
                    s.staging.taken(Some(i), number);
                }
            }
        }
        let active_n = if s.active_slots != 0 {
            OWNED_IN_FLIGHT.collect_active(&mut s.active_slots, &mut slot_wait)
        } else {
            0
        };
        (sends, arenas, active_n)
    };
    for &(idx, epoch) in &slot_wait[..active_n] {
        OWNED_IN_FLIGHT.wait_slot(idx, epoch);
    }
    static MERGE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if sends.len() > 1
        && crate::perf_flags::env_bool_default_off(&MERGE, "XIAOHU_SHADOW_UPLOAD_MERGE", "merge repeated shadow uploads")
    {
        keep_latest_upload(&mut sends, |send| {
            // Arena bookkeeping and in-flight waits are complete. Arena-only
            // cuts carry no individual COM resource to release on this thread.
            (send.arena.is_some()
                && send.upload.is_none()
                && send.at == 0
                && send.len > 0
                && send.len == send.copy.len
                && send.zero_len == 0
                && send.copy.readback.is_none())
                .then(|| Arc::as_ptr(&send.copy))
        });
    }
    TakenOwnedSends { sends, arenas }
}

trait BufferTable<S> {
    fn table_insert(&mut self, key: (u64, usize), entry: Entry<S>) -> Option<Entry<S>>;
    fn table_remove(&mut self, key: &(u64, usize)) -> Option<Entry<S>>;
}

impl BufferTable<Arc<Shadow>> for Buffers {
    fn table_insert(&mut self, key: (u64, usize), entry: Entry<Arc<Shadow>>) -> Option<Entry<Arc<Shadow>>> {
        self.insert(key, entry)
    }

    fn table_remove(&mut self, key: &(u64, usize)) -> Option<Entry<Arc<Shadow>>> {
        self.remove(key)
    }
}

impl<S> BufferTable<S> for BTreeMap<(u64, usize), Entry<S>> {
    fn table_insert(&mut self, key: (u64, usize), entry: Entry<S>) -> Option<Entry<S>> {
        self.insert(key, entry)
    }

    fn table_remove(&mut self, key: &(u64, usize)) -> Option<Entry<S>> {
        self.remove(key)
    }
}

fn insert_entry<S, T: BufferTable<S>>(
    map: &mut T,
    key: (u64, usize),
    entry: Entry<S>,
    told: &mut u64,
    stale: &mut Vec<S>,
) {
    if let Some(old) = map.table_insert(key, entry) {
        *told = (*told).max(old.end);
        stale.extend(old.shadow);
    }
}

fn unregister_from<'a, S: 'a, T: BufferTable<S> + 'a>(
    lock: impl FnOnce() -> std::sync::RwLockWriteGuard<'a, T>,
    resource: usize,
    start: u64,
    on_change: impl FnOnce(u64, u64),
    retire: impl FnOnce(S),
) {
    let gone = {
        let mut map = lock();
        // Another buffer or a window answers for its range from now on (told
        // under the lock).
        map.table_remove(&(start, resource)).and_then(|entry| {
            on_change(start, entry.end);
            entry.shadow
        })
    };
    if let Some(shadow) = gone {
        retire(shadow);
    }
}

/// The title released it; lists that still hold its copy keep it alive, and
/// any copy still stored in the table is retired outside `BUFFERS.write()` via
/// [`crate::host::retire`] so pooled card blocks cannot be reused while
/// in-flight submissions may read it.
pub(crate) fn unregister(resource: usize, start: u64) {
    unregister_from(
        buffers_mut,
        resource,
        start,
        crate::descriptor::stage::changed,
        retire_copy,
    );
}

/// Whether `buffer` is the copy of a title buffer that holds `address`. Makes
/// none.
pub(crate) fn copies(address: u64, buffer: &ID3D12Resource) -> bool {
    buffers()
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .any(|(_, e)| e.end > address && e.shadow.as_ref().is_some_and(|s| s.buffer == *buffer))
}

/// The title buffer holding `address`, as (start, length), without making
/// its copy (`crate::fill_waits`: how far a root view without a size may reach; and
/// in diagnostics builds which buffer a dropped program's root view names).
pub(crate) fn extent(address: u64) -> Option<(u64, u64)> {
    let end = address.checked_add(1)?;
    let map = buffers();
    let key = holding(&map, address, end)?;
    let entry = map.get(&key)?;
    Some((key.0, entry.end - key.0))
}

/// The copy of the innermost title buffer holding `[address, address +
/// len)`, made on first use. A `len` of 0 or 1 is an ask without a length
/// (a root view: the caller reads on to the copy's end).
#[track_caller]
pub(crate) fn find(address: u64, len: u64) -> Option<Arc<Shadow>> {
    found(address, len).map(Found::shared)
}

/// Current epoch of `BUFFERS` mutations (`OPENED`), for validating cached spans.
#[inline]
pub(crate) fn opened_epoch() -> u64 {
    OPENED.load(Ordering::Acquire)
}

/// Finds an owned, non-window, object-free `Shadow` covering `[address, address + len)`
/// together with its maximal non-overlapping title-address span `[from, until)` and
/// `OPENED` epoch. Safe to reuse across different offsets in `[from, until)` while
/// `opened_epoch()` and `stage::seq()` are unchanged.
pub(crate) fn find_span(address: u64, len: u64) -> Option<(Arc<Shadow>, u64, u64, u64)> {
    let end = address.checked_add(len.max(1))?;
    if crate::pieces::meets_reservation(address, end) {
        return None;
    }
    let kept_all = crate::perf_flags::shadow_kept_all();
    if kept_all {
        let opened = OPENED.load(Ordering::Acquire);
        let hit = KEPT_FAST_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            let (copy, flags, from, until, entry_end) = cache.find(opened, address, end)?;
            if (flags & KEPT_FLAG_OWNED_NON_WINDOW) == 0 {
                return Some(None);
            }
            let safe_from = from.max(copy.start);
            let safe_until = until.min(entry_end).min(copy.start.saturating_add(copy.len));
            if address >= safe_from && end <= safe_until {
                Some(Some((Arc::clone(&copy), safe_from, safe_until, opened)))
            } else {
                Some(None)
            }
        });
        if let Some(res) = hit {
            return res;
        }
    }
    let map = buffers();
    let opened = OPENED.load(Ordering::Acquire);
    let (entry_end, from, until, has_object, shadow) =
        if crate::perf_flags::shadow_aug_direct() && crate::perf_flags::opt_shadow_aug_tree() {
            let (_, entry_end, from, until, has_object, shadow) = map.aug.find_span_direct(address, end)?;
            (entry_end, from, until, has_object, shadow?)
        } else {
            let (key, from, until) = holding_span(&map, address, end)?;
            let entry = map.map.get(&key)?;
            (entry.end, from, until, entry.object.is_some(), entry.shadow.as_ref()?)
        };
    if has_object || !shadow.owned || shadow.window {
        return None;
    }
    let safe_from = from.max(shadow.start);
    let safe_until = until.min(entry_end).min(shadow.start.saturating_add(shadow.len));
    if address >= safe_from && end <= safe_until {
        let result = shadow.clone();
        if kept_all {
            keep(Kept {
                opened,
                from,
                until,
                end: entry_end,
                flags: kept_flags_for(&result, false),
                copy: std::rc::Rc::new(result.clone()),
            });
        }
        Some((result, safe_from, safe_until, opened))
    } else {
        None
    }
}

/// Thread-local per-`HostList::id()` fast-hold cache for `XIAOHU_FAST_REFRESH`.
struct RefreshCache {
    fed_list_id: u64,
    fed_ptr: usize,
    held_list_id: u64,
    held: [usize; 64],
}

impl RefreshCache {
    const fn new() -> Self {
        Self {
            fed_list_id: 0,
            fed_ptr: 0,
            held_list_id: 0,
            held: [0; 64],
        }
    }

    #[inline]
    fn fed_hit(&self, list_id: u64, ptr: usize) -> bool {
        self.fed_list_id == list_id && self.fed_ptr == ptr
    }

    #[inline]
    fn record_fed(&mut self, list_id: u64, ptr: usize) {
        self.fed_list_id = list_id;
        self.fed_ptr = ptr;
    }

    #[inline]
    fn held_hit(&self, list_id: u64, ptr: usize) -> bool {
        self.held_list_id == list_id && self.held[(ptr >> 6) & 63] == ptr
    }

    #[inline]
    fn record_held(&mut self, list_id: u64, ptr: usize) {
        if self.held_list_id != list_id {
            self.held = [0; 64];
            self.held_list_id = list_id;
        }
        self.held[(ptr >> 6) & 63] = ptr;
    }
}

thread_local! {
    static REFRESH_CACHE: std::cell::RefCell<RefreshCache> = const { std::cell::RefCell::new(RefreshCache::new()) };
}

/// Keep the ordinary mirror path for any watch touching the pieces reservation
/// or covered by a registered buffer. This does not resolve a view or open a window.
pub(crate) fn keep_mirror(address: u64, len: u64) -> bool {
    let Some(end) = address.checked_add(len.max(1)) else {
        return false;
    };
    if crate::pieces::meets_reservation(address, end) {
        return true;
    }
    let map = buffers();
    holding_span(&map, address, end).is_some()
}
/// Why a title barrier cannot name a single existing backing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExclusiveMiss {
    Pieces,
    Missing,
    Overlapping,
}

/// Borrow the sole stable copy of a nonempty title range without triggering
/// first use, publishing a mirror or scheduling an upload.
pub(crate) fn existing_exclusive(address: u64, end: u64) -> Result<Arc<Shadow>, ExclusiveMiss> {
    if address >= end {
        return Err(ExclusiveMiss::Missing);
    }
    if crate::pieces::meets_reservation(address, end) {
        return Err(ExclusiveMiss::Pieces);
    }
    let map = buffers();
    exclusive_in(&map, address, end)
}

fn exclusive_in(map: &Buffers, address: u64, end: u64) -> Result<Arc<Shadow>, ExclusiveMiss> {
    let (key, _, _) = holding_span(map, address, end).ok_or(ExclusiveMiss::Missing)?;
    let entry = &map.map[&key];
    let copy = entry.shadow.as_ref().ok_or(ExclusiveMiss::Missing)?;
    if copy.uploaded.is_some() && entry.object.as_ref().is_some_and(|o| !o.in_class()) {
        // The next bind replaces the uploaded copy with a mirror.
        return Err(ExclusiveMiss::Missing);
    }
    if map.has_other_overlap(address, end, key) {
        return Err(ExclusiveMiss::Overlapping);
    }
    Ok(copy.clone())
}

/// Install an ordinary mirror for a registered test resource without a device.
#[cfg(test)]
pub(crate) fn install_test_mirror(start: u64, resource: usize) {
    let key = (start, resource);
    let len = buffers().map[&key].end - start;
    let buffer = crate::host::pix_test_support::mock_resource();
    let copy = Arc::new(Shadow::new(buffer, std::ptr::null_mut(), 0, start, len));
    buffers_mut().get_mut(&key).unwrap().shadow = Some(copy);
}

/// Inspect the actual registry slot, including a registered but unused buffer.
#[cfg(test)]
pub(crate) fn test_has_copy(start: u64, resource: usize) -> bool {
    buffers().map[&(start, resource)].shadow.is_some()
}

/// [`find`], with the copy as the calling thread has it ([`Found`]): for an
/// ask that uses the copy and lets it go.
#[track_caller]
pub(crate) fn found(address: u64, len: u64) -> Option<Found> {
    found_with_span(address, len, &mut None)
}

/// Start addresses and exclusive end limit proven by the same registry lookup.
/// Loose windows, pieces and heap shortcuts supply no reusable interval.
pub(crate) struct AnswerSpan {
    pub(crate) starts: std::ops::Range<u64>,
    pub(crate) end: u64,
}

#[track_caller]
pub(crate) fn find_with_span(address: u64, len: u64) -> (Option<Arc<Shadow>>, Option<AnswerSpan>) {
    let mut span = None;
    let copy = found_with_span(address, len, &mut span).map(Found::shared);
    (copy, span)
}

#[track_caller]
fn found_with_span(address: u64, len: u64, span: &mut Option<AnswerSpan>) -> Option<Found> {
    let end = address.checked_add(len.max(1))?;
    // Raw pages and rounded views can extend past a suballocation, but never
    // past its backing buffer. Synthetic bytes cannot use a loose CPU window.
    if crate::pieces::meets_reservation(address, end) {
        return crate::pieces::answer(address)
            .filter(|copy| copy.left(address) >= end - address)
            .map(Found::Shared);
    }
    // An address of the streaming allocator's arena reaching the card with
    // no piece: answered as any title memory, and counted with its asker.
    #[cfg(feature = "diagnostics")]
    if crate::pager::in_arena(address as usize, 1) {
        crate::pieces::arena_asked(address, std::panic::Location::caller());
    }
    // The fed heap, asked about by the thread before, the table as it was
    // then: the same copy, with no lock taken. Single `OPENED` load and single
    // TLS borrow on the common non-stale miss path.
    let opened = OPENED.load(Ordering::Acquire);
    if crate::perf_flags::shadow_kept_all() {
        let hit = KEPT_FAST_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            cache.find(opened, address, end)
        });
        if let Some((copy, flags, from, until, entry_end)) = hit {
            #[cfg(feature = "diagnostics")]
            if copy.fed {
                KEPT_ASKS[0].fetch_add(1, Ordering::Relaxed);
            }
            if (flags & KEPT_FLAG_NOTE_SMALL) != 0 {
                note_small(&copy);
            }
            if (flags & KEPT_FLAG_CHECK_IN_CLASS) == 0 {
                *span = Some(AnswerSpan { starts: from..until, end: entry_end });
            }
            return Some(Found::Kept(copy));
        }
        return lookup(address, len, end, span).map(Found::Shared);
    }
    let (hit, stale) = KEPT_ANSWERS.with_borrow(|(kept, _)| {
        let mut stale = false;
        for k in kept {
            if k.opened != opened {
                stale = true;
            } else if k.from <= address && address < k.until && end <= k.end {
                return (Some((std::rc::Rc::clone(&k.copy), k.from, k.until, k.end)), false);
            }
        }
        (None, stale)
    });
    if let Some((copy, from, until, entry_end)) = hit {
        #[cfg(feature = "diagnostics")]
        KEPT_ASKS[0].fetch_add(1, Ordering::Relaxed);
        *span = Some(AnswerSpan { starts: from..until, end: entry_end });
        return Some(Found::Kept(copy));
    }
    // Not answered: the answers the table's change has ended go, with
    // their copies, whatever this ask finds.
    if stale {
        KEPT_ANSWERS.with_borrow_mut(|(kept, _)| {
            kept.retain(|k| k.opened == opened);
        });
    }
    lookup(address, len, end, span).map(Found::Shared)
}

/// The first 64 KiB of the address space: never mapped on Windows (nor
/// under Wine), and no title memory on the console.
///
/// An ask for title memory there outside any buffer gets no copy, nor an
/// ask outside buffers whose window would begin there (`loose`): the caller
/// then does what it does for memory with no copy (a view is left null, a
/// vertex buffer unbound, an indexed draw dropped), and a root constant
/// buffer or shader resource view there is bound to a buffer of zeros
/// (`crate::draw`, [`zeros`]): what a null view reads. Such an ask would
/// otherwise make the 4 MiB window at 0, whose bytes are whatever the host
/// has from 0x10000 on (on Wine a thread's stack, read through its guard
/// page).
///
/// One run: the window at 0 refreshed 0.4-3.1 times a frame, each time all
/// 4 MiB from 0 (1.6-13 MB a frame, 1-45 ms): only a root shader
/// resource view brings a copy up to date from its address to the copy's
/// end (`crate::draw`'s `root_view`), so that is a root view at address 0.
/// The asks the diagnostics named were at 0 (lengths 0, 1, 32, 80, 96 and
/// 480), at 2 (480) and at 7 (48).
const NULL_PAGE: u64 = 0x1_0000;

/// Asks for a copy of memory in the first 64 KiB outside any buffer since
/// the start.
pub(crate) static NULL_ASKS: AtomicU64 = AtomicU64::new(0);

/// Whether `address` lies in the first 64 KiB, where nothing is mapped.
pub(crate) fn in_null_page(address: u64) -> bool {
    address < NULL_PAGE
}

/// A committed buffer of `bytes` zeros in `pool`, named `what`: what nothing writes
/// and a shader reads in place of a view the title did not give. Its GPU
/// address and the buffer, or `None` if it could not be made.
fn zeros_of(
    bytes: u64,
    pool: crate::hostmem::Pool,
    what: &'static str,
) -> Option<(ID3D12Resource, u64)> {
    // A committed resource starts zeroed.
    let (buffer, _) = host()?.shared_buffer(pool, bytes)?;
    crate::host::name(&buffer, || what.into());
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    Some((buffer, gpu))
}

/// The value of `cell`, which `make` makes at the first ask that succeeds. A failed make (a
/// buffer the host could not allocate under pressure) is not kept: a later ask makes again, but
/// not within the frame the failure finished in (`failed` holds that frame plus one, updated
/// monotonically so an older slow failure cannot overwrite a newer frame's marker), as every
/// draw of a frame asks. `frame` is read only when `cell` is empty, and read again if `make`
/// fails so a failure spanning a frame boundary suppresses retries for the frame it finished in.
/// Two asks racing may both make; one value is kept and the other dropped unused.
pub(crate) fn kept_once<'a, T>(
    cell: &'a std::sync::OnceLock<T>,
    failed: &std::sync::atomic::AtomicU64,
    mut frame: impl FnMut() -> u64,
    make: impl FnOnce() -> Option<T>,
) -> Option<&'a T> {
    use std::sync::atomic::Ordering::Relaxed;
    if let Some(kept) = cell.get() {
        return Some(kept);
    }
    let start = frame();
    if failed.load(Relaxed) >= start.saturating_add(1) {
        return None;
    }
    let Some(made) = make() else {
        if let Some(kept) = cell.get() {
            return Some(kept);
        }
        let finished = frame().max(start);
        failed.fetch_max(finished.saturating_add(1), Relaxed);
        return None;
    };
    Some(cell.get_or_init(|| made))
}

/// A buffer of zeros of 64 KiB, that nothing writes: what a root view at a
/// null address reads ([`NULL_PAGE`]), and the most a constant buffer view
/// can reach. Made at the first ask that can ([`kept_once`]). Its GPU
/// address, or `None` if this ask could not make it.
pub(crate) fn zeros() -> Option<u64> {
    static ZEROS: std::sync::OnceLock<(ID3D12Resource, u64)> = std::sync::OnceLock::new();
    static FAILED: AtomicU64 = AtomicU64::new(0);
    kept_once(&ZEROS, &FAILED, crate::frame::current, || {
        zeros_of(
            NULL_PAGE,
            crate::hostmem::Pool::Copies,
            "zeros for views at a null address",
        )
    })
    .map(|z| z.1)
}

/// The bytes of a table the shaders index by a view heap slot
/// (`xiaohu_shader::emit::SLOT_STRIDES`, `SLOT_SHIFTS`): a dword for each of
/// the [`xiaohu_shader::emit::SLOT_STRIDES_COUNT`] slots a shader can name.
const HEAP_TABLE_BYTES: u64 = xiaohu_shader::emit::SLOT_STRIDES_COUNT as u64 * 4;

/// A buffer of [`HEAP_TABLE_BYTES`] zeros that nothing writes, made at the first ask that can
/// ([`kept_once`]):
/// what a shader that picks buffers by view heap slot reads when no view
/// heap is bound, for the stride and the shift of every slot it can name
/// (a root view has no size, so a shorter buffer is read past its end).
/// Its GPU address, or `None` if this ask could not make it.
pub(crate) fn heap_table_zeros() -> Option<u64> {
    static ZEROS: std::sync::OnceLock<(ID3D12Resource, u64)> = std::sync::OnceLock::new();
    static FAILED: AtomicU64 = AtomicU64::new(0);
    kept_once(&ZEROS, &FAILED, crate::frame::current, || {
        zeros_of(
            HEAP_TABLE_BYTES,
            crate::hostmem::Pool::Bind,
            "zeros for the tables of a view heap that is not set",
        )
    })
    .map(|z| z.1)
}

/// Diagnostics: asks in the first 64 KiB outside any buffer, by where in
/// our code they were made (`std::panic::Location` of the caller of
/// `find`; s1's backtraces had no symbols): the first of each
/// place said with its address and length, then every power of two.
#[cfg(feature = "diagnostics")]
fn say_null_ask(address: u64, len: u64, at: &'static std::panic::Location<'static>) {
    static SAID: Mutex<Vec<(&'static std::panic::Location<'static>, u64)>> = Mutex::new(Vec::new());
    let times = {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        match said.iter_mut().find(|s| s.0 == at) {
            Some(s) => {
                s.1 += 1;
                s.1
            }
            None => {
                said.push((at, 1));
                1
            }
        }
    };
    if !times.is_power_of_two() {
        return;
    }
    tracing::warn!(
        address = format_args!("{address:#x}"),
        len,
        times,
        asked_at = %at,
        "host copy: of title memory asked for in the first 64 KiB, or outside buffers where its window would begin there, \
         none is made"
    );
}

/// The innermost title buffer holding `[address, end)`: as [`lookup`]
/// finds it, in O(log n) via [`AugIndex`] or the lazy [`BufferIndex`].
fn holding(map: &Buffers, address: u64, end: u64) -> Option<(u64, usize)> {
    map.find(address, end)
}

/// The outermost registered title buffer of the graphics heap that holds
/// the buffer `key`, as `[start, end)`: the heap's own title buffer (the
/// title's resource over its transient pool, frame heaps and pools), inside
/// which every other buffer of the heap lies. `None` if `key` is not in the
/// graphics heap.
fn heap_buffer(map: &Buffers, key: (u64, usize)) -> Option<(u64, u64)> {
    let end = map.get(&key)?.end;
    if !crate::regions::in_graphics_heap(key.0 as usize, end as usize) {
        return None;
    }
    map.range(..=(key.0, usize::MAX))
        .filter(|(k, e)| e.end >= end && crate::regions::in_graphics_heap(k.0 as usize, e.end as usize))
        .map(|(k, e)| (k.0, e.end))
        .min_by_key(|&(start, end)| (start, std::cmp::Reverse(end)))
}

/// [`holding`], with the span of addresses whose asks ending at or below
/// the holder's end find the same holder while the table is as it is
/// ([`Kept`]): from the start of the first buffer at or below `address`, or
/// the furthest end of the buffers passed over if that is higher, up to the
/// start of the next buffer above `address`.
fn holding_span(map: &Buffers, address: u64, end: u64) -> Option<((u64, usize), u64, u64)> {
    map.find_span(address, end)
}

/// The bytes from `base` a buffer view described as `[base, base + width)`
/// is found by, the view's elements ending at `read_end`: `width`, or the
/// size of the buffer registered at `base` where the description pads it.
///
/// The title describes the placed views of its vertex and index buffers
/// with the buffer's count x stride rounded up to 16 B
/// (`desc_create_buffer_srv_r16_q` 0x1415E6C70, `desc_create_buffer_srv_raw_q`
/// 0x144EC5A70; `gbuf_create_resource` 0x14006DC20 sizes their API resource
/// so too), while their memory is count x stride, allocated on 16 B, and
/// such a buffer with no API resource is registered with count x stride
/// (`crate::bufobj`). The view's elements end inside count x stride; the 4
/// to 12 bytes past it are the allocation's alignment. Found by the padded
/// width, no registered buffer held the view and the lookup made a window
/// outside buffers over it. So when
/// no registered buffer holds `[base, base + width)`, `width` is the
/// longest buffer at `base` rounded up to 16 B and the view's elements end
/// inside that buffer, the view is that buffer's.
pub(crate) fn view_extent(base: u64, width: u64, read_end: u64) -> u64 {
    if width == 0 || !width.is_multiple_of(16) {
        return width;
    }
    if crate::perf_flags::opt_heap_pass_opt() && crate::pieces::holds(base, width) {
        return width;
    }
    let Some(end) = base.checked_add(width) else { return width };
    // (A kept answer: a registered buffer holds it.)
    if kept(base, end, |_| ()).is_some() {
        return width;
    }
    let map = buffers();
    if holding(&map, base, end).is_some() {
        return width;
    }
    let Some((_, entry)) = map.range((base, 0)..=(base, usize::MAX)).max_by_key(|(_, e)| e.end) else {
        return width;
    };
    let len = entry.end - base;
    let padded = len.next_multiple_of(16) == width;
    let inside = read_end <= entry.end;
    #[cfg(feature = "diagnostics")]
    {
        // Another buffer registered in the bytes the cut leaves out: they
        // would not be the allocation's alignment (must be 0).
        let tail_held = map.range((entry.end, 0)..(end, 0)).next().is_some();
        let chain = entry.object.as_ref().map(|o| o.chain());
        drop(map);
        padded::seen(base, len, width, padded, inside, tail_held, chain);
    }
    if padded && inside { len } else { width }
}

/// Diagnostics of [`view_extent`] and of the windows outside buffers in the
/// two heaps.
#[cfg(feature = "diagnostics")]
mod padded {
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::writers::DEPTH;

    /// Views found by their buffer cut to its size, by the bytes cut
    /// (1 to 15); left to the padded width: not the buffer rounded up to
    /// 16 B, the view's elements past the buffer's end; cut with another
    /// buffer registered in the bytes left out; windows outside buffers
    /// made for asks in the two heaps.
    const CUT: usize = 0;
    const NOT_PADDED: usize = 16;
    const READ_PAST: usize = 17;
    const TAIL_HELD: usize = 18;
    const WINDOWS: usize = 19;
    const N: usize = 20;
    static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    /// The counts at the last report.
    static LAST: Mutex<[u64; N]> = Mutex::new([0; N]);

    /// Per creation chain of the buffer cut to (none: a buffer of the
    /// API's): views cut, distinct buffers, the most bytes cut.
    #[derive(Default)]
    struct Site {
        views: u64,
        buffers: u64,
        most: u64,
    }
    type Sites = HashMap<[u64; DEPTH], Site>;
    static SITES: Mutex<Option<Sites>> = Mutex::new(None);
    /// The buffers (start, bytes) cut to so far, at most [`BUFFERS_MOST`].
    static CUT_TO: Mutex<Option<HashSet<(u64, u64)>>> = Mutex::new(None);
    const BUFFERS_MOST: usize = 1 << 16;

    pub(super) fn seen(
        base: u64,
        len: u64,
        width: u64,
        padded: bool,
        inside: bool,
        tail_held: bool,
        chain: Option<[u64; DEPTH]>,
    ) {
        let add = |i: usize| COUNTS[i].fetch_add(1, Relaxed);
        if !padded {
            add(NOT_PADDED);
            return;
        }
        if !inside {
            add(READ_PAST);
            return;
        }
        let cut = width - len;
        add(CUT + cut as usize);
        if tail_held {
            add(TAIL_HELD);
        }
        let new = {
            let mut set = CUT_TO.lock().unwrap_or_else(|e| e.into_inner());
            let set = set.get_or_insert_with(HashSet::new);
            set.len() < BUFFERS_MOST && set.insert((base, len))
        };
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        let site = sites.get_or_insert_with(HashMap::new).entry(chain.unwrap_or([0; DEPTH])).or_default();
        site.views += 1;
        site.buffers += u64::from(new);
        site.most = site.most.max(cut);
    }

    /// A window outside buffers was made for an ask in the two heaps.
    pub(super) fn window_made() {
        COUNTS[WINDOWS].fetch_add(1, Relaxed);
    }

    pub(super) fn report(frames: f64) {
        let now: [u64; N] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
        let last = std::mem::replace(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()), now);
        let per = |i: usize| (now[i] - last[i]) as f64 / frames.max(1.0);
        let cut_now: u64 = now[CUT..CUT + 16].iter().sum();
        let cut_last: u64 = last[CUT..CUT + 16].iter().sum();
        let by_bytes: Vec<String> =
            (1..16).filter(|&b| now[CUT + b] > 0).map(|b| format!("{b} B {}", now[CUT + b])).collect();
        let sites: Vec<String> = {
            let sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
            let mut rows: Vec<(&[u64; DEPTH], &Site)> = sites.iter().flatten().collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r.1.views));
            rows.iter()
                .take(12)
                .map(|(chain, s)| {
                    let by = if chain.iter().all(|&f| f == 0) {
                        "a buffer of the API's".to_owned()
                    } else {
                        crate::writers::chain_text(chain)
                    };
                    format!("{} views, {} buffers, up to {} B cut: {by}", s.views, s.buffers, s.most)
                })
                .collect()
        };
        let (alive, alive_bytes) = super::windows_in_heaps();
        tracing::debug!(
            "  buffer views whose description pads their buffer (the width rounded up to 16 B past it), per frame: \
             found by the buffer cut to its size {:.1} ({cut_now} since the start; by the bytes cut: {}); left to the \
             padded width: not the buffer's size rounded up to 16 B {:.1} ({} since the start), elements past the \
             buffer's end {:.1} ({} since the start); cut with another buffer registered in the bytes left out (must \
             be 0) {} since the start; by the creation of the buffer cut to, since the start: {}. Windows outside \
             buffers for asks in the two heaps: made {:.2} a frame ({} since the start), alive {alive} ({:.1} MB)",
            (cut_now - cut_last) as f64 / frames.max(1.0),
            if by_bytes.is_empty() { "none".to_owned() } else { by_bytes.join(", ") },
            per(NOT_PADDED),
            now[NOT_PADDED],
            per(READ_PAST),
            now[READ_PAST],
            now[TAIL_HELD],
            if sites.is_empty() { "none".to_owned() } else { sites.join("; ") },
            per(WINDOWS),
            now[WINDOWS],
            alive_bytes as f64 / 1e6,
        );
    }
}

/// Diagnostics: the frame line of [`view_extent`] and of the windows
/// outside buffers in the two heaps.
#[cfg(feature = "diagnostics")]
pub(crate) fn padded_report(frames: f64) {
    padded::report(frames);
}

/// Diagnostics: the windows outside buffers alive whose lowest ask lies in
/// the two heaps, and their bytes.
#[cfg(feature = "diagnostics")]
fn windows_in_heaps() -> (u64, u64) {
    let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
    loose
        .values()
        .filter(|s| crate::bufobj::counts_miss(s.asked[0].load(Ordering::Relaxed) as usize))
        .fold((0, 0), |(n, bytes), s| (n + 1, bytes + s.len))
}

/// Small copies asked for this frame, by placement ([`SMALL`]).
fn note_small(shadow: &Shadow) {
    if !shadow.owned && !shadow.mapped && shadow.len.next_multiple_of(1 << 16) < CARD_LEAST {
        // Read first: most asks find it noted (a store each time made
        // every binding thread write the copy's line).
        let frame = crate::frame::current();
        if shadow.seen.load(Ordering::Relaxed) != frame && shadow.seen.swap(frame, Ordering::Relaxed) != frame {
            SMALL[if shadow.card.is_some() { 1 } else { 2 }].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// How [`lookup`] makes a title buffer's copy: decided under the table's
/// read lock, made with no lock held.
enum Plan {
    /// A buffer object in its class (`crate::bufobj`): its copy
    /// ([`Shadow::uploaded_copy`]), to which title memory's bytes go up
    /// ahead of the next submission.
    Uploaded(Arc<crate::bufobj::Object>),
    /// Memory the GPU owns (`crate::regions::owned`): a copy in the card's
    /// memory and nothing else ([`Shadow::owned_copy`]).
    Owned,
    /// The title's graphics heap while it is fed (`crate::heapfeed`): the
    /// fed heap's copy, which the heap's title buffer `[.0, .1)` is made
    /// and filled as if it is not yet ([`fed_for`]).
    Fed(u64, u64),
    /// Any other title memory: a copy of its own ([`mirrored`]).
    Mirrored,
}

/// What [`lookup`] read of a table entry when it decided its [`Plan`]:
/// the copy made is stored only in an entry that is still so.
struct Seen {
    end: u64,
    taken: bool,
    object: Option<Arc<crate::bufobj::Object>>,
    in_class: bool,
}

impl Seen {
    fn of(entry: &Entry) -> Seen {
        Seen {
            end: entry.end,
            taken: entry.taken,
            object: entry.object.clone(),
            in_class: entry.object.as_ref().is_some_and(|o| o.in_class()),
        }
    }

    fn holds(&self, entry: &Entry) -> bool {
        entry.end == self.end
            && entry.taken == self.taken
            && match (&entry.object, &self.object) {
                (None, None) => true,
                (Some(now), Some(then)) => Arc::ptr_eq(now, then) && now.in_class() == self.in_class,
                _ => false,
            }
    }
}

/// Copies [`lookup`] made and let go because another thread stored one
/// first, or the entry changed meanwhile (diagnostics builds, for
/// [`kept_report`]).
#[cfg(feature = "diagnostics")]
static LOST: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Set on the `xiaohu-heap-preresolve` background worker thread
    /// (`XIAOHU_HEAP_PASS_PRERESOLVE`): prevents `lookup` from allocating
    /// loose windows outside registered buffers, snapshotting a buffer object
    /// with an open write lock, or racing initial fed-heap creation.
    static IS_PRERESOLVE_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the current thread as the background heap-pass pre-resolve worker.
pub(crate) fn set_preresolve_worker_thread() {
    IS_PRERESOLVE_WORKER.with(|flag| flag.set(true));
}

#[inline]
fn is_preresolve_worker() -> bool {
    IS_PRERESOLVE_WORKER.with(std::cell::Cell::get)
}

/// [`found`] by the table of title buffers.
///
/// The table's lock protects the table; the host's calls that make a copy
/// are made with no lock of the table held, since every recording thread's
/// find waits for its write lock. So an ask that finds no copy decides what
/// to make under the read lock ([`Plan`], [`Seen`]), makes it with no lock
/// held, and stores it under the write lock with the entry looked up again:
/// if the buffer that holds the ask, its end or its class changed
/// meanwhile, it starts over; if another thread stored a usable copy
/// first, that one is the answer. A copy made and not stored is dropped
/// with the table let go; no submission named it, so it is not retired.
/// What its making counted (the host's account of its memory, the copies
/// alive, the bytes of copies in the card's memory, the small copies) its
/// drop takes back (`impl Drop for Shadow`).
#[track_caller]
fn lookup(address: u64, len: u64, end: u64, span: &mut Option<AnswerSpan>) -> Option<Arc<Shadow>> {
    // Upload memory made for a copy's first upload ([`first_sends`]),
    // carried to the next try. Declared before the table's guards: what is
    // left of it is dropped after they are let go.
    let mut upload: Option<crate::staging::Made> = None;
    'ask: loop {
        // Most asks find the buffer's copy made and its class as it was:
        // under the read lock, which all recording threads share. Else what
        // to make is decided there.
        let (key, seen, plan) = {
            let map = buffers();
            let kept_all = crate::perf_flags::shadow_kept_all();
            let key = if crate::perf_flags::shadow_aug_direct() && crate::perf_flags::opt_shadow_aug_tree() {
                let Some((key, entry_end, from, until, has_object, shadow_opt)) =
                    map.aug.find_span_direct(address, end)
                else {
                    *span = None;
                    if is_preresolve_worker() {
                        return None;
                    }
                    return missed(map, address, end, len);
                };
                *span = (!has_object).then_some(AnswerSpan { starts: from..until, end: entry_end });
                if let Some(shadow) = shadow_opt {
                    if !has_object {
                        if kept_all || shadow.fed {
                            #[cfg(feature = "diagnostics")]
                            if shadow.fed {
                                KEPT_ASKS[1].fetch_add(1, Ordering::Relaxed);
                            }
                            keep(Kept {
                                opened: OPENED.load(Ordering::Acquire),
                                from,
                                until,
                                end: entry_end,
                                flags: kept_flags_for(shadow, false),
                                copy: std::rc::Rc::new(shadow.clone()),
                            });
                        }
                        note_small(shadow);
                        return Some(shadow.clone());
                    } else if shadow.uploaded.as_ref().is_some_and(|o| o.in_class()) {
                        if kept_all {
                            keep(Kept {
                                opened: OPENED.load(Ordering::Acquire),
                                from,
                                until,
                                end: entry_end,
                                flags: kept_flags_for(shadow, true),
                                copy: std::rc::Rc::new(shadow.clone()),
                            });
                        }
                        return Some(shadow.clone());
                    }
                }
                key
            } else {
                let Some((key, from, until)) = holding_span(&map, address, end) else {
                    *span = None;
                    if is_preresolve_worker() {
                        return None;
                    }
                    return missed(map, address, end, len);
                };
                let entry = &map.map[&key];
                *span = entry.object.is_none().then_some(AnswerSpan { starts: from..until, end: entry.end });
                if let Some(shadow) = &entry.shadow {
                    // The fed heap, which is no buffer object's: its copy stands
                    // until the table is opened, and the thread keeps the answer
                    // (under the read lock: the count is the table's as read).
                    if entry.object.is_none() && (kept_all || shadow.fed) {
                        #[cfg(feature = "diagnostics")]
                        if shadow.fed {
                            KEPT_ASKS[1].fetch_add(1, Ordering::Relaxed);
                        }
                        keep(Kept {
                            opened: OPENED.load(Ordering::Acquire),
                            from,
                            until,
                            end: entry.end,
                            flags: kept_flags_for(shadow, false),
                            copy: std::rc::Rc::new(shadow.clone()),
                        });
                    }
                    match &entry.object {
                        // A buffer object in its class: its copy as made.
                        Some(object) if object.in_class() => {
                            if kept_all && shadow.uploaded.is_some() {
                                keep(Kept {
                                    opened: OPENED.load(Ordering::Acquire),
                                    from,
                                    until,
                                    end: entry.end,
                                    flags: kept_flags_for(shadow, true),
                                    copy: std::rc::Rc::new(shadow.clone()),
                                });
                            }
                            return Some(shadow.clone());
                        }
                        // One that left its class: once its uploaded copy is
                        // replaced (below), the mirrored copy.
                        Some(_) if shadow.uploaded.is_some() => {}
                        _ => {
                            note_small(shadow);
                            return Some(shadow.clone());
                        }
                    }
                }
                key
            };
            let entry = &map.map[&key];
            if let Some(shadow) = &entry.shadow {
                match &entry.object {
                    Some(object) if object.in_class() => return Some(shadow.clone()),
                    Some(_) if shadow.uploaded.is_some() => {}
                    _ => {
                        note_small(shadow);
                        return Some(shadow.clone());
                    }
                }
            }
            let bytes = entry.end - key.0;
            let plan = match &entry.object {
                // A buffer object in its class: its copy is made at its first
                // use, and title memory's bytes go up to it ahead of the next
                // submission. Once it has left the class: its copy goes (the
                // lists and views holding it keep it) and another is made as
                // for any title buffer.
                Some(object) if object.in_class() => {
                    if is_preresolve_worker() && object.lock_open() {
                        return None;
                    }
                    Plan::Uploaded(object.clone())
                }
                _ if crate::regions::owned(key.0 as usize, bytes as usize) => Plan::Owned,
                // The title's graphics heap, whatever the size: fed in the
                // card's memory, another title buffer inside it sharing its
                // copy. While the card buffer is not yet made, the heap's own
                // title buffer is what is fed, whichever buffer of the heap is
                // asked for first ([`heap_buffer`]).
                _ if crate::regions::in_graphics_heap(key.0 as usize, (key.0 + bytes) as usize)
                    && crate::heapfeed::feeding(key.0, bytes) =>
                {
                    if is_preresolve_worker() && crate::heapfeed::on() && !crate::heapfeed::made() {
                        return None;
                    }
                    let heap = if crate::heapfeed::on() && !crate::heapfeed::made() { heap_buffer(&map, key) } else { None };
                    let (from, to) = heap.unwrap_or((key.0, key.0 + bytes));
                    Plan::Fed(from, to)
                }
                _ => Plan::Mirrored,
            };
            (key, Seen::of(entry), plan)
        };
        let bytes = seen.end - key.0;
        // Made with no lock held.
        let copy = match plan {
            Plan::Uploaded(object) => match take_prepared(&object) {
                Some(prepared) => prepared,
                None => Arc::new(Shadow::uploaded_copy(object)?),
            },
            Plan::Owned => Arc::new(Shadow::owned_copy(key.0, bytes, false)?),
            Plan::Fed(from, to) => match fed_for(key.0, bytes, from, to) {
                Some(fed) => fed,
                None => Arc::new(mirrored(key.0, bytes)?),
            },
            Plan::Mirrored => Arc::new(mirrored(key.0, bytes)?),
        };
        // Register carded copies before publishing `entry.shadow` so concurrent
        // `card_dirty` sweeps cannot miss dirty ranges written right after `drop(map)`.
        if let Some(card) = &copy.card {
            note_carded_in(&CARDED, &copy);
            if card.needs_zero.load(Ordering::Relaxed) {
                CARD_ANY_DIRTY.store(true, Ordering::Release);
            }
        }
        // Whether no upload memory could be made for its first upload: it
        // is stored without one.
        let mut no_memory = false;
        let least = owned_upload_slots_threshold();
        // Stored under the write lock, the entry found again.
        loop {
            let mut map = buffers_mut();
            let entry = match holding(&map, address, end) {
                Some(k) if k == key => map.get_mut(&key).filter(|e| seen.holds(e)),
                _ => None,
            };
            let Some(entry) = entry else {
                drop(map);
                lost(copy);
                continue 'ask;
            };
            // An uploaded copy of a buffer object that left its class is
            // replaced; any other copy another thread stored is the answer.
            let stale = !seen.in_class && entry.shadow.as_ref().is_some_and(|s| s.uploaded.is_some());
            if !stale && let Some(shadow) = &entry.shadow {
                let shadow = shadow.clone();
                drop(map);
                lost(copy);
                note_small(&shadow);
                return Some(shadow);
            }
            // A taken buffer whose title memory holds bytes the CPU wrote
            // (read here: a close may have said so since the plan) and a
            // buffer object: their bytes go up once, ahead of the next
            // submission, queued before another thread can find the copy
            // ([`first_sends`]).
            enum FirstSend {
                Upload(std::sync::MutexGuard<'static, Sends>, crate::staging::RawPiece),
                Refused,
                None,
            }
            let first = copy.uploaded.is_some() || (entry.taken && entry.upload && copy.taken);
            let sends = if first && !no_memory {
                match first_sends(copy.len, &mut upload) {
                    Ok((sends, piece)) => FirstSend::Upload(sends, piece),
                    Err(want) => {
                        // Nothing stored: both locks let go while it is made.
                        drop(map);
                        drop(upload.take());
                        match want.make() {
                            Some(made) => upload = Some(made),
                            None => no_memory = true,
                        }
                        continue;
                    }
                }
            } else if first {
                first_refused(&copy);
                FirstSend::Refused
            } else {
                FirstSend::None
            };
            if let Some(object) = &copy.uploaded {
                object.first_use();
            }
            if let Some(rb) = &copy.readback {
                rb.copy_made(&copy);
            }
            if first && copy.uploaded.is_none() {
                entry.upload = false;
            }
            let old = if stale { entry.shadow.take() } else { None };
            if old.is_some() {
                crate::descriptor::stage::changed(key.0, entry.end);
            }
            entry.shadow = Some(copy.clone());
            map.sync_aug_shadow(&key, Some(copy.clone()));
            drop(map);
            if copy.uploaded.is_some() {
                FIRST_UPLOADS[0].fetch_add(1, Ordering::Relaxed);
                FIRST_UPLOADS[1].fetch_add(u64::from(copy.needs_zero), Ordering::Relaxed);
            }
            match sends {
                FirstSend::Upload(sends, piece) => owned_upload_held(sends, piece, &copy, Upload::First, least),
                FirstSend::Refused => note_no_upload(&copy),
                FirstSend::None => {}
            }
            if let Some(old) = old {
                retire_copy(old);
            }
            note_small(&copy);
            return Some(copy);
        }
    }
}

/// Copies of buffer objects stored for their first use, and those of them
/// placed where another copy was before: until their first upload has run they
/// hold zeros, or that copy's bytes.
static FIRST_UPLOADS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The counts of [`FIRST_UPLOADS`] now.
pub(crate) fn first_uploads() -> [u64; 2] {
    FIRST_UPLOADS.each_ref().map(|n| n.load(Ordering::Relaxed))
}

/// A copy [`lookup`] made and did not store, let go with no lock of the
/// table held (counted, diagnostics builds). The fed heap's copy is not
/// lost: the feed holds it.
fn lost(copy: Arc<Shadow>) {
    #[cfg(feature = "diagnostics")]
    if !copy.fed {
        LOST.fetch_add(1, Ordering::Relaxed);
    }
    drop(copy);
}

/// The fed heap's copy for the title buffer `[start, start + len)` of the
/// graphics heap, made and filled if it is not yet (`crate::heapfeed`
/// [`fill`](crate::heapfeed::fill)) as the copy of the heap's title buffer
/// `[from, to)`. `None` where the heap is not fed, or the card buffer is
/// made and does not hold the buffer: the buffer then has a copy of its own.
///
/// Made with no lock of the table held, under a lock of its own: it is made
/// once a run, and two threads would each make a card buffer of the heap's
/// size and the upload memory of its first fill.
fn fed_for(start: u64, len: u64, from: u64, to: u64) -> Option<Arc<Shadow>> {
    static MAKING: Mutex<()> = Mutex::new(());
    let making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    if !crate::heapfeed::feeding(start, len) {
        return None;
    }
    if let Some(fed) = crate::heapfeed::holding(start, len) {
        return Some(fed);
    }
    if crate::heapfeed::made() {
        crate::heapfeed::beside(start, len);
        return None;
    }
    let fed = Shadow::fed_copy(from, to - from).map(Arc::new);
    if let Some(fed) = &fed
        && crate::heapfeed::fill(fed)
    {
        return Some(fed.clone());
    }
    let filled = crate::heapfeed::holding(start, len);
    if filled.is_none() {
        crate::heapfeed::refused(start, len, "its card buffer, or upload memory for its first fill, could not be made");
    }
    // What was made and not filled goes with the lock let go.
    drop(making);
    drop(fed);
    filled
}

/// A mirrored copy of the title buffer `[start, start + len)`: a buffer in
/// the PC's memory of its size on 64 KiB (views ending in the buffer's last
/// 256 bytes fit; shaders write some buffers, so not upload memory), and,
/// for a big one with `cards`, a buffer in the card's memory that shaders
/// see, the one in the PC's memory then the CPU's side ([`card_for`]).
fn mirrored(start: u64, len: u64) -> Option<Shadow> {
    let size = len.next_multiple_of(1 << 16);
    let host = host()?;
    let mut slab = None;
    let placed = crate::perf_flags::mirrored_l0_pool()
        .then(|| crate::ownedslab::place_shared(size))
        .flatten()
        .and_then(|(heap, offset, placed)| {
            let (buffer, data) = host
                .shared_buffer_from(&heap, offset, size)
                .filter(|(buffer, _)| crate::poolheap::hold(buffer, &heap))?;
            crate::host::note_buffer("shared", &buffer, size);
            slab = Some(placed);
            Some((buffer, data))
        });
    let (buffer, data) = match placed {
        Some(made) => {
            #[cfg(feature = "diagnostics")]
            note_mirrored_slab_in(&MIRRORED_SLAB_COUNTS, true);
            made
        }
        None => {
            let made = host.shared_buffer(crate::hostmem::Pool::Copies, size)?;
            #[cfg(feature = "diagnostics")]
            note_mirrored_slab_in(&MIRRORED_SLAB_COUNTS, false);
            made
        }
    };
    crate::host::name(&buffer, || format!("title buffer {start:#x}+{len:#x}"));
    let (buffer, card) = match card_for(size) {
        Some((on_card, needs_zero)) => {
            crate::host::name(&on_card, || format!("title buffer {start:#x}+{len:#x} on the card"));
            tracing::debug!(start = format_args!("{start:#x}"), len, "host copy: a buffer's is in the card's memory");
            let card = Card {
                staging: buffer,
                before: Mutex::default(),
                dirty: Mutex::default(),
                has_dirty: AtomicBool::new(false),
                sent: Mutex::default(),
                has_sent: AtomicBool::new(false),
                needs_zero: AtomicBool::new(needs_zero),
                size,
            };
            (on_card, Some(card))
        }
        None => (buffer, None),
    };
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    if len >= 16 << 20 {
        tracing::debug!(start = format_args!("{start:#x}"), len, "host copy: a large buffer's made");
    } else {
        tracing::trace!(start = format_args!("{start:#x}"), len, "host copy: a buffer's made");
    }
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.slab = slab;
    // A small one in the PC's memory alone: counted alive until its drop.
    if card.is_none() && size < CARD_LEAST {
        SMALL[0].fetch_add(1, Ordering::Relaxed);
    }
    shadow.card = card;
    Some(shadow)
}

/// An ask that no registered title buffer holds (`map`, the table as the
/// lookup read it, is let go first): no copy in the first 64 KiB, else the
/// window outside buffers ([`loose`]).
#[track_caller]
fn missed<M: std::ops::Deref<Target = Buffers>>(map: M, address: u64, end: u64, len: u64) -> Option<Arc<Shadow>> {
    // The miss count (`crate::bufobj`): an ask in the two heaps that
    // finds no registered object, and whether it begins inside a
    // registered buffer and ends beyond it.
    #[cfg(feature = "diagnostics")]
    let crossing = crate::bufobj::counts_miss(address as usize).then(|| {
        address.checked_add(1).is_some_and(|one| holding(&map, address, one).is_some())
    });
    drop(map);
    // An ask in the first 64 KiB, which nothing maps (one run: a window
    // at 0 refreshed 2.2 times a frame, 15 ms, reaching a thread's
    // stack at 0x10000; a refresh of 0x0+0x20).
    if address < NULL_PAGE {
        #[cfg(feature = "diagnostics")]
        say_null_ask(address, len, std::panic::Location::caller());
        NULL_ASKS.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(crossing) = crossing {
        use crate::bufobj::Miss;
        let what = if crossing { Miss::Crossing } else { Miss::Unknown };
        crate::bufobj::missed(address as usize, (end - address) as usize, std::panic::Location::caller(), what);
    }
    loose(address, end, len <= 1)
}

/// Titles also use memory outside any buffer object as GPU memory (
/// the title's interface vertices, from its own allocator). Such memory
/// gets copies of the aligned windows it touches.
/// A window nothing names any more is let go ([`let_go_idle`]).
/// shortcut: a window is 4 MiB however little of it is read (the memory
/// line says how much was ever asked for, and how much was ever copied):
/// 803 windows held 3.3 GB in one run's gameplay, and all that was ever
/// asked for in them lay within 1.6 GB; of one run's 3,236 MB of windows,
/// 1,988 MB were ever copied, and 513 of its 782 windows (2,052 MB) were
/// asked for without a length, a root view that reads from its address to
/// the window's end. Cut on a 256 KiB grid, windows of draws that
/// bound different ranges of the same memory each copied their range: 350
/// MB copied per frame against 120 MB, 7,087 write-watch askings against
/// 2,600, and 5,263 windows (4.5 GB) let go in two minutes against 393 in
/// a whole run.
const WINDOW: u64 = 4 << 20;

/// The window (start, bytes) of title memory for an ask of `[address,
/// end)` on a grid of `grid` bytes.
fn window_of(address: u64, end: u64, grid: u64) -> Option<(u64, u64)> {
    let start = address & !(grid - 1);
    Some((start, end.checked_next_multiple_of(grid)? - start))
}

/// The unclamped window containing a view. Taking or releasing bytes anywhere
/// in it can change the gap selected by `clamp_outside_taken`, even when the
/// view's own bytes do not overlap the changed range.
pub(crate) fn window_watch((start, end): (u64, u64)) -> (u64, u64) {
    // A watch may include an invalid extent even when just the view
    // resolved. Its upper bound is for overlap tests, never allocation.
    let Some((base, len)) = window_of(start, end, WINDOW) else {
        return (start & !(WINDOW - 1), u64::MAX);
    };
    (base, base + len)
}

/// For the memory line: the bytes of title memory the windows alive lie
/// over (each byte once), beside the windows' own bytes in
/// [`memory`]: the difference is memory that is in more than one window,
/// which is copied once for each.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_cover() -> u64 {
    let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
    cover(loose.keys().copied())
}

/// The bytes `windows` (start, bytes; in order of start) lie over, each
/// byte once.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn cover(windows: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (mut covered, mut reached) = (0, 0);
    for (start, bytes) in windows {
        let end = start + bytes;
        if end > reached {
            covered += end - start.max(reached);
            reached = end;
        }
    }
    covered
}

/// Copies of title memory outside buffers, by (start, length).
static LOOSE: Mutex<BTreeMap<(u64, u64), Arc<Shadow>>> = Mutex::new(BTreeMap::new());

/// The title memory an ask through a window reads, as (address, bytes):
/// its own range `[address, end)`, or, for an ask without a length (a root
/// view, which reads on to its copy's end), from its address to the
/// window's end.
#[cfg_attr(not(test), allow(dead_code))]
fn window_reach(address: u64, end: u64, window_end: u64, unsized_ask: bool) -> (u64, u64) {
    let until = if unsized_ask { window_end } else { end };
    (address, until.max(address.saturating_add(1)) - address)
}

/// What an ask finds in the table of windows.
enum Look<T, W, N> {
    /// Its window, noted as used.
    Here(Arc<T>),
    /// None yet: which to make.
    Make(W),
    /// It gets none, and why.
    No(N),
}

/// The window `look` finds in `table`, made with `make` and put in with `store`
/// where there is none; `Err`: the ask gets none, said with no lock held.
///
/// With `apart` it is made with the table let go: the thread that submits
/// sweeps the table every frame ([`let_go_idle`]), the thread that shows the
/// picture and the memory line read it, and every recording thread that asks
/// for a window that is there passes through it. `making` is held meanwhile, by
/// makers alone: two that miss the same window make one. Always taken before
/// `table`, never behind it.
///
/// What is made is put in under the table's lock only if `look` asks for the
/// same one again there: a buffer taken meanwhile cuts the window (its
/// registration takes out the windows over it under the same lock, and this
/// one was not there to be taken out).
fn window_from<T, W: Copy + PartialEq, N>(
    table: &Mutex<BTreeMap<(u64, u64), Arc<T>>>,
    making: &Mutex<()>,
    apart: bool,
    look: impl Fn(&BTreeMap<(u64, u64), Arc<T>>) -> Look<T, W, N>,
    make: impl Fn(W) -> Option<Arc<T>>,
    store: impl Fn(&mut BTreeMap<(u64, u64), Arc<T>>, W, &Arc<T>),
) -> Result<Option<Arc<T>>, N> {
    {
        let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
        match look(&map) {
            Look::Here(window) => return Ok(Some(window)),
            Look::No(why) => return Err(why),
            Look::Make(which) if !apart => {
                let made = make(which);
                if let Some(window) = &made {
                    store(&mut map, which, window);
                }
                return Ok(made);
            }
            Look::Make(_) => {}
        }
    }
    let _making = making.lock().unwrap_or_else(|e| e.into_inner());
    // Declared before the table's guard below: one that is not wanted after
    // all is dropped with the table let go.
    let mut made: Option<(W, Arc<T>)> = None;
    loop {
        let which = {
            let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
            match look(&map) {
                Look::Here(window) => return Ok(Some(window)),
                Look::No(why) => return Err(why),
                Look::Make(which) => {
                    if let Some((of, window)) = &made
                        && *of == which
                    {
                        store(&mut map, which, window);
                        return Ok(Some(window.clone()));
                    }
                    which
                }
            }
        };
        drop(made.take());
        let Some(window) = make(which) else { return Ok(None) };
        made = Some((which, window));
    }
}

/// A window to make: its start and bytes, and whether its memory is the GPU's.
#[derive(Clone, Copy, PartialEq, Eq)]
struct WindowOf {
    start: u64,
    len: u64,
    owned: bool,
}

/// Why an ask outside buffers gets no window.
enum NoWindow {
    Overflow,
    /// It would begin in the first 64 KiB ([`NULL_PAGE`]).
    Null,
    /// It reaches a taken buffer: the window's start and bytes.
    OverTaken(u64, u64),
}

/// Held by the thread that makes a window ([`window_from`]).
static WINDOW_MAKING: Mutex<()> = Mutex::new(());

#[track_caller]
fn loose(address: u64, end: u64, unsized_ask: bool) -> Option<Arc<Shadow>> {
    let caller = std::panic::Location::caller();
    let answer = window_from(
        &LOOSE,
        &WINDOW_MAKING,
        crate::perf_flags::window_make_apart(),
        |map| look_loose(map, address, end, unsized_ask, caller),
        |which| make_loose(which, address, end),
        |map, which, window| {
            note_loose(window, address, end, unsized_ask);
            map.insert((which.start, which.len), window.clone());
            crate::descriptor::stage::changed(which.start, which.start + which.len);
        },
    );
    match answer {
        Ok(window) => window,
        Err(NoWindow::Overflow) => None,
        Err(NoWindow::Null) => {
            #[cfg(feature = "diagnostics")]
            say_null_ask(address, end - address, caller);
            NULL_ASKS.fetch_add(1, Ordering::Relaxed);
            None
        }
        Err(NoWindow::OverTaken(start, len)) => {
            crate::regions::window_over_taken(
                address as usize,
                (end - address) as usize,
                start as usize,
                len as usize,
                caller,
            );
            None
        }
    }
}

/// Notes an ask of a window. Under the table's lock, with the handing out: see
/// [`let_go_idle`].
fn note_loose(shadow: &Shadow, address: u64, end: u64, unsized_ask: bool) {
    crate::host::note_used(&shadow.used);
    shadow.asked[0].fetch_min(address, Ordering::Relaxed);
    shadow.asked[1].fetch_max(end, Ordering::Relaxed);
    if unsized_ask {
        shadow.unsized_asks.fetch_add(1, Ordering::Relaxed);
    }
}

/// The window for an ask of `[address, end)` as the table and the buffers the
/// GPU owns stand now ([`loose`]).
fn look_loose(
    map: &BTreeMap<(u64, u64), Arc<Shadow>>,
    address: u64,
    end: u64,
    unsized_ask: bool,
    caller: &'static std::panic::Location<'static>,
) -> Look<Shadow, WindowOf, NoWindow> {
    let Some((mut start, mut len)) = window_of(address, end, WINDOW) else {
        return Look::No(NoWindow::Overflow);
    };
    let (clamped, over_taken) = crate::regions::clamp_outside_taken(
        address as usize,
        end as usize,
        start as usize,
        len as usize,
    );
    if let Some((cs, cl)) = clamped {
        start = cs as u64;
        len = cl as u64;
    }
    // A window that would begin in the first 64 KiB, for an ask above it
    // ([`NULL_PAGE`]): none either. One run refused every ask below
    // 0x10000 and still had the window at 0 (1.3 refreshes a frame, 5.6 MB,
    // 4.6 ms): an ask at 0x10000 or a little above, outside every buffer,
    // makes the 4 MiB window from 0 all the same. Such asks come from the
    // directory of title memory by address (`crate::memory`), which makes
    // a copy for a 64 KiB page a shader reached by a raw address (the
    // structure builder's stages reached page 0x10000) and asks for the page's start
    // without a length; on Wine 0x10000 holds a thread's stack ("a copy of
    // title memory spans a guard page ... copy=0x0+0x400000 region=0x11000").
    if start < NULL_PAGE {
        return Look::No(NoWindow::Null);
    }
    if let Some(shadow) = map.get(&(start, len)) {
        // Every ask is checked here as when a window is made: a buffer
        // taken since the window was made may lie in its reach (an ask
        // without a length reads on to the window's end; a sized ask may
        // start below the buffer and run into it).
        let (at, bytes) = window_reach(address, end, start + len, unsized_ask);
        if crate::regions::touches_taken(at as usize, bytes as usize) {
            crate::regions::ask_reaches_taken(
                address as usize,
                bytes as usize,
                start as usize,
                len as usize,
                caller,
            );
        }
        note_loose(shadow, address, end, unsized_ask);
        return Look::Here(shadow.clone());
    }
    // Memory the GPU owns: a window of its own in the card's memory, kept
    // for the run. Outside buffers there it shows bytes no buffer's copy
    // shares (said once: no such ask is expected, the title's pool holds
    // buffer and texture objects only).
    if crate::regions::owned(start as usize, len as usize) {
        return Look::Make(WindowOf { start, len, owned: true });
    }
    // If the ask reaches a taken buffer, lookup should supply those bytes.
    // Reuse an existing guarded window if present, but never create a new
    // fallback window that could read memory still owned by the GPU.
    // Because no loose window is created or returned, do not call
    // `ask_reaches_taken` / increment `WINDOW_READS_TAKEN` (no stale bytes
    // are read through a window).
    if over_taken {
        return Look::No(NoWindow::OverTaken(start, len));
    }
    Look::Make(WindowOf { start, len, owned: false })
}

/// Makes a window for an ask of `[address, end)`. Host calls: a 4 MiB buffer,
/// mapped. It reads and copies nothing of title memory.
fn make_loose(WindowOf { start, len, owned }: WindowOf, address: u64, end: u64) -> Option<Arc<Shadow>> {
    if owned {
        crate::regions::refused(crate::regions::Refused::Window, address as usize, (end - address) as usize);
        return Shadow::owned_copy(start, len, true).map(Arc::new);
    }
    // Mapped in the card's memory, with room (`window_mapped_most`).
    let mapped = window_mapped_for(len);
    let is_mapped = mapped.is_some();
    let (buffer, data) = match mapped {
        Some(made) => made,
        None => host()?.shared_buffer(crate::hostmem::Pool::Copies, len)?,
    };
    crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}"));
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    tracing::trace!(
        start = format_args!("{start:#x}"),
        len,
        "host copy: of loose memory, made"
    );
    #[cfg(feature = "diagnostics")]
    if crate::bufobj::counts_miss(address as usize) {
        padded::window_made();
    }
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.mapped = is_mapped;
    shadow.skip_taken = true;
    Some(Arc::new(shadow))
}

/// For device-removed reports: the copy of title memory whose host range
/// starts closest below host GPU address `va`, and where `va` is in it.
pub(crate) fn near(va: u64) -> String {
    let mut all: Vec<(u64, u64, u64)> = buffers()
        .values()
        .filter_map(|e| e.shadow.as_deref().map(|s| (s.gpu, s.start, s.len)))
        .collect();
    all.extend(
        LOOSE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| (s.gpu, s.start, s.len)),
    );
    let below = all.iter().filter(|c| c.0 <= va).max();
    let above = all.iter().filter(|c| c.0 > va).min();
    let mut text = match below {
        Some(&(gpu, start, len)) => format!(
            "; the nearest title memory copy below it: {start:#x}+{len:#x} at host {gpu:#x}, offset {:#x}",
            va - gpu
        ),
        None => "; no title memory copy below it".into(),
    };
    if let Some(&(gpu, start, len)) = above {
        text.push_str(&format!(
            "; the nearest above: {start:#x}+{len:#x} at host {gpu:#x} ({} copies in all)",
            all.len()
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn shadow_upload_merge_keeps_latest_snapshot_and_respects_boundaries() {
        // None stands for an ineligible send such as a first-use tail zero.
        let mut sends = vec![
            (Some(0), 1), (Some(0), 2), (Some(0), 3), (None, 4), (None, 5),
            (Some(0), 6), (Some(1), 7), (Some(0), 8), (Some(0), 9),
        ];
        super::keep_latest_upload(&mut sends, |send| send.0);
        assert_eq!(sends, [(Some(0), 3), (None, 4), (None, 5), (Some(0), 6), (Some(1), 7), (Some(0), 9)]);
    }

    use super::*;

    #[test]
    fn exclusive_matches_all_overlaps_after_registry_changes() {
        fn mirror(start: u64, end: u64, taken: bool) -> Entry {
            let buffer = crate::host::pix_test_support::mock_resource();
            let copy = Arc::new(Shadow::new(buffer, std::ptr::null_mut(), 0, start, end - start));
            Entry { end, shadow: Some(copy), taken, upload: false, object: None }
        }

        fn check(map: &Buffers) {
            for from in 0..10 {
                for to in from + 1..=10 {
                    let mut hits = map.map.iter().filter(|&(&(start, _), e)| start < e.end && start < to && e.end > from);
                    let holder = hits.clone().find(|&(&(start, _), e)| start <= from && e.end >= to);
                    let result = exclusive_in(map, from, to);
                    let valid = match holder {
                        None => matches!(result, Err(ExclusiveMiss::Missing)),
                        Some(_) if hits.nth(1).is_some() => matches!(result, Err(ExclusiveMiss::Overlapping)),
                        Some((_, e)) => result.is_ok_and(|copy| Arc::ptr_eq(&copy, e.shadow.as_ref().unwrap())),
                    };
                    assert!(valid, "query [{from}, {to}), keys {:?}", map.map.keys());
                }
            }
        }

        let mut map = Buffers::new();
        map.insert((3, 1), mirror(3, 7, false));
        check(&map);
        for start in 0..=10 {
            let key = (start, 2);
            // (No buffer is registered with no bytes.)
            for end in (start + 1..=10).chain((start + 1..10).rev()) {
                map.insert(key, mirror(start, end, true));
                check(&map);
            }
            if start < 10 {
                map.remove(&key).unwrap();
            }
            check(&map);
        }
        map.insert((3, 2), mirror(3, 8, true));
        map.insert((3, 3), mirror(3, 6, true));
        check(&map);
        map.remove(&(3, 2));
        map.remove(&(3, 3));
        assert_eq!(map.map.len(), 1);
        check(&map);
    }

    #[test]
    fn failed_upload_reads_force_full_recovery_on_a_disjoint_close() {
        let title = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let start = title.as_ptr() as usize;
        for failed_full in [true, false] {
            let ready = AtomicBool::new(false);
            let mut staged = [0xff; 8];
            if !failed_full {
                read_upload(&ready, title.as_ptr(), &mut staged, true);
                assert!(ready.load(Ordering::Relaxed));
            }
            let failed_len = if failed_full { 8 } else { 4 };
            read_upload(&ready, std::ptr::null(), &mut staged[..failed_len], failed_full);
            assert_eq!(&staged[..failed_len], &[0; 8][..failed_len]);
            let close = || {
                partial_window(
                    start as u64,
                    8,
                    ready.load(Ordering::Relaxed),
                    Some((start + 4, 4)),
                )
            };
            assert_eq!(close(), None, "failed_full={failed_full}");
            read_upload(&ready, title.as_ptr(), &mut staged, true);
            assert_eq!(staged, title);
            assert_eq!(close(), Some((4, 8)));
        }
    }

    #[test]
    fn owed_uploads_are_made_again_until_there_is_memory() {
        let owed: Owed<u64> = Owed::new();
        let len = |copy: &u64| *copy;
        let (large, small, gone) = (Arc::new(9u64), Arc::new(1u64), Arc::new(2u64));
        owed.pay(len, |_| panic!("nothing is owed"));
        for copy in [&large, &small, &gone, &large] {
            owed.add(copy);
        }
        drop(gone);
        // Refused once more: owed once more, and the larger one is not asked for.
        // A copy let go meanwhile is not owed any longer.
        let mut asked = Vec::new();
        owed.pay(len, |copy| {
            asked.push(**copy);
            owed.add(copy);
        });
        assert_eq!(asked, [1]);
        assert!(owed.is_any());
        owed.pay(len, |copy| asked.push(**copy));
        assert_eq!(asked, [1, 1, 9]);
        assert!(!owed.is_any());
        assert_eq!(Arc::weak_count(&large) + Arc::weak_count(&small), 0, "nothing keeps them");
    }

    #[test]
    fn a_refused_first_upload_is_owed_with_or_without_a_zero() {
        const NAME: &str = "a_refused_first_upload_is_owed_with_or_without_a_zero";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[], || {
            use crate::host::pix_test_support::mock_resource;
            for reused in [false, true] {
                let mut copy = Shadow::new(mock_resource(), std::ptr::null_mut(), 0, 0x10000, 65536);
                copy.needs_zero = reused;
                let copy = Arc::new(copy);
                first_refused(&copy);
                assert!(owned_sends_waiting());
                let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
                let due = OWED.take_all();
                assert!(due.len() == 1 && Arc::ptr_eq(&due[0], &copy));
                assert_eq!(sends.sends.pop().map(|s| s.zero_len), reused.then_some(copy.len));
            }
        });
    }

    #[test]
    fn a_due_copy_goes_through_the_reserve_whole() {
        use crate::host::pix_test_support::mock_resource;

        let title: Vec<u8> = (0..=255u8).cycle().take(700).collect();
        let copy = Arc::new(Shadow::new(mock_resource(), std::ptr::null_mut(), 0, title.as_ptr() as u64, 700));
        DUE.add(&copy);
        assert!(owes() && is_due());
        let mut memory = vec![0u8; 256];
        let data = memory.as_mut_ptr();
        let mut card = vec![0u8; 700];
        let mut send = |copies: Vec<crate::host::CopyUp>| {
            for c in copies {
                // SAFETY: the reserve's memory, `c.len` bytes from `c.offset`.
                let up = unsafe { std::slice::from_raw_parts(data.add(c.offset as usize), c.len as usize) };
                card[c.at as usize..(c.at + c.len) as usize].copy_from_slice(up);
            }
        };
        let mut rounds = crate::upload_reserve::Rounds::new(mock_resource(), data, 256, &mut send);
        let written = pay_from_reserve(&mut rounds);
        rounds.flush();
        drop(rounds);
        assert!(written.len() == 1 && Arc::ptr_eq(&written[0], &copy));
        assert_eq!(card, title);
        assert!(!is_due());
    }

    #[test]
    fn no_upload_publishes_invalidation_to_cross_thread_partial_close() {
        use crate::host::pix_test_support::mock_resource;

        let copy = Arc::new(Shadow::new(mock_resource(), std::ptr::null_mut(), 0, 0x1000, 64));
        {
            let _sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            copy.upload_ready.store(true, Ordering::Release);
            assert_eq!(
                partial_window(
                    copy.start,
                    copy.len,
                    copy.upload_ready.load(Ordering::Acquire),
                    Some((0x1010, 12)),
                ),
                Some((16, 28))
            );
        }
        no_upload(&copy);
        let copy_other = Arc::clone(&copy);
        let range = std::thread::spawn(move || {
            let _sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            partial_window(
                copy_other.start,
                copy_other.len,
                copy_other.upload_ready.load(Ordering::Acquire),
                Some((0x1010, 12)),
            )
        })
        .join()
        .unwrap();
        assert_eq!(range, None);
    }

    #[test]
    fn blocked_upload_alloc_forces_concurrent_close_to_full_snapshot() {
        use crate::host::pix_test_support::mock_resource;
        use std::sync::mpsc;
        use std::time::Duration;

        let copy = Arc::new(Shadow::new(mock_resource(), std::ptr::null_mut(), 0, 0x1000, 64));
        let (started_tx, started_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let copy_alloc = Arc::clone(&copy);
        let alloc_thread = std::thread::spawn(move || {
            let sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            copy_alloc.upload_ready.store(true, Ordering::Release);
            let got: Option<()> = unlock_for_upload_alloc(&copy_alloc, sends, None, || {
                started_tx.send(()).unwrap();
                resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                None
            });
            assert!(got.is_none());
            no_upload(&copy_alloc);
        });

        // Wait until the allocating thread has released OWNED_SENDS and is blocked inside make(),
        // strictly before no_upload() runs.
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let range = {
            let _sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            partial_window(
                copy.start,
                copy.len,
                copy.upload_ready.load(Ordering::Acquire),
                Some((0x1010, 12)),
            )
        };
        assert_eq!(
            range, None,
            "concurrent close during unlocked upload alloc must take a full snapshot"
        );
        resume_tx.send(()).unwrap();
        alloc_thread.join().unwrap();
    }

    #[test]
    fn owned_windows_require_a_baseline_and_checked_aligned_extent() {
        let span = Some((0x1010, 12));
        assert_eq!(partial_window(0x1000, 64, true, span), Some((16, 28)));
        assert_eq!(partial_window(0x1000, 64, false, span), None);
        for bad in [
            None,
            Some((0x1000, 64)),
            Some((0xffc, 8)),
            Some((0x1001, 4)),
            Some((0x1010, 3)),
            Some((0x1030, 32)),
            Some((0x1010, usize::MAX)),
        ] {
            assert_eq!(partial_window(0x1000, 64, true, bad), None);
        }
        assert_eq!(
            partial_window(u64::MAX - 7, 16, true, Some((usize::MAX - 7, 4))),
            None
        );
    }

    #[test]
    fn guarded_copy_releases_ownership_before_changed() {
        let ownership = std::cell::RefCell::new(());
        let mut notified = false;
        let copied = copy_guarded_parts(
            [(4, 12)],
            |_, _| Some(ownership.borrow_mut()),
            |lo, hi| {
                assert!(ownership.try_borrow().is_err());
                hi - lo
            },
            |_, _| {
                assert!(ownership.try_borrow_mut().is_ok());
                notified = true;
            },
        );
        assert_eq!(copied, 8);
        assert!(notified);
    }

    #[test]
    fn dedicated_dirty_ranges_charge_one_full_cut() {
        use crate::host::pix_test_support::mock_resource;

        let size = 16 << 20;
        let copy = Arc::new(Shadow::new(mock_resource(), std::ptr::null_mut(), 0, 0, size));
        let mut dirty = Dirty::default();
        dirty.record((4096, 8192), size);
        dirty.record((size - 8192, size), size);
        let mut sends = Sends {
            pending: Some(PendingRanges {
                send: OwnedSend {
                    at: 0,
                    first_range: true,
                    copy,
                    upload: Some(mock_resource()),
                    offset: 0,
                    len: size,
                    zero_at: 0,
                    zero_len: 0,
                    arena: None,
                },
                mapping: 0,
                dirty,
            }),
            sends: Vec::new(),
            staging: crate::staging::Staging::new("test uploads", crate::bufobj::upload_memory),
            active_slots: 0,
        };
        sends.finish_ranges();
        let ranges = &sends.sends;
        assert_eq!(
            ranges.iter().map(|s| (s.at, s.offset, s.len)).collect::<Vec<_>>(),
            [(4096, 4096, 4096), (size - 8192, size - 8192, 8192),]
        );
        assert_eq!(
            ranges.iter().map(|s| s.first_range).collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(
            ranges
                .iter()
                .filter(|s| s.own_buffer())
                .map(OwnedSend::reaper_bytes)
                .collect::<Vec<_>>(),
            [16 << 20, 0]
        );
    }

    #[test]
    fn watch_groups_borrow_pieces_without_crossing_gaps_or_skipped_pages() {
        let gap = (0, 6 * PAGE);
        let pieces = [
            (0, 4, gap),
            (8, PAGE, gap),
            (PAGE + 1, 2 * PAGE, gap),
            (3 * PAGE, 3 * PAGE + 8, gap),
            (6 * PAGE, 6 * PAGE + 4, (6 * PAGE, 6 * PAGE + 4)),
            (6 * PAGE + 4, 6 * PAGE + 8, (6 * PAGE + 4, 7 * PAGE)),
        ];
        assert_eq!(watch_groups(&[]).count(), 0);
        let groups: Vec<_> = watch_groups(&pieces).collect();
        assert_eq!(groups, [&pieces[..3], &pieces[3..4], &pieces[4..5], &pieces[5..]]);
        assert_eq!(groups[0].as_ptr(), pieces.as_ptr());
    }

    #[test]
    fn the_upload_slots_switch_takes_words_and_bytes() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("FALSE"), Some(" no "), Some("\"0\"")] {
            assert_eq!(parse_upload_slots(off), None, "{off:?}");
        }
        for bad in ["255", "much"] {
            assert_eq!(parse_upload_slots(Some(bad)), None, "{bad:?}");
        }
        for on in ["1", "on", "true", "yes"] {
            assert_eq!(parse_upload_slots(Some(on)), Some(UPLOAD_SLOT_LEAST), "{on:?}");
        }
        assert_eq!(parse_upload_slots(Some("256")), Some(256));
        assert_eq!(parse_upload_slots(Some("4096")), Some(4096));
    }

    #[test]
    fn the_line_of_waiting_first_uses_reads_as_one_sentence() {
        assert_eq!(
            first_waits_text([3, 4_560, 2_350]).trim_start(),
            "first uses of buffers that waited for another buffer's upload with the table of buffers locked, since the last line: 3, 4.6 ms in all, the longest 2.35 ms"
        );
    }

    /// The caller, who asked before it took the lock, says from how many bytes
    /// on a copy lets it go: with none, a large one is read under it.
    #[test]
    fn an_upload_goes_by_the_threshold_its_caller_asked_for() {
        use crate::host::pix_test_support::mock_resource;

        let title = vec![7u8; UPLOAD_SLOT_LEAST];
        let mut upload = vec![0u8; UPLOAD_SLOT_LEAST];
        let copy =
            Arc::new(Shadow::new(mock_resource(), std::ptr::null_mut(), 0, title.as_ptr() as u64, title.len() as u64));
        ON_SLOT_COPY.set(Some(Box::new(|_| panic!("read with the lock let go"))));
        let sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        let piece =
            crate::staging::RawPiece { own: Some(mock_resource()), offset: 0, data: upload.as_mut_ptr(), arena: None };
        owned_upload_held(sends, piece, &copy, Upload::First, None);
        ON_SLOT_COPY.set(None);
        assert_eq!(upload, title);
        // Not left for another test's submission.
        let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        sends.sends.retain(|send| !Arc::ptr_eq(&send.copy, &copy));
    }

    #[test]
    fn a_first_use_that_waits_for_the_uploads_is_counted() {
        let before = FIRST_WAITS[0].load(Ordering::Relaxed);
        let held = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        let first = std::thread::spawn(|| drop(first_zero_sends()));
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(held);
        first.join().unwrap();
        assert!(FIRST_WAITS[0].load(Ordering::Relaxed) > before);
        assert!(FIRST_WAITS[2].load(Ordering::Relaxed) > 0);
    }

    /// While a large buffer's bytes are read for its first use, the lock the
    /// next first use takes under the table's is free; an upload of the same
    /// bytes sees the read, and the submission waits until they are in.
    #[cfg(not(feature = "diagnostics"))]
    #[test]
    fn a_large_first_uses_bytes_are_read_with_the_uploads_lock_free() {
        use crate::host::pix_test_support::mock_resource;
        use std::sync::mpsc;
        use std::time::Duration;

        const LEN: usize = UPLOAD_SLOT_LEAST;
        const WAIT: Duration = Duration::from_secs(10);
        let title: Vec<u8> = (0..=250u8).cycle().take(LEN).collect();
        let mut upload = vec![0u8; LEN];
        let (from, into) = (title.as_ptr() as usize, upload.as_mut_ptr() as usize);
        let copy = Arc::new(Shadow::new(mock_resource(), std::ptr::null_mut(), 0, from as u64, LEN as u64));
        let (begun, has_begun) = mpsc::channel();
        let (go_on, may_go_on) = mpsc::channel::<()>();
        let first = {
            let copy = copy.clone();
            std::thread::spawn(move || {
                ON_SLOT_COPY.set(Some(Box::new(move |start| {
                    begun.send(start).unwrap();
                    may_go_on.recv_timeout(WAIT).unwrap();
                })));
                let sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
                let piece =
                    crate::staging::RawPiece { own: Some(mock_resource()), offset: 0, data: into as *mut u8, arena: None };
                owned_upload_held(sends, piece, &copy, Upload::First, Some(UPLOAD_SLOT_LEAST));
                ON_SLOT_COPY.set(None);
            })
        };
        assert_eq!(has_begun.recv_timeout(WAIT).unwrap(), from as u64);
        // Another thread's first use, under the table's lock.
        let (free, is_free) = mpsc::channel();
        std::thread::spawn(move || {
            let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            let same = OWNED_IN_FLIGHT.reap_and_find_overlap(&mut sends.active_slots, from + 256, from + 512);
            let _ = free.send(same.is_some());
        });
        let same = is_free.recv_timeout(Duration::from_secs(5)).expect("the lock is free while the bytes are read");
        assert!(same, "an upload of the same bytes waits for the read");
        // The submission takes the upload, and comes back once its bytes are in.
        let (taken, was_taken) = mpsc::channel();
        let submission = {
            let copy = copy.clone();
            std::thread::spawn(move || {
                let taken_sends = owned_sends(1);
                let mine = taken_sends.sends.iter().filter(|send| Arc::ptr_eq(&send.copy, &copy)).count();
                // SAFETY: `upload` outlives this thread, and its writer is done.
                let last = unsafe { *(into as *const u8).add(LEN - 1) };
                taken.send((mine, last)).unwrap();
            })
        };
        let early = was_taken.recv_timeout(Duration::from_millis(100));
        assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)), "sent before its bytes were in: {early:?}");
        go_on.send(()).unwrap();
        assert_eq!(was_taken.recv_timeout(WAIT).unwrap(), (1, title[LEN - 1]));
        first.join().unwrap();
        submission.join().unwrap();
        assert!(copy.upload_ready.load(Ordering::Acquire));
        assert_eq!(upload, title);
    }

    #[test]
    fn a_whole_upload_goes_behind_the_ranges_asked_for_before_it() {
        use crate::host::pix_test_support::mock_resource;

        let copy = Arc::new(Shadow::new(mock_resource(), std::ptr::null_mut(), 0, 0x1000, 64));
        let send = |offset: u64| OwnedSend {
            at: 0,
            first_range: true,
            copy: copy.clone(),
            upload: None,
            offset,
            len: 64,
            zero_at: 0,
            zero_len: 0,
            arena: Some(0),
        };
        let mut dirty = Dirty::default();
        assert!(dirty.insert((16, 28)));
        let mut sends = Sends {
            pending: Some(PendingRanges { send: send(256), mapping: 0, dirty }),
            sends: Vec::new(),
            staging: crate::staging::Staging::new("test uploads", crate::bufobj::upload_memory),
            active_slots: 0,
        };
        sends.queue_whole(send(512));
        assert!(sends.pending.is_none());
        let order: Vec<_> = sends.sends.iter().map(|s| (s.at, s.offset, s.len)).collect();
        assert_eq!(order, [(16, 272, 12), (0, 512, 64)], "the older bytes first");
    }

    #[test]
    fn owned_dirty_snapshots_merge_and_preserve_unwritten_gpu_bytes() {
        let mut dirty = Dirty::default();
        let mut staging = [0; 64];
        for (span, value) in [((16, 24), 1), ((4, 12), 2), ((12, 20), 3), ((32, 36), 4)] {
            let (a, b) = dirty.record(span, 64);
            staging[a as usize..b as usize].fill(value);
        }
        let mut gpu = [9; 64];
        assert_eq!(&dirty.spans[..dirty.count], &[(4, 24), (32, 36)]);
        assert_eq!(
            dirty.copies(128).collect::<Vec<_>>(),
            [
                DirtyCopy { at: 4, offset: 132, len: 20, first_range: true },
                DirtyCopy { at: 32, offset: 160, len: 4, first_range: false },
            ]
        );
        for DirtyCopy { at, offset, len, .. } in dirty.copies(128) {
            let src = (offset - 128) as usize;
            gpu[at as usize..(at + len) as usize]
                .copy_from_slice(&staging[src..src + len as usize]);
        }
        assert_eq!(
            &gpu[..],
            [
                vec![9; 4],
                vec![2; 8],
                vec![3; 8],
                vec![1; 4],
                vec![9; 8],
                vec![4; 4],
                vec![9; 28]
            ]
            .concat()
        );
    }

    #[test]
    fn owned_dirty_overflow_requires_full_snapshot() {
        let mut dirty = Dirty::default();
        for i in 0..MAX_DIRTY as u64 {
            let span = (8 * i, 8 * i + 4);
            assert_eq!(dirty.record(span, 512), span);
        }
        assert_eq!(dirty.record((256, 260), 512), (0, 512));
        assert_eq!(&dirty.spans[..dirty.count], &[(0, 512)]);
    }

    #[test]
    fn taken_ranges_are_skipped_only_for_non_owned_windows() {
        let called = std::cell::Cell::new(false);
        let parts = copy_parts(0x1000, 0x5000, true, false, true, || {
            called.set(true);
            vec![(0x3000, 0x4000), (0x2000, 0x2800)]
        });
        assert!(called.get());
        assert_eq!(
            parts,
            Some(vec![(0x1000, 0x2000), (0x2800, 0x3000), (0x4000, 0x5000)])
        );

        for (window, owned, skip_taken) in [
            (false, false, true),
            (true, true, true),
            (true, false, false),
        ] {
            let called = std::cell::Cell::new(false);
            assert_eq!(
                copy_parts(0x1000, 0x5000, window, owned, skip_taken, || {
                    called.set(true);
                    vec![(0x2000, 0x3000)]
                }),
                None
            );
            assert!(!called.get());
        }
    }

    #[test]
    fn padded_fallback_window_copies_only_unowned_parts() {
        const START: usize = 0x7010_0000_0000;
        const TAKEN_LEN: usize = 0x48;
        let taken_start = START + 0x548;
        assert!(crate::regions::take(taken_start, TAKEN_LEN));
        struct Untake(usize);
        impl Drop for Untake {
            fn drop(&mut self) {
                let _ = crate::regions::untake(self.0);
            }
        }
        let _untake = Untake(taken_start);

        let (window, over_taken) = crate::regions::clamp_outside_taken(
            START + 0x800,
            START + 0x900,
            START,
            0x4000,
        );
        assert!(!over_taken);
        let (start, len) = window.expect("ask is inside an unowned gap");
        assert_eq!((start, len), (START, 0x10000));

        let parts = copy_parts(start, start + len, true, false, true, || {
            crate::regions::taken_in(start, start + len)
        })
        .expect("window has a taken range to exclude");
        let mut copied_ranges = Vec::new();
        let copied = copy_guarded_parts(
            parts,
            crate::regions::guard_not_taken,
            |lo, hi| {
                copied_ranges.push((lo, hi));
                hi - lo
            },
            |_, _| {},
        );

        assert_eq!(
            copied_ranges,
            vec![(START, taken_start), (taken_start + TAKEN_LEN, START + 0x10000)]
        );
        assert_eq!(copied, 0x10000 - TAKEN_LEN);
        assert!(crate::regions::guard_not_taken(taken_start, TAKEN_LEN).is_none());
    }

    /// A make that fails is asked again, but not in the frame it failed in; one that succeeded
    /// is kept, and no later ask makes again.
    #[test]
    fn a_failed_make_is_retried_next_frame_and_a_made_value_is_kept() {
        let cell = std::sync::OnceLock::new();
        let failed = AtomicU64::new(0);
        let mut makes = 0;
        let mut ask = |frame: u64, value: Option<u32>| {
            kept_once(
                &cell,
                &failed,
                || frame,
                || {
                    makes += 1;
                    value
                },
            )
            .copied()
        };
        assert_eq!(ask(5, None), None);
        // The same frame: not made again, even where it would succeed.
        assert_eq!(ask(5, Some(7)), None);
        // The next: made again, and it fails again.
        assert_eq!(ask(6, None), None);
        assert_eq!(ask(6, Some(7)), None);
        // An older frame read after a newer failure still stays suppressed.
        assert_eq!(ask(5, Some(7)), None);
        // A later frame: made, kept.
        assert_eq!(ask(8, Some(7)), Some(7));
        // Kept: a later ask, whatever it would give, in any frame, does not make or read frame.
        assert_eq!(ask(8, Some(9)), Some(7));
        assert_eq!(ask(9, None), Some(7));
        assert_eq!(
            kept_once(&cell, &failed, || panic!("read the frame on a hit"), || Some(9)),
            Some(&7)
        );
        assert_eq!(makes, 3);
        // Frame 0 is a frame like any other.
        let cell = std::sync::OnceLock::new();
        let failed = AtomicU64::new(0);
        assert_eq!(kept_once(&cell, &failed, || 0, || None::<u32>), None);
        assert_eq!(kept_once(&cell, &failed, || 0, || Some(1)), None);
        assert_eq!(kept_once(&cell, &failed, || 1, || Some(1)), Some(&1));
    }

    #[test]
    fn overlapping_two_frame_failures_preserve_the_newer_frame_marker() {
        const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
        let cell = std::sync::OnceLock::new();
        let failed = AtomicU64::new(0);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let (cell_ref, failed_ref) = (&cell, &failed);
        std::thread::scope(|s| {
            let worker = s.spawn(move || {
                let res = kept_once(cell_ref, failed_ref, || 5, || {
                    entered_tx.send(()).expect("signal frame 5 entry");
                    release_rx.recv_timeout(TIMEOUT).expect("wait for frame 6 failure");
                    None
                });
                assert_eq!(res, None);
            });
            entered_rx.recv_timeout(TIMEOUT).expect("frame 5 worker entered make");
            assert_eq!(kept_once(&cell, &failed, || 6, || None), None);
            assert_eq!(failed.load(Ordering::Relaxed), 7);
            release_tx.send(()).expect("release frame 5 worker");
            worker.join().expect("frame 5 worker completed");
        });

        assert_eq!(failed.load(Ordering::Relaxed), 7);
        let mut retried_in_frame_6 = false;
        assert_eq!(
            kept_once(&cell, &failed, || 6, || {
                retried_in_frame_6 = true;
                Some(11)
            }),
            None
        );
        assert!(!retried_in_frame_6);
        assert_eq!(kept_once(&cell, &failed, || 7, || Some(11)), Some(&11));
    }

    #[test]
    fn a_failed_make_spanning_a_frame_boundary_suppresses_the_finish_frame() {
        let cell = std::sync::OnceLock::new();
        let failed = AtomicU64::new(0);
        let current_frame = AtomicU64::new(5);
        let clock = || current_frame.load(Ordering::Relaxed);

        assert_eq!(
            kept_once(&cell, &failed, clock, || {
                current_frame.store(6, Ordering::Relaxed);
                None
            }),
            None
        );
        assert_eq!(failed.load(Ordering::Relaxed), 7);
        assert_eq!(
            kept_once(&cell, &failed, clock, || panic!("retried in finish frame 6")),
            None
        );
        current_frame.store(7, Ordering::Relaxed);
        assert_eq!(kept_once(&cell, &failed, clock, || Some(23)), Some(&23));
    }

    /// A shader clamps the heap index it computes to `SLOT_STRIDES_COUNT - 1`
    /// and reads that dword of each table through a root view, which has no
    /// size: the buffer of zeros standing for a table holds the dword of
    /// every index it can name, which the 64 KiB buffer of zeros does not.
    #[test]
    fn the_zeros_of_a_heap_table_hold_every_index_a_shader_can_name() {
        let last = u64::from(xiaohu_shader::emit::SLOT_STRIDES_COUNT - 1);
        assert!((last + 1) * 4 <= HEAP_TABLE_BYTES);
        assert!(HEAP_TABLE_BYTES > NULL_PAGE);
    }

    #[test]
    fn exact_free_keeps_writers_across_gaps_and_counts_only_requested_bytes() {
        let reads = [(2, 6), (8, 10), (12, 24), (28, 32)];
        let busy = [(0, 2), (4, 14), (16, 18), (19, 20), (24, 28), (32, 50)];
        let mut free = Vec::new();
        let skipped = visit_exact_free(&reads, &busy, |a, b| free.push((a, b)));
        assert_eq!(free, [(2, 4), (14, 16), (18, 19), (20, 24), (28, 32)]);
        assert_eq!(skipped, 9);
        assert_eq!(visit_exact_free(&reads, &[(0, 40)], |_, _| unreachable!()), 22);
        free.clear();
        assert_eq!(visit_exact_free(&reads, &[], |a, b| free.push((a, b))), 0);
        assert_eq!(free, reads);
    }

    #[test]
    fn pending_overlaps_clamped_sorts_and_merges_unsorted_writers_for_exact_free() {
        let mut pending = Pending::default();
        // Declared out of address order with overlapping ranges:
        pending.push((50, 70));
        pending.push((10, 30));
        pending.push((20, 40));
        pending.push((80, 120));
        let busy = pending.overlaps_clamped(0, 100);
        assert_eq!(busy, [(10, 40), (50, 70), (80, 100)]);

        let reads = [(0, 100)];
        let mut free = Vec::new();
        let skipped = visit_exact_free(&reads, &busy, |a, b| free.push((a, b)));
        assert_eq!(free, [(0, 10), (40, 50), (70, 80)]);
        assert_eq!(skipped, 70);
    }

    // cargo test --release -p xiaohu-gpu --lib exact_free_cost -- --ignored --nocapture
    #[test]
    #[ignore]
    fn exact_free_cost() {
        use std::hint::black_box;

        let reads: Vec<_> = (0..1024).map(|i| (8 * i, 8 * i + 6)).collect();
        let busy: Vec<_> = (0..256).map(|i| (32 * i + 3, 32 * i + 11)).collect();
        let mut times = Vec::new();
        for pass in 0..16 {
            let start = std::time::Instant::now();
            let skipped = visit_exact_free(black_box(&reads), black_box(&busy), |a, b| {
                black_box((a, b));
            });
            assert_eq!(skipped, 256 * 6);
            if pass != 0 {
                times.push(start.elapsed());
            }
        }
        times.sort_unstable();
        eprintln!("1024 exact reads min/median/max {:?} {:?} {:?}", times[0], times[7], times[14]);
    }

    #[test]
    fn find_pieces_preserves_offsets_on_either_side_of_one_job() {
        let old = vec![0u8; WIDE_JOB + PIECE];
        let mut now = old.clone();
        let base = 17;
        let edge = PIECE - base;
        now[edge - 1] = 1;
        now[edge] = 2;
        now[WIDE_JOB] = 3;
        let (a, b) = (now.as_ptr() as usize, old.as_ptr() as usize);
        assert!(find_pieces(Vec::new()).is_empty());
        for len in [WIDE_JOB - 1, WIDE_JOB, WIDE_JOB + 1] {
            let scans = vec![(0, 0, 0, 0, 0), (a, b, base, 0, len), (a, b, 0, 3, 3)];
            let mut expected = vec![(0, edge), (edge, PIECE)];
            if len > WIDE_JOB {
                expected.push((WIDE_JOB - base, base + 1));
            }
            assert_eq!(find_pieces(scans), [vec![], expected, vec![]]);
        }
        let scans = vec![(a, b, base, edge - 1, edge + 1), (a, b, 0, 0, 1)];
        assert_eq!(find_pieces(scans), [vec![(edge - 1, 1), (edge, 1)], vec![]]);
    }

    /// cargo test --release -p xiaohu-gpu --lib find_pieces_cost -- --ignored --nocapture
    #[test]
    #[ignore = "manual release benchmark"]
    fn find_pieces_cost() {
        use std::hint::black_box;

        let old = vec![0u8; WIDE_JOB + PIECE];
        let mut now = old.clone();
        now[3] = 1;
        let (a, b) = (now.as_ptr() as usize, old.as_ptr() as usize);
        for (n, len) in [(1, 32), (32, 64), (1, PIECE), (16, PIECE), (1, WIDE_JOB + 1)] {
            let scans = (0..n).map(|i| (a, b, i, 0, len)).collect::<Vec<_>>();
            let reps = (20_000_000 / (n * len)).clamp(10, 10_000);
            let mut times = Vec::new();
            for _ in 0..16 {
                let inputs = vec![scans.clone(); reps];
                let start = std::time::Instant::now();
                for input in inputs {
                    black_box(find_pieces(black_box(input)));
                }
                times.push(start.elapsed().as_nanos() / reps as u128);
            }
            times.remove(0);
            times.sort_unstable();
            eprintln!("{n} x {len} ns min/median/max {} {} {}", times[0], times[7], times[14]);
        }
    }

    #[test]
    fn snapshot_copies_preserve_gaps_and_split_across_full_jobs() {
        let src = (0..4 * WIDE_JOB).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        for lengths in [[0, 0, 0], [1, WIDE_JOB - 1, 0], [WIDE_JOB, 1, 0], [17, 3 * WIDE_JOB, 31]] {
            let mut dst = vec![255; src.len()];
            let mut expected = dst.clone();
            let mut copies = vec![(0, 0, 0)];
            let mut at = 1;
            for len in lengths {
                copies.push((src.as_ptr() as usize + at, dst.as_mut_ptr() as usize + at, len));
                expected[at..at + len].copy_from_slice(&src[at..at + len]);
                at += len + 7;
            }
            copy_snapshots(copies);
            assert_eq!(dst.iter().zip(&expected).position(|(a, b)| a != b), None, "{lengths:?}");
        }
    }

    /// cargo test --release -p xiaohu-gpu --lib snapshot_copies_cost -- --ignored --nocapture
    #[test]
    #[ignore = "manual release benchmark"]
    fn snapshot_copies_cost() {
        use std::hint::black_box;

        for (n, len) in [(1, 32), (32, 64), (1, PIECE), (16, PIECE), (1, WIDE_JOB + 1), (1, 8 * WIDE_JOB)] {
            let src = vec![7u8; n * len];
            let mut dst = vec![0u8; n * len];
            let (a, b) = (src.as_ptr() as usize, dst.as_mut_ptr() as usize);
            let parts = (0..n).map(|i| (a + i * len, b + i * len, len)).collect::<Vec<_>>();
            let reps = (20_000_000 / (n * len)).clamp(4, 10_000);
            let mut times = Vec::new();
            for _ in 0..16 {
                let inputs = vec![parts.clone(); reps];
                let start = std::time::Instant::now();
                for input in inputs {
                    copy_snapshots(black_box(input));
                    black_box(&dst);
                }
                times.push(start.elapsed().as_nanos() / reps as u128);
            }
            assert_eq!(dst, src);
            times.remove(0);
            times.sort_unstable();
            eprintln!("{n} x {len} ns min/median/max {} {} {}", times[0], times[7], times[14]);
        }
    }

    #[test]
    fn snapshot_pool_preserves_ties_and_can_evict_all_eight() {
        let buffers = Mutex::new(Vec::new());
        for marker in 0..8 {
            return_snapshot(&buffers, vec![marker]);
        }
        return_snapshot(&buffers, vec![8]);
        {
            let pool = buffers.lock().unwrap();
            assert_eq!(pool.iter().map(|v| v[0]).collect::<Vec<_>>(), (0..8).collect::<Vec<_>>());
        }
        return_snapshot(&buffers, Vec::with_capacity(SNAPSHOT_POOL_KEPT));
        let pool = buffers.lock().unwrap();
        assert_eq!(pool.len(), 1);
        assert_eq!(pool[0].capacity(), SNAPSHOT_POOL_KEPT);
    }

    // cargo test --release -p xiaohu-gpu --lib snapshot_pool_cost -- --ignored --nocapture
    #[test]
    #[ignore]
    fn snapshot_pool_cost() {
        let buffers = Mutex::new(Vec::new());
        for _ in 0..8 {
            return_snapshot(&buffers, Vec::with_capacity(1024));
        }
        let mut times = Vec::new();
        for pass in 0..16 {
            let input: Vec<_> = (0..10000).map(|_| Vec::with_capacity(1024)).collect();
            let start = std::time::Instant::now();
            for v in input {
                return_snapshot(&buffers, std::hint::black_box(v));
            }
            if pass != 0 {
                times.push(start.elapsed());
            }
        }
        times.sort_unstable();
        eprintln!("10k full pool returns min/median/max {:?} {:?} {:?}", times[0], times[7], times[14]);
    }

    #[test]
    fn snapshot_pool_caps_at_kept_and_rejects_oversized_single_buffers() {
        let _drain = std::mem::take(&mut *POOL.lock().unwrap_or_else(|e| e.into_inner()));
        // Single buffer > 64 MiB must be refused, not kept.
        give_back(Vec::with_capacity(SNAPSHOT_POOL_KEPT + 4096));
        assert!(POOL.lock().unwrap_or_else(|e| e.into_inner()).is_empty());

        // Returning 3 * 30 MiB = 90 MiB keeps total <= 64 MiB (at most 2 buffers = 60 MiB).
        for _ in 0..3 {
            give_back(Vec::with_capacity(30 << 20));
        }
        {
            let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            let total: usize = pool.iter().map(Vec::capacity).sum();
            assert!(total <= SNAPSHOT_POOL_KEPT, "total {total} exceeded {SNAPSHOT_POOL_KEPT}");
            assert_eq!(pool.len(), 2);
        }

        // Reuse pops a matching buffer.
        let reused = pooled(20 << 20);
        assert!(reused.capacity() >= (20 << 20));
        assert_eq!(POOL.lock().unwrap_or_else(|e| e.into_inner()).len(), 1);
        drop(reused);
        let _drain = std::mem::take(&mut *POOL.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// The memory line's count of windows: each copy once, and apart those
    /// the sweep cannot let go, by what keeps them.
    #[test]
    fn windows_are_counted_once_and_by_what_keeps_them() {
        const MIB: u64 = 1 << 20;
        // Copy, bytes, holders of the `Arc`, references on the host buffer.
        let windows = [
            // Held by the table alone, shown by no slot: the sweep's to take.
            (0x1000, 4 * MIB, 1, 1),
            // A list, a pass or a numbering holds it too.
            (0x2000, 4 * MIB, 2, 1),
            // A view slot shows its buffer.
            (0x3000, 8 * MIB, 1, 2),
            // Both.
            (0x4000, 4 * MIB, 3, 5),
            // The first again, under another key.
            (0x1000, 4 * MIB, 1, 1),
        ];
        assert_eq!(windows_held(windows.into_iter()), [4, 20 * MIB, 2, 8 * MIB, 2, 12 * MIB]);
        assert_eq!(windows_held(std::iter::empty()), [0; 6]);
    }

    /// A window's place and size follow from the ask alone, so the same
    /// memory asked for again finds the same window and the table gains no
    /// entry: it grows only with the memory the title's asks reach.
    #[test]
    fn asks_in_one_window_share_its_key() {
        let first = window_of(0x4000_1000, 0x4000_1001, WINDOW);
        assert_eq!(first, Some((0x4000_0000, WINDOW)));
        assert_eq!(window_of(0x403f_ff00, 0x4040_0000, WINDOW), first);
        // An ask that crosses the window's end takes the next one too,
        // under a key of its own.
        assert_eq!(window_of(0x403f_ff00, 0x4040_0001, WINDOW), Some((0x4000_0000, 2 * WINDOW)));
    }

    #[test]
    fn a_loose_window_cannot_round_past_the_address_space() {
        let last = u64::MAX & !(WINDOW - 1);
        assert_eq!(window_of(last - 1, last, WINDOW), Some((last - WINDOW, WINDOW)));
        assert_eq!(window_of(last, last + 1, WINDOW), None);
        assert!(loose(u64::MAX - 255, u64::MAX - 254, true).is_none());
        assert_eq!(window_watch((last, last + 1)), (last, u64::MAX));
    }

    #[test]
    fn memory_caps_scale_with_vram_and_ram() {
        const GIB: u64 = 1 << 30;
        assert_eq!(window_mapped_most_for(Some(8 * GIB)), 256 << 20);
        assert_eq!(window_mapped_most_for(Some(9 * GIB)), 256 << 20);
        assert_eq!(window_mapped_most_for(Some(12 * GIB)), 1024 << 20);
        assert_eq!(window_mapped_most_for(Some(13 * GIB)), 1024 << 20);
        assert_eq!(window_mapped_most_for(Some(16 * GIB)), 1536 << 20);
        assert_eq!(window_mapped_most_for(Some(18 * GIB)), 1536 << 20);
        assert_eq!(window_mapped_most_for(Some(24 * GIB)), 4096 << 20);
        assert_eq!(window_mapped_most_for(None), 1024 << 20);

        assert_eq!(card_most_for(16 * GIB, None), 384 << 20);
        assert_eq!(card_most_for(32 * GIB, None), 1024 << 20);
        assert_eq!(card_most_for(0, None), 1024 << 20);
        // VRAM-budget tiers: <= 6.5 GiB -> 256 MiB, <= 9 GiB -> 384 MiB, 12 GiB+ untouched.
        let gib_6_5 = 6 * GIB + (512 << 20);
        assert_eq!(card_most_for(32 * GIB, Some(6 * GIB)), 256 << 20);
        assert_eq!(card_most_for(32 * GIB, Some(gib_6_5)), 256 << 20);
        assert_eq!(card_most_for(16 * GIB, Some(6 * GIB)), 256 << 20);
        assert_eq!(card_most_for(32 * GIB, Some(7 * GIB)), 384 << 20);
        assert_eq!(card_most_for(32 * GIB, Some(8 * GIB)), 384 << 20);
        assert_eq!(card_most_for(32 * GIB, Some(9 * GIB)), 384 << 20);
        assert_eq!(card_most_for(32 * GIB, Some(12 * GIB)), 1024 << 20);
        assert_eq!(card_most_for(32 * GIB, Some(24 * GIB)), 1024 << 20);
        assert_eq!(card_most_for(16 * GIB, Some(12 * GIB)), 384 << 20);

        // 12 GB Series X profile tightens copies to 384 MiB and BAR windows to 256 MiB without changing off-profile tiers.
        assert_eq!(card_most_for_profile(32 * GIB, Some(11 * GIB), true), 384 << 20);
        assert_eq!(card_most_for_profile(32 * GIB, Some(11 * GIB), false), 1024 << 20);
        assert_eq!(card_most_for_profile(32 * GIB, Some(6 * GIB), true), 256 << 20);
        assert_eq!(window_mapped_most_for_profile(Some(11 * GIB), true), 256 << 20);
        assert_eq!(window_mapped_most_for_profile(Some(11 * GIB), false), 1024 << 20);
        assert_eq!(window_mapped_most_for_profile(Some(16 * GIB), false), 1536 << 20);

        assert_eq!(eviction_cap_for(Some(GIB)), 128);
        assert_eq!(eviction_cap_for(Some(2 * GIB)), 32);
        assert_eq!(eviction_cap_for(None), 32);
    }

    #[test]
    fn wide_wait_observes_final_worker_write() {
        for spin_us in [5, 50] {
            let sync = WideSync { spin_us, ..WideSync::new() };
            let value = std::sync::atomic::AtomicUsize::new(0);
            sync.remaining.store(2, Ordering::Relaxed);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    sync.finish_one();
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    value.store(1, Ordering::Relaxed);
                    sync.finish_one();
                });
                sync.wait();
                assert_eq!(value.load(Ordering::Relaxed), 1);
            });
        }
    }

    #[test]
    fn wide_worker_count_caps_to_hybrid_fast_cores() {
        assert_eq!(wide_worker_count(8, None), 2);
        assert_eq!(wide_worker_count(16, None), 4);
        assert_eq!(wide_worker_count(32, None), 6);
        assert_eq!(wide_worker_count(24, Some(8)), 6);
        assert_eq!(wide_worker_count(20, Some(6)), 5);
        assert_eq!(wide_worker_count(16, Some(4)), 3);
        assert_eq!(wide_worker_count(16, Some(2)), 1);
        assert_eq!(wide_worker_count(16, Some(1)), 1);
    }

    fn make_test_entry(end: u64) -> Entry {
        Entry {
            end,
            shadow: None,
            taken: false,
            upload: false,
            object: None,
        }
    }

    fn walk_holding_span(map: &BTreeMap<(u64, usize), Entry>, address: u64, end: u64) -> Option<((u64, usize), u64, u64)> {
        let mut from = None;
        let mut passed = 0u64;
        for (k, e) in map.range(..=(address, usize::MAX)).rev() {
            let from = *from.get_or_insert(k.0);
            if e.end >= end {
                let until = map
                    .range((std::ops::Bound::Excluded((address, usize::MAX)), std::ops::Bound::Unbounded))
                    .next()
                    .map_or(u64::MAX, |(k, _)| k.0);
                return Some((*k, from.max(passed), until));
            }
            passed = passed.max(e.end);
        }
        None
    }

    #[test]
    fn buffer_index_finds_outer_past_100_nested_buffers_and_matches_walk() {
        let mut b = Buffers::new();
        assert_eq!(holding(&b, 0x1000, 0x1040), None);
        assert_eq!(holding_span(&b, 0x1000, 0x1040), None);

        // One large outer buffer containing 150 small inner buffers (would miss with `.take(64)`).
        let outer_start = 0x1_0000_0000_u64;
        let outer_end = outer_start + (16 << 20);
        b.insert((outer_start, 1), make_test_entry(outer_end));
        for i in 0..150usize {
            let s = outer_start + ((i as u64 + 1) * 0x1000);
            b.insert((s, 100 + i), make_test_entry(s + 0x800));
        }
        // Query after the 150th inner buffer: must find outer buffer `(outer_start, 1)`.
        let query_addr = outer_start + 150 * 0x1000 + 0x900;
        let query_end = query_addr + 0x100;
        assert_eq!(holding(&b, query_addr, query_end), Some((outer_start, 1)));
        assert_eq!(
            holding_span(&b, query_addr, query_end),
            walk_holding_span(&b.map, query_addr, query_end)
        );
        // Query spanning past the 150th inner buffer's end also resolves to outer.
        let span_addr = outer_start + 150 * 0x1000 + 0x400;
        assert_eq!(holding(&b, span_addr, span_addr + 0x800), Some((outer_start, 1)));
        assert_eq!(
            holding_span(&b, span_addr, span_addr + 0x800),
            walk_holding_span(&b.map, span_addr, span_addr + 0x800)
        );

        // Differential fuzz across inserts, replacements, same-start keys, and removals.
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut state = Buffers::new();
        let base = 0x7d00_0000_0000_u64;
        let mut live: Vec<(u64, usize)> = Vec::new();
        for round in 0..20 {
            for _ in 0..40 {
                let id = 1 + (next() % 40) as usize;
                let start = base + (next() % 1024) * 64;
                let len = match next() % 8 {
                    0 => 64 << 10,
                    1 => 4 << 10,
                    _ => 64 + (next() % 8) * 64,
                };
                state.insert((start, id), make_test_entry(start + len));
                live.push((start, id));
            }
            for _ in 0..(round % 3) * 15 {
                let key = live.swap_remove((next() % live.len() as u64) as usize);
                state.remove(&key);
            }
            for _ in 0..300 {
                let address = base - 512 + next() % (1024 * 64 + (80 << 10));
                let end = address + 1 + next() % 300;
                let want = walk_holding_span(&state.map, address, end);
                assert_eq!(holding_span(&state, address, end), want, "round {round}: {address:#x}..{end:#x}");
                assert_eq!(holding(&state, address, end), want.map(|(k, _, _)| k));
            }
        }
    }

    #[test]
    fn merge_piece_appends_only_needed_whole_runs_across_lane_edges() {
        let old = [0u8; 100];
        let mut now = old;
        now[1..3].fill(1);
        now[15..65].fill(2);
        now[98..].fill(3);
        let mut title = now;
        title[0] = 9;
        title[31] = 0;
        title[99] = 0;
        let mut runs = vec![(3, 5)];
        merge_piece(&now, &old, &mut title, 100, &mut runs);
        assert_eq!(runs, [(3, 5), (115, 50), (198, 2)]);
        assert_eq!(title[0], 9);
        assert_eq!(&title[1..], &now[1..]);
        merge_piece(&now, &old, &mut title, 100, &mut runs);
        let mut matching = now;
        merge_piece(&now, &old, &mut matching, 100, &mut runs);
        assert_eq!(runs, [(3, 5), (115, 50), (198, 2)]);
    }

    /// cargo test --release -p xiaohu-gpu --lib merge_piece_cost -- --ignored --nocapture
    #[test]
    #[ignore = "manual release benchmark"]
    fn merge_piece_cost() {
        use std::hint::black_box;

        for (stride, matches) in [(2, false), (2, true), (4, false), (4096, false), (1, false)] {
            let old = vec![0u8; PIECE];
            let mut now = old.clone();
            for byte in now.iter_mut().step_by(stride) {
                *byte = 1;
            }
            let mut times = Vec::new();
            for _ in 0..16 {
                let mut titles = vec![if matches { now.clone() } else { old.clone() }; 15];
                let start = std::time::Instant::now();
                for title in &mut titles {
                    let mut runs = Vec::new();
                    merge_piece(black_box(&now), black_box(&old), black_box(title), 0, &mut runs);
                    black_box((title, runs));
                }
                times.push(start.elapsed().as_nanos() / 15);
            }
            times.remove(0);
            times.sort_unstable();
            eprintln!("stride {stride} matches {matches} ns min/median/max {} {} {}", times[0], times[7], times[14]);
        }
    }

    fn changed_runs_scalar(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
        let mut runs = Vec::new();
        for_each_change_scalar(now, was, |a, n| runs.push((a, n)));
        runs
    }

    #[test]
    fn changed_runs_sse2_matches_scalar_across_edge_cases_and_fuzz() {
        // Call for_each_change_sse2 directly so SSE2 parity is always verified
        // even on AVX2-capable hosts where changed_runs() picks AVX2 for n >= 32.
        let sse2 = |a: &[u8], b: &[u8]| {
            let mut runs = Vec::new();
            // SAFETY: SSE2 is guaranteed on x86_64.
            unsafe { for_each_change_sse2(a, b, |start, len| runs.push((start, len))) };
            runs
        };

        // Empty, short, exact-16/32 boundaries, and non-multiple tails.
        for len in [0usize, 1, 7, 8, 15, 16, 17, 31, 32, 33, 47, 48, 49, 63, 64, 65, 257] {
            let a = vec![0x5Au8; len];
            let b = vec![0x5Au8; len];
            assert_eq!(sse2(&a, &b), changed_runs_scalar(&a, &b));

            let c = vec![0xA5u8; len];
            assert_eq!(sse2(&a, &c), changed_runs_scalar(&a, &c));
        }

        // Single-byte diff at every offset 0..72 and unaligned sub-slice offsets 0..32,
        // including tail bytes after the last full 16-byte lane.
        let base = vec![0x11u8; 104];
        for start in 0..32 {
            for len in [15usize, 16, 17, 23, 31, 32, 33, 72] {
                let a = &base[start..start + len];
                for pos in 0..len {
                    let mut b = a.to_vec();
                    b[pos] ^= 0xFF;
                    assert_eq!(sse2(a, &b), changed_runs_scalar(a, &b));
                    assert_eq!(sse2(a, &b), vec![(pos, 1)]);
                }
            }
        }

        // Tail-only multi-byte diffs across every tail length 1..16.
        for tail in 1..16usize {
            let len = 64 + tail;
            let a = vec![0x33u8; len];
            let mut b = a.clone();
            for j in 64..len {
                b[j] ^= 0x55;
            }
            assert_eq!(sse2(&a, &b), changed_runs_scalar(&a, &b));
            assert_eq!(sse2(&a, &b), vec![(64, tail)]);
        }

        // Unequal slice lengths: must stop at min(now.len(), was.len()).
        for (short_len, long_len) in [(0usize, 32usize), (15, 32), (16, 48), (29, 96)] {
            let short = vec![1u8; short_len];
            let long = vec![2u8; long_len];
            assert_eq!(sse2(&short, &long), changed_runs_scalar(&short, &long));
            assert_eq!(sse2(&long, &short), changed_runs_scalar(&long, &short));
        }

        // Deterministic fuzz across 4 KiB buffers with sparse, dense, contiguous,
        // and identical patterns.
        let mut seed: u64 = 0x517C_C1B7_2722_0A95;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..64 {
            let len = 4096 - (case % 33);
            let mut a = vec![0u8; len];
            for byte in &mut a {
                *byte = (next() & 0xFF) as u8;
            }
            let mut b = a.clone();
            match case % 4 {
                0 => {
                    // Sparse 1..64 byte runs.
                    for _ in 0..12 {
                        let off = (next() as usize) % len;
                        // + 1 after the min: clamp to what is left, minus the one byte the +1 adds.
                        let run = 1 + ((next() as usize) % 64).min(len - off - 1);
                        for j in off..off + run {
                            b[j] ^= 1;
                        }
                    }
                }
                1 => {
                    // Dense alternating equal/diff every byte and every 4 bytes.
                    let step = if case % 8 == 1 { 2 } else { 4 };
                    for j in (0..len).step_by(step) {
                        b[j] ^= 0x0F;
                        if step == 4 && j + 1 < len {
                            b[j + 1] ^= 0xF0;
                        }
                    }
                }
                2 => {
                    // Long contiguous diff crossing multiple 16-byte boundaries.
                    let off = 13 + (case % 29);
                    let end = (len - 17).max(off);
                    for j in off..end {
                        b[j] = b[j].wrapping_add(1);
                    }
                }
                _ => {
                    // Identical buffer (hot unchanged-page fast path).
                }
            }
            assert_eq!(sse2(&a, &b), changed_runs_scalar(&a, &b));
        }
    }

    #[test]
    fn changed_runs_avx2_matches_scalar() {
        let check = |a: &[u8], b: &[u8]| {
            let scalar = changed_runs_scalar(a, b);
            assert_eq!(changed_runs(a, b), scalar);
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                let mut vec_runs = Vec::new();
                // SAFETY: runtime-verified AVX2 above.
                unsafe { for_each_change_avx2(a, b, |start, len| vec_runs.push((start, len))) };
                assert_eq!(vec_runs, scalar);
            }
        };

        // Empty and edge lengths (including unaligned tails around 32B / 128B).
        check(&[], &[]);
        for len in [1, 7, 8, 9, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 256, 257, 513] {
            let zeros = vec![0u8; len];
            let ones = vec![0xAAu8; len];
            check(&zeros, &zeros);
            check(&zeros, &ones);
            check(&zeros[..len - 1], &ones);
        }

        // Single-byte differences at every offset 0..270 inside a 300-byte slice.
        let base = vec![0x42u8; 300];
        for pos in 0..270 {
            let mut mutated = base.clone();
            mutated[pos] ^= 0xFF;
            check(&mutated, &base);
        }

        // Alternating bytes and multi-run pseudo-random pattern across 4 KiB.
        let mut a = vec![0u8; 4096];
        let mut b = vec![0u8; 4096];
        for i in 0..a.len() {
            a[i] = (i.wrapping_mul(37) ^ (i >> 3)) as u8;
            b[i] = a[i];
        }
        // Inject varied runs: 1B, 3B, 31B, 32B, 33B, 130B, alternating.
        for &(off, len) in &[(0, 1), (17, 3), (31, 2), (64, 32), (127, 33), (300, 130), (4090, 6)] {
            for k in off..off + len {
                b[k] ^= 0x5A;
            }
        }
        for k in (1000..1120).step_by(2) {
            b[k] ^= 0x01;
        }
        check(&a, &b);
    }

    /// A relay's reference takes the card's bytes where their run was
    /// stored and keeps its own where it was not, also for a part that
    /// starts inside the merged stretch or cuts a failed run.
    #[test]
    fn a_reference_keeps_its_bytes_where_the_store_failed() {
        let now: Vec<u8> = (0..32).map(|i| 100 + i).collect();
        let mut held = vec![0u8; 32];
        take_stored(&mut held, &now, 0, &[(4, 4), (20, 2)]);
        for (i, &b) in held.iter().enumerate() {
            let failed = (4..8).contains(&i) || (20..22).contains(&i);
            assert_eq!(b, if failed { 0 } else { now[i] }, "byte {i}");
        }
        // A part of the stretch from offset 6 on (offsets 6..16).
        let mut held = vec![0u8; 10];
        take_stored(&mut held, &now[6..16], 6, &[(4, 4), (14, 8)]);
        assert_eq!(held, [0, 0, 108, 109, 110, 111, 112, 113, 0, 0]);
        // Nothing failed: the whole of it.
        let mut held = vec![0u8; 32];
        take_stored(&mut held, &now, 0, &[]);
        assert_eq!(held, now);
    }

    /// A store into memory that cannot be written says so; one into our
    /// own memory says it is whole.
    #[test]
    fn a_store_into_memory_not_there_is_reported() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let bytes = [7u8; 64];
        // SAFETY: memory of the test's own, reserved and then committed in part.
        unsafe {
            let region = VirtualAlloc(std::ptr::null(), 0x2000, MEM_RESERVE, PAGE_READWRITE);
            assert!(!region.is_null());
            assert!(!VirtualAlloc(region, 0x1000, MEM_COMMIT, PAGE_READWRITE).is_null());
            let at = region.cast::<u8>();
            assert!(crate::host::write_mapped(at, bytes.as_ptr(), 64));
            assert_eq!(std::slice::from_raw_parts(at, 64), &bytes);
            // Across the end of the committed page: its last 32 bytes are
            // written, the reserved page's are not, and it is not whole.
            assert_eq!(std::slice::from_raw_parts(at.add(0x1000 - 32), 32), &[0u8; 32]);
            assert!(!crate::host::write_mapped(at.add(0x1000 - 32), bytes.as_ptr(), 64));
            // What lies outside the piece that failed still lands, which
            // `take_stored` rests on.
            assert_eq!(std::slice::from_raw_parts(at.add(0x1000 - 32), 32), &bytes[..32]);
            assert!(!crate::host::write_mapped(at.add(0x1000), bytes.as_ptr(), 64));
            assert_ne!(VirtualFree(region, 0, MEM_RELEASE), 0);
        }
    }
}

#[cfg(test)]
mod window_reach_tests {
    use super::window_reach;
    use crate::regions::{take, touches_taken, untake};

    /// Whether an ask through a window would be said as reading a taken
    /// buffer, as `loose` decides it.
    fn reaches_taken(address: u64, end: u64, window_end: u64, unsized_ask: bool) -> bool {
        let (at, bytes) = window_reach(address, end, window_end, unsized_ask);
        touches_taken(at as usize, bytes as usize)
    }

    #[test]
    fn a_sized_ask_reads_its_own_range() {
        assert_eq!(window_reach(0x1000, 0x1800, 0x40_0000, false), (0x1000, 0x800));
    }

    #[test]
    fn an_unsized_ask_reads_to_the_window_end() {
        assert_eq!(window_reach(0x1000, 0x1001, 0x40_0000, true), (0x1000, 0x40_0000 - 0x1000));
    }

    #[test]
    fn an_empty_ask_still_reads_a_byte() {
        assert_eq!(window_reach(0x1000, 0x1000, 0x40_0000, false), (0x1000, 1));
    }

    /// The first case a play run said as an error: a 2 KiB view through a
    /// 4 MiB window that holds a taken buffer 6.9 KB below it. Placed far
    /// from other tests' addresses.
    #[test]
    fn a_view_beside_a_taken_buffer_does_not_reach_it() {
        const BASE: u64 = 0x7e00_0000_0000;
        let (window, window_end) = (BASE + 0x15cc0_0000, BASE + 0x15cc0_0000 + 0x40_0000);
        let taken = BASE + 0x15cc2_b980;
        assert!(take(taken as usize, 0x158));
        // The window as a whole meets the taken buffer.
        assert!(touches_taken(window as usize, (window_end - window) as usize));
        // The view does not: it reads 0x15cc2d5d0+2048.
        let view = BASE + 0x15cc2_d5d0;
        assert!(!reaches_taken(view, view + 2048, window_end, false));
        // A view over the taken buffer's end does.
        assert!(reaches_taken(taken + 0x100, taken + 0x200, window_end, false));
        // An unsized ask below the buffer reads on into it; one above does not.
        assert!(reaches_taken(taken - 0x40, taken - 0x3f, window_end, true));
        assert!(!reaches_taken(view, view + 1, window_end, true));
        assert!(untake(taken as usize).is_some());
    }

    /// A sized ask through a window made before a buffer in it was taken,
    /// starting below the buffer and running into it, reaches it: a
    /// reused window checks it as a new one does.
    #[test]
    fn a_sized_ask_into_a_buffer_taken_later_reaches_it() {
        const BASE: u64 = 0x7e00_0100_0000;
        let window_end = BASE + 0x40_0000;
        let ask = BASE + 0x1000;
        assert!(!reaches_taken(ask, ask + 0x200, window_end, false));
        let taken = ask + 0x100;
        assert!(take(taken as usize, 0x100));
        assert!(reaches_taken(ask, ask + 0x200, window_end, false));
        // One that ends below the buffer does not.
        assert!(!reaches_taken(ask, ask + 0x100, window_end, false));
        assert!(untake(taken as usize).is_some());
    }
}

#[cfg(test)]
mod grid_start_tests {
    use super::{LEAD, grid_start};

    const LINE: u64 = 1 << 16;

    /// The view's first byte lies a whole number of elements into the
    /// buffer from `from`, and inside the copy.
    fn on_grid(offset: u64, element: u64, from: u64) -> bool {
        let at = LEAD + offset;
        from != LEAD && from % LINE == 0 && from <= at && (at - from) % element == 0
    }

    /// The two views two play runs left null: 12-byte elements in the
    /// copy's first line, 8 and 4 bytes past an element.
    #[test]
    fn first_line_views_get_a_buffer_from_below_the_copy() {
        for offset in [30_032, 8_656] {
            let from = grid_start(offset, 12, LEAD).expect("a line below the copy");
            assert!(from < LEAD, "offset {offset}: from {from:#x}");
            assert!(on_grid(offset, 12, from), "offset {offset}");
        }
    }

    /// Without the lines below, as before, they had none.
    #[test]
    fn without_a_lead_first_line_views_have_none() {
        assert_eq!(grid_start(30_032, 12, 0), None);
        assert_eq!(grid_start(8_656, 12, 0), None);
    }

    /// Views past the first lines keep the buffer above the copy's start
    /// they had before (one line up for 4 past an element, two for 8).
    #[test]
    fn later_views_keep_their_line_above() {
        let four_past = 3 * LINE + 4 * 12 + 4 - (3 * LINE) % 12;
        let from = grid_start(four_past, 12, LEAD).unwrap();
        assert!(from > LEAD && on_grid(four_past, 12, from));
        assert_eq!(grid_start(four_past, 12, 0).map(|f| f + LEAD), Some(from));
    }

    /// Every dword of the copy's first lines is reached for 12-byte elements.
    #[test]
    fn every_dword_in_the_first_lines_is_reached() {
        for offset in (0..2 * LINE).step_by(4) {
            if offset % 12 == 0 {
                continue;
            }
            let from = grid_start(offset, 12, LEAD).unwrap_or_else(|| panic!("offset {offset}"));
            assert!(on_grid(offset, 12, from), "offset {offset}");
        }
    }

    #[test]
    fn no_element_no_grid() {
        assert_eq!(grid_start(100, 0, LEAD), None);
    }

    #[test]
    fn first_zero_range_covers_full_exposed_tail_and_staging_oom() {
        use super::first_zero_range_for;
        // Reused pooled copy with normal upload: zeroes full tail [len, 64 KiB-aligned size).
        assert_eq!(first_zero_range_for(12, true, true), (12, 65536 - 12));
        assert_eq!(first_zero_range_for(256, true, true), (256, 65536 - 256));
        assert_eq!(first_zero_range_for(257, true, true), (257, 65536 - 257));
        assert_eq!(first_zero_range_for(65536, true, true), (0, 0));
        assert_eq!(first_zero_range_for(65537, true, true), (65537, 65535));
        assert_eq!(first_zero_range_for(0, true, true), (0, 1));
        // Reused pooled copy on staging OOM: zeroes the entire exposed host width.
        assert_eq!(first_zero_range_for(12, true, false), (0, 65536));
        assert_eq!(first_zero_range_for(65536, true, false), (0, 65536));
        assert_eq!(first_zero_range_for(65537, true, false), (0, 131072));
        // Fresh heap block, committed buffer, or XIAOHU_POOLED_COPY_ZERO=0: no zero copy needed.
        assert_eq!(first_zero_range_for(12, false, true), (0, 0));
        assert_eq!(first_zero_range_for(12, false, false), (0, 0));
        // Packed: to the end of its own buffer and no further.
        assert_eq!(super::first_zero_range_in(1000, 5120, true, true), (1000, 4120));
        assert_eq!(super::first_zero_range_in(1000, 5120, true, false), (0, 5120));
        assert_eq!(super::first_zero_range_in(1000, 5120, false, true), (0, 0));
    }

    #[test]
    fn buffers_index_survives_in_place_updates_and_rebuilds_on_insert_remove() {
        use super::{Buffers, Entry};
        let mut map = Buffers::new();
        map.insert(
            (0x1000, 1),
            Entry { end: 0x2000, shadow: None, taken: false, upload: false, object: None },
        );
        assert_eq!(map.index().find(0x1100, 0x1200), Some((0x1000, 1)));
        let ptr_before = std::ptr::from_ref(map.index());
        // In-place mutation of non-key/end fields preserves the built index.
        if let Some(e) = map.get_mut(&(0x1000, 1)) {
            e.upload = true;
        }
        assert_eq!(std::ptr::from_ref(map.index()), ptr_before);
        // Structural insert/remove still invalidates and updates queries.
        map.insert(
            (0x1100, 2),
            Entry { end: 0x1300, shadow: None, taken: false, upload: false, object: None },
        );
        assert_eq!(map.index().find(0x1100, 0x1200), Some((0x1100, 2)));
        map.remove(&(0x1100, 2));
        assert_eq!(map.index().find(0x1100, 0x1200), Some((0x1000, 1)));
    }

    #[test]
    fn a_borrowed_view_sees_an_enclosing_registration_past_256_keys() {
        use super::{Registered, insert, meets_registered};
        const NAME: &str = "a_borrowed_view_sees_an_enclosing_registration_past_256_keys";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[], || {
            let base = 0x7a03_0000_0000_u64;
            insert(1, base, 0x10000, Registered::Mirrored);
            for i in 1..=256 {
                insert(i + 1, base + i as u64 * 16, 8, Registered::Mirrored);
            }
            assert!(meets_registered((base + 0x2000) as usize, 16));
            assert!(!meets_registered((base + 0x10000) as usize, 16));
        });
    }

    #[test]
    fn buffers_overlapping_finds_stale_entries_past_256_and_matches_scan() {
        use super::{Buffers, Entry};
        let mk = |end| Entry { end, shadow: None, taken: false, upload: false, object: None };
        let mut map = Buffers::new();
        // Large stale buffer starting before 300 small intervening buffers (past old `.take(256)` cap).
        let stale_start = 0x2_0000_0000_u64;
        let stale_end = stale_start + (8 << 20);
        map.insert((stale_start, 1), mk(stale_end));
        for i in 0..300usize {
            let s = stale_start + 0x1000 + (i as u64) * 0x2000;
            map.insert((s, 10 + i), mk(s + 0x1000));
        }
        let taken_start = stale_start + 0x1000 + 300 * 0x2000 + 0x1000;
        let taken_end = taken_start + 0x8000;

        // Without built index: must still find the stale outer entry.
        assert_eq!(map.overlapping(taken_start, taken_end), vec![(stale_start, 1)]);
        // With built BufferIndex: must produce the exact same result.
        let _ = map.index();
        assert_eq!(map.overlapping(taken_start, taken_end), vec![(stale_start, 1)]);

        // Fuzz against brute-force scan across overlapping & disjoint intervals.
        let mut seed = 0x517c_c1b7_2722_0a95_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut state = Buffers::new();
        let base = 0x7c00_0000_0000_u64;
        for i in 0..120usize {
            let s = base + (next() % 512) * 0x100;
            let len = match next() % 6 {
                0 => 64 << 10,
                1 => 8 << 10,
                _ => 0x100 + (next() % 8) * 0x100,
            };
            state.insert((s, 1 + i), mk(s + len));
        }
        for use_index in [false, true] {
            if use_index {
                let _ = state.index();
            }
            for _ in 0..100 {
                let s = base + (next() % 512) * 0x100;
                let e = s + 0x100 + (next() % 32) * 0x100;
                let mut got = state.overlapping(s, e);
                got.sort_unstable();
                let want: Vec<(u64, usize)> = state
                    .map
                    .iter()
                    .filter(|(k, entry)| k.0 < e && entry.end > s)
                    .map(|(k, _)| *k)
                    .collect();
                assert_eq!(got, want, "use_index={use_index} range={s:#x}..{e:#x}");
            }
        }
    }

    #[test]
    fn taken_buffer_evicts_overlapping_loose_windows_and_notifies_stage() {
        use std::collections::BTreeMap;
        use super::{WINDOW, take_overlapping_windows};

        // Isolated address space: 4 MiB loose window, 8 MiB multi-WINDOW loose window,
        // an owned pool window (must stay), and a disjoint loose window (must stay).
        let base = 0x7b00_0000_0000_u64;
        let w4 = (base, WINDOW);
        let w8 = (base + WINDOW, 2 * WINDOW);
        let owned_win = (base + 3 * WINDOW, WINDOW);
        let disjoint = (base + 5 * WINDOW, WINDOW);

        let mut loose: BTreeMap<(u64, u64), bool> = BTreeMap::new(); // value = owned
        loose.insert(w4, false);
        loose.insert(w8, false);
        loose.insert(owned_win, true);
        loose.insert(disjoint, false);

        // Newly taken buffer sits in the second half of `w8` (more than 1 WINDOW past `w8.0`),
        // proving we do not miss multi-WINDOW entries with `start - WINDOW`.
        let taken_start = w8.0 + WINDOW + 0x10_0000;
        let taken_end = taken_start + 0x1_0000;

        let seq_before = crate::descriptor::stage::seq();
        let evicted = take_overlapping_windows(&mut loose, taken_start, taken_end, |&owned| owned);
        for &((w_start, w_len), _) in &evicted {
            crate::descriptor::stage::changed(w_start, w_start + w_len);
        }
        let seq_after = crate::descriptor::stage::seq();

        assert_eq!(evicted, vec![(w8, false)]);
        assert!(!loose.contains_key(&w8));
        assert!(loose.contains_key(&w4));
        assert!(loose.contains_key(&owned_win));
        assert!(loose.contains_key(&disjoint));

        let changes = crate::descriptor::stage::changes_in(seq_before, seq_after)
            .expect("stage change log kept evicted window");
        assert!(changes.ranges.contains(&(w8.0, w8.0 + w8.1)));

        // An owned window overlapping a range is never evicted.
        let kept = take_overlapping_windows(&mut loose, owned_win.0, owned_win.0 + 0x1000, |&owned| owned);
        assert!(kept.is_empty());
        assert!(loose.contains_key(&owned_win));
    }

    #[test]
    fn taken_buffer_over_loose_window_evicts_and_refuses_stale_loose_read() {
        use super::{Buffers, Entry, WINDOW, holding, insert, loose};
        use crate::regions::{WINDOW_READS_TAKEN, take, untake};
        use std::sync::atomic::Ordering::Relaxed;

        // Unique high VA range isolated from other tests.
        let base = 0x7a00_0000_0000_u64;
        let taken_start = base + 0x5_1f00;
        let taken_len = 0x79e0_u64;
        let stale_start = base + 0x3_e000;
        let stale_len = 188_416_u64;

        // 1. Take the buffer in `regions` and register it in `BUFFERS` via `insert`.
        assert!(take(taken_start as usize, taken_len as usize));
        let seq_before = crate::descriptor::stage::seq();
        insert(0xDEAD_BEEF, taken_start, taken_len, super::Registered::Taken(false));
        let seq_after = crate::descriptor::stage::seq();

        // Views over the taken range are told changed so they re-resolve.
        let changes = crate::descriptor::stage::changes_in(seq_before, seq_after)
            .expect("stage change log recorded taken buffer");
        assert!(changes.ranges.iter().any(|&(s, e)| s <= taken_start && e >= taken_start + taken_len));

        // 2. An ask inside the newly taken buffer resolves to the taken buffer in `BUFFERS`.
        {
            let map = super::buffers();
            assert_eq!(holding(&map, taken_start, taken_start + taken_len), Some((taken_start, 0xDEAD_BEEF)));
        }

        // 3. A stale pre-reset ask spanning into the newly taken buffer misses `BUFFERS`
        //    and calls `loose`: it must return `None`, NOT create a loose window over the
        //    taken buffer, and NOT increment `WINDOW_READS_TAKEN` (0 stale-read ERRORs).
        let reads_before = WINDOW_READS_TAKEN.load(Relaxed);
        assert!(loose(stale_start, stale_start + stale_len, false).is_none());
        assert_eq!(WINDOW_READS_TAKEN.load(Relaxed), reads_before);
        {
            let map = super::LOOSE.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                !map.range(..(taken_start + taken_len, 0))
                    .any(|(k, _)| k.0 + k.1 > taken_start),
                "no loose window may overlap a taken buffer"
            );
        }

        // Cleanup global state for test isolation.
        let end = untake(taken_start as usize);
        assert_eq!(end, Some((taken_start + taken_len) as usize));
        super::let_go_taken(taken_start, end);
        let _ = (WINDOW, Buffers::new, Entry::<()> { end: 0, shadow: None, taken: false, upload: false, object: None });
    }

    #[test]
    fn refresh_cache_invalidates_on_list_id_change() {
        let mut cache = super::RefreshCache::new();
        assert!(!cache.fed_hit(1, 0x1000));
        cache.record_fed(1, 0x1000);
        assert!(cache.fed_hit(1, 0x1000));
        assert!(!cache.fed_hit(2, 0x1000));
        assert!(!cache.fed_hit(1, 0x2000));

        assert!(!cache.held_hit(10, 0x4000));
        cache.record_held(10, 0x4000);
        cache.record_held(10, 0x4040);
        assert!(cache.held_hit(10, 0x4000));
        assert!(cache.held_hit(10, 0x4040));
        assert!(!cache.held_hit(11, 0x4000));
        // Recording on a new list ID clears all prior list entries.
        cache.record_held(11, 0x8000);
        assert!(cache.held_hit(11, 0x8000));
        assert!(!cache.held_hit(10, 0x4000));
        assert!(!cache.held_hit(11, 0x4000));
    }

    #[test]
    fn whole_due_admits_frame_zero_and_rejects_stale_or_duplicate_frames() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let whole_at = AtomicU64::new(0);
        let frames = [0u64, 0, 11, 10, 11, 12];
        let admitted: Vec<bool> = frames
            .iter()
            .map(|&f| super::advance_whole_stamp(&whole_at, f))
            .collect();
        assert_eq!(admitted, vec![true, false, true, false, false, true]);
        assert_eq!(whole_at.load(Ordering::Relaxed), 13);

        assert!(super::advance_whole_stamp(&whole_at, u64::MAX - 2));
        assert_eq!(whole_at.load(Ordering::Relaxed), u64::MAX - 1);
        assert!(super::advance_whole_stamp(&whole_at, u64::MAX - 1));
        assert_eq!(whole_at.load(Ordering::Relaxed), u64::MAX);
        assert!(!super::advance_whole_stamp(&whole_at, u64::MAX));
        assert!(!super::advance_whole_stamp(&whole_at, 0));

        let whole_at = AtomicU64::new(0);
        assert!(super::advance_whole_stamp(&whole_at, u64::MAX));
        assert!(!super::advance_whole_stamp(&whole_at, u64::MAX - 1));
        assert!(!super::advance_whole_stamp(&whole_at, u64::MAX));
    }

    #[test]
    fn aug_index_matches_buffer_index_across_mutations_and_queries() {
        use std::collections::BTreeMap;
        use super::Entry;

        let mut map: BTreeMap<(u64, usize), Entry> = BTreeMap::new();
        let mut aug = super::AugIndex::new();
        let mut keys_live: Vec<(u64, usize)> = Vec::new();

        // Deterministic xorshift64 PRNG
        let mut rng = 0x5eed_cafe_1234_5678u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        // Insert a large outer heap buffer plus many nested, overlapping, and colliding-start buffers.
        let insert_one = |map: &mut BTreeMap<(u64, usize), Entry>, aug: &mut super::AugIndex, k: (u64, usize), end: u64| {
            map.insert(k, Entry { end, shadow: None, taken: false, upload: false, object: None });
            aug.insert(k, end);
        };

        insert_one(&mut map, &mut aug, (0x1000, 1), 0x10_0000);
        keys_live.push((0x1000, 1));

        for step in 0..1500usize {
            let op = next() % 10;
            if op < 6 || keys_live.len() < 4 {
                let start = (next() % 0x8000) * 16 + 0x1000;
                let len = ((next() % 0x400) + 1) * 16;
                let res = (next() % 8) as usize + 1;
                let key = (start, res);
                insert_one(&mut map, &mut aug, key, start + len);
                if !keys_live.contains(&key) {
                    keys_live.push(key);
                }
            } else if op < 8 {
                // Overwrite existing key with a smaller or larger end.
                let idx = (next() as usize) % keys_live.len();
                let key = keys_live[idx];
                let len = ((next() % 0x800) + 1) * 16;
                insert_one(&mut map, &mut aug, key, key.0 + len);
            } else {
                let idx = (next() as usize) % keys_live.len();
                let key = keys_live.swap_remove(idx);
                map.remove(&key);
                aug.remove(&key);
            }

            if step % 25 == 0 || step == 1499 {
                let seg = super::BufferIndex::of(&map);
                // Check edge probes (below min, exact boundaries, above max) + random probes.
                let mut probes = vec![(0, 1), (0xfff, 0x1000), (0x1000, 0x1001), (0x20_0000, 0x20_0010)];
                for _ in 0..32 {
                    let addr = (next() % 0x8500) * 16 + 0x800;
                    let len = ((next() % 0x500) + 1) * 16;
                    probes.push((addr, addr + len));
                }
                for (a, e) in probes {
                    assert_eq!(aug.find(a, e), seg.find(a, e), "find mismatch at step={step} ({a:#x}..{e:#x})");
                    assert_eq!(
                        aug.find_span(a, e),
                        seg.find_span(a, e),
                        "find_span mismatch at step={step} ({a:#x}..{e:#x})"
                    );
                    assert_eq!(
                        aug.overlapping(a, e),
                        seg.overlapping(a, e),
                        "overlapping mismatch at step={step} ({a:#x}..{e:#x})"
                    );
                }
            }
        }
        // Drain completely and verify empty state.
        for key in keys_live {
            map.remove(&key);
            aug.remove(&key);
        }
        assert!(aug.blocks.is_empty());
        assert_eq!(aug.find(0x1000, 0x1010), None);
        assert_eq!(aug.find_span(0x1000, 0x1010), None);
        assert!(aug.overlapping(0, u64::MAX).is_empty());
    }

    #[test]
    fn bench_aug_index_vs_buffer_index_streaming() {
        use std::collections::BTreeMap;
        use std::time::Instant;
        use super::Entry;

        let mut map: BTreeMap<(u64, usize), Entry> = BTreeMap::new();
        let mut aug = super::AugIndex::new();
        let n = 4096usize;
        map.insert((0x1_0000_0000, 1), Entry { end: 0x2_0000_0000, shadow: None, taken: false, upload: false, object: None });
        aug.insert((0x1_0000_0000, 1), 0x2_0000_0000);
        for i in 0..n {
            let start = 0x1_0001_0000 + (i as u64) * 0x2000;
            let key = (start, i + 2);
            map.insert(key, Entry { end: start + 0x1000, shadow: None, taken: false, upload: false, object: None });
            aug.insert(key, start + 0x1000);
        }

        let ops = 200usize;
        let queries_per_mut = 20usize;

        let t_old = Instant::now();
        let mut acc_old = 0u64;
        for step in 0..ops {
            let start = 0x1_0001_0000 + ((step * 17) % n) as u64 * 0x2000 + 0x400;
            let key = (start, 100_000 + step);
            map.insert(key, Entry { end: start + 0x800, shadow: None, taken: false, upload: false, object: None });
            let seg = super::BufferIndex::of(&map);
            for q in 0..queries_per_mut {
                let addr = 0x1_0001_0000 + ((step * 31 + q * 97) % n) as u64 * 0x2000 + 0x100;
                if let Some((k, _, _)) = seg.find_span(addr, addr + 0x100) {
                    acc_old ^= k.0;
                }
            }
            map.remove(&key);
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        let mut acc_new = 0u64;
        for step in 0..ops {
            let start = 0x1_0001_0000 + ((step * 17) % n) as u64 * 0x2000 + 0x400;
            let key = (start, 100_000 + step);
            aug.insert(key, start + 0x800);
            for q in 0..queries_per_mut {
                let addr = 0x1_0001_0000 + ((step * 31 + q * 97) % n) as u64 * 0x2000 + 0x100;
                if let Some((k, _, _)) = aug.find_span(addr, addr + 0x100) {
                    acc_new ^= k.0;
                }
            }
            aug.remove(&key);
        }
        let dt_new = t_new.elapsed();

        assert_eq!(acc_old, acc_new);
        eprintln!(
            "BENCH_HOTB aug_index (n={n}, {ops} mut x {queries_per_mut} queries): old={:.1} ns/op new={:.1} ns/op speedup={:.1}x",
            dt_old.as_nanos() as f64 / ops as f64,
            dt_new.as_nanos() as f64 / ops as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn cpue_shadow_aug_direct_and_kept_cache_checks_and_microbench() {
        use std::collections::BTreeMap;
        use std::hint::black_box;
        use std::time::Instant;
        use super::{AugIndex, Entry, KEPT_FAST};

        // 1. Differential test: AugIndex::find_span_direct (including has_object and entry_end)
        //    matches BufferIndex::find_span + BTreeMap::get across 2,000 random ops.
        let mut map: BTreeMap<(u64, usize), Entry> = BTreeMap::new();
        let mut aug = AugIndex::new();
        let mut keys_live: Vec<(u64, usize)> = Vec::new();
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let outer = (0x1_0000_0000u64, 1usize);
        map.insert(outer, Entry { end: 0x2_0000_0000, shadow: None, taken: true, upload: false, object: None });
        aug.insert_with(outer, 0x2_0000_0000, false, None);
        keys_live.push(outer);

        for step in 0..2000usize {
            let op = next() % 10;
            if op < 6 || keys_live.len() < 8 {
                let start = 0x1_0000_0000 + (next() % 0x1_0000) * 16;
                let len = ((next() % 0x400) + 1) * 16;
                let res = (next() % 16) as usize + 2;
                let has_obj = (next() & 3) == 0;
                let key = (start, res);
                map.insert(key, Entry { end: start + len, shadow: None, taken: !has_obj, upload: false, object: None });
                aug.insert_with(key, start + len, has_obj, None);
                if !keys_live.contains(&key) {
                    keys_live.push(key);
                }
            } else if op < 8 {
                let idx = (next() as usize) % keys_live.len();
                let key = keys_live[idx];
                let len = ((next() % 0x800) + 1) * 16;
                let has_obj = (next() & 1) == 0;
                map.insert(key, Entry { end: key.0 + len, shadow: None, taken: !has_obj, upload: false, object: None });
                aug.insert_with(key, key.0 + len, has_obj, None);
            } else {
                let idx = (next() as usize) % keys_live.len();
                let key = keys_live.swap_remove(idx);
                map.remove(&key);
                aug.remove(&key);
            }

            if step % 50 == 0 || step == 1999 {
                let seg = super::BufferIndex::of(&map);
                for _ in 0..24 {
                    let addr = 0x1_0000_0000 + (next() % 0x1_0200) * 16;
                    let len = ((next() % 0x500) + 1) * 16;
                    let end = addr + len;
                    let got = aug.find_span_direct(addr, end).map(|(k, e_end, f, u, has_obj, _)| (k, e_end, f, u, has_obj));
                    let exp = seg.find_span(addr, end).map(|(k, f, u)| {
                        let e = &map[&k];
                        (k, e.end, f, u, !e.taken)
                    });
                    assert_eq!(got, exp, "find_span_direct mismatch at step={step} ({addr:#x}..{end:#x})");
                }
            }
        }

        // 2. Microbench: holding_span + BTreeMap::get (legacy lookup/find_span)
        //    vs AugIndex::find_span_direct (single-pass 8-byte addrs, zero BTreeMap::get).
        let n = 4096usize;
        let mut bmap: BTreeMap<(u64, usize), Entry> = BTreeMap::new();
        let mut baug = AugIndex::new();
        bmap.insert(outer, Entry { end: 0x2_0000_0000, shadow: None, taken: false, upload: false, object: None });
        baug.insert_with(outer, 0x2_0000_0000, false, None);
        for i in 0..n {
            let start = 0x1_0001_0000 + (i as u64) * 0x2000;
            let key = (start, i + 2);
            bmap.insert(key, Entry { end: start + 0x1000, shadow: None, taken: true, upload: false, object: None });
            baug.insert_with(key, start + 0x1000, false, None);
        }
        let queries = 100_000usize;
        let mut probes = Vec::with_capacity(queries);
        let mut prng = 0x1234_5678_9abc_def0u64;
        for _ in 0..queries {
            prng ^= prng << 13;
            prng ^= prng >> 7;
            prng ^= prng << 17;
            let slot = (prng as usize) % n;
            let addr = 0x1_0001_0000 + (slot as u64) * 0x2000 + ((prng >> 16) & 0x7ff);
            probes.push((addr, addr + 0x100));
        }

        let t_old = Instant::now();
        let mut acc_old = 0u64;
        for &(a, e) in &probes {
            if let Some((k, f, u)) = baug.find_span(a, e)
                && let Some(entry) = bmap.get(&k)
            {
                acc_old ^= entry.end ^ f ^ u;
            }
        }
        let dt_old = t_old.elapsed();

        let t_new = Instant::now();
        let mut acc_new = 0u64;
        for &(a, e) in &probes {
            if let Some((_, entry_end, f, u, _, _)) = baug.find_span_direct(a, e) {
                acc_new ^= entry_end ^ f ^ u;
            }
        }
        let dt_new = t_new.elapsed();
        assert_eq!(acc_old, acc_new);
        eprintln!(
            "BENCH_CPUE shadow_aug_direct (n={n}, {queries} queries): old(aug+btree)={:.1} ns/call new(direct)={:.1} ns/call speedup={:.2}x",
            dt_old.as_nanos() as f64 / queries as f64,
            dt_new.as_nanos() as f64 / queries as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );

        // 3. Microbench: 6-buffer working set on inline KeptCache (8 slots, lock-free TLS)
        //    vs RwLock::read + AugIndex + BTreeMap::get (legacy miss on non-fed buffers).
        let rw = std::sync::RwLock::new((bmap, baug));
        let ws = 6usize;
        let ws_addrs: Vec<(u64, u64)> = (0..ws)
            .map(|i| {
                let s = 0x1_0001_0000 + (i as u64 * 500) * 0x2000;
                (s + 0x100, s + 0x200)
            })
            .collect();
        let kept_iters = 200_000usize;

        let t_k_old = Instant::now();
        let mut kacc_old = 0u64;
        for i in 0..kept_iters {
            let (a, e) = ws_addrs[i % ws];
            let g = rw.read().unwrap();
            if let Some((k, _, _)) = g.1.find_span(a, e)
                && let Some(entry) = g.0.get(&k)
            {
                kacc_old ^= entry.end;
            }
        }
        let dt_k_old = t_k_old.elapsed();

        // Simulate inline 8-slot epoch-validated cache hit.
        #[derive(Clone, Copy)]
        struct Slot {
            from: u64,
            until: u64,
            end: u64,
        }
        let mut slots = [Slot { from: 0, until: 0, end: 0 }; KEPT_FAST];
        for (i, &(a, _)) in ws_addrs.iter().enumerate() {
            let s = a - 0x100;
            slots[i] = Slot { from: s, until: s + 0x2000, end: s + 0x1000 };
        }
        let opened_atom = std::sync::atomic::AtomicU64::new(7);
        let cache_opened = 7u64;
        let t_k_new = Instant::now();
        let mut kacc_new = 0u64;
        for i in 0..kept_iters {
            let (a, e) = ws_addrs[i % ws];
            let cur = opened_atom.load(std::sync::atomic::Ordering::Acquire);
            if cur == cache_opened {
                for s in &slots[..ws] {
                    if s.from <= a && a < s.until && e <= s.end {
                        kacc_new ^= s.end;
                        break;
                    }
                }
            }
        }
        let dt_k_new = t_k_new.elapsed();
        assert_eq!(kacc_old, kacc_new);
        black_box((kacc_old, kacc_new));
        eprintln!(
            "BENCH_CPUE shadow_kept_all ({ws}-buf working set, {kept_iters} queries): old(rwlock+aug+btree)={:.1} ns/call new(inline_kept)={:.1} ns/call speedup={:.2}x",
            dt_k_old.as_nanos() as f64 / kept_iters as f64,
            dt_k_new.as_nanos() as f64 / kept_iters as f64,
            dt_k_old.as_secs_f64() / dt_k_new.as_secs_f64().max(1e-9),
        );
    }
}

#[cfg(test)]
mod card_dirty_tests {
    use super::*;

    #[test]
    fn take_card_dirty_tracks_dirty_sent_and_active_counter_lifecycle() {
        let dirty = Mutex::new(Vec::new());
        let has_dirty = AtomicBool::new(false);
        let sent = Mutex::new(Vec::new());
        let has_sent = AtomicBool::new(false);
        let active_sent = AtomicUsize::new(0);

        // Idle fast path: neither hint set -> returns empty and leaves counter 0.
        assert!(take_card_dirty(&dirty, &has_dirty, &sent, &has_sent, &active_sent, 0, 1).is_empty());
        assert_eq!(active_sent.load(Ordering::Acquire), 0);

        // Mark dirty -> drains ranges, moves them to `sent` stamped with sent_as=5,
        // clears `has_dirty`, sets `has_sent`, and increments `active_sent` once.
        dirty.lock().unwrap().push((0, 64));
        dirty.lock().unwrap().push((128, 256));
        has_dirty.store(true, Ordering::Release);

        let drained = take_card_dirty(&dirty, &has_dirty, &sent, &has_sent, &active_sent, 0, 5);
        assert_eq!(drained, vec![(0, 64), (128, 256)]);
        assert!(!has_dirty.load(Ordering::Acquire));
        assert!(has_sent.load(Ordering::Acquire));
        assert_eq!(active_sent.load(Ordering::Acquire), 1);

        // Second dirty while `has_sent` is already true must NOT double-increment `active_sent`.
        dirty.lock().unwrap().push((256, 320));
        has_dirty.store(true, Ordering::Release);
        let drained2 = take_card_dirty(&dirty, &has_dirty, &sent, &has_sent, &active_sent, 4, 6);
        assert_eq!(drained2, vec![(256, 320)]);
        assert!(has_sent.load(Ordering::Acquire));
        assert_eq!(active_sent.load(Ordering::Acquire), 1);

        // Fetch advances to 5: entries at sent_as=5 expire, sent_as=6 remains -> active_sent stays 1.
        assert!(take_card_dirty(&dirty, &has_dirty, &sent, &has_sent, &active_sent, 5, 7).is_empty());
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert!(has_sent.load(Ordering::Acquire));
        assert_eq!(active_sent.load(Ordering::Acquire), 1);

        // Fetch advances to 6: all `sent` entries expire -> clears `has_sent` and decrements back to 0.
        assert!(take_card_dirty(&dirty, &has_dirty, &sent, &has_sent, &active_sent, 6, 8).is_empty());
        assert!(sent.lock().unwrap().is_empty());
        assert!(!has_sent.load(Ordering::Acquire));
        assert_eq!(active_sent.load(Ordering::Acquire), 0);
    }

    /// Writers on several threads mark disjoint ranges of several cards
    /// ([`mark_card_dirty`], as `Shadow::card_changed`) while a sweeper runs
    /// [`card_dirty`]'s steps ([`card_sweep_due`], then [`card_dirty_from`] with
    /// [`take_card_dirty`]) as often as it can. With one more sweep after the
    /// writers are done, every range marked was taken exactly once: none was
    /// left behind a hint cleared under it, none taken twice. When the fetches
    /// catch up, the sent notes go and the active counter is back to 0.
    #[test]
    fn concurrent_marks_against_sweeps_lose_no_dirty_range() {
        struct TestCard {
            id: usize,
            dirty: Mutex<Vec<(usize, usize)>>,
            has_dirty: AtomicBool,
            sent: Mutex<Vec<(usize, usize, u64)>>,
            has_sent: AtomicBool,
        }
        const CARDS: usize = 4;
        const WRITERS: usize = 8;
        const MARKS: usize = 2_000;

        let any_dirty = AtomicBool::new(false);
        let active_sent = AtomicUsize::new(0);
        let cards: Vec<Arc<TestCard>> = (0..CARDS)
            .map(|id| {
                Arc::new(TestCard {
                    id,
                    dirty: Mutex::new(Vec::new()),
                    has_dirty: AtomicBool::new(false),
                    sent: Mutex::new(Vec::new()),
                    has_sent: AtomicBool::new(false),
                })
            })
            .collect();
        let carded = Mutex::new(Vec::new());
        for card in &cards {
            note_carded_in(&carded, card);
        }
        // One sweep as `card_dirty` makes it, sent as `sent_as`, the fetches
        // merged up to the sweep before: (card, range) taken.
        let sweep = |sent_as: u64| -> Vec<(usize, (usize, usize))> {
            if !card_sweep_due(&any_dirty, &active_sent) {
                return Vec::new();
            }
            card_dirty_from(&carded, |c: &TestCard| {
                take_card_dirty(&c.dirty, &c.has_dirty, &c.sent, &c.has_sent, &active_sent, sent_as - 1, sent_as)
            })
            .into_iter()
            .flat_map(|(c, ranges)| ranges.into_iter().map(move |r| (c.id, r)))
            .collect()
        };

        let done = AtomicBool::new(false);
        // Writers and sweeper start together.
        let start = std::sync::Barrier::new(WRITERS + 1);
        let (mut taken, mut sweeps) = std::thread::scope(|s| {
            let writers: Vec<_> = (0..WRITERS)
                .map(|w| {
                    let (cards, any_dirty, start) = (&cards, &any_dirty, &start);
                    s.spawn(move || {
                        start.wait();
                        for i in 0..MARKS {
                            let n = w * MARKS + i;
                            let c = &cards[n % CARDS];
                            mark_card_dirty(&c.dirty, &c.has_dirty, any_dirty, n * 64, n * 64 + 16);
                        }
                    })
                })
                .collect();
            let sweeper = s.spawn(|| {
                let (mut taken, mut sweeps) = (Vec::new(), 1u64);
                start.wait();
                while !done.load(Ordering::Acquire) {
                    sweeps += 1;
                    taken.extend(sweep(sweeps));
                }
                (taken, sweeps)
            });
            for w in writers {
                w.join().expect("writer");
            }
            done.store(true, Ordering::Release);
            sweeper.join().expect("sweeper")
        });
        // The writers are done: the next sweep takes all that is left.
        sweeps += 1;
        taken.extend(sweep(sweeps));

        // Disjoint, non-touching ranges: none is joined with another.
        let mut expected: Vec<(usize, (usize, usize))> =
            (0..WRITERS * MARKS).map(|n| (n % CARDS, (n * 64, n * 64 + 16))).collect();
        expected.sort_unstable();
        taken.sort_unstable();
        assert_eq!(taken.len(), expected.len(), "ranges lost or taken twice");
        assert_eq!(taken, expected);
        assert!(!any_dirty.load(Ordering::Acquire));
        for c in &cards {
            assert!(!c.has_dirty.load(Ordering::Acquire));
            assert!(c.dirty.lock().unwrap().is_empty());
        }
        // Nothing was marked since: the next sweep finds nothing to take.
        assert!(sweep(sweeps + 1).is_empty());

        // Every fetch merged: the sent notes go, and the counter with them.
        assert!(
            card_dirty_from(&carded, |c: &TestCard| {
                take_card_dirty(&c.dirty, &c.has_dirty, &c.sent, &c.has_sent, &active_sent, u64::MAX, u64::MAX)
            })
            .is_empty()
        );
        assert_eq!(active_sent.load(Ordering::Acquire), 0);
        assert!(cards.iter().all(|c| !c.has_sent.load(Ordering::Acquire) && c.sent.lock().unwrap().is_empty()));
    }

    #[test]
    #[ignore]
    fn benchmark_card_dirty_clean_and_sparse_sweep() {
        use std::hint::black_box;
        use std::time::Instant;

        struct BenchCard {
            dirty: Mutex<Vec<(usize, usize)>>,
            has_dirty: AtomicBool,
            sent: Mutex<Vec<(usize, usize, u64)>>,
            has_sent: AtomicBool,
        }

        const CARDS: usize = 128;
        const CLEAN_ITERS: usize = 200_000;
        const SPARSE_ITERS: usize = 50_000;

        let any_dirty = AtomicBool::new(false);
        let active_sent = AtomicUsize::new(0);
        let cards: Vec<Arc<BenchCard>> = (0..CARDS)
            .map(|_| {
                Arc::new(BenchCard {
                    dirty: Mutex::new(Vec::new()),
                    has_dirty: AtomicBool::new(false),
                    sent: Mutex::new(Vec::new()),
                    has_sent: AtomicBool::new(false),
                })
            })
            .collect();
        let carded = Mutex::new(Vec::new());
        for c in &cards {
            note_carded_in(&carded, c);
        }

        // 1. Clean submission sweep (0 dirty, 0 active sent): old always locked CARDED + 2*N card mutexes.
        let t0 = Instant::now();
        let mut old_clean = 0usize;
        for step in 0..CLEAN_ITERS {
            let fetched = step as u64;
            let sent_as = fetched + 1;
            let res = card_dirty_from(&carded, |c: &BenchCard| {
                let mut dirty = c.dirty.lock().unwrap_or_else(|e| e.into_inner());
                let ranges = std::mem::take(&mut *dirty);
                let mut sent = c.sent.lock().unwrap_or_else(|e| e.into_inner());
                sent.retain(|s| s.2 > fetched);
                sent.extend(ranges.iter().map(|&(a, b)| (a, b, sent_as)));
                ranges
            });
            old_clean += black_box(res.len());
        }
        let old_clean_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_clean = 0usize;
        for step in 0..CLEAN_ITERS {
            let fetched = step as u64;
            let sent_as = fetched + 1;
            let res = if !card_sweep_due(&any_dirty, &active_sent) {
                Vec::new()
            } else {
                card_dirty_from(&carded, |c: &BenchCard| {
                    take_card_dirty(&c.dirty, &c.has_dirty, &c.sent, &c.has_sent, &active_sent, fetched, sent_as)
                })
            };
            new_clean += black_box(res.len());
        }
        let new_clean_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_clean, new_clean);

        // 2. Sparse dirty sweep (2 of 128 cards marked dirty per submission): per-card hints skip 126 untouched cards.
        let t2 = Instant::now();
        let mut old_sparse = 0usize;
        for step in 1..=SPARSE_ITERS as u64 {
            for idx in [0usize, 64] {
                let mut dirty = cards[idx].dirty.lock().unwrap();
                dirty.push((0, 256));
            }
            let res = card_dirty_from(&carded, |c: &BenchCard| {
                let mut dirty = c.dirty.lock().unwrap_or_else(|e| e.into_inner());
                let ranges = std::mem::take(&mut *dirty);
                let mut sent = c.sent.lock().unwrap_or_else(|e| e.into_inner());
                sent.retain(|s| s.2 > step - 1);
                sent.extend(ranges.iter().map(|&(a, b)| (a, b, step)));
                ranges
            });
            old_sparse += black_box(res.len());
        }
        let old_sparse_ms = t2.elapsed().as_secs_f64() * 1000.0;

        for c in &cards {
            c.sent.lock().unwrap().clear();
        }

        let t3 = Instant::now();
        let mut new_sparse = 0usize;
        for step in 1..=SPARSE_ITERS as u64 {
            for idx in [0usize, 64] {
                mark_card_dirty(&cards[idx].dirty, &cards[idx].has_dirty, &any_dirty, 0, 256);
            }
            let res = if !card_sweep_due(&any_dirty, &active_sent) {
                Vec::new()
            } else {
                card_dirty_from(&carded, |c: &BenchCard| {
                    take_card_dirty(&c.dirty, &c.has_dirty, &c.sent, &c.has_sent, &active_sent, step - 1, step)
                })
            };
            new_sparse += black_box(res.len());
        }
        let new_sparse_ms = t3.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_sparse, new_sparse);

        println!(
            "shadow card_dirty clean sweep ({CARDS} cards x {CLEAN_ITERS}): old={old_clean_ms:.2} ms -> new={new_clean_ms:.2} ms ({:.2}x)",
            old_clean_ms / new_clean_ms
        );
        println!(
            "shadow card_dirty sparse sweep (2/{CARDS} dirty x {SPARSE_ITERS}): old={old_sparse_ms:.2} ms -> new={new_sparse_ms:.2} ms ({:.2}x)",
            old_sparse_ms / new_sparse_ms
        );
    }
}

#[cfg(test)]
mod retire_tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, RwLock};

    use super::{Entry, insert_entry, unregister_from};

    struct TrackDrop(Arc<AtomicBool>);

    impl Drop for TrackDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn test_entry(end: u64, shadow: Option<TrackDrop>) -> Entry<TrackDrop> {
        Entry { end, shadow, taken: false, upload: false, object: None }
    }

    #[test]
    fn unregister_retires_shadow_after_releasing_buffers_lock() {
        let dropped = Arc::new(AtomicBool::new(false));
        let table = RwLock::new(BTreeMap::from([(
            (0x1000, 0x2000),
            test_entry(0x1400, Some(TrackDrop(Arc::clone(&dropped)))),
        )]));

        let mut changed_range = None;
        let mut retired = None;
        unregister_from(
            || table.write().unwrap(),
            0x2000,
            0x1000,
            |start, end| {
                assert!(
                    table.try_read().is_err(),
                    "stage::changed must still run while BUFFERS write lock is held"
                );
                assert!(!dropped.load(Ordering::SeqCst), "shadow must not drop under BUFFERS write lock");
                changed_range = Some((start, end));
            },
            |shadow| {
                assert!(
                    table.try_write().is_ok(),
                    "BUFFERS write lock must be released before retiring shadow"
                );
                assert!(!dropped.load(Ordering::SeqCst), "shadow must reach retire alive");
                retired = Some(shadow);
            },
        );

        assert_eq!(changed_range, Some((0x1000, 0x1400)));
        assert!(retired.is_some());
        assert!(table.read().unwrap().is_empty());
        assert!(!dropped.load(Ordering::SeqCst));
        drop(retired);
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn insert_entry_collects_replaced_shadow_for_retirement() {
        let dropped = Arc::new(AtomicBool::new(false));
        let mut map = BTreeMap::from([(
            (0x4000, 0x5000),
            test_entry(0x4800, Some(TrackDrop(Arc::clone(&dropped)))),
        )]);
        let mut told = 0x4400;
        let mut stale = Vec::new();

        insert_entry(&mut map, (0x4000, 0x5000), test_entry(0x4400, None), &mut told, &mut stale);

        assert_eq!(told, 0x4800);
        assert_eq!(stale.len(), 1);
        assert!(!dropped.load(Ordering::SeqCst), "replaced shadow must not drop inline under BUFFERS.write()");
        drop(stale);
        assert!(dropped.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod carded_tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, RwLock, Weak};
    use std::thread;

    use super::{Entry, batch_shadow_chunks, card_dirty_from, let_go_idle_from, note_carded_in};

    #[derive(Default)]
    struct MockCard {
        dirty: Mutex<Vec<(usize, usize)>>,
        len: u64,
    }

    #[test]
    fn let_go_idle_empty_skips_memory_queries_and_retirement() {
        let loose = Mutex::new(BTreeMap::<_, Arc<MockCard>>::new());
        let carded = Mutex::new(Vec::new());
        let mut queried = false;
        let_go_idle_from(&loose, &carded, || {
            queried = true;
            |_| true
        }, |_| panic!("empty sweep retired a window"));
        assert!(!queried);
        assert!(carded.lock().unwrap().is_empty());
    }

    #[test]
    fn let_go_idle_prunes_dead_cards_without_evictions() {
        let live = Arc::new(MockCard::default());
        let dead = Arc::new(MockCard::default());
        let loose = Mutex::new(BTreeMap::from([((1, 1), live.clone())]));
        let carded = Mutex::new(vec![Arc::downgrade(&dead), Arc::downgrade(&live)]);
        drop(dead);

        let_go_idle_from(&loose, &carded, || {
            assert!(loose.try_lock().is_ok(), "memory query held the map lock");
            |_| true
        }, |_| panic!("a second owner still holds the window"));

        assert!(Arc::ptr_eq(&loose.lock().unwrap()[&(1, 1)], &live));
        let cards = carded.lock().unwrap();
        assert_eq!(cards.len(), 1);
        assert!(cards[0].ptr_eq(&Arc::downgrade(&live)));
    }

    #[test]
    fn let_go_idle_batches_evictions_and_keeps_oversized_windows_whole() {
        const MIB: u64 = 1024 * 1024;
        let mut map = BTreeMap::new();
        for (i, size) in [4, 12, 8, 20, 4].into_iter().enumerate() {
            let len = size * MIB;
            map.insert((i as u64, len), Arc::new(MockCard { len, ..Default::default() }));
        }
        let loose = Mutex::new(map);
        let carded = Mutex::new(Vec::new());
        let mut batches = Vec::new();
        let_go_idle_from(&loose, &carded, || |_| true, |gone| {
            assert!(loose.try_lock().unwrap().is_empty());
            batch_shadow_chunks(gone, |s| s.len, |bytes, batch| {
                batches.push((bytes, batch.iter().map(|s| s.len / MIB).collect::<Vec<_>>()));
            });
        });
        assert_eq!(batches, [
            (16 << 20, vec![4, 12]),
            (8 << 20, vec![8]),
            (20 << 20, vec![20]),
            (4 << 20, vec![4]),
        ]);
    }

    fn take_mock_dirty(card: &MockCard) -> Vec<(usize, usize)> {
        std::mem::take(&mut *card.dirty.lock().unwrap())
    }

    #[test]
    fn note_carded_and_card_dirty_prune_dropped_losers_and_coalesce_ranges() {
        let carded: Mutex<Vec<Weak<MockCard>>> = Mutex::new(Vec::new());
        let loser = Arc::new(MockCard::default());
        note_carded_in(&carded, &loser);
        drop(loser);

        let winner = Arc::new(MockCard::default());
        note_carded_in(&carded, &winner);
        // `loser` should already be pruned on the next `note_carded_in`.
        assert_eq!(carded.lock().unwrap().len(), 1);

        winner.dirty.lock().unwrap().extend([(64, 128), (0, 64), (256, 512)]);
        let dirty = card_dirty_from(&carded, take_mock_dirty);
        assert_eq!(dirty.len(), 1);
        assert!(Arc::ptr_eq(&dirty[0].0, &winner));
        assert_eq!(dirty[0].1, vec![(0, 128), (256, 512)]);

        drop(dirty);
        drop(winner);
        assert!(card_dirty_from(&carded, take_mock_dirty).is_empty());
        assert!(carded.lock().unwrap().is_empty());
    }

    #[test]
    fn carded_registration_is_visible_as_soon_as_shadow_is_published() {
        let carded: Arc<Mutex<Vec<Weak<MockCard>>>> = Arc::new(Mutex::new(Vec::new()));
        let table: Arc<RwLock<BTreeMap<(u64, usize), Entry<Arc<MockCard>>>>> = Arc::new(RwLock::new(
            (0..64u64)
                .map(|i| {
                    (
                        (0x1000 * (i + 1), 1),
                        Entry { end: 0x1000 * (i + 1) + 0x1000, shadow: None, taken: false, upload: false, object: None },
                    )
                })
                .collect(),
        ));

        let carded_writer = Arc::clone(&carded);
        let table_writer = Arc::clone(&table);
        let writer = thread::spawn(move || {
            for i in 0..64u64 {
                let key = (0x1000 * (i + 1), 1);
                let copy = Arc::new(MockCard::default());
                note_carded_in(&carded_writer, &copy);
                let mut map = table_writer.write().unwrap();
                map.get_mut(&key).unwrap().shadow = Some(Arc::clone(&copy));
                drop(map);
                // Simulate extra post-unlock work (`owned_upload_held` / `retire`) that previously ran
                // before `CARDED.push`, widening the race window.
                thread::yield_now();
            }
        });

        for i in 0..64u64 {
            let key = (0x1000 * (i + 1), 1);
            let seen = loop {
                let map = table.read().unwrap();
                if let Some(shadow) = map.get(&key).and_then(|e| e.shadow.clone()) {
                    break shadow;
                }
                drop(map);
                thread::yield_now();
            };
            seen.dirty.lock().unwrap().push((i as usize * 16, i as usize * 16 + 16));
            let flushed = card_dirty_from(&carded, take_mock_dirty);
            assert!(
                flushed.iter().any(|(s, r)| Arc::ptr_eq(s, &seen) && r == &vec![(i as usize * 16, i as usize * 16 + 16)]),
                "published carded copy #{i} was missing from card_dirty sweep"
            );
        }

        writer.join().expect("writer completed");
    }
    #[test]
    fn prepared_store_enforces_cap_matches_owner_and_sweeps_dead_entries() {
        let mut store = super::PreparedStore::<u32, String>::new(128 << 10);
        let a = Arc::new(1u32);
        let b = Arc::new(2u32);
        let c = Arc::new(3u32);
        let ka = Arc::as_ptr(&a) as usize;
        let kb = Arc::as_ptr(&b) as usize;
        let kc = Arc::as_ptr(&c) as usize;

        assert!(store.insert(ka, Arc::downgrade(&a), "copy-a".into(), 64 << 10).is_ok());
        assert_eq!(store.bytes, 64 << 10);
        // Duplicate key rejected, returning the value for unlocked drop.
        assert_eq!(
            store.insert(ka, Arc::downgrade(&a), "dup-a".into(), 64 << 10),
            Err("dup-a".to_string())
        );
        // Over-cap insert rejected.
        assert_eq!(
            store.insert(kb, Arc::downgrade(&b), "big-b".into(), 128 << 10),
            Err("big-b".to_string())
        );
        // Exact-cap insert succeeds.
        assert!(store.insert(kb, Arc::downgrade(&b), "copy-b".into(), 64 << 10).is_ok());
        assert_eq!(store.bytes, 128 << 10);

        // Wrong owner at key `ka` does not receive `a`'s copy, returns it as stale.
        assert_eq!(store.take(ka, &c), (None, Some("copy-a".to_string())));
        assert_eq!(store.bytes, 64 << 10);

        // Matching owner receives its prepared copy and frees budget.
        assert_eq!(store.take(kb, &b), (Some("copy-b".to_string()), None));
        assert_eq!(store.bytes, 0);

        // Dead owners are swept cleanly.
        assert!(store.insert(ka, Arc::downgrade(&a), "live-a".into(), 64 << 10).is_ok());
        assert!(store.insert(kc, Arc::downgrade(&c), "dead-c".into(), 64 << 10).is_ok());
        drop(c);
        let shared = Mutex::new(Some(store));
        super::sweep_prepared(&shared, |o| **o == 1);
        let mut store = shared.into_inner().unwrap().unwrap();
        assert_eq!(store.bytes, 64 << 10);
        assert!(!store.entries.contains_key(&kc));

        // Remove returns the entry for unlocked drop.
        assert_eq!(store.remove(ka, &a), Some("live-a".to_string()));
        assert_eq!(store.bytes, 0);
        assert_eq!(store.remove(ka, &a), None);
    }

    type Windows = Mutex<BTreeMap<(u64, u64), Arc<u32>>>;

    /// A 4 MiB buffer takes Windows a while: the sweep on the submitting thread
    /// and the asks for windows that are there pass meanwhile, and a second ask
    /// for the same window waits for this one.
    #[test]
    fn a_window_is_made_once_with_the_table_let_go() {
        use std::sync::mpsc::channel;
        const BOUND: std::time::Duration = std::time::Duration::from_secs(30);
        fn ask(table: &Windows, making: &Mutex<()>, make: impl Fn((u64, u64)) -> Option<Arc<u32>>) -> Option<Arc<u32>> {
            let look = |map: &BTreeMap<(u64, u64), Arc<u32>>| match map.get(&(0, 4)) {
                Some(window) => super::Look::<_, _, ()>::Here(window.clone()),
                None => super::Look::Make((0, 4)),
            };
            super::window_from(table, making, true, look, make, |map, which, window| {
                map.insert(which, window.clone());
            })
            .unwrap()
        }
        let (table, making) = (Windows::default(), Mutex::new(()));
        let (begun, inside) = channel();
        let (passed, through) = channel();
        let (first, second) = thread::scope(|s| {
            let (table, making) = (&table, &making);
            let first = s.spawn(move || {
                ask(table, making, |_| {
                    begun.send(()).unwrap();
                    through.recv_timeout(BOUND).expect("the table is held while a window is made");
                    Some(Arc::new(7))
                })
            });
            inside.recv_timeout(BOUND).expect("the making began");
            drop(table.lock().unwrap());
            let second = s.spawn(move || ask(table, making, |_| panic!("made twice")));
            passed.send(()).unwrap();
            (first.join().unwrap(), second.join().unwrap())
        });
        assert!(Arc::ptr_eq(&first.unwrap(), &second.unwrap()));
        assert_eq!(table.lock().unwrap().len(), 1);
    }

    /// A buffer the GPU owns is taken while the window is made: its
    /// registration found no window to take out, so the one made must not go in.
    #[test]
    fn a_window_cut_while_it_was_made_is_not_put_in() {
        use std::cell::{Cell, RefCell};
        for (apart, refuse) in [(true, false), (true, true), (false, false)] {
            let (table, making) = (Windows::default(), Mutex::new(()));
            let taken = Cell::new(false);
            let made = RefCell::new(Vec::new());
            let answer = super::window_from(
                &table,
                &making,
                apart,
                |map| {
                    if refuse && taken.get() {
                        return super::Look::No("taken");
                    }
                    let which = if taken.get() { (0, 2) } else { (0, 4) };
                    map.get(&which).map_or(super::Look::Make(which), |window| super::Look::Here(window.clone()))
                },
                |which| {
                    assert_eq!(table.try_lock().is_ok(), apart, "switched off it is made under the lock");
                    taken.set(true);
                    let window = Arc::new(1);
                    made.borrow_mut().push((which, Arc::downgrade(&window)));
                    Some(window)
                },
                |map, which, window| {
                    map.insert(which, window.clone());
                },
            );
            let keys: Vec<_> = table.lock().unwrap().keys().copied().collect();
            let made = made.into_inner();
            let alive: Vec<_> = made.iter().map(|(which, window)| (*which, window.strong_count() > 0)).collect();
            match (apart, refuse) {
                (true, true) => {
                    assert_eq!(answer, Err("taken"));
                    assert_eq!((keys, alive), (vec![], vec![((0, 4), false)]));
                }
                (true, false) => {
                    assert!(answer.unwrap().is_some());
                    assert_eq!((keys, alive), (vec![(0, 2)], vec![((0, 4), false), ((0, 2), true)]));
                }
                _ => assert_eq!((keys, alive), (vec![(0, 4)], vec![((0, 4), true)])),
            }
        }
    }

    /// A copy as it is: it holds the object it was made of.
    struct OwnCopy(#[allow(dead_code)] Arc<u32>);

    /// The title releases the object while its copy is made, or a list's first
    /// use makes a copy of its own: nobody comes for the parked one again, and
    /// its hold keeps the object from ever counting as gone.
    #[test]
    fn a_prepared_copy_nobody_waits_for_goes_though_it_holds_its_object() {
        const BYTES: u64 = 64 << 10;
        let store = Mutex::new(None);
        let used = |store: &Mutex<Option<super::PreparedStore<u32, OwnCopy>>>| {
            store.lock().unwrap().as_ref().map_or(0, |s| s.bytes)
        };
        let object = Arc::new(7u32);

        // Released before the parking: found out at once.
        let stayed = super::park_prepared(&store, &object, OwnCopy(object.clone()), BYTES, || {
            assert_eq!(used(&store), BYTES, "asked once it is parked, with the store free");
            false
        });
        assert!(!stayed);
        assert_eq!((used(&store), Arc::strong_count(&object)), (0, 1));

        // Parked, and the owner's need gone after that.
        assert!(super::park_prepared(&store, &object, OwnCopy(object.clone()), BYTES, || true));
        super::sweep_prepared(&store, |_| true);
        assert_eq!((used(&store), Arc::strong_count(&object)), (BYTES, 2), "still waited for");
        super::sweep_prepared(&store, |o| {
            assert!(store.try_lock().is_ok() && **o == 7);
            false
        });
        assert_eq!((used(&store), Arc::strong_count(&object)), (0, 1));

        // The room is there for the next.
        assert!(super::park_prepared(&store, &object, OwnCopy(object.clone()), BYTES, || true));
        // A second one for the same object is not kept, nor the first lost.
        assert!(!super::park_prepared(&store, &object, OwnCopy(object.clone()), BYTES, || true));
        assert_eq!((used(&store), Arc::strong_count(&object)), (BYTES, 2));
    }

    #[test]
    fn a_registered_object_waits_until_it_has_a_copy_or_its_entry_goes() {
        let start = 0x7932_0000_0000usize;
        let object = crate::bufobj::Object::new(start, 0x1000, 0, 0, crate::bufobj::Heap::WcHeap, false, false);
        assert!(!super::waits_for_copy(&object), "not registered");
        super::register_object(object.clone());
        assert!(super::waits_for_copy(&object));
        let copy = super::Shadow::test_uploaded(object.clone());
        super::buffers_mut().get_mut(&(start as u64, 0)).unwrap().shadow = Some(copy);
        assert!(!super::waits_for_copy(&object), "a first use made one");
        super::buffers_mut().get_mut(&(start as u64, 0)).unwrap().shadow = None;
        assert!(super::waits_for_copy(&object));
        super::let_go_object(&object);
        assert!(!super::waits_for_copy(&object));
        super::register_object(object.clone());
        super::unregister(0, start as u64);
        assert!(!super::waits_for_copy(&object), "its entry went before its release");
    }

    #[test]
    fn complement_ranges_covers_exact_unwritten_regions_for_card_zeroing() {
        // No dirty ranges -> zero the entire buffer.
        assert_eq!(super::complement_ranges(256, &[]), vec![(0, 256)]);
        // Fully covered -> zero nothing.
        assert_eq!(super::complement_ranges(256, &[(0, 256)]), Vec::<(u64, u64)>::new());
        // Prefix, interior gap, and suffix uncovered.
        let covered = [(32, 64), (128, 192)];
        let comp = super::complement_ranges(256, &covered);
        assert_eq!(comp, vec![(0, 32), (64, 64), (192, 64)]);
        // Verify disjoint union equals [0, 256) with every byte touched exactly once.
        let mut marks = vec![0u8; 256];
        for &(a, b) in &covered {
            for m in &mut marks[a..b] {
                *m += 1;
            }
        }
        for (a, len) in comp {
            for m in &mut marks[a as usize..(a + len) as usize] {
                *m += 1;
            }
        }
        assert!(marks.iter().all(|&m| m == 1));
        // Covered range clamped past total is safe.
        assert_eq!(super::complement_ranges(100, &[(50, 200)]), vec![(0, 50)]);
    }

    #[test]
    fn heap_pass_preresolve_worker_thread_flag_is_isolated_and_skips_unregistered_lookup() {
        assert!(!super::is_preresolve_worker());
        let ok = std::thread::spawn(|| {
            assert!(!super::is_preresolve_worker());
            super::set_preresolve_worker_thread();
            assert!(super::is_preresolve_worker());
            // An unregistered address must return None on the pre-resolve
            // worker without calling `missed()` / creating a loose window.
            let unbacked = 0x7FFF_1234_0000u64;
            assert!(super::lookup(unbacked, 64, unbacked + 64, &mut None).is_none());
            true
        })
        .join()
        .unwrap();
        assert!(ok);
        assert!(!super::is_preresolve_worker());
    }

    #[test]
    fn tls_scratch_is_reentrant_clears_on_drop_and_trims_above_256k() {
        thread_local! {
            static TEST_SLOT: std::cell::Cell<Vec<(usize, u64)>> = const { std::cell::Cell::new(Vec::new()) };
        }
        // First take grows and returns capacity to TLS.
        let cap_after_first;
        {
            let mut s = super::TlsScratch::take(&TEST_SLOT);
            s.push((1, 2));
            s.push((3, 4));
            cap_after_first = s.capacity();
        }
        // Second take reuses allocation and starts empty; nested take does not panic.
        {
            let mut outer = super::TlsScratch::take(&TEST_SLOT);
            assert!(outer.is_empty());
            assert_eq!(outer.capacity(), cap_after_first);
            outer.push((9, 10));
            let mut inner = super::TlsScratch::take(&TEST_SLOT);
            assert!(inner.is_empty());
            inner.push((11, 12));
        }
        // Oversized allocation (> 256 KiB) is dropped instead of pinned in TLS.
        {
            let mut big = super::TlsScratch::take(&TEST_SLOT);
            big.reserve(super::SHADOW_TLS_KEEP_BYTES / std::mem::size_of::<(usize, u64)>() + 64);
        }
        let next = super::TlsScratch::take(&TEST_SLOT);
        assert_eq!(next.capacity(), 0);
    }

    #[test]
    fn title_page_scratch_reuses_64k_buffer_and_allows_reentry() {
        let ptr1 = {
            let mut p = super::TitlePageScratch::take();
            assert_eq!(p.as_mut_slice().len(), super::PAGE);
            p.as_mut_slice()[0] = 0x5A;
            p.as_mut_slice().as_ptr() as usize
        };
        let mut outer = super::TitlePageScratch::take();
        assert_eq!(outer.as_mut_slice().as_ptr() as usize, ptr1);
        let mut inner = super::TitlePageScratch::take();
        assert_ne!(inner.as_mut_slice().as_ptr() as usize, ptr1);
        assert_eq!(inner.as_mut_slice().len(), super::PAGE);
    }

    #[test]
    fn prepared_store_fast_map_mode_round_trips() {
        let mut store = super::PreparedStore::<u32, u64>::new_with_mode(1024, true);
        assert!(store.entries.is_fast());
        let owner = Arc::new(42u32);
        let key = Arc::as_ptr(&owner) as usize;
        assert!(store.insert(key, Arc::downgrade(&owner), 99, 128).is_ok());
        assert_eq!(store.take(key, &owner), (Some(99), None));
        assert_eq!(store.bytes, 0);
    }

    #[test]
    fn let_go_idle_budgeted_carries_across_slices_and_never_frees_early() {
        #[derive(Default)]
        struct Entry {
            id: u64,
            idle: bool,
        }
        let mut map = BTreeMap::new();
        let mut pinned = Vec::new();
        for i in 0u64..10 {
            let entry = Arc::new(Entry { id: i, idle: i % 2 == 0 });
            if i == 4 {
                // Extra strong reference: must NEVER be freed even though idle=true.
                pinned.push(entry.clone());
            }
            map.insert((i * 64, 64), entry);
        }
        let dead = Arc::new(Entry { id: 99, idle: true });
        let carded = Mutex::new(vec![Arc::downgrade(&dead), Arc::downgrade(&pinned[0])]);
        drop(dead);
        let loose = Mutex::new(map);
        let mut cursor = None;
        let mut slices = 0usize;
        let mut retired_ids = Vec::new();

        loop {
            slices += 1;
            let more = super::let_go_idle_budgeted_from(
                &loose,
                &carded,
                &mut cursor,
                3,
                || false,
                || |e: &Entry| e.idle,
                |gone| retired_ids.extend(gone.into_iter().map(|e| e.id)),
            );
            if !more {
                break;
            }
            assert!(slices < 10, "budgeted sweep must terminate");
        }

        // 10 entries at max_items=3 takes 4 slices (3 + 3 + 3 + 1).
        assert_eq!(slices, 4);
        assert!(cursor.is_none());
        // Only idle entries with strong_count == 1 (0, 2, 6, 8) were retired;
        // non-idle (1, 3, 5, 7, 9) and pinned (4) remain untouched.
        assert_eq!(retired_ids, vec![0, 2, 6, 8]);
        let remaining: Vec<u64> = loose.lock().unwrap().values().map(|e| e.id).collect();
        assert_eq!(remaining, vec![1, 3, 4, 5, 7, 9]);
        // Dead weak ref pruned on pass completion, live ref preserved.
        assert_eq!(carded.lock().unwrap().len(), 1);
    }

    #[test]
    fn mirrored_slab_counter_reports_only_successful_path_choices() {
        let counts = [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];
        assert_eq!(super::take_mirrored_slab_in(&counts), (0, 0));
        super::note_mirrored_slab_in(&counts, true);
        super::note_mirrored_slab_in(&counts, false);
        super::note_mirrored_slab_in(&counts, false);
        assert_eq!(super::take_mirrored_slab_in(&counts), (1, 2));
        assert_eq!(super::take_mirrored_slab_in(&counts), (0, 0));
    }

    #[test]
    fn wide_run_completes_when_worker_job_panics() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let completed = Arc::new(AtomicUsize::new(0));
        let mut jobs: Vec<super::Job> = Vec::new();
        for i in 0..8 {
            let done = Arc::clone(&completed);
            jobs.push(Box::new(move || {
                // Job index 0 runs on the first worker (or caller); ensure the
                // panicking job lands on a worker by letting it panic only when
                // invoked from a `xiaohu-wide-*` thread, or always test a worker
                // batch via WideSync + WideFinishGuard.
                if i == 1
                    && std::thread::current()
                        .name()
                        .is_some_and(|n| n.starts_with("xiaohu-wide-"))
                {
                    panic!("simulated xiaohu-wide worker panic");
                }
                done.fetch_add(1, Ordering::Relaxed);
            }));
        }
        // Directly exercise WideFinishGuard unwind + worker catch_unwind.
        let sync = super::take_wide_sync(1);
        let sync_bg = Arc::clone(&sync);
        let panicker = std::thread::spawn(move || {
            let _guard = super::WideFinishGuard(Some(sync_bg));
            panic!("simulated caller steal unwind");
        });
        sync.wait();
        assert!(panicker.join().is_err());

        super::wide_run(jobs);
        assert!(completed.load(Ordering::Relaxed) >= 7);
    }
}
