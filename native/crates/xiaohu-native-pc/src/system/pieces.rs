//! Memory of the game's that the card can be shown where it lies ("Memory" in docs/PC_SYSTEM.md).
//!
//! The console's processors see the same memory. Here the card sees of the game's what the renderer opens for it (`render::space`), and
//! Windows opens memory in two ways, each with a catch. By its address: then it reads the first byte of every page and writes it back, and
//! what another thread wrote there in between is lost. (The engine's heap for small blocks keeps its books in just those places. It lost a
//! step of them now and then, and two threads had the same block.) By the handle of a section: then nobody's bytes are touched, but Windows
//! keeps the section for good, whatever is closed and even when the process is gone: each start of the game cost the PC 2 GB until its next.
//!
//! So a piece is opened by its address when it is new. Before anybody has it, there is nothing in it to lose.
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Device13, ID3D12Heap, ID3D12Pageable};
use windows::core::Interface;

use super::memory::{PAGE, commit, range};
use crate::d3d::err;
use crate::render::careful::{self, Part};
use crate::render::slow::{self, On};

/// Whole pages of 64 KiB, and the heap they are for the card (none: there was no card when they were new). They stay as long as the process does.
#[derive(Clone, Debug)]
pub(crate) struct Piece {
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) heap: Option<ID3D12Heap>,
}

/// By where they begin.
static PIECES: RwLock<BTreeMap<usize, Piece>> = RwLock::new(BTreeMap::new());
/// Who opens them.
static CARD: OnceLock<ID3D12Device13> = OnceLock::new();

/// What is new from here on is opened with this device.
pub(crate) fn open_with(device: &ID3D12Device) -> Result<(), String> {
    let device = device.cast().map_err(err("a device that opens memory in place"))?;
    CARD.get_or_init(|| device);
    Ok(())
}

/// The piece an address lies in. (None: nothing is there, or it came from somewhere else.)
pub(crate) fn around(address: usize) -> Option<Piece> {
    let pieces = PIECES.read().unwrap_or_else(PoisonError::into_inner);
    pieces.range(..=address).next_back().map(|(_, piece)| piece).filter(|piece| address < piece.to).cloned()
}

/// New memory in one piece, whole pages of 64 KiB. Its addresses begin on `align` (0: on such a page).
pub(crate) fn new(bytes: usize, align: usize) -> Option<usize> {
    let bytes = bytes.next_multiple_of(PAGE);
    range(bytes, align, false).filter(|&at| fill(at, bytes))
}

/// Memory in one piece behind whole pages of a range that have none.
pub(super) fn fill(at: usize, bytes: usize) -> bool {
    if !commit(at, bytes) {
        return false;
    }
    one(at, bytes);
    true
}

/// New memory that is there is one piece for the card from now on (without a heap where there is no card yet).
fn one(at: usize, bytes: usize) {
    let began = Instant::now();
    let heap = CARD.get().and_then(|card| match opened(card, at, bytes) {
        Ok(heap) => Some(heap),
        Err(e) => {
            tracing::error!("memory: the card cannot be shown {bytes:#x} bytes at {at:#x}: {e}");
            None
        }
    });
    slow::spent(On::Memory, began.elapsed());
    PIECES.write().unwrap_or_else(PoisonError::into_inner).insert(at, Piece { from: at, to: at + bytes, heap });
}

/// How many bytes of pieces stay in reach of an AMD card from when they are new: `XIAOHU_NATIVE_PC_PIECES_STAY`, MiB, `1` for all; unset or `0` none, and
/// none on any other card. An RX 6700 XT was lost reading a piece that was put away and never shown; what stays reads as what is there. It is held in the
/// PC's memory for good, some 1.8 GB of it if all stay. (From NOTICE#03, a request by LFreitag to its fork for AMD's cards; by way of NOTICE#28.)
fn stay_for(radeon: bool, asked: Option<&str>) -> u64 {
    match asked.and_then(|a| a.trim().parse::<u64>().ok()).filter(|_| radeon) {
        Some(1) => u64::MAX,
        Some(mib) => mib.saturating_mul(1 << 20),
        None => 0,
    }
}

/// From so much memory of the PC's on all pieces stay by themselves on an RX 9000 with rays ([`Part::Pieces`]).
const PLENTY: u64 = 23 << 30;
/// Cap in bytes when `XIAOHU_NATIVE_RADEON_PIECES_ALL=1` keeps pieces resident across all Radeon families.
const RADEON_ALL_CAP: u64 = 3072 << 20;

/// When `XIAOHU_NATIVE_RADEON_PIECES_ALL=1` (off by default), keep up to 3 GiB (or a quarter of system RAM below 16 GiB)
/// of game memory pieces resident on any Radeon under Windows, including RX 6000/7000 and runs with ray tracing off.
fn stay_on_all_radeons(wanted: bool, radeon: bool, wine: bool, ram: impl FnOnce() -> u64) -> u64 {
    if !wanted || !radeon || wine {
        return 0;
    }
    match ram() {
        0 => RADEON_ALL_CAP,
        ram if ram >= 16 << 30 => RADEON_ALL_CAP,
        ram => (ram / 4).min(RADEON_ALL_CAP),
    }
}

/// The same where nobody asked, on such a card: all of them, some 1.8 GB, or a quarter of the PC's memory where that is less than [`PLENTY`] (with 16 GB
/// 4 GB, so all as well; an eighth was so near to what there is that the last pieces could have been put away). It is memory the game has anyway, which
/// Windows then cannot put on the disk. `ram`: 0 where nobody knows.
fn stay_by_themselves(careful: bool, ram: impl FnOnce() -> u64) -> u64 {
    if !careful {
        return 0;
    }
    match ram() {
        0 => 4 << 30,
        ram if ram >= PLENTY => u64::MAX,
        ram => ram / 4,
    }
}

/// What [`stay_for`] said.
static MOST: AtomicU64 = AtomicU64::new(0);
/// Whether the card is one of AMD's ([`may_stay`]).
static RADEON: AtomicBool = AtomicBool::new(false);

/// Whether new pieces may leave the working set until somebody uses them (`memory.rs`, `XIAOHU_NATIVE_PC_PIECES_OUT`).
pub(super) fn may_go() -> bool {
    go(MOST.load(Relaxed), RADEON.load(Relaxed), crate::panels::on_wine())
}

/// Not where some stay in the card's reach, and on no Radeon at all: one was lost reading a piece that was put away and never shown, and what has left
/// the working set is the first that Windows gives to somebody else. Nor under Wine, where nothing leaves a working set that way.
fn go(most: u64, radeon: bool, wine: bool) -> bool {
    most == 0 && !radeon && !wine
}

/// `XIAOHU_NATIVE_PC_PIECES_AFTER_LOSS=1` (off by default): once a Radeon of any kind was lost while pieces were put away, they stay in its reach with
/// this version, as they do on an RX 9000 with rays. An RX 6700 XT was lost at just that, an RX 9070 XT stopped in five runs of five without them and in none
/// with them (29 Dec 2026). Read once: whether a lost card is written down hangs on it, too.
fn stay_after_loss() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_PIECES_AFTER_LOSS"))
}

/// Whether the loss of this card says something of its pieces: a Radeon under Windows, and not all of them stayed.
fn says_something(wanted: bool, amds: bool, wine: bool, most: u64) -> bool {
    wanted && amds && !wine && most != u64::MAX
}

/// The card's device is gone: whether the next start is to have the pieces in its reach.
pub(crate) fn may_be_why(amds: bool) -> bool {
    says_something(stay_after_loss(), amds, crate::panels::on_wine(), MOST.load(Relaxed))
}

/// For the pieces from here on: whether the card is one of AMD's.
pub(crate) fn may_stay(radeon: bool) {
    let asked = std::env::var("XIAOHU_NATIVE_PC_PIECES_STAY").ok();
    let lost = || radeon && stay_after_loss() && crate::settings::was_lost_with_pieces_away();
    let by_themselves = || {
        let ram = || super::ram::now().map_or(0, |ram| ram.all);
        let careful_bytes = stay_by_themselves(careful::on(Part::Pieces) || lost(), ram);
        let all_bytes = stay_on_all_radeons(xiaohu_native_core::switch::on("XIAOHU_NATIVE_RADEON_PIECES_ALL"), radeon, crate::panels::on_wine(), ram);
        careful_bytes.max(all_bytes)
    };
    let most = if asked.is_some() { stay_for(radeon, asked.as_deref()) } else { by_themselves() };
    if most != 0 {
        tracing::info!("memory: {} of the game's stay in reach of the card from when they are new (XIAOHU_NATIVE_PC_PIECES_STAY)", if most == u64::MAX { "all pieces".to_owned() } else { format!("up to {} MiB", most >> 20) });
    }
    MOST.store(most, Relaxed);
    RADEON.store(radeon, Relaxed);
}

/// Whether a new piece stays; it is counted then.
fn stays(kept: &AtomicU64, most: u64, bytes: usize) -> bool {
    most != 0 && kept.fetch_update(Relaxed, Relaxed, |kept| kept.checked_add(bytes as u64).filter(|&all| all <= most)).is_ok()
}

fn opened(card: &ID3D12Device13, at: usize, bytes: usize) -> windows::core::Result<ID3D12Heap> {
    // SAFETY: memory of ours that nobody else knows of yet.
    unsafe {
        let heap: ID3D12Heap = card.OpenExistingHeapFromAddress1(at as *const c_void, bytes)?;
        careful::piece(card, &heap, at, bytes);
        // (Much of it the card is never shown: until it is, Windows may do with the pages as with any other. See `render::space`.)
        static KEPT: AtomicU64 = AtomicU64::new(0);
        if !stays(&KEPT, MOST.load(Relaxed), bytes) {
            card.Evict(&[Some(heap.cast::<ID3D12Pageable>()?)])?;
        }
        Ok(heap)
    }
}

// ---- A heap of the engine's in parts -------------------------------------------------------------------------------------------------------
//
// The engine asks for its own heaps whole, memory and all, and each was one piece: the card is shown a piece as a whole, and what it is shown Windows
// holds in the PC's memory. In the engine's general heap (1172 MiB) lie the buffers that processor and card both use, so the first of them, in the first
// second of every run, held all of it for good, used or not.
//
// In parts the card is shown 16 MiB at a time, as of the shared heap. That heap's allocator keeps a block out of two pieces; the general heap's is the
// engine's own, and nobody tells it where a part ends. So what lies in two parts needs a block of its own, and a block has to be opened while the
// memory is new (see the module): with the parts, each part is opened once more together with its neighbour, and all of it once more as a whole. The
// same memory is then open three or four times, which touches every page as often, before anybody has it.
//
// The renderer's books have one block for each 64 KiB, and an address alone says where in that block it lies. So a wider block takes over all that
// was shown through the narrower ones it covers, and never the other way round ([`Lot`]): whatever lies in a block also lies in the one that took
// over, at the same bytes. What was made for the narrower ones before goes on showing the same memory.

/// How large a part is: as a piece of the shared heap.
pub(crate) const PART: usize = 16 << 20;
/// From so many bytes on a heap of the engine's is in parts. Its general heap alone has as much (1162 or 1172 MiB); those of its pools have 194 to
/// 596 MiB, and the logs know of nothing in them that the card was shown.
const PARTS_FROM: usize = 1 << 30;

/// `XIAOHU_NATIVE_PC_HEAP_PARTS=1` (off by default): the engine's general heap is shown to the card in parts, each when something in it needs that.
fn parts_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_HEAP_PARTS"))
}

/// Whether a heap of so many bytes is in parts. `may_go`: on no Radeon, not where pieces stay in the card's reach, not under Wine ([`go`]). Where
/// pieces stay nothing would be gained. On the other Radeons a card was lost reading a piece that was put away and never shown, and in parts most of
/// the heap is put away where as one piece all of it is in reach from the first second. Under Wine putting away and fetching do nothing, and whether
/// the same memory can be opened there several times nobody has tried.
fn parts_wanted(on: bool, may_go: bool, bytes: usize) -> bool {
    on && may_go && bytes >= PARTS_FROM
}

/// Whether a new heap of so many bytes leaves the working set until somebody uses it. `out`: `XIAOHU_NATIVE_PC_PIECES_OUT`; `may_go`: as above. The heaps of the
/// engine's pools do it with that alone: opening them touched every page (563 and 596 MiB, in the first second), the card is shown nothing in them, and
/// most of those pages nobody uses. The general heap only where it is in parts: in one piece the card holds all of it in the PC's memory from the first
/// buffer on, and what had left would be read back at once.
fn leaves(out: bool, parts: bool, may_go: bool, bytes: usize) -> bool {
    out && may_go && (parts || bytes < PARTS_FROM)
}

/// What stands for some bytes of a heap in parts on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    Part(usize),
    /// This part and the next one.
    Pair(usize),
    Whole,
}

impl Block {
    /// From where to where it goes in a heap of `bytes`. (The last part is as long as what is left.)
    fn ends(self, bytes: usize) -> (usize, usize) {
        match self {
            Block::Part(n) => (n * PART, ((n + 1) * PART).min(bytes)),
            Block::Pair(n) => (n * PART, ((n + 2) * PART).min(bytes)),
            Block::Whole => (0, bytes),
        }
    }
}

/// Which block stands for each part of a heap.
///
/// A part stands for itself until something lies in it and its neighbour: from then on the pair stands for both. A pair cannot take in a third part,
/// nor another pair: then the whole heap stands for all of it, for good, which is what there was without parts.
#[derive(Debug, Default)]
struct Lot {
    /// For each part the first part of the pair it is in, if it is in one.
    pair: Vec<Option<usize>>,
    whole: bool,
    /// The blocks the card was shown.
    shown: Vec<Block>,
}

impl Lot {
    fn new(parts: usize) -> Lot {
        Lot { pair: vec![None; parts], whole: false, shown: Vec::new() }
    }

    /// The block for what lies in the parts `first` to `last`, and whether it is news: some of those parts stood for themselves, or in a pair, until
    /// now. Nothing changes by the question ([`Self::stands`]).
    fn block(&self, first: usize, last: usize) -> (Block, bool) {
        if self.whole {
            return (Block::Whole, false);
        }
        match (self.pair[first], self.pair[last]) {
            (None, None) if first == last => (Block::Part(first), false),
            (None, None) if first + 1 == last => (Block::Pair(first), true),
            (Some(a), Some(b)) if a == b => (Block::Pair(a), false),
            _ => (Block::Whole, true),
        }
    }

    /// The card is shown the block, and it stands for its parts from now on. Whether it was not shown before.
    fn stands(&mut self, block: Block) -> bool {
        match block {
            Block::Part(_) => {}
            Block::Pair(first) => self.pair[first..first + 2].fill(Some(first)),
            Block::Whole => self.whole = true,
        }
        let new = !self.shown.contains(&block);
        if new {
            self.shown.push(block);
        }
        new
    }

    /// How many parts and pairs the card was shown, whether the whole, and how many bytes of a heap of `bytes` that holds in the PC's memory.
    fn reach(&self, bytes: usize) -> (usize, usize, bool, usize) {
        let count = |of: fn(&Block) -> bool| self.shown.iter().filter(|block| of(block)).count();
        let whole = self.shown.contains(&Block::Whole);
        let held = |n: usize| self.shown.iter().any(|block| matches!(*block, Block::Part(p) if p == n) || matches!(*block, Block::Pair(p) if p == n || p + 1 == n));
        let of_parts: usize = (0..self.pair.len()).filter(|&n| held(n)).map(|n| Block::Part(n).ends(bytes)).map(|(from, to)| to - from).sum();
        (count(|b| matches!(b, Block::Part(_))), count(|b| matches!(b, Block::Pair(_))), whole, if whole { bytes } else { of_parts })
    }
}

/// A heap of the engine's with a heap of the card's over each part, over each part with the next, and over all of it: opened when it was new.
struct Parted {
    from: usize,
    bytes: usize,
    parts: Box<[ID3D12Heap]>,
    pairs: Box<[ID3D12Heap]>,
    whole: ID3D12Heap,
    lot: Mutex<Lot>,
}

impl Parted {
    /// Opens new memory that is there, as often as there are blocks it may be shown through. Any of them that the card refuses ends it, and what was
    /// opened until then is closed again.
    fn open(card: &ID3D12Device13, from: usize, bytes: usize) -> windows::core::Result<Parted> {
        let parts = bytes.div_ceil(PART);
        let heap = |block: Block| {
            let (begins, ends) = block.ends(bytes);
            opened(card, from + begins, ends - begins)
        };
        Ok(Parted {
            from,
            bytes,
            parts: (0..parts).map(|n| heap(Block::Part(n))).collect::<windows::core::Result<_>>()?,
            pairs: (0..parts - 1).map(|n| heap(Block::Pair(n))).collect::<windows::core::Result<_>>()?,
            whole: heap(Block::Whole)?,
            lot: Mutex::new(Lot::new(parts)),
        })
    }

    fn heap(&self, block: Block) -> &ID3D12Heap {
        match block {
            Block::Part(n) => &self.parts[n],
            Block::Pair(n) => &self.pairs[n],
            Block::Whole => &self.whole,
        }
    }

    fn holds(&self, address: usize) -> bool {
        self.from <= address && address < self.from + self.bytes
    }

    fn lot(&self) -> std::sync::MutexGuard<'_, Lot> {
        self.lot.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The heaps in parts. (One, in the game.)
static PARTED: RwLock<Vec<Parted>> = RwLock::new(Vec::new());

/// The block of a heap in parts that some bytes are shown to the card through.
pub(crate) struct Shows {
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) heap: ID3D12Heap,
    /// It takes over parts that stood for themselves or in a pair: what is shown through those is shown through this one from now on.
    pub(crate) news: bool,
    block: Block,
}

/// The block through which the bytes from `address` up to `end` are shown, if they lie in a heap in parts. Nothing changes by the question: whoever
/// has shown the card the block says so ([`stands`]). (The renderer asks under the lock of its books, one at a time.)
pub(crate) fn block(address: usize, end: usize) -> Option<Shows> {
    let all = PARTED.read().unwrap_or_else(PoisonError::into_inner);
    let heap = all.iter().find(|heap| heap.holds(address))?;
    if end <= address || end > heap.from + heap.bytes {
        return None;
    }
    let (block, news) = heap.lot().block((address - heap.from) / PART, (end - 1 - heap.from) / PART);
    let (begins, ends) = block.ends(heap.bytes);
    Some(Shows { from: heap.from + begins, to: heap.from + ends, heap: heap.heap(block).clone(), news, block })
}

/// The card is shown a block now, for the bytes from `address` up to `end`.
pub(crate) fn stands(shows: &Shows, address: usize, end: usize) {
    /// So many pairs are told of. (The whole always is: it ends what the parts are for.)
    const TOLD: usize = 16;
    let all = PARTED.read().unwrap_or_else(PoisonError::into_inner);
    let Some(heap) = all.iter().find(|heap| heap.holds(shows.from)) else { return };
    let mut lot = heap.lot();
    if !lot.stands(shows.block) {
        return;
    }
    let (_, pairs, ..) = lot.reach(heap.bytes);
    match shows.block {
        Block::Part(_) => {}
        Block::Pair(n) if pairs <= TOLD => {
            tracing::info!("memory: heap parts: {} bytes at {address:#x} lie in parts {n} and {} of the engine's heap: the two are one block for the card from now on", end - address, n + 1);
        }
        Block::Pair(_) => {}
        Block::Whole => tracing::warn!(
            "memory: heap parts: {} bytes at {address:#x} lie in more of the engine's heap than a pair of parts has, or in two pairs: the card is shown all {} MiB of it from now on, as without parts",
            end - address,
            heap.bytes >> 20
        ),
    }
}

/// Engine heaps that left the working set when they were new: where, how many bytes, and how many of them went.
static WENT_OUT: Mutex<Vec<(usize, usize, u64)>> = Mutex::new(Vec::new());

/// New memory for one of the engine's own heaps: whole pages of 64 KiB whose addresses begin on `align`, in parts for the card where that is asked for
/// and may be ([`parts_wanted`]), else one piece. `out`: new memory is to leave the working set until somebody uses it (`memory.rs`,
/// `XIAOHU_NATIVE_PC_PIECES_OUT`; [`leaves`] says which). Showing them to the card touched every page, and the pools the engine has in them are as large
/// as they can ever get.
pub(super) fn heap(bytes: usize, align: usize, out: bool) -> Option<usize> {
    let bytes = bytes.next_multiple_of(PAGE);
    let at = made(bytes, align, parts_wanted(parts_on(), may_go(), bytes))?;
    // (Before the engine hears of it: nobody has written there, and what goes is empty pages. See `memory.rs`, `Heap::goes_out`.)
    if leaves(out, parts_on(), may_go(), bytes) {
        let began = Instant::now();
        let went = super::trim::take(at, bytes);
        slow::spent(On::Memory, began.elapsed());
        WENT_OUT.lock().unwrap_or_else(PoisonError::into_inner).push((at, bytes, went));
    }
    if parts_on() && bytes >= PARTS_FROM && !may_go() {
        tracing::info!("memory: heap parts: not on this card (a Radeon, or pieces stay in its reach, or Wine): the engine's heap of {} MiB is one piece (XIAOHU_NATIVE_PC_HEAP_PARTS)", bytes >> 20);
    }
    if parts_on() || leaves(out, false, may_go(), bytes) {
        tells();
    }
    Some(at)
}

/// See [`heap`]. `parts`: in parts, if there is a card and it opens the same memory more than once.
fn made(bytes: usize, align: usize, parts: bool) -> Option<usize> {
    let at = range(bytes, align, false).filter(|&at| commit(at, bytes))?;
    let began = Instant::now();
    let parted = CARD.get().filter(|_| parts).and_then(|card| match Parted::open(card, at, bytes) {
        Ok(heap) => Some(heap),
        Err(e) => {
            tracing::warn!("memory: heap parts: the card is not shown {} MiB of the engine's at {at:#x} in parts: {e}; they are one piece, as without XIAOHU_NATIVE_PC_HEAP_PARTS", bytes >> 20);
            None
        }
    });
    let Some(heap) = parted else {
        one(at, bytes);
        return Some(at);
    };
    slow::spent(On::Memory, began.elapsed());
    tracing::info!(
        "memory: heap parts: the engine's heap of {} MiB at {at:#x} is {} parts of {} MiB for the card, each of them once more with its neighbour, and all of it once more as a whole; opened in {} ms (XIAOHU_NATIVE_PC_HEAP_PARTS)",
        bytes >> 20,
        heap.parts.len(),
        PART >> 20,
        began.elapsed().as_millis()
    );
    // (For everybody but the renderer's books it is one piece, as it was: an address in it is memory that was opened when it was new.)
    PIECES.write().unwrap_or_else(PoisonError::into_inner).insert(at, Piece { from: at, to: at + bytes, heap: Some(heap.whole.clone()) });
    PARTED.write().unwrap_or_else(PoisonError::into_inner).push(heap);
    Some(at)
}

/// As [`heap`] does it where the parts are on, for a test.
#[cfg(test)]
pub(crate) fn in_parts(bytes: usize) -> Option<usize> {
    made(bytes.next_multiple_of(PAGE), 0, true)
}

/// What is known of the heaps in parts without asking Windows, for the log's line; nothing without them.
pub(super) fn line() -> String {
    let all = PARTED.read().unwrap_or_else(PoisonError::into_inner);
    all.iter().fold(String::new(), |line, heap| {
        let (parts, pairs, whole, held) = heap.lot().reach(heap.bytes);
        line + &format!(
            "; of the engine's heap of {} MiB the card holds {} MiB in the PC's memory ({parts} of {} parts, {pairs} pairs{})",
            heap.bytes >> 20,
            held >> 20,
            heap.parts.len(),
            if whole { ", and the whole" } else { "" }
        )
    })
}

/// After 1, 3 and 10 minutes the log says how much of these heaps is in the working set: what the parts are worth. (A thread of its own: each question
/// takes a lock of Windows' that others want as well, so it asks 16 MiB at a time and rests between.)
fn tells() {
    static TELLS: std::sync::Once = std::sync::Once::new();
    TELLS.call_once(|| {
        let tells = || {
            for wait in [60, 120, 420] {
                std::thread::sleep(std::time::Duration::from_secs(wait));
                told();
            }
        };
        if let Err(e) = std::thread::Builder::new().name("pc-heap-parts".into()).spawn(tells) {
            tracing::warn!("memory: nobody tells of the heaps in parts: {e}");
        }
    });
}

fn told() {
    let there = |at: usize, bytes: usize| -> u64 {
        (0..bytes).step_by(PART).fold(0, |there, from| {
            std::thread::sleep(std::time::Duration::from_millis(1));
            there + super::trim::there(at + from, PART.min(bytes - from))
        })
    };
    let parted: Vec<_> = {
        let all = PARTED.read().unwrap_or_else(PoisonError::into_inner);
        all.iter().map(|heap| (heap.from, heap.bytes, heap.parts.len(), heap.lot().reach(heap.bytes))).collect()
    };
    let went = WENT_OUT.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let out = |at: usize| went.iter().find(|heap| heap.0 == at).map_or_else(String::new, |heap| format!("; {} MiB left it when it was new", heap.2 >> 20));
    for &(at, bytes, all, (parts, pairs, whole, held)) in &parted {
        tracing::info!(
            "memory: heap parts: the engine's heap of {} MiB at {at:#x}: the card holds {} MiB of it ({parts} of {all} parts, {pairs} pairs{}); {} MiB of it are in the working set{}",
            bytes >> 20,
            held >> 20,
            if whole { ", and the whole" } else { "" },
            there(at, bytes) >> 20,
            out(at)
        );
    }
    for &(at, bytes, _) in went.iter().filter(|heap| parted.iter().all(|parted| parted.0 != heap.0)) {
        tracing::info!("memory: heap parts: the engine's heap of {} MiB at {at:#x}, one piece: {} MiB of it are in the working set{}", bytes >> 20, there(at, bytes) >> 20, out(at));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heap_is_in_parts_only_where_it_is_asked_for_large_and_may_be_put_away() {
        const GENERAL: usize = 1172 << 20;
        assert!(parts_wanted(true, true, GENERAL) && parts_wanted(true, true, 1162 << 20));
        // Not without the switch, not on a card where nothing may be put away (a Radeon, Wine), and none of the pools' heaps.
        assert!(!parts_wanted(false, true, GENERAL) && !parts_wanted(true, false, GENERAL) && !parts_wanted(true, true, 596 << 20));
        assert!(!go(0, true, false) && !go(0, false, true) && !go(4 << 30, false, false), "what `may_go` is");
    }

    #[test]
    fn a_new_heap_leaves_the_working_set_where_the_card_does_not_hold_it() {
        const GENERAL: usize = 1172 << 20;
        // The pools' with PIECES_OUT alone; the general one only in parts.
        assert!([194 << 20, 563 << 20, 596 << 20].iter().all(|&pool| leaves(true, false, true, pool) && leaves(true, true, true, pool)));
        assert!(!leaves(true, false, true, GENERAL) && leaves(true, true, true, GENERAL));
        // None without the switch, and none where nothing may be put away.
        assert!([GENERAL, 596 << 20].iter().all(|&heap| !leaves(false, true, true, heap) && !leaves(true, true, false, heap)));
    }

    #[test]
    fn a_block_ends_where_its_parts_end_and_the_last_one_is_short() {
        let bytes = 3 * PART + (4 << 20);
        assert_eq!([Block::Part(0), Block::Part(2), Block::Part(3)].map(|b| b.ends(bytes)), [(0, PART), (2 * PART, 3 * PART), (3 * PART, bytes)]);
        assert_eq!([Block::Pair(0), Block::Pair(2), Block::Whole].map(|b| b.ends(bytes)), [(0, 2 * PART), (2 * PART, bytes), (0, bytes)]);
        // The engine's general heap: 74 parts, the last of 4 MiB.
        assert_eq!(((1172usize << 20).div_ceil(PART), Block::Part(73).ends(1172 << 20)), (74, (73 * PART, 1172 << 20)));
    }

    #[test]
    fn a_part_stands_for_itself_until_something_lies_in_two() {
        let bytes = 8 * PART;
        let mut lot = Lot::new(8);
        // What lies in one part is shown through it, as often as it is asked for.
        assert_eq!((lot.block(3, 3), lot.stands(Block::Part(3)), lot.stands(Block::Part(3)), lot.block(3, 3)), ((Block::Part(3), false), true, false, (Block::Part(3), false)));
        assert_eq!(lot.reach(bytes), (1, 0, false, PART));
        // Something in parts 3 and 4: the pair, which is news until it stands, and holds one part more.
        assert_eq!(lot.block(3, 4), (Block::Pair(3), true));
        assert_eq!(lot.block(3, 4), (Block::Pair(3), true), "the question changes nothing");
        assert!(lot.stands(Block::Pair(3)));
        assert_eq!([lot.block(3, 4), lot.block(3, 3), lot.block(4, 4)], [(Block::Pair(3), false); 3]);
        assert_eq!(lot.reach(bytes), (1, 1, false, 2 * PART));
        // Another pair elsewhere, and a part by itself beside a pair.
        assert_eq!((lot.block(6, 7), lot.stands(Block::Pair(6)), lot.block(5, 5), lot.stands(Block::Part(5))), ((Block::Pair(6), true), true, (Block::Part(5), false), true));
        assert_eq!(lot.reach(bytes), (2, 2, false, 5 * PART));
    }

    #[test]
    fn what_no_pair_has_room_for_is_shown_through_the_whole_heap_for_good() {
        let bytes = 8 * PART - 100;
        // Over three parts; a pair and the part beside it; two pairs; a pair and a part that is in none.
        let pair = |first: usize| {
            let mut lot = Lot::new(8);
            lot.stands(Block::Pair(first));
            lot
        };
        assert_eq!(Lot::new(8).block(2, 4), (Block::Whole, true));
        assert_eq!([pair(3).block(4, 5), pair(3).block(2, 3), pair(3).block(2, 5)], [(Block::Whole, true); 3]);
        let mut lot = pair(3);
        lot.stands(Block::Pair(5));
        assert_eq!(lot.block(4, 5), (Block::Whole, true));
        // From then on everything is, and it is no news any more.
        assert!(lot.stands(Block::Whole) && !lot.stands(Block::Whole));
        assert_eq!([lot.block(0, 0), lot.block(3, 4), lot.block(0, 7)], [(Block::Whole, false); 3]);
        assert_eq!(lot.reach(bytes), (0, 2, true, bytes));
        // (The last part is the short one.)
        let mut last = Lot::new(8);
        last.stands(Block::Part(7));
        assert_eq!(last.reach(bytes), (1, 0, false, PART - 100));
    }

    /// Where nobody asks for parts a heap of the engine's is one piece with memory, as it always was, and the renderer is told of no block in it.
    #[test]
    fn a_heap_that_is_not_in_parts_is_one_piece() {
        let at = made(4 * PAGE, 2 << 20, false).unwrap();
        assert!(at.is_multiple_of(2 << 20));
        assert_eq!(around(at + 4 * PAGE - 1).map(|piece| (piece.from, piece.to)), Some((at, at + 4 * PAGE)));
        assert!(block(at, at + 8).is_none());
        // SAFETY: memory of this test's: it is there to its last byte.
        unsafe { ((at + 4 * PAGE - 1) as *mut u8).write(5) };
    }

    #[test]
    fn pieces_stay_on_a_radeon_that_is_asked_to_keep_them() {
        assert_eq!([None, Some("0"), Some("x"), Some("3072"), Some(" 1 ")].map(|asked| stay_for(true, asked)), [0, 0, 0, 3 << 30, u64::MAX]);
        assert_eq!([None, Some("3072"), Some("1")].map(|asked| stay_for(false, asked)), [0; 3]);
        // As many as there is room for, and a smaller one still after one that was too large.
        let kept = AtomicU64::new(0);
        assert_eq!([60, 50, 40, 1].map(|bytes| stays(&kept, 100, bytes)), [true, false, true, false]);
        assert!(!stays(&AtomicU64::new(0), 0, 0) && stays(&kept, u64::MAX, 1 << 40));
    }

    #[test]
    fn new_pieces_go_only_where_none_stays_and_the_card_is_no_radeon() {
        assert!(go(0, false, false));
        assert!(![(1 << 30, false, false), (u64::MAX, false, false), (0, true, false), (0, false, true)].into_iter().any(|(most, radeon, wine)| go(most, radeon, wine)));
    }

    #[test]
    fn all_radeons_keep_pieces_only_with_the_switch_and_within_ram() {
        assert_eq!(stay_on_all_radeons(false, true, false, || unreachable!("off by default")), 0);
        assert_eq!(stay_on_all_radeons(true, false, false, || unreachable!("non-radeon")), 0);
        assert_eq!(stay_on_all_radeons(true, true, true, || unreachable!("wine")), 0);
        assert_eq!([8u64, 12, 16, 32].map(|gib| stay_on_all_radeons(true, true, false, || gib << 30)), [2 << 30, 3 << 30, 3 << 30, 3 << 30]);
        assert_eq!(stay_on_all_radeons(true, true, false, || 0), 3 << 30);
    }

    #[test]
    fn pieces_stay_by_themselves_on_an_rx_9000_with_rays_alone() {
        assert_eq!(stay_by_themselves(false, || unreachable!("nobody asks how much the PC has")), 0);
        assert_eq!([8u64, 16, 32].map(|gib| stay_by_themselves(true, || gib << 30)), [2 << 30, 4 << 30, u64::MAX]);
        assert_eq!(stay_by_themselves(true, || 0), 4 << 30);
    }

    #[test]
    fn only_a_radeon_lost_with_pieces_away_has_them_in_reach_the_next_time() {
        assert!(says_something(true, true, false, 0) && says_something(true, true, false, 4 << 30));
        // Not without the switch, on no other card, not under Wine, and not where all of them were in reach.
        assert!(![(false, true, false, 0), (true, false, false, 0), (true, true, true, 0), (true, true, false, u64::MAX)]
            .into_iter()
            .any(|(wanted, amds, wine, most)| says_something(wanted, amds, wine, most)));
    }

    #[test]
    fn an_address_leads_to_its_piece() {
        let at = new(3 * PAGE + 1, 2 << 20).unwrap();
        assert!(at.is_multiple_of(2 << 20) && at >= 1 << 32 && at + 4 * PAGE < 1 << 40);
        let piece = around(at + 4 * PAGE - 1).unwrap();
        assert_eq!((piece.from, piece.to), (at, at + 4 * PAGE));
        assert!(around(at - 1).is_none_or(|p| p.from != at) && around(at + 4 * PAGE).is_none_or(|p| p.from != at));
        // SAFETY: memory of this test's: it is there to its last byte, and empty.
        unsafe {
            let last = (at + 4 * PAGE - 1) as *mut u8;
            assert_eq!(last.read(), 0);
            last.write(5);
        }
    }

    #[test]
    fn pieces_fill_a_range_in_any_order() {
        let at = range(16 * PAGE, 0, false).unwrap();
        // From the middle, up to its neighbours, at both ends, and one that is all there is between two others.
        for (first, pages) in [(6, 2), (8, 1), (0, 1), (15, 1), (3, 3), (1, 2)] {
            assert!(around(at + first * PAGE).is_none() && fill(at + first * PAGE, pages * PAGE), "pages {first} to {}", first + pages);
            let piece = around(at + (first + pages) * PAGE - 1).unwrap();
            assert_eq!((piece.from, piece.to), (at + first * PAGE, at + (first + pages) * PAGE));
            // SAFETY: memory of this test's.
            unsafe { ((at + first * PAGE) as *mut usize).write(first) };
        }
        assert!(around(at + 9 * PAGE).is_none() && around(at + 14 * PAGE).is_none());
        // SAFETY: as above.
        assert!([0, 1, 3, 6, 8, 15].iter().all(|&first| unsafe { ((at + first * PAGE) as *const usize).read() } == first));
    }
}
