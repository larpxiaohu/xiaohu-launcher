//! The game's memory ("Memory" in docs/PC_SYSTEM.md): ranges of addresses from Windows, with memory behind what is in use.
//!
//! The console's program puts its ranges together from pages of 64 KiB by hand, some of them at two addresses, one for each processor. Here a
//! range is a range: the heaps have memory at once, in pieces the card can be shown ([`pieces`]), what is streamed gets it as it comes
//! ([`super::streamed`]), the heap both processors use as it is handed out, and the pool of the render targets has none: each of those is a
//! texture on the card, and its address no more than a name.
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, Once, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_COMMITMENT_LIMIT, GetLastError, S_OK};
use windows::Win32::System::Memory::{
    MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_DECOMMIT, MEM_EXTENDED_PARAMETER, MEM_RESERVE,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VIRTUAL_ALLOCATION_TYPE, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualProtect,
};
use windows::core::HRESULT;

use super::imports::Ours;
use super::{pieces, trim};
use crate::render::promise;
use crate::render::slow::{self, On};

pub(super) const PAGE: usize = 64 << 10;

/// The game packs some addresses into 40 bits; what lies below 4 GiB is left to those who need it.
const LOWEST: usize = 1 << 32;
const HIGHEST: usize = (1 << 40) - 1;

/// New addresses the game can name, which begin on `align` (0: on a page of 64 KiB).
fn addresses(bytes: usize, align: usize, kind: VIRTUAL_ALLOCATION_TYPE) -> Option<usize> {
    let mut limits = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: LOWEST as *mut c_void,
        HighestEndingAddress: HIGHEST as *mut c_void,
        Alignment: align,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements.0 as u64;
    parameter.Anonymous2.Pointer = (&raw mut limits).cast();
    let access = if kind.contains(MEM_COMMIT) { PAGE_READWRITE } else { PAGE_NOACCESS };
    // SAFETY: new addresses of Windows' choice; the limits live through the call.
    let at = unsafe { VirtualAlloc2(None, None, bytes, kind, access.0, Some(&mut [parameter])) } as usize;
    if at == 0 {
        tracing::error!("memory: Windows gave no range of {bytes:#x} bytes: {}", windows::core::Error::from_thread());
    }
    (at != 0).then_some(at)
}

/// A range of addresses that begins on `align` (0: on a page of 64 KiB), with memory behind all of it or none.
pub(super) fn range(bytes: usize, align: usize, memory: bool) -> Option<usize> {
    addresses(bytes, align, if memory { MEM_RESERVE | MEM_COMMIT } else { MEM_RESERVE })
}

/// Memory behind whole pages of a range; what is there stays as it is. If Windows has none left, it is asked again for a while: it makes the page file
/// larger meanwhile, and textures that are only kept on the card go ([`promise`]).
pub(super) fn commit(at: usize, bytes: usize) -> bool {
    let began = Instant::now();
    // SAFETY: pages of a range of ours ([`range`]).
    let done = again(|| !unsafe { VirtualAlloc(Some(at as *const c_void), bytes, MEM_COMMIT, PAGE_READWRITE) }.is_null(), || {
        // SAFETY: the thread's own last error.
        unsafe { GetLastError() == ERROR_COMMITMENT_LIMIT }
    });
    if !done {
        tracing::error!("memory: Windows gave none for {bytes:#x} bytes at {at:#x}: {}", windows::core::Error::from_thread());
    }
    slow::spent(On::Memory, began.elapsed());
    done
}

/// Does what `gets` memory again and again while there is `none` left, for [`PATIENCE`] at the most. Where that was in vain, nobody waits like that for
/// some seconds: the game would stand still.
fn again(mut gets: impl FnMut() -> bool, none: impl Fn() -> bool) -> bool {
    const PATIENCE: Duration = Duration::from_secs(2);
    const PAUSE: Duration = Duration::from_millis(50);
    const REST: Duration = Duration::from_secs(20);
    static VAIN: Mutex<Option<Instant>> = Mutex::new(None);
    if gets() {
        return true;
    }
    if !none() {
        return false;
    }
    promise::refused();
    if VAIN.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|last| last.elapsed() < REST) {
        return false;
    }
    let began = Instant::now();
    while began.elapsed() < PATIENCE {
        std::thread::sleep(PAUSE);
        if gets() {
            tracing::warn!("memory: Windows had none left for {} ms", began.elapsed().as_millis());
            return true;
        }
        if !none() {
            return false;
        }
    }
    *VAIN.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    promise::in_vain();
    // (What follows says why, by the last error.)
    gets()
}

const HISTORY: usize = 256;

fn repeats(recent: &mut VecDeque<(usize, usize)>, at: usize, bytes: usize) -> usize {
    let count = recent.iter().filter(|&&range| range == (at, bytes)).count();
    if recent.len() == HISTORY {
        recent.pop_front();
    }
    recent.push_back((at, bytes));
    count
}

/// Gives it back, and what was in it is gone.
pub(super) fn empty(at: usize, bytes: usize) {
    let began = Instant::now();
    // SAFETY: pages of a range of ours that nobody uses any more (the caller's).
    if let Err(e) = unsafe { VirtualFree(at as *mut c_void, bytes, MEM_DECOMMIT) } {
        static RECENT: Mutex<VecDeque<(usize, usize)>> = Mutex::new(VecDeque::new());
        let prior = {
            let mut recent = RECENT.lock().unwrap_or_else(PoisonError::into_inner);
            repeats(&mut recent, at, bytes)
        };
        let held = crate::render::space::retained(at, bytes, began);
        tracing::error!(
            "memory: {bytes:#x} bytes at {at:#x} did not go back: {e}, \
             same range in previous {HISTORY} failures: {prior}, retained address heaps: {held}"
        );
    }
    slow::spent(On::Memory, began.elapsed());
}

/// In place of the console's function for ranges of addresses. The game also says there which processor uses the range and how, which makes no
/// difference on a PC.
extern "system" fn region(at: usize, bytes: usize, kind: u32, by: u64, access: u32) -> usize {
    /// Pages of 2 MiB; with the other, of 64 KiB.
    const LARGE: u32 = 0x2000_0000;
    const MIDDLE: u32 = 0x40_0000;
    /// How the game asks for the heap that both processors use, and for its others.
    const SHARED: (u64, u32) = (0x283, 0x2404);
    const OTHERS: (u64, u32) = (0x183, 0x2_2004);
    if at != 0 {
        tracing::error!("memory: the game wants {bytes:#x} bytes at {at:#x} ({kind:#x}, {by:#x}, {access:#x}), and nothing of ours does that");
        return 0;
    }
    let align = if kind & (LARGE | MIDDLE) == LARGE { 2 << 20 } else { 0 };
    let new = match (by, access) {
        SHARED => Heap::new(bytes, align).map(|heap| HEAP.get_or_init(|| heap).at),
        // (In parts for the card where that is asked for: `XIAOHU_NATIVE_PC_HEAP_PARTS`.)
        OTHERS => pieces::heap(bytes, align, out()),
        _ => range(bytes, align, kind & MEM_COMMIT.0 != 0),
    };
    new.unwrap_or(0)
}

// ---- The heap both processors use ----------------------------------------------------------------------------------------------------------

/// It gets memory in pieces of this size. (The card is shown a piece as a whole, which then stays in the computer's memory.)
const PIECE: usize = 16 << 20;

/// It has more addresses than anything the game puts there needs, and a piece of memory from the first time something in it is handed out. That
/// stays: the card may look at it.
struct Heap {
    at: usize,
    bytes: usize,
    /// For each piece whether it is there.
    filled: Box<[AtomicBool]>,
    /// Somebody puts some there.
    filling: Mutex<()>,
    /// Blocks that lie in two pieces, which the card cannot be shown.
    across: AtomicU64,
}

static HEAP: OnceLock<Heap> = OnceLock::new();

/// `XIAOHU_NATIVE_PC_PIECES_OUT=1` (off by default): what is new in the heap leaves the working set until somebody uses it ([`Heap::goes_out`]). With
/// `XIAOHU_NATIVE_PC_HEAP_PARTS` the engine's own heaps do the same ([`pieces::heap`]).
fn out() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_PIECES_OUT"))
}

/// Bytes of new pieces that left the working set.
static WENT_OUT: AtomicU64 = AtomicU64::new(0);

/// So many bytes went. After 1, 3 and 10 minutes the log says how much of the heap is in the working set: what the part is worth.
fn went_out(bytes: u64) {
    static TELLS: Once = Once::new();
    WENT_OUT.fetch_add(bytes, Relaxed);
    TELLS.call_once(|| {
        let tells = || {
            for wait in [60, 120, 420] {
                std::thread::sleep(Duration::from_secs(wait));
                if let Some(heap) = HEAP.get() {
                    let (there, all) = heap.there();
                    tracing::info!(
                        "memory: pieces out: {} MiB of the heap for both processors left the working set when new; {} of its {} MiB are there now",
                        WENT_OUT.load(Relaxed) >> 20,
                        there >> 20,
                        all >> 20
                    );
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("pc-pieces-out".into()).spawn(tells) {
            tracing::warn!("memory: nobody tells of the pieces that are out: {e}");
        }
    });
}

impl Heap {
    fn new(bytes: usize, align: usize) -> Option<Heap> {
        let at = range(bytes, align.max(PIECE), false)?;
        Some(Heap { at, bytes, filled: (0..bytes.div_ceil(PIECE)).map(|_| AtomicBool::new(false)).collect(), filling: Mutex::new(()), across: AtomicU64::new(0) })
    }

    /// `bytes` at `at` were handed out: there is memory then.
    fn used(&self, at: usize, bytes: usize) -> bool {
        let (from, to) = (at - self.at, (at - self.at + bytes.max(1)).min(self.bytes));
        let (first, last) = (from / PIECE, (to - 1) / PIECE);
        let there = |n: usize| self.filled[n].load(Acquire);
        if !(first..=last).all(there) {
            let _one = self.filling.lock().unwrap_or_else(PoisonError::into_inner);
            let mut n = first;
            while n <= last {
                // (What is missing in a row becomes one piece: so the first block over it lies in one, whatever its size.)
                let end = (n..=last).find(|&n| there(n)).unwrap_or(last + 1);
                if end > n {
                    if !pieces::fill(self.at + n * PIECE, (end * PIECE).min(self.bytes) - n * PIECE) {
                        return false;
                    }
                    // (Before anybody is told that they are there: nobody has written to them then.)
                    if out() && pieces::may_go() {
                        went_out(self.goes_out(n, end));
                    }
                    self.filled[n..end].iter().for_each(|piece| piece.store(true, Release));
                }
                n = end + 1;
            }
        }
        if first != last && pieces::around(at).is_none_or(|piece| piece.to < self.at + to) {
            self.across.fetch_add(1, Relaxed);
        }
        true
    }

    /// New pieces, `first` up to `end`, leave the working set: showing them to the card touched every page ([`pieces`]), used or not, and there they
    /// stay until Windows runs short. How many bytes went.
    ///
    /// It is done before they are written down as there, so nobody has written to them: whoever else is handed a block in them waits for
    /// [`Self::filling`], and the block that brought them here has not been handed out. What goes is empty pages, then, and none that somebody is at work
    /// in. They go as they are, and Windows keeps them ([`trim::take`]): a page comes back when the game touches it or the card is shown the piece
    /// (`MakeResident`), from the page file if Windows has written it there by then. Nothing is freed: the pieces stay committed, and their heaps for the
    /// card too. (Windows could be told to forget them, `MEM_RESET`, and would write none down. Not done: a page the card's side still held then would be
    /// another one than the game's from there on, and nobody has looked whether that can be.)
    fn goes_out(&self, first: usize, end: usize) -> u64 {
        let began = Instant::now();
        let (at, to) = (self.at + first * PIECE, self.at + (end * PIECE).min(self.bytes));
        let went = trim::take(at, to - at);
        slow::spent(On::Memory, began.elapsed());
        went
    }

    /// How many bytes of its pieces are in the working set, and how many they have. It takes its time: each question takes a lock that others want as
    /// well.
    fn there(&self) -> (u64, u64) {
        let (mut there, mut all) = (0, 0);
        for n in (0..self.filled.len()).filter(|&n| self.filled[n].load(Acquire)) {
            let bytes = PIECE.min(self.bytes - n * PIECE);
            there += trim::there(self.at + n * PIECE, bytes);
            all += bytes as u64;
            std::thread::sleep(Duration::from_millis(1));
        }
        (there, all)
    }

    fn line(&self) -> String {
        let pieces = self.filled.iter().filter(|piece| piece.load(Relaxed)).count();
        let out = if out() { format!(", {} MiB of it left the working set when new", WENT_OUT.load(Relaxed) >> 20) } else { String::new() };
        format!("the heap for both processors has {} MiB, {} blocks in two pieces of it{out}", pieces * PIECE >> 20, self.across.load(Relaxed))
    }
}

/// Where the engine keeps such a heap: its first address, the book of what is free, and the size of the pages no block may cross (0: it may), which
/// the engine uses for other memory. And what it does with them.
mod heap {
    pub const AT: usize = 0x20;
    pub const FREE: usize = 0x38;
    pub const PAGES: usize = 0x78;
    pub const LOCK: usize = 0x71B_FA88;
    pub const TAKE: usize = 0x4B40;
    pub const GIVE: usize = 0x4D9_DAB0;
    /// The place for a block, from the heap's beginning on, or `u32::MAX`.
    pub const FIND: usize = 0x10C_A6D0;
    pub const GIVE_BACK: usize = 0x53E_A000;
}

/// The function by which a heap of the engine's hands out memory (0: no room). In the shared one a block lies in one piece, if it fits into one, and
/// has memory then.
extern "system" fn hand_out(object: usize, bytes: usize, align: usize) -> usize {
    let base = super::base();
    // SAFETY: the engine's functions, its lock and its object, as its own function used them.
    unsafe {
        let lock = |rva: usize| std::mem::transmute::<usize, extern "system" fn(usize)>(base + rva)(base + heap::LOCK);
        let find = std::mem::transmute::<usize, extern "system" fn(usize, usize, usize) -> u32>(base + heap::FIND);
        let start = ((object + heap::AT) as *const usize).read();
        let shared = HEAP.get().filter(|shared| shared.at == start);
        lock(heap::TAKE);
        if shared.is_some() {
            ((object + heap::PAGES) as *mut usize).write(if bytes <= PIECE { PIECE } else { 0 });
        }
        let found = find(object + heap::FREE, bytes.max(1), if align == 0 { 16 } else { align });
        lock(heap::GIVE);
        if found == u32::MAX {
            return 0;
        }
        let at = start + found as usize;
        if shared.is_some_and(|shared| !shared.used(at, bytes)) {
            std::mem::transmute::<usize, extern "system" fn(usize, usize)>(base + heap::GIVE_BACK)(object, at);
            return 0;
        }
        at
    }
}

/// What is known of the shared heap, for the log.
pub(crate) fn line() -> String {
    HEAP.get().map_or_else(|| "there is no heap for both processors yet".into(), Heap::line) + &pieces::line()
}

// ---- The render targets' pool --------------------------------------------------------------------------------------------------------------

/// How many pages the game may lay its render targets over at one time: 4 GiB of them. The engine stops the game (int3 at +0x2473E88) where it needs
/// more at once: 2406 MiB for a scene of 3840x2160 with every quality option at its most, so 2 GiB ended each such start, and a third more, 3208 MiB,
/// for one of 5120x2160. They are numbers and addresses, no memory. (The engine reckons with 64 bits: +0x2473E7F.)
const POOL_PAGES: usize = 0x1_0000;
/// The table of the pages' numbers, moved to where that many fit.
static POOL_TABLE: AtomicUsize = AtomicUsize::new(0);

/// The pool as a whole. The pages have numbers, by which the engine sees which targets lie over one another, and nothing else.
extern "system" fn pool() -> u32 {
    // SAFETY: the table [`install`] made.
    let table = unsafe { std::slice::from_raw_parts_mut(POOL_TABLE.load(Relaxed) as *mut u64, POOL_PAGES) };
    table.iter_mut().zip(1..).for_each(|(page, number)| *page = number);
    POOL_PAGES as u32
}
/// The ranges of the pool, each from where to where.
static POOL_RANGES: RwLock<Vec<[usize; 2]>> = RwLock::new(Vec::new());

pub(crate) extern "system" fn pool_range(bytes: usize) -> usize {
    let Some(at) = range(bytes, 0, false) else { return 0 };
    POOL_RANGES.write().unwrap_or_else(PoisonError::into_inner).push([at, at + bytes]);
    at
}

/// An address of the pool's, where the processor has no memory: what lies there is the card's alone.
pub(crate) fn in_pool(at: u64) -> bool {
    POOL_RANGES.read().unwrap_or_else(PoisonError::into_inner).iter().any(|[from, to]| (*from as u64..*to as u64).contains(&at))
}
/// The engine lays page `number` of the pool behind the 64 KiB at `at`. Ours are textures by themselves: this is only to know which of them the console has in
/// the same memory ([`pool_pages_of`], and [`pool_pages`] for the log).
extern "system" fn pool_page(at: usize, number: u64) {
    if pool_is_told() || crate::render::wants_pool_pages() {
        let before = POOL_MAPPED.lock().unwrap_or_else(PoisonError::into_inner).insert(at / PAGE, number);
        if before.is_some_and(|n| n != number) {
            POOL_MOVED.fetch_add(1, Relaxed);
            POOL_MOVED_IN.store(crate::render::frame_now(), Relaxed);
        }
    }
}

/// Which page lies behind which 64 KiB of the pool's addresses, if somebody wants to know; how often another came there later, and in which frame at last.
static POOL_MAPPED: Mutex<BTreeMap<usize, u64>> = Mutex::new(BTreeMap::new());
static POOL_MOVED: AtomicU64 = AtomicU64::new(0);
static POOL_MOVED_IN: AtomicU32 = AtomicU32::new(0);

/// The frame in which another page came behind an address of the pool's at last (0: never). What was written until then may lie on other pages than those known now.
pub(crate) fn pool_moved_in() -> u32 {
    POOL_MOVED_IN.load(Relaxed)
}

/// The numbers of the pages behind `bytes` at `at` in the pool, rising. `None`: nobody knows them all, or two are the same, or one is none of the table's
/// ([`pool`]): then they are no pages' numbers.
pub(crate) fn pool_pages_of(at: u64, bytes: u64) -> Option<Box<[u64]>> {
    if bytes == 0 || !in_pool(at) {
        return None;
    }
    pages_of(&POOL_MAPPED.lock().unwrap_or_else(PoisonError::into_inner), at, bytes)
}

fn pages_of(mapped: &BTreeMap<usize, u64>, at: u64, bytes: u64) -> Option<Box<[u64]>> {
    let (first, last) = (at as usize / PAGE, at.checked_add(bytes - 1)? as usize / PAGE);
    let mut pages: Vec<u64> = mapped.range(first..=last).map(|(_, &number)| number).collect();
    pages.sort_unstable();
    let known = pages.len() == last - first + 1 && pages.windows(2).all(|two| two[0] != two[1]) && pages.last().is_some_and(|&n| n <= POOL_PAGES as u64);
    known.then(|| pages.into())
}

/// `XIAOHU_NATIVE_POOL_PAGES=1`: the log says how many pages the engine would have needed for what we give memory of its own.
pub(crate) fn pool_is_told() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_POOL_PAGES"))
}

/// For the log: `all` are things in the engine's memory, each with its address, its bytes there and the bytes it has on the card. Of those in the pool: how
/// much they have on the card, how many addresses they lie over, how many different pages are behind those, and how many the pool has in all.
pub(crate) fn pool_pages(what: &str, all: impl Iterator<Item = (u64, u64, u64)>) -> String {
    let mapped = POOL_MAPPED.lock().unwrap_or_else(PoisonError::into_inner);
    let [n, card, addresses, pages, bare] = behind(&mapped, all.filter(|&(at, ..)| in_pool(at)));
    let whole = mapped.values().collect::<HashSet<_>>().len() as u64;
    let mib = |pages: u64| pages * PAGE as u64 >> 20;
    format!(
        "; the engine's pool: {n} {what} with {} MiB on the card lie over {} MiB of addresses and {} MiB of pages ({} MiB without a page); {} MiB of pages in all, {} times another came behind an address (frame {} the last)",
        card >> 20,
        mib(addresses),
        mib(pages),
        mib(bare),
        mib(whole),
        POOL_MOVED.load(Relaxed),
        pool_moved_in()
    )
}

/// How many there are, their bytes on the card, and in pages of 64 KiB: the different addresses, the different pages behind them, and addresses without one.
fn behind(mapped: &BTreeMap<usize, u64>, all: impl Iterator<Item = (u64, u64, u64)>) -> [u64; 5] {
    let (mut n, mut card, mut addresses) = (0, 0, HashSet::new());
    for (at, bytes, on_card) in all.filter(|a| a.1 != 0) {
        (n, card) = (n + 1, card + on_card);
        addresses.extend(at as usize / PAGE..=(at + bytes - 1) as usize / PAGE);
    }
    let pages: HashSet<u64> = addresses.iter().filter_map(|at| mapped.get(at).copied()).collect();
    let bare = addresses.iter().filter(|at| !mapped.contains_key(at)).count();
    [n, card, addresses.len() as u64, pages.len() as u64, bare as u64]
}

// ---- The block of the frames' data ---------------------------------------------------------------------------------------------------------

/// Where the engine keeps the block: its device, the block and how much of it comes before the frames' data, the object for the three parts
/// of those and the parts themselves.
mod place {
    pub const DEVICE: usize = 0x75D_F048;
    pub const BLOCK: usize = 0x75D_F188;
    pub const BEFORE: usize = 0x75D_F190;
    pub const OBJECT: usize = 0x75D_F0E8;
    pub const PARTS: [usize; 3] = [0x75D_F140, 0x75D_F148, 0x75D_F150];
    /// The first part once more.
    pub const FIRST: usize = 0x75D_F138;
    /// The engine's description of a buffer.
    pub const DESCRIBE: usize = 0x32_0090;
    pub const RESOURCE: usize = 0x63F_A690;
}

/// Sets the block up: two parts the engine keeps to itself, then the three of the frames' data, with a buffer over them. (Those move into the
/// renderer's memory before anything is written, see `render::hooks::arena`.)
extern "system" fn frames(own: usize, more: usize, first: usize, second: usize, third: usize) -> bool {
    let (before, of_frames) = (own + more, first + second + third);
    let Some(block) = range(before + of_frames, 0, true) else { return false };
    let base = super::base();
    let parts = [block + before, block + before + first, block + before + first + second];
    /// A plain buffer, as Direct3D describes it.
    #[repr(C)]
    struct Buffer {
        kind: u32,
        align: u64,
        bytes: u64,
        height: u32,
        depth_and_mips: [u16; 2],
        format: u32,
        samples: [u32; 2],
        layout: u32,
        flags: u32,
        more: [u32; 3],
    }
    let buffer = Buffer { kind: 1, align: 0, bytes: of_frames as u64, height: 1, depth_and_mips: [1; 2], format: 0, samples: [1, 0], layout: 1, flags: 0x2_0004, more: [0; 3] };
    let mut made = 0usize;
    // SAFETY: the engine's own variables, device and function, as its function used them; it runs once, before anything reads them.
    unsafe {
        let write = |rva: usize, value: usize| ((base + rva) as *mut usize).write(value);
        write(place::BLOCK, block);
        write(place::BEFORE, before);
        write(place::FIRST, parts[0]);
        place::PARTS.iter().zip(parts).for_each(|(&rva, at)| write(rva, at));
        let device = ((base + place::DEVICE) as *const *const *const usize).read();
        type Placed = extern "system" fn(*const *const usize, usize, *const Buffer, u32, usize, usize, *mut usize) -> HRESULT;
        let placed = std::mem::transmute::<usize, Placed>((*device).add(0x428 / 8).read());
        let done = placed(device, parts[0], &buffer, u32::MAX, 0, base + place::RESOURCE, &mut made);
        if done.is_err() {
            tracing::error!("memory: no buffer over the frames' data: {done}");
            return false;
        }
        type Describe = extern "system" fn(usize, u32, u32, u32, u32, u8, u8, u8);
        let describe = std::mem::transmute::<usize, Describe>(base + place::DESCRIBE);
        describe(base + place::OBJECT, (of_frames / 4) as u32, 4, 1, 0x19F, 1, 0x27, 0);
        write(place::OBJECT + 0x20, made);
        write(place::OBJECT + 0x38, parts[0]);
    }
    true
}

/// What to do with the inner whole pages of the frames' old block once `crate::render::engine::move_frames` has moved it
/// (`XIAOHU_NATIVE_PC_FRAMES_OLD_BLOCK`: `watch`, `1`, or off by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OldBlock {
    Keep,
    Watch,
    Decommit,
}

fn old_block_mode(said: Option<&str>) -> OldBlock {
    match said.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "watch" => OldBlock::Watch,
        "1" => OldBlock::Decommit,
        _ => OldBlock::Keep,
    }
}

/// The inner whole 4 KiB pages strictly inside `[at, at + bytes)`, or `None` if none fit.
fn inner_pages(at: usize, bytes: usize) -> Option<(usize, usize)> {
    const OS_PAGE: usize = 4096;
    let start = at.checked_next_multiple_of(OS_PAGE)?;
    let end = at.checked_add(bytes)? & !(OS_PAGE - 1);
    (end > start).then_some((start, end - start))
}

fn apply_old_block(at: usize, bytes: usize, mode: OldBlock) {
    if mode == OldBlock::Keep {
        return;
    }
    let Some((start, len)) = inner_pages(at, bytes) else {
        tracing::warn!("memory: frames' old block {bytes:#x} bytes at {at:#x} has no inner whole pages to touch");
        return;
    };
    match mode {
        OldBlock::Keep => {}
        OldBlock::Watch => {
            let mut was = PAGE_PROTECTION_FLAGS::default();
            // SAFETY: whole 4 KiB pages strictly inside the moved frames' block of ours ([`frames`]).
            match unsafe { VirtualProtect(start as *const c_void, len, PAGE_NOACCESS, &mut was) } {
                Ok(()) => tracing::info!(
                    "memory: frames' old block set to PAGE_NOACCESS: {start:#x}+{len:#x} ({} MiB; XIAOHU_NATIVE_PC_FRAMES_OLD_BLOCK=watch)",
                    len >> 20
                ),
                Err(e) => tracing::error!("memory: frames' old block {start:#x}+{len:#x} did not become PAGE_NOACCESS: {e}"),
            }
        }
        OldBlock::Decommit => {
            // SAFETY: whole 4 KiB pages strictly inside the moved frames' block of ours ([`frames`]); the range stays reserved.
            match unsafe { VirtualFree(start as *mut c_void, len, MEM_DECOMMIT) } {
                Ok(()) => tracing::info!(
                    "memory: frames' old block decommitted: {start:#x}+{len:#x} ({} MiB; XIAOHU_NATIVE_PC_FRAMES_OLD_BLOCK=1)",
                    len >> 20
                ),
                Err(e) => tracing::error!("memory: frames' old block {start:#x}+{len:#x} did not go back: {e}"),
            }
        }
    }
}

/// Handles the frames' old block after `crate::render::engine::move_frames` succeeded, as `XIAOHU_NATIVE_PC_FRAMES_OLD_BLOCK` asks.
pub(crate) fn frames_old_block(at: usize, bytes: usize) {
    apply_old_block(at, bytes, old_block_mode(std::env::var("XIAOHU_NATIVE_PC_FRAMES_OLD_BLOCK").ok().as_deref()));
}

// ---- Small things --------------------------------------------------------------------------------------------------------------------------

unsafe extern "C" {
    fn _aligned_malloc(bytes: usize, align: usize) -> *mut c_void;
    fn _aligned_free(at: *mut c_void);
}

/// Pieces the game gave back, for the next that wants as many bytes: the card may have been shown one, and it stays open.
static GIVEN_BACK: Mutex<Vec<pieces::Piece>> = Mutex::new(Vec::new());

/// The allocator beneath the game's own. The alignment is in the attributes, as a power of two. What it is asked for is whole pages of 64 KiB, some
/// of them for the card, fifteen times or so while the game starts: each is a piece of its own.
extern "system" fn plain(bytes: usize, attributes: u64) -> *mut c_void {
    let align = 1usize << (attributes >> 24 & 0x1F).max(4);
    if align < PAGE {
        // SAFETY: a plain allocation.
        return unsafe { _aligned_malloc(bytes, align) };
    }
    let mut back = GIVEN_BACK.lock().unwrap_or_else(PoisonError::into_inner);
    let fits = |piece: &pieces::Piece| piece.to - piece.from == bytes.next_multiple_of(PAGE) && piece.from.is_multiple_of(align);
    match back.iter().position(fits) {
        Some(n) => back.swap_remove(n).from as *mut c_void,
        None => pieces::new(bytes.max(1), align).unwrap_or(0) as *mut c_void,
    }
}
extern "system" fn plain_back(at: *mut c_void, _attributes: u64) {
    match pieces::around(at as usize) {
        Some(piece) => GIVEN_BACK.lock().unwrap_or_else(PoisonError::into_inner).push(piece),
        // SAFETY: from [`plain`], or nothing.
        None => unsafe { _aligned_free(at) },
    }
}

/// (How much of its address space the console's program wants the card to see: all, here.)
extern "system" fn all_of_it(_: usize) -> HRESULT {
    S_OK
}

/// The game's own allocator, which stood behind the console's names for one (its program names them as `__XMemAllocationHooks__`).
const ALLOCATE: usize = 0x4DE_B420;
const FREE: usize = 0x4E3_8EC0;

/// Bytes and what kind of them, and back.
pub(crate) type Allocate = extern "system" fn(usize, u64) -> *mut c_void;
pub(crate) type Free = extern "system" fn(*mut c_void, u64);

/// The game's own allocator.
///
/// # Safety
/// The game's program is mapped at `base`, of the build this is for, for good.
pub(crate) unsafe fn allocator(base: usize) -> (Allocate, Free) {
    // SAFETY: two functions of that program, with these signatures.
    unsafe { (std::mem::transmute::<usize, Allocate>(base + ALLOCATE), std::mem::transmute::<usize, Free>(base + FREE)) }
}

/// What stands in the game's address slots.
pub(super) fn imports(base: usize) -> Vec<Ours> {
    vec![
        ("xmem.dll", "XMemVirtualAlloc", region as *const () as usize),
        ("xmem.dll", "XMemAlloc", base + ALLOCATE),
        ("xmem.dll", "XMemFree", base + FREE),
        ("xmem.dll", "XMemAllocDefault", plain as *const () as usize),
        ("xmem.dll", "XMemFreeDefault", plain_back as *const () as usize),
        ("d3d12_xs.dll", "D3D12ConfigureVirtualMemoryX", all_of_it as *const () as usize),
    ]
}

/// Sizes in the game's table of its heaps, what stands there and what they get: three of the smaller console's are the larger one's (see
/// [`SHARED_PAGES`]), and the heap both processors use is as large as its allocator can count, for either.
const HEAP_SIZES: [(usize, u64, u64); 5] = [
    (0x618_6258, 0x48A0_0000, 0x4940_0000),
    (0x618_6278, 0x0C20_0000, 0x2330_0000),
    (0x618_6280, 0x1020_0000, 0x2540_0000),
    (0x618_6268, 0x4FD0_0000, 0xF000_0000),
    (0x618_62B8, 0x8970_0000, 0xF000_0000),
];
/// On the smaller console the engine's pools share 220 MiB: each has a range of addresses, and pages are put behind whichever part is in use. On the
/// larger one, and here for either, each has memory of its own. This is where the engine says how many bytes they share (`mov eax, …`).
const SHARED_PAGES: (usize, [u8; 5], [u8; 5]) = (0x221_6BFD, [0xB8, 0x00, 0x00, 0xC0, 0x0D], [0xB8, 0x00, 0x00, 0x00, 0x00]);
/// The table of the pool's pages and the instructions that name it (`lea r11, [table]`).
const TABLE: usize = 0x75E_AEE0;
const TABLE_NAMED: [usize; 3] = [0x247_3FA1, 0x247_4079, 0x247_40EC];

/// # Safety
/// `base` is where the game's program is mapped, of the build this is for, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY (all of it): functions, code and data of the build's, each compared with what it should be before it is written.
    unsafe {
        let replace = |rva: usize, entry: &[u8], ours: usize| super::take("the memory function", base, rva, entry, ours);
        replace(0x1D4_88A0, &[0x56, 0x48, 0x83, 0xEC, 0x20], pool as *const () as usize)?;
        replace(0x5EB_1FA0, &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCA], pool_range as *const () as usize)?;
        replace(0x247_4660, &[0x48, 0x83, 0xEC, 0x28, 0x4C, 0x8D, 0x44, 0x24, 0x20], pool_page as *const () as usize)?;
        replace(0x1E8_6440, &[0x55, 0x41, 0x57, 0x41, 0x56], frames as *const () as usize)?;
        replace(0x221_A620, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28], hand_out as *const () as usize)?;
        for (rva, was, gets) in HEAP_SIZES {
            xiaohu_native_loader::patch(base + rva, &was.to_le_bytes(), &gets.to_le_bytes()).map_err(|e| format!("a heap's size at +{rva:x}: {e}"))?;
        }
        let (rva, was, gets) = SHARED_PAGES;
        xiaohu_native_loader::patch(base + rva, &was, &gets).map_err(|e| format!("the pools' shared pages: {e}"))?;
        let table = xiaohu_native_loader::near_data(base + TABLE, POOL_PAGES * 8).map_err(|e| format!("the pool's table: {e}"))?;
        for rva in TABLE_NAMED {
            let named = |at: usize| {
                let mut code = [0x4C, 0x8D, 0x1D, 0, 0, 0, 0];
                code[3..].copy_from_slice(&((at as i64 - (base + rva + 7) as i64) as i32).to_le_bytes());
                code
            };
            xiaohu_native_loader::patch(base + rva, &named(base + TABLE), &named(table)).map_err(|e| format!("the pool's table at +{rva:x}: {e}"))?;
        }
        POOL_TABLE.store(table, Relaxed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Memory::{MEM_RELEASE, MEMORY_BASIC_INFORMATION, VirtualQuery};

    use super::*;

    fn is_there(at: usize) -> bool {
        let mut what = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: asks about an address, into a place of ours.
        unsafe { VirtualQuery(Some(at as *const c_void), &mut what, size_of_val(&what)) };
        what.State == MEM_COMMIT && what.Protect == PAGE_READWRITE
    }

    #[test]
    fn things_that_share_pages_are_counted_once() {
        const P: u64 = PAGE as u64;
        // Addresses 10 to 13 and 20 to 23 show the same four pages, 30 another; nothing is behind 40.
        let mapped: BTreeMap<usize, u64> = (0..4).flat_map(|n| [(10 + n, 100 + n as u64), (20 + n, 100 + n as u64)]).chain([(30, 7)]).collect();
        let all = [(10 * P, 4 * P, 5 * P), (20 * P + 256, 3 * P, 3 * P), (30 * P, 1, P), (40 * P, P, P), (50 * P, 0, P)];
        assert_eq!(behind(&mapped, all.into_iter()), [4, 10 * P, 4 + 4 + 1 + 1, 4 + 1, 1]);
        assert_eq!(behind(&mapped, std::iter::empty()), [0; 5]);
    }

    #[test]
    fn memory_is_asked_for_again_while_windows_has_none() {
        let mut asked = 0;
        let mut at_the = |n: u32| {
            asked += 1;
            asked >= n
        };
        assert!(again(|| at_the(4), || true), "it came the fourth time");
        assert_eq!(asked, 4);
        // Refused for another reason: at once, and once.
        let mut asked = 0;
        let mut never = || {
            asked += 1;
            false
        };
        assert!(!again(&mut never, || false));
        // In vain: for a while the first time, and not at all right after that.
        let began = Instant::now();
        assert!(!again(&mut never, || true) && began.elapsed() >= Duration::from_secs(2));
        let began = Instant::now();
        assert!(!again(&mut never, || true) && began.elapsed() < Duration::from_secs(1));
        assert!(asked > 3);
    }

    #[test]
    fn decommit_repeats_are_for_the_same_range() {
        let mut recent = VecDeque::new();
        let mut failed = |at, bytes| repeats(&mut recent, at, bytes);
        assert_eq!(failed(PAGE, PAGE), 0);
        assert_eq!(failed(2 * PAGE, PAGE), 0);
        assert_eq!(failed(PAGE, 2 * PAGE), 0);
        assert_eq!(failed(PAGE, PAGE), 1);
        assert_eq!(failed(PAGE, PAGE), 2);
        for _ in 0..HISTORY {
            failed(2 * PAGE, PAGE);
        }
        assert_eq!(failed(PAGE, PAGE), 0);
        assert_eq!(recent.len(), HISTORY);
    }

    #[test]
    fn ranges_lie_where_the_game_can_name_them() {
        let plain = region(0, 0x30_0000, 0x2000_3000, 0x181, 4);
        assert!(plain >= LOWEST && plain + 0x30_0000 <= HIGHEST && plain.is_multiple_of(2 << 20) && is_there(plain));
        let none = region(0, 24 << 30, 0x2040_2000, 0x21, 4);
        assert!(none >= LOWEST && none.is_multiple_of(PAGE) && !is_there(none));
        assert!(commit(none + PAGE, PAGE) && is_there(none + PAGE) && !is_there(none + 2 * PAGE));
        // SAFETY: memory from the line above.
        unsafe { ((none + PAGE) as *mut u8).write(1) };
        empty(none + PAGE, PAGE);
        assert!(!is_there(none + PAGE));
        assert_eq!(region(plain, PAGE, 0x1000, 0, 4), 0);
        for at in [plain, none] {
            // SAFETY: ranges of this test's.
            unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) }.unwrap();
        }
    }

    #[test]
    fn the_shared_heap_has_memory_where_it_is_handed_out() {
        // (Its last piece is a short one.)
        let bytes = 20 * PIECE + 3 * PAGE;
        let heap = Heap::new(bytes, 2 << 20).unwrap();
        let at = heap.at;
        let there = || (0..=20).filter(|n| is_there(at + n * PIECE)).collect::<Vec<_>>();
        assert!(at.is_multiple_of(PIECE) && there().is_empty());
        assert!(heap.used(at + PIECE - 16, 16) && heap.used(at + PAGE, 100) && heap.used(at, 0));
        assert_eq!((there(), heap.across.load(Relaxed)), (vec![0], 0));
        // The first block over several has them in one, the next over that one and another does not.
        let ends = |n: usize| pieces::around(at + n * PIECE).map(|piece| ((piece.from - at) / PIECE, (piece.to - at) / PIECE));
        assert!(heap.used(at + 3 * PIECE + 5, 2 * PIECE) && ends(4) == Some((3, 6)) && heap.across.load(Relaxed) == 0);
        assert!(heap.used(at + 2 * PIECE + 5, 5 * PIECE) && ends(2) == Some((2, 3)) && ends(5) == Some((3, 6)) && ends(7) == Some((6, 8)));
        assert_eq!((there(), heap.across.load(Relaxed)), (vec![0, 2, 3, 4, 5, 6, 7], 1));
        assert!(heap.used(at + bytes - 16, 16) && is_there(at + bytes - 1) && pieces::around(at + bytes - 1).unwrap().to == at + bytes);
        assert_eq!(heap.line(), "the heap for both processors has 128 MiB, 1 blocks in two pieces of it");
    }

    #[test]
    fn new_pieces_of_the_shared_heap_leave_the_working_set_and_come_back_as_they_are_used() {
        let heap = Heap::new(4 * PIECE, 0).unwrap();
        let (at, both) = (heap.at, 2 * PIECE as u64);
        // Two pieces in one, for a block that begins in the first and ends in the second.
        assert!(heap.used(at + PIECE - 4096, 8192) && heap.there().1 == both);
        // As when the card is shown them: the first byte of every page is read and written back.
        for page in (at..at + 2 * PIECE).step_by(4096) {
            // SAFETY: memory of this test's.
            unsafe { (page as *mut u8).write_volatile((page as *const u8).read_volatile()) };
        }
        assert!(heap.there().0 >= both / 4 * 3);
        assert!(heap.goes_out(0, 2) >= both / 4 * 3 && heap.there().0 <= both / 4);
        // What is written from then on brings back no more than its own pages; the rest is as empty as it was.
        let (block, bytes) = (at + PIECE - 4096, 8192);
        // SAFETY: as above.
        unsafe {
            (0..bytes).for_each(|i| ((block + i) as *mut u8).write((i * 7 + 1) as u8));
            assert!((0..bytes).all(|i| ((block + i) as *const u8).read() == (i * 7 + 1) as u8));
            assert_eq!([((at + 5 * 4096) as *const u8).read(), ((at + 2 * PIECE - 1) as *const u8).read()], [0, 0]);
        }
        let there = heap.there().0;
        assert!(there >= bytes as u64 && there <= both / 4 + 4 * 4096, "{there}");
    }

    #[test]
    fn the_games_heaps_are_pieces() {
        for (by, access, piece) in [(0x183, 0x2_2004, true), (0x283, 0x2004, false), (0x181, 4, false)] {
            let at = region(0, 0x30_0000, 0x2000_3000, by, access);
            assert!(is_there(at) && at.is_multiple_of(2 << 20));
            assert_eq!(pieces::around(at).map(|p| (p.from, p.to)), piece.then_some((at, at + 0x30_0000)));
        }
    }

    #[test]
    fn the_render_targets_have_room_for_the_largest_scene() {
        let mut table = vec![0u64; POOL_PAGES];
        POOL_TABLE.store(table.as_mut_ptr() as usize, Relaxed);
        let pages = pool() as usize;
        POOL_TABLE.store(0, Relaxed);
        assert!(pages == table.len() && pages << 16 > 2406 << 20);
        assert!(table.iter().zip(1..).all(|(page, number)| *page == number));
    }

    #[test]
    fn the_pages_behind_a_target_are_known_or_nothing_is() {
        const P: u64 = PAGE as u64;
        // (Not in their order, as the engine gives them.)
        let mapped: BTreeMap<usize, u64> = [(10, 7), (11, 3), (12, 9), (14, 5), (15, 5), (16, 1), (18, POOL_PAGES as u64 + 1)].into();
        let of = |at, bytes| pages_of(&mapped, at, bytes).map(Vec::from);
        assert_eq!(of(10 * P, 3 * P), Some(vec![3, 7, 9]));
        assert_eq!((of(11 * P, 1), of(11 * P + 256, P)), (Some(vec![3]), Some(vec![3, 9])));
        // One without a page, one page twice, nothing at all, and a number the table does not have.
        assert_eq!([of(12 * P, 2 * P), of(14 * P, 2 * P), of(20 * P, P), of(18 * P, P)], [None, None, None, None]);
        // (What nobody knows the size of.)
        assert_eq!(of(10 * P, u64::MAX), None);
        assert!(pool_pages_of(10 * P, 3 * P).is_none(), "in no range of the pool's");
    }

    #[test]
    fn plain_memory_is_aligned() {
        for power in [0, 4, 12, 16] {
            let at = plain(100, power << 24);
            assert!((at as usize).is_multiple_of(1 << power.max(4)));
            plain_back(at, power << 24);
            // (Whole pages come again for whoever wants as many.)
            assert!(power < 16 || plain(PAGE, power << 24) == at);
        }
        let (one, other) = (plain(100, 16 << 24), plain(100, 16 << 24));
        assert!(one != other && !one.is_null() && !other.is_null());
        plain_back(std::ptr::null_mut(), 0);
    }

    #[test]
    fn frames_old_block_protects_or_decommits_only_inner_whole_pages() {
        assert_eq!([None, Some(""), Some("0"), Some("off"), Some("yes"), Some("other")].map(old_block_mode), [OldBlock::Keep; 6]);
        assert_eq!([Some("watch"), Some(" WATCH ")].map(old_block_mode), [OldBlock::Watch; 2]);
        assert_eq!([Some("1"), Some(" 1 ")].map(old_block_mode), [OldBlock::Decommit; 2]);
        assert_eq!(inner_pages(0x1_0000, 0x3000), Some((0x1_0000, 0x3000)));
        assert_eq!(inner_pages(0x1_0100, 0x3100), Some((0x1_1000, 0x2000)));
        assert_eq!(inner_pages(0x1_0100, 0x1000), None);
        assert_eq!(inner_pages(0x1_0000, 0), None);
        assert_eq!(inner_pages(usize::MAX - 100, 200), None);
        let query = |at: usize| {
            let mut what = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: asks about an address of this test's.
            unsafe { VirtualQuery(Some(at as *const c_void), &mut what, size_of_val(&what)) };
            (what.State, what.Protect)
        };
        let at = range(4 * 4096, 0, true).unwrap();
        // Unaligned head and tail: only the two middle 4 KiB pages lie strictly inside.
        let (slice_at, slice_len) = (at + 256, 4 * 4096 - 512);
        apply_old_block(slice_at, slice_len, OldBlock::Keep);
        assert!((0..4).all(|i| query(at + i * 4096) == (MEM_COMMIT, PAGE_READWRITE)));
        apply_old_block(slice_at, slice_len, OldBlock::Watch);
        assert_eq!(query(at), (MEM_COMMIT, PAGE_READWRITE));
        assert_eq!(query(at + 4096), (MEM_COMMIT, PAGE_NOACCESS));
        assert_eq!(query(at + 2 * 4096), (MEM_COMMIT, PAGE_NOACCESS));
        assert_eq!(query(at + 3 * 4096), (MEM_COMMIT, PAGE_READWRITE));
        apply_old_block(slice_at, slice_len, OldBlock::Decommit);
        assert_eq!(query(at), (MEM_COMMIT, PAGE_READWRITE));
        assert_eq!(query(at + 4096).0, MEM_RESERVE);
        assert_eq!(query(at + 2 * 4096).0, MEM_RESERVE);
        assert_eq!(query(at + 3 * 4096), (MEM_COMMIT, PAGE_READWRITE));
        // SAFETY: range of this test's.
        unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) }.unwrap();
    }
}
