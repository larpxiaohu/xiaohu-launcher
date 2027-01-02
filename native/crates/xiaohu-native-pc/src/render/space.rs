//! The title's address space on the card (`docs/PC_RENDER.md`, "Memory").
//!
//! The engine keeps one kind of address for the processor and the graphics chip, does arithmetic on it and stores it in views, tables and
//! root arguments. So the card gets the same space: reserved buffers ("windows") over every address the title can have ([`SPAN`]). A window
//! begins every [`STEP`] and is twice as long, so whatever begins in one and is no longer than a step ends in it; the byte at title address
//! `a` is byte `a % STEP` of window `a / STEP`. Turning an address into the card's is one table entry and one addition.
//!
//! (One buffer over all of it would do without the table, and shaders and address writes take it, but the driver of the card this was
//! written on cuts the offsets of copy commands to 32 bits: a copy from 5 GiB read what lies at 1 GiB. No offset here passes 32 bits.)
//!
//! Card memory stands behind the parts that hold buffers, [`GRANULE`] by granule (the pages the engine's streaming allocator works in),
//! from the first time a buffer lies there ([`Space::hold`]) to a few frames after the last one there went ([`Space::let_go`]). It is
//! memory of the card that the processor writes in place (an upload heap on the card, "resizable BAR"), in heaps of [`HEAP`] bytes that go
//! back to the card some seconds after the last buffer in them went (a thread makes them ahead and lets them go, [`Space::work`]): what the
//! engine writes for the
//! card is copied there once, at the end of its write window, with no staging, no copy list and no order between queues to keep. That is
//! right for the reason it was right on the console: the engine never writes what a list in flight still reads. The engine's block for a
//! frame's small things is that memory itself as far as the engine only writes there ([`Space::arena`]): nothing of it is copied. What it
//! reads there too is ordinary memory, with a copy on the card ([`super::cached`]).
//!
//! What processor and card both use at any time (results the processor reads, memory it writes with no window around it) is the title's own
//! memory on the card too: a buffer of ours lies over it in place ([`Space::show`]), so both see each other's writes as on the console. The
//! card reaches it over the bus, which is for small things. (The driver takes such memory for buffers of their own and not for the windows'
//! tiles; so an address in it leads to the buffer over it.) The title's heaps are sections of Windows', which are opened whole and by their
//! handles: opening memory by its address loses what others write there meanwhile ([`crate::system::pieces`]). But only the granules somebody
//! asked for are the title's from then on, and who asked is kept ([`Wants`]): where nobody needs that memory (any more), a buffer that does not
//! either gets the card's instead ([`Space::hold`]). Else the engine's largest buffers would end up behind the bus, one after the other.
//!
//! The finished programs name constants by a short address, below 2 GiB ([`SHORT`]). Constants that lie higher get a second address there
//! that shows the same memory ([`Space::short`]): addresses nobody else is given, because we take them from the process first. What is
//! shown in place has none, however low it lies: constants there (the engine writes a draw's into heaps of the frame's in its own memory) are
//! copied into memory of ours that has ([`Space::near`]).
//!
//! The card counts a typed view's texels from its buffer's beginning. Texels of three floats begin on any four bytes of the game's buffers,
//! and a window's beginning is no multiple of 12. So the windows can begin one or two granules earlier as well ([`Space::on_twelve`]): a
//! granule is 4 bytes more than a multiple of 12, and one of the three fits.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Memory::*;
use windows::core::{HSTRING, Interface};

use super::cached::{Cached, PART};
use super::card;
use super::careful;
use super::cvv;
use super::files;
use super::files_card::Stretches;
use super::mapper::{Mapper, Row};
use super::porter;
use super::promise;
use super::slow::{self, On};
use super::views::Mapped;
use crate::d3d::err;
use crate::system::pieces;

/// Title addresses lie below this, as all of a program's do. (The title's own heaps lie where Windows puts them: terabytes up.)
pub(crate) const SPAN: u64 = 1 << 47;
/// How far apart the windows begin, and the longest thing that surely lies in one.
pub(crate) const STEP: u64 = 2 << 30;
/// How much is given memory at a time: a tile of the card's.
pub(crate) const GRANULE: u64 = 64 << 10;
/// Granules between the beginnings of two windows.
const PER: u64 = STEP / GRANULE;
/// One live granule keeps the entire heap. Deal from small heaps to limit unused space.
/// Whole allocations such as the lasting copies of constants keep their own sizes.
const HEAP: u64 = 1 << 20;
/// For cards that are not NVIDIA's they are larger. With the small ones a Radeon drew 6 frames a second where it had drawn 26, and under Linux about 1 GiB of
/// the buffers lay beside the card's memory. It costs some 100 to 200 MiB of memory nobody uses. (An NVIDIA card has the small ones under Wine too, until
/// somebody has looked at the others there.)
const HEAP_ELSEWHERE: u64 = 4 << 20;
/// Frames such a heap stays with nothing in it.
const KEPT: u64 = 300;
/// Shorter empty-heap retention under `XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1`.
const KEPT_TIGHT: u64 = 60;
/// Smaller pre-allocated granule reserve under `XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1` (16 MiB).
const LOW_TIGHT: usize = (16 << 20) / GRANULE as usize;
const SPARE_TIGHT: u64 = 16 << 20;
const SPARE_LEAST_TIGHT: u64 = 4 << 20;

/// `XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1` (off by default): packs buffer granules into the fullest partially-used
/// heap, trims empty-heap retention to 60 frames, lowers pre-allocated headroom to 16 MiB, and keeps at most 4 MiB
/// of empty heaps once partial-heap holes already supply 16 MiB of free granules.
fn tight_heaps() -> bool {
    #[cfg(test)]
    if tests::TIGHT_HEAPS_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_SPACE_TIGHT_HEAPS");
        if on {
            tracing::info!("PC renderer: tight buffer heaps on (fullest-first packing, 60-frame empty retention, 16 MiB headroom; XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1)");
        }
        on
    })
}
/// `XIAOHU_NATIVE_SPARSE_FRAMES_COPY=1` (off by itself until a run has shown it): the card's copy of the part of the frames' data the processor reads too
/// (100 MiB) gets memory in parts of 1 MiB, each when the engine is first done with bytes in it or the card is to write there itself, and keeps it. The job
/// of a frame sends the lasting data and what a frame took of its three heaps from below, some 17 MiB: the rest of the heaps is asked for by nobody.
fn sparse_copy() -> bool {
    #[cfg(test)]
    if tests::SPARSE_COPY_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_SPARSE_FRAMES_COPY"))
}

/// Why that copy is made whole all the same. `copies`: the processor does not write the card's memory in place (the copy is ordinary memory then, and what
/// the card writes goes by another way); `compared`: `XIAOHU_NATIVE_CACHED_LASTING_DIFF` writes to the copy as one piece; `stays`: [`keeps_heaps`].
fn whole_copy_why(copies: bool, compared: bool, stays: bool) -> Option<&'static str> {
    if copies {
        Some("the processor does not write the card's memory in place here")
    } else if compared {
        Some("XIAOHU_NATIVE_CACHED_LASTING_DIFF compares it in one piece")
    } else if stays {
        Some("on a Radeon nothing the card may read is left without memory (XIAOHU_NATIVE_RADEON_KEEPS_HEAPS=0: not so)")
    } else {
        None
    }
}

/// `XIAOHU_NATIVE_SPACE_AHEAD_GO_BACK=1` (off by itself until a run has shown it): a heap that was made ahead of need stands in the row of the empty ones
/// from the start ([`Backing::empty`]), and goes back to the card as they do if nobody took a granule of it. Else only a heap whose last granule went is
/// in that row, and one that never had any stays for good: it counts as empty, so the reserve is right as long as it is larger than what is made ahead
/// (48 MiB against 32), but where the holes in other heaps are the reserve (`SPACE_TIGHT_HEAPS`, `FIXED_ROOM_SMALL`) 4 or 8 MiB are to stay and up to 16
/// or 32 do: 12 to 17 MiB in today's logs of the 8 GB set.
fn ahead_go_back() -> bool {
    #[cfg(test)]
    if tests::AHEAD_GO_BACK_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_SPACE_AHEAD_GO_BACK"))
}

/// After the card had no memory for a part of that copy, nobody asks again for so long: thousands of stretches a frame would, each with a heap.
const PARTS_AGAIN: Duration = Duration::from_secs(1);

/// Pacing interval between freeing empty GPU heaps (`XIAOHU_NATIVE_SPACE_PACED_FREE=1`, off by default):
/// Windows takes ~0.25 ms/MiB to release heaps and blocks card-memory operations meanwhile; freeing one at a time
/// with a short pause avoids long hitches after fast driving when dozens of heaps empty at once.
const PACED_FREE_BETWEEN: std::time::Duration = std::time::Duration::from_millis(4);
/// With the same switch: so many heaps leave the books in a frame at the most ([`Space::heaps_go_but`]), at its end and under their lock. Five seconds after a street with
/// much in it hundreds were due in one frame. (As a rule 8 MiB: at 60 frames a second half a gigabyte in a second.)
const PACED_IN_A_FRAME: usize = 8;

/// `XIAOHU_NATIVE_SPACE_HEAPS_OUTSIDE=1` (off until a drive held to few processors has shown it): where a buffer needs heaps nobody made ahead, they are made
/// before the books are locked ([`Space::heaps_before`]). A heap takes a millisecond or two, and on a full PC with four cores many more; whoever records or
/// ends a frame stood behind that lock for all of them.
fn heaps_outside() -> bool {
    #[cfg(test)]
    if tests::HEAPS_OUTSIDE_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_SPACE_HEAPS_OUTSIDE");
        if on {
            tracing::info!("PC renderer: heaps for buffers that are needed at once are made before the books are locked (XIAOHU_NATIVE_SPACE_HEAPS_OUTSIDE=1)");
        }
        on
    })
}

/// `pc-memory` fills the free-tile reserve back to [`low`] before releasing empty heaps in `gone`, and end-of-frame retirement holds empty
/// heaps while retiring one would drop free tiles below [`low`]; ignored when [`promise::is_in_doubt`] or below [`FILL_FIRST_ROOM`].
/// On by itself; `XIAOHU_NATIVE_SPACE_FILL_FIRST=0` turns it off.
fn fill_first() -> bool {
    #[cfg(test)]
    if tests::FILL_FIRST_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::system::ram::on("XIAOHU_NATIVE_SPACE_FILL_FIRST");
        if !on {
            tracing::info!("PC renderer: fill-first buffer heap retirement disabled (XIAOHU_NATIVE_SPACE_FILL_FIRST=0)");
        }
        on
    })
}

/// Minimum free bytes under Windows' (or the player's) card-memory budget for `XIAOHU_NATIVE_SPACE_FILL_FIRST=1` to hold back frees.
const FILL_FIRST_ROOM: u64 = 256 << 20;

/// Whether the card has enough headroom under Windows' budget for fill-first to hold empty heaps back.
fn fill_first_has_room(free: Option<u64>) -> bool {
    free.is_some_and(|bytes| bytes >= FILL_FIRST_ROOM)
}

/// Whether `Space::round` may release ready `gone` heaps now, or must refill first.
fn round_may_free(free_tiles: usize, low_tiles: usize, in_doubt: bool, has_room: bool, fill: bool) -> bool {
    !(fill && has_room && free_tiles < low_tiles && !in_doubt)
}

/// Whether `Space::heaps_go_but` may retire an empty heap of `heap_tiles` tiles without leaving free tiles below `low_tiles`.
fn retire_may_go(free_tiles: usize, low_tiles: usize, heap_tiles: usize, in_doubt: bool, has_room: bool, fill: bool) -> bool {
    !(fill && has_room && !in_doubt && free_tiles < low_tiles.saturating_add(heap_tiles))
}

fn paced_free() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::system::ram::on("XIAOHU_NATIVE_SPACE_PACED_FREE");
        if !on {
            tracing::info!("PC renderer: paced GPU buffer heap release disabled (XIAOHU_NATIVE_SPACE_PACED_FREE=0)");
        }
        on
    })
}

fn past_limit(paced: bool) -> usize {
    if paced { 1 } else { usize::MAX }
}

#[cfg(test)]
mod paced_free_tests {
    use super::{paced_free, past_limit};

    #[test]
    fn paced_free_is_on_by_default_and_caps_drain_to_one() {
        if std::env::var_os("XIAOHU_NATIVE_SPACE_PACED_FREE").is_none() {
            assert!(paced_free());
        }
        assert_eq!(past_limit(false), usize::MAX);
        assert_eq!(past_limit(true), 1);
    }
}
/// With fewer free granules than this, heaps are made ahead of need ...
const LOW: usize = (32 << 20) / GRANULE as usize;
/// ... and up to 48 MiB of empty heaps stay for reuse.
const SPARE: u64 = 48 << 20;
/// With [`LARGER`] both are so many times as large.
const TIMES: usize = 3;
/// From so much free memory of the card's on they may be, and until there is so much less.
const PLENTY: u64 = 2 << 30;
const LESS: u64 = 512 << 20;
/// The reserve is larger just now ([`look_at_reserve`]).
static LARGER: AtomicBool = AtomicBool::new(false);
/// The most blocks of the title's memory that the card is shown.
const SHOWS: usize = 4096;
/// How much is taken at the most until two kinds of memory lie in a row.
const TRIED: u64 = 3 << 30;
/// Frames after which no list reads what was let go any more.
const FRAMES: u64 = 6;
/// In [`Part::shown_at`]: nobody needs the title's own memory there (any more).
const LOOSE: u16 = 1 << 15;
/// Likewise: nobody but those who had an address alone ([`Wants::Always`]). A buffer of the card's may take the place of either.
const NAMED: u16 = 1 << 14;
/// What is left of it is the block's number and one.
const BLOCK: u16 = NAMED - 1;
/// Addresses below this have the short form.
pub(crate) const SHORT: u64 = 0x7fff_0000;
/// `MEM_TOP_DOWN`: from the highest free addresses on (low ones are what the title gets for its own 32-bit requests).
const MEM_TOP_DOWN: u32 = 0x10_0000;
/// `MEM_WRITE_WATCH`: asks Windows to track 4 KiB pages written by the processor.
const WRITE_WATCH: VIRTUAL_ALLOCATION_TYPE = VIRTUAL_ALLOCATION_TYPE(0x0020_0000);
/// We leave alone what lies below this.
const LOWEST: u64 = 256 << 20;
/// How much of them we ask for, the first that is to be had.
const SECOND: [u64; 5] = [1 << 30, 768 << 20, 512 << 20, 256 << 20, 128 << 20];
/// So many granules of them, or an eighth where there are few, are never second addresses: memory of ours lies there that is taken late
/// ([`Space::near`]), above all the copies of the constants that got none ([`super::kept`]). In a long game the others do run out.
const ASIDE: u32 = (64 << 20) / GRANULE as u32;
/// So many rows of them go in one look, one look in two seconds or so: who wants a new one waits meanwhile. (The fastest climb in a player's log was 3,100
/// granules in a minute.)
const AT_ONCE: usize = 512;
/// Frames after which a second address nobody asks for goes to others ([`Space::seconds_go`]). Whoever has one from a list or a table asks again long
/// before that.
const UNASKED: u32 = 600;
/// The same where they are nearly out ([`Space::seconds_scarce`]). Of these frames no more than four or so go by while a list is open or on its way.
const UNASKED_SOON: u32 = 200;

/// `XIAOHU_NATIVE_PC_SECONDS_HURRY=1` (off by itself until a run has shown it): with less than an eighth of the second addresses left they are looked at four
/// times as often, and go after [`UNASKED_SOON`] frames. By frames alone a slow PC is worst off: a drive at 20 frames a second asked for 12,212 in a minute,
/// and 600 frames are half of that minute.
fn hurries() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_SECONDS_HURRY"))
}

/// With fewer second addresses left than this they are taken back; none: a quarter of them. (For a run that has to show it: with a million it is at once.)
fn few_seconds() -> Option<u64> {
    static FEW: OnceLock<Option<u64>> = OnceLock::new();
    *FEW.get_or_init(|| std::env::var("XIAOHU_NATIVE_PC_SECONDS_LOW").ok().and_then(|v| v.trim().parse().ok()))
}

/// As after hours of play, for a run that has to show it: `XIAOHU_NATIVE_PC_SECONDS_NONE=<seconds>` after the first one was asked for nobody gets another, and
/// memory of ours has only what is kept for it. (Ten at the least: what is made at the start always has its own.)
fn none_any_more() -> bool {
    static AFTER: OnceLock<Option<(Instant, Duration)>> = OnceLock::new();
    let after = AFTER.get_or_init(|| super::views::asked_for("XIAOHU_NATIVE_PC_SECONDS_NONE").map(|seconds| (Instant::now(), Duration::from_secs(seconds.max(10)))));
    after.is_some_and(|(since, long)| since.elapsed() >= long)
}

/// What [`Part::second`] holds for number `n`, asked for in frame `now`.
const fn asked_in(n: u32, now: u32) -> u64 {
    (n + 1) as u64 | (now as u64) << 32
}

/// Memory of the card's alone, for buffers where the processor cannot write it in place.
const UNSEEN: D3D12_HEAP_PROPERTIES = D3D12_HEAP_PROPERTIES {
    Type: D3D12_HEAP_TYPE_DEFAULT,
    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
    CreationNodeMask: 0,
    VisibleNodeMask: 0,
};
/// In [`Part::granules`]: there is such memory.
const NO_ADDRESS: usize = 1;
/// In [`Part::granules`]: unmapped on purpose ([`Space::hollow`]); reads as noughts and drops writes.
const HOLLOW: usize = 2;

/// Memory of the card that the processor writes in place.
const UPLOAD: D3D12_HEAP_PROPERTIES = D3D12_HEAP_PROPERTIES {
    Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
    CreationNodeMask: 0,
    VisibleNodeMask: 0,
};

struct Heap {
    heap: ID3D12Heap,
    /// Kept: its mapping is where the processor writes.
    _whole: ID3D12Resource,
    /// (0: the processor does not see it.)
    cpu: usize,
}

/// `XIAOHU_NATIVE_FULLEST_HEAP_FIRST=1` (off by default): pack new buffer granules into the fullest partially-used heap
/// so emptier heaps drain and can be returned on tight-VRAM cards.
fn fullest_heap_first() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_FULLEST_HEAP_FIRST"))
}

/// Pure selection helper for testing [`Backing::take_tile`] without D3D12 heaps.
#[cfg(test)]
fn pick_tile_from(used_and_cap: &[(u32, usize)], free: &mut BTreeSet<(u32, u32)>, fullest: bool) -> Option<(u32, u32)> {
    if fullest {
        let best = used_and_cap
            .iter()
            .enumerate()
            .filter(|&(_, &(used, cap))| cap > 0 && (used as usize) < cap)
            .max_by_key(|&(n, &(used, _))| (used, std::cmp::Reverse(n)))
            .map(|(n, _)| n as u32);
        if let Some(n) = best
            && let Some(&tile) = free.range((n, 0)..(n + 1, 0)).next()
        {
            free.remove(&tile);
            return Some(tile);
        }
    }
    free.pop_first()
}

/// How large the heaps are whose granules are dealt out: `XIAOHU_NATIVE_PC_RENDER_BUFFER_HEAP=0.5` (a trial), `1` or `4` (MiB), or what fits the system. `maker` is the
/// card's, if it is known.
fn dealt_from(maker: Option<u32>, said: Option<&str>) -> u64 {
    match said.map(str::trim) {
        // (Twice as many heaps for Windows to look after, and fewer holes: [`empty_halves`] says how many before anybody tries.)
        Some("0.5") => 512 << 10,
        Some("1") => 1 << 20,
        Some("4") => 4 << 20,
        _ if maker.is_some_and(|m| m != super::driver_profile::NVIDIA) => HEAP_ELSEWHERE,
        _ => HEAP,
    }
}

/// Bytes of the halves with nothing in them, of heaps of `each` bytes that something lies in: heaps half as large would not take them. `free`: the tiles
/// nobody has, by heap and number.
fn empty_halves(free: &BTreeSet<(u32, u32)>, each: u64) -> u64 {
    let half = (each / GRANULE / 2) as u32;
    let free: Vec<(u32, u32)> = free.iter().copied().collect();
    let of_a_heap = |tiles: &[(u32, u32)]| [0, 1].into_iter().filter(|&n| tiles.iter().filter(|t| t.1 / half == n).count() == half as usize).count() as u64;
    let halves: u64 = free.chunk_by(|a, b| a.0 == b.0).filter(|tiles| tiles.len() < 2 * half as usize).map(of_a_heap).sum();
    halves * u64::from(half) * GRANULE
}

/// `XIAOHU_NATIVE_PC_LARGE_RESERVE=1` (off until it is measured): where the card has much memory free, more heaps are made ahead of need and more empty ones stay.
/// In five players' logs 400 to 1,100 heaps were made at once in a session, by whoever loaded or drew and with the books locked, up to a millisecond or two each.
/// (Whose idea it is: CREDITS.md. There it goes by the size of the card, here by what is free.)
fn wants_large_reserve() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_LARGE_RESERVE"))
}

/// Whether it may be larger. `was`: it is; `memory`: what we have of the card's and what we may have.
fn may_be_larger(was: bool, memory: Option<[u64; 2]>) -> bool {
    memory.is_some_and(|[used, room]| room.saturating_sub(used) >= if was { PLENTY - LESS } else { PLENTY })
}

/// Looks once in a while whether it may. (Where the rooms are to be small nothing is larger: what is made ahead would go back at once.)
fn look_at_reserve(frame: u64) {
    if frame.is_multiple_of(64) && wants_large_reserve() {
        let was = LARGER.load(Relaxed);
        let is = !small_rooms() && !card::short() && may_be_larger(was, card::memory_used());
        if is != was {
            LARGER.store(is, Relaxed);
            tracing::debug!("space: the reserve of heaps for buffers is {}", if is { "larger" } else { "as large as ever" });
        }
    }
}

/// [`LOW`] and [`SPARE`] as they are just now.
fn reserve(larger: bool) -> (usize, u64) {
    if larger { (LOW * TIMES, SPARE * TIMES as u64) } else { (LOW, SPARE) }
}

fn low() -> usize {
    if tight_heaps() {
        return LOW_TIGHT;
    }
    reserve(LARGER.load(Relaxed)).0
}

/// Empty heaps of `each` bytes above the reserve, regardless of their age.
fn excess_heaps(empty: usize, each: u64) -> usize {
    empty.saturating_sub((reserve(LARGER.load(Relaxed)).1 / each) as usize)
}

/// Empty heaps that stay in any case where what is free in the others counts, too.
const SPARE_LEAST: u64 = 8 << 20;

/// The same where `holes`, the bytes free in heaps something lies in, are part of the reserve: a granule goes into any heap. In every log there were 48
/// empty heaps beside 50 to 500 MiB of such holes. (No less than [`SPARE`] stays free in all, which is more than [`LOW`], so none is made again for it.)
fn excess_beside(empty: usize, each: u64, holes: u64) -> usize {
    empty.saturating_sub(SPARE.saturating_sub(holes).max(SPARE_LEAST).div_ceil(each) as usize)
}

/// Tighter variant of [`excess_beside`] used under `XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1`.
fn excess_tight(empty: usize, each: u64, holes: u64) -> usize {
    empty.saturating_sub(SPARE_TIGHT.saturating_sub(holes).max(SPARE_LEAST_TIGHT).div_ceil(each) as usize)
}

/// `XIAOHU_NATIVE_FIXED_ROOM_SMALL=1` (off by itself until a run has shown it): what is set aside once for good on the card is as large as was ever used of
/// it, and half as much again or more, and empty heaps for buffers do not stay where others have room.
pub(super) fn small_rooms() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = super::limit::in_set("XIAOHU_NATIVE_FIXED_ROOM_SMALL");
        if on {
            tracing::info!("PC renderer: the rooms set aside for tables, copies of constants and materials are small (XIAOHU_NATIVE_FIXED_ROOM_SMALL=1)");
        }
        on
    })
}

/// On a Radeon empty heaps go back to the card only when less than this is free of what Windows gives us: more than what makes a card short of memory, or
/// they alone could hold one of 8 GB so, and less than the gigabyte the files' textures leave free ([`super::files`]), or they would go on every card.
const FREE: u64 = card::SHORT + super::guard::BETWEEN + (64 << 20);

/// `XIAOHU_NATIVE_RADEON_KEEPS_HEAPS=0`: heaps with nothing in them go back after a while, as on other cards. Otherwise they stay on a Radeon under
/// Windows, and what shows them goes on showing them until their places are dealt out again: a program that reads there late finds memory, and not a
/// place with nothing behind it, which is said to have cost such cards. (Our classic engine keeps what lies behind its buffers mapped, too.)
fn keeps_heaps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| card::radeon().is_some() && !crate::panels::on_wine() && crate::system::ram::on("XIAOHU_NATIVE_RADEON_KEEPS_HEAPS"))
}

/// How many empty heaps go back at once where they stay otherwise: as many as bring back what is to be free. `memory`: what we have of the card's and what
/// we may have; `going`: heaps on their way back already, of `each` bytes. (Where nobody can say how much there is, it is as on other cards.)
fn heaps_wanted(memory: Option<[u64; 2]>, going: usize, each: u64) -> usize {
    let Some([used, room]) = memory else { return usize::MAX };
    (FREE.saturating_sub(room.saturating_sub(used)).div_ceil(each) as usize).saturating_sub(going)
}

/// A heap by its number.
struct Tiles {
    /// (Gone when nothing was in it for a while.)
    heap: Option<Heap>,
    /// How many of its tiles are dealt out.
    used: u32,
    /// For each tile the places in the windows it was mapped to; some show another one by now. None for a heap that is somebody's as a whole:
    /// that stays for good.
    shows: Vec<Vec<Place>>,
}

impl Tiles {
    fn whole(heap: Heap) -> Tiles {
        Tiles { heap: Some(heap), used: 0, shows: Vec::new() }
    }
    fn dealt(heap: Heap, bytes: u64) -> Tiles {
        Tiles { heap: Some(heap), used: 0, shows: vec![Vec::new(); (bytes / GRANULE) as usize] }
    }
    fn there(&self) -> &Heap {
        self.heap.as_ref().expect("a heap something lies in is there")
    }
}

/// A granule of a window: its step, how many granules the window begins earlier, and the number in it.
type Place = (u32, u8, u32);

/// The block the engine writes its frames' data into, in one piece for the processor: the arena, and the frame heaps behind it.
struct Arena {
    /// Where the processor sees it.
    cpu: u64,
    /// Its title address, and its length.
    address: u64,
    len: u64,
    /// How much from its beginning on holds constants, and the address of that below [`SHORT`] (0: none).
    named: u64,
    short: u64,
    /// How much from its beginning on is memory of the card, which the processor writes in place.
    on_card: u64,
    /// The rest, which the processor reads too.
    cached: Option<Cached>,
}

/// Second addresses, below [`SHORT`].
struct Second {
    /// Our stretch of addresses: its beginning and its granules.
    from: u64,
    granules: u32,
    /// So many of them are for all, the rest is aside.
    shared: u32,
    /// The first of them for some granules in a row (the first one's number and how many), and in which frame it was asked for last. (Of a granule alone
    /// [`Part::second`] knows better.)
    of: HashMap<(u64, u32), (u32, u32)>,
    /// Those of them that are given for good: whoever has one keeps the address and never asks again ([`Space::arena`]).
    lasting: Vec<(u64, u32)>,
    /// All of them that show a granule, each with the granules in a row it was given for.
    at: HashMap<u64, Vec<(u32, (u64, u32))>>,
    /// What nobody has, in granules: rows of any length that end beside each other are one again. (tikD1337's pull request 1237. By their length
    /// alone, a long game had only short ones left, and the lasting copies of constants found no room.)
    free: Stretches,
    /// The same at the end, for memory of ours alone ([`ASIDE`]).
    aside: Stretches,
}

struct Backing {
    second: Option<Second>,
    heaps: Vec<Tiles>,
    /// Numbers of heaps that are gone.
    vacant: BTreeSet<u32>,
    /// Heaps whose last granule went, in which frame and when. (With [`ahead_go_back`] also those made ahead, from when they were made.)
    empty: VecDeque<(u64, u32, Instant)>,
    /// Heaps nothing leads to any more once the queue has come so far.
    gone: VecDeque<(u64, Heap)>,
    /// What each place in the windows shows that was ever mapped: heap and tile.
    shown: HashMap<Place, (u32, u32)>,
    /// Tiles with nothing in them: heap and number.
    free: BTreeSet<(u32, u32)>,
    /// Where each granule's memory lies.
    places: HashMap<u64, (u32, u32)>,
    /// How many hold each granule that somebody holds.
    held: HashMap<u64, u32>,
    /// How many need the title's own memory in each granule that somebody needs it in ([`Wants`]).
    meant: HashMap<u64, Meant>,
    /// Which bytes of a granule shown in place are the buffers' that lie there now, from the first to the one behind the last, with what addresses named
    /// that reaches into them: that was one of them.
    lying: HashMap<u64, (u32, u32)>,
    /// Granules with memory of the card's where the title's own was shown before: views from that time may still name that.
    taken: HashSet<u64>,
    /// Granules the last holder left, and in which frame.
    leaving: VecDeque<(u64, u64)>,
    /// The last frame each of them was left in: one can be held and left again before its first turn comes.
    left: HashMap<u64, u64>,
    /// Granules whose bytes are a copy of the title's ([`Space::copy_for_now`]), with no buffer in them.
    copied: BTreeSet<u64>,
    /// Granules of buffers nobody reads, with nothing behind them ([`Space::hollow`]).
    hollow: HashSet<u64>,
    /// The tiles they had, and since which frame nobody is led there: lists on their way may still write there for [`FRAMES`] of them.
    hollowed: VecDeque<(u64, (u32, u32))>,
}

/// Who needs the title's own memory in a granule.
#[derive(Default)]
struct Meant {
    /// How many buffers that processor and card both use lie in it.
    buffers: u32,
    named: Option<Named>,
}

/// Bytes of a granule that were named by an address alone.
struct Named {
    who: &'static str,
    /// The first of them in the granule, and the one behind the last.
    from: u32,
    to: u32,
    /// The frame it began in.
    frame: u64,
}

/// Bytes of a granule in one word, by the first and the one behind the last: each half of it grows as they reach further. (Nought: none.)
fn span(from: u32, to: u32) -> u32 {
    (0xffff - from) | (to - 1) << 16
}

/// Whether some bytes ([`span`]) lie within others.
fn within(some: u32, all: u32) -> bool {
    some & 0xffff <= all & 0xffff && some >> 16 <= all >> 16
}

/// The bytes of a granule that lie from `address` up to `end`: the first, and the one behind the last. (There are some.)
fn in_granule(g: u64, address: u64, end: u64) -> (u32, u32) {
    let begin = g * GRANULE;
    ((address.max(begin) - begin) as u32, (end.min(begin + GRANULE) - begin) as u32)
}

/// Why somebody has the title's own memory shown in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wants {
    /// Somebody (by this name) has only an address, of which nobody said what lies there: processor and card both use it, until a buffer of the
    /// card's alone is announced over it.
    Always(&'static str),
    /// A buffer that both use lies there, until [`Space::no_longer`].
    Buffer,
    /// Nobody said what lies there. A buffer may, soon.
    Perhaps,
}

/// `XIAOHU_NATIVE_PC_RENDER_SPACE=1`: the log has every address that is named without a buffer, and every buffer that lies with others.
fn says() -> bool {
    static SAYS: OnceLock<bool> = OnceLock::new();
    *SAYS.get_or_init(|| std::env::var_os("XIAOHU_NATIVE_PC_RENDER_SPACE").is_some_and(|v| v == "1"))
}

/// Tiles in a row, in a window and in a heap.
#[derive(Clone, Copy)]
struct Run {
    window: u64,
    /// The window begins so many granules before its step (nearly always none).
    earlier: u32,
    to: u32,
    heap: u32,
    from: u32,
    tiles: u32,
}

/// Tiles to be mapped, those in a row as one.
#[derive(Default)]
struct Runs(Vec<Run>);

impl Runs {
    fn add(&mut self, window: u64, earlier: u32, to: u32, (heap, from): (u32, u32)) {
        match self.0.last_mut() {
            Some(r) if (r.window, r.earlier, r.heap) == (window, earlier, heap) && r.to + r.tiles == to && r.from + r.tiles == from => r.tiles += 1,
            _ => self.0.push(Run { window, earlier, to, heap, from, tiles: 1 }),
        }
    }
}

struct Window {
    resource: ID3D12Resource,
    va: u64,
}

/// What is known of the granules from one window's beginning to the next one's. Made when the first of them is used.
struct Part {
    window: OnceLock<Window>,
    /// The same that begin one and two granules earlier, for views of 12-byte texels.
    earlier: [OnceLock<Window>; 2],
    /// In which of those each granule is shown: its own step's (bits 0 and 1), the step's before (bits 2 and 3). It stays so when its memory
    /// goes: the next one's is shown there too.
    in_earlier: Box<[AtomicU8]>,
    /// The processor's address of the memory behind each granule (0: none yet, or not yet mapped in the granule's own window; [`NO_ADDRESS`]: memory it
    /// does not see; [`HOLLOW`]: unmapped on purpose).
    granules: Box<[AtomicUsize]>,
    /// Whether the window before the granule's own has it too (in its second half: something that crosses the seam lies there).
    also_before: Box<[AtomicBool]>,
    /// For each granule the block of the title's own memory that stands for it (its number and one, and [`LOOSE`] or [`NAMED`]; 0: none).
    shown_at: Box<[AtomicU16]>,
    /// For each granule that shows it, the bytes that are needed there and written down ([`Named`], as [`span`] has them), or all while a buffer lies there:
    /// an address alone that names others is news ([`Space::known`]). Of one that does not show it: nought, in which no bytes lie.
    known: Box<[AtomicU32]>,
    /// Whether a granule's bytes are a copy ([`Backing::copied`]): a bit for each, so that nobody needs the books to ask.
    copied: Box<[AtomicU64]>,
    /// How often each granule was written, or got other memory.
    written: Box<[AtomicU32]>,
    /// The second address of each granule for itself, as [`Second::of`] has it: its number and one, and above that the frame it was asked for last. 0: none.
    second: Box<[AtomicU64]>,
}

fn granules(address: u64, end: u64) -> (u64, u64) {
    (address / GRANULE * GRANULE, end.next_multiple_of(GRANULE))
}

fn overlap(from: u64, to: u64, at: u64, end: u64) -> u64 {
    to.min(end).saturating_sub(from.max(at))
}

/// Snapshot after a failed decommit. Only published blocks hold both the heap and its buffer.
pub(crate) fn retained(at: usize, bytes: usize, began: Instant) -> String {
    use std::fmt::Write;

    let Some(space) = super::hooks::space() else {
        return "no renderer".into();
    };
    let end = at.saturating_add(bytes) as u64;
    let mut found = String::new();
    for shown in space.shown.iter().map_while(OnceLock::get) {
        let Some(opened) = shown.opened else { continue };
        let (from, to) = (shown.from, shown.to);
        let shared = overlap(from, to, at as u64, end);
        if shared == 0 {
            continue;
        }
        if !found.is_empty() {
            found.push_str(", ");
        }
        let _ = write!(found, "[{from:#x}, {to:#x}) overlap={shared:#x}");
        match began.checked_duration_since(opened) {
            Some(age) => {
                let _ = write!(found, " opened {} ms before decommit", age.as_millis());
            }
            None => found.push_str(" opened after decommit began"),
        }
    }
    if found.is_empty() {
        found.push_str("none");
    }
    found
}

/// Stretches (where, how long) as text, those that touch as one. Not more than a line of the log bears.
fn runs(mut all: Vec<(u64, u64)>) -> String {
    const MOST: usize = 40;
    all.sort_unstable();
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for (at, len) in all {
        match runs.last_mut() {
            Some((_, end)) if at <= *end => *end = (*end).max(at + len),
            _ => runs.push((at, at + len)),
        }
    }
    let mut text: Vec<_> = runs.iter().take(MOST).map(|(from, to)| format!("{from:#x} to {to:#x}")).collect();
    if runs.len() > MOST {
        text.push(format!("{} more", runs.len() - MOST));
    }
    if text.is_empty() { "nowhere".into() } else { text.join(", ") }
}

/// A buffer over a block of the title's own memory.
struct Shown {
    resource: ID3D12Resource,
    va: u64,
    from: u64,
    to: u64,
    /// The same without its first granule, and without the first two, for views of 12-byte texels.
    later: [OnceLock<ID3D12Resource>; 2],
    heap: ID3D12Heap,
    /// When opening by address succeeded here. Pre-opened pieces have no timestamp.
    opened: Option<Instant>,
    flags: D3D12_RESOURCE_FLAGS,
}

/// See the module.
pub(crate) struct Space {
    device: ID3D12Device,
    /// One for every [`STEP`] of the span.
    parts: Box<[OnceLock<Box<Part>>]>,
    shown: Box<[OnceLock<Shown>]>,
    backing: Mutex<Backing>,
    /// How many [`Backing::copied`] there are.
    copied_now: AtomicUsize,
    mapper: Arc<Mapper>,
    /// The processor cannot write the card's memory in place: what it writes goes by copies ([`Mapper::carry`]).
    copies: bool,
    /// But the part of the frames' data that the engine only writes is to lie where the driver shows some of the card's memory ([`cvv::window`]).
    window: bool,
    /// How large the heaps are whose granules are dealt out ([`dealt_from`]).
    dealt: u64,
    /// Somebody is in [`Space::work`], and is to look at the books.
    worker: AtomicBool,
    called: Condvar,
    /// Where the stretch of second addresses begins (0: there is none).
    second_from: u64,
    frame: AtomicU64,
    arena: OnceLock<Arena>,
    /// Whoever gives parts of the copy of the frames' data their memory, one after the other ([`Space::parts_for`]); and when the card had none for one.
    parting: Mutex<Option<Instant>>,
    /// Which vertices of the game's files rest, with no memory of the card's until a draw reaches them again ([`super::rests`]).
    pub(crate) rests: super::rests::Rests,
    pub(crate) counts: Counts,
}

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) backed: AtomicU64,
    pub(crate) given_back: AtomicU64,
    /// Bytes in heaps now, and at the most.
    pub(crate) heaps: AtomicU64,
    pub(crate) heaps_most: AtomicU64,
    /// Those of them that are ordinary memory in place of the card's ([`Space::copies`]).
    pub(crate) beside: AtomicU64,
    pub(crate) heaps_gone: AtomicU64,
    /// Heaps made ahead, and by whoever needed one at once.
    pub(crate) ahead: AtomicU64,
    pub(crate) at_once: AtomicU64,
    /// Rounds of `pc-memory` that held back ready frees while refilling (`XIAOHU_NATIVE_SPACE_FILL_FIRST=1`).
    pub(crate) fill_first_waits: AtomicU64,
    pub(crate) mappings: AtomicU64,
    pub(crate) mapping_us: AtomicU64,
    /// Granules a second window has too.
    pub(crate) over_seams: AtomicU64,
    pub(crate) writes: AtomicU64,
    pub(crate) written: AtomicU64,
    /// Writes by copies whose bytes did not lie at the same address of the title's ([`Space::read`] looks there).
    pub(crate) from_elsewhere: AtomicU64,
    /// Addresses that lie past the span (nothing was done for them).
    pub(crate) outside: AtomicU64,
    /// Blocks of the title's own memory shown to the card, their bytes, and requests that did not work.
    pub(crate) shows: AtomicU64,
    pub(crate) shown: AtomicU64,
    pub(crate) not_shown: AtomicU64,
    /// Granules shown in place that got memory of the card instead.
    pub(crate) instead: AtomicU64,
    /// Buffers of the card's alone that lie in the title's own memory, because something needs that in the same 64 KiB.
    pub(crate) with_others: AtomicU64,
    /// Those of them that begin in the card's memory and end in the title's.
    in_two: AtomicU64,
    /// Blocks that came from somewhere else than the title's heaps.
    pub(crate) by_address: AtomicU64,
    /// Granules with a second address now, and constants that got none.
    pub(crate) second: AtomicU64,
    pub(crate) no_second: AtomicU64,
    /// The longest row of granules that got none, and how many were free at the last such time, in rows too short for it: with many free it was their order.
    pub(crate) second_refused: AtomicU64,
    pub(crate) second_free_then: AtomicU64,
    /// Those that went to others because nobody asked for them any more.
    pub(crate) second_back: AtomicU64,
    /// The longest that taking them back held up the end of a frame (microseconds).
    pub(crate) second_longest: AtomicU64,
    /// Bytes of empty heaps returned sooner under `XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1`.
    pub(crate) tight_saved: AtomicU64,
    /// Granules seen from a window that begins earlier.
    pub(crate) earlier: AtomicU64,
    /// Parts of the copy of the frames' data that got memory late ([`sparse_copy`]); those of them the card had no memory of its own for, which lie beside
    /// it; how often the card was to write where the copy had none yet; and how often there was no memory at all.
    pub(crate) copy_parts: AtomicU64,
    pub(crate) copy_beside: AtomicU64,
    pub(crate) copy_for_card: AtomicU64,
    pub(crate) copy_refused: AtomicU64,
}

// SAFETY: D3D12 objects are free-threaded; the rest is atomics and a mutex.
unsafe impl Send for Space {}
// SAFETY: as above.
unsafe impl Sync for Space {}

pub(super) fn buffer_desc(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
    }
}

/// The stretch [`keep_low`] took, until there is a space for it.
static TAKEN: Mutex<Option<Second>> = Mutex::new(None);

/// Takes the low addresses as the program begins. Where Windows deals addresses out from the lowest on (a PC on which its randomizing of them is
/// switched off), all that drivers and the engine take while the game starts lies there, and nothing is left when the renderer asks.
pub(crate) fn keep_low() {
    *TAKEN.lock().unwrap_or_else(|e| e.into_inner()) = low_addresses();
}

/// Takes a stretch of low addresses out of the process: nobody else is given them as long as it lives.
#[cfg(not(test))]
fn second() -> Option<Second> {
    let taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner()).take();
    let found = taken.or_else(low_addresses);
    if found.is_none() {
        tracing::error!("PC renderer: no low addresses are to be had: {}", who_has(LOWEST, SHORT));
    }
    found
}

/// The same for tests, of which many have a space at the same time, more than there are low addresses for: it waits until one of them is through.
#[cfg(test)]
fn second() -> Option<Second> {
    let until = Instant::now() + std::time::Duration::from_secs(300);
    loop {
        let found = low_addresses();
        if found.is_some() || Instant::now() > until {
            return found;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// How much of the addresses between these two is free, how much of it in one piece, and what lies in the rest: the largest, for the log.
fn who_has(from: u64, to: u64) -> String {
    const MIB: u64 = 1 << 20;
    let (mut free, mut most, mut others) = (0, 0, BTreeMap::<u64, (u64, u32)>::new());
    let mut at = from;
    while at < to {
        let mut m = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a plain query into our own structure.
        if unsafe { VirtualQuery(Some(at as *const _), &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let end = (m.BaseAddress as u64 + m.RegionSize as u64).min(to);
        if m.State == MEM_FREE {
            (free, most) = (free + (end - at), most.max(end - at));
        } else {
            others.entry(m.AllocationBase as u64).or_insert((0, m.Type.0)).0 += end - at;
        }
        at = end.max(at + 1);
    }
    let count = others.len();
    let mut others: Vec<_> = others.into_iter().collect();
    others.sort_by_key(|&(_, (bytes, _))| std::cmp::Reverse(bytes));
    let kind = |of: u32| if of == MEM_IMAGE.0 { "a program" } else if of == MEM_MAPPED.0 { "a file" } else { "memory" };
    let largest: Vec<_> = others.iter().take(6).map(|&(at, (bytes, of))| format!("{} MiB at {at:#x} ({})", bytes / MIB, kind(of))).collect();
    format!("{} MiB of {} are free, {} in one piece; {count} others have the rest: {}", free / MIB, (to - from) / MIB, most / MIB, largest.join(", "))
}

fn low_addresses() -> Option<Second> {
    for bytes in SECOND {
        let mut within =
            MEM_ADDRESS_REQUIREMENTS { LowestStartingAddress: LOWEST as *mut _, HighestEndingAddress: (SHORT - 1) as *mut _, Alignment: 0 };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements.0 as u64;
        parameter.Anonymous2.Pointer = (&raw mut within).cast();
        // SAFETY: a plain reservation; the parameters live for the call.
        let at = unsafe { VirtualAlloc2(None, None, bytes as usize, MEM_RESERVE | VIRTUAL_ALLOCATION_TYPE(MEM_TOP_DOWN), PAGE_NOACCESS.0, Some(&mut [parameter])) } as u64;
        if at != 0 {
            // (Reservations begin on granules.)
            let granules = (bytes / GRANULE) as u32;
            return Some(Second::new(at, granules, ASIDE.min(granules / 8)));
        }
    }
    None
}

impl Drop for Space {
    fn drop(&mut self) {
        self.mapper.settle();
    }
}

impl Drop for Second {
    fn drop(&mut self) {
        if self.from == 0 {
            return;
        }
        // SAFETY: our own reservation, with nothing committed in it.
        let _ = unsafe { VirtualFree(self.from as *mut _, 0, MEM_RELEASE) };
    }
}

impl Backing {
    /// These bytes of the granule are a buffer's.
    fn lies(&mut self, g: u64, (from, to): (u32, u32)) {
        let all = self.lying.entry(g).or_insert((from, to));
        *all = (all.0.min(from), all.1.max(to));
    }

    /// Takes a free tile: when `fullest` (`XIAOHU_NATIVE_FULLEST_HEAP_FIRST=1`), from the fullest partially-used heap
    /// (lowest index on tie) so emptier heaps drain and return to the card; otherwise the first free tile as before.
    fn take_tile(&mut self, fullest: bool) -> Option<(u32, u32)> {
        if fullest {
            let best = self
                .heaps
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.shows.is_empty() && (t.used as usize) < t.shows.len() && t.heap.is_some())
                .max_by_key(|&(n, t)| (t.used, std::cmp::Reverse(n)))
                .map(|(n, _)| n as u32);
            if let Some(n) = best
                && let Some(&tile) = self.free.range((n, 0)..(n + 1, 0)).next()
            {
                self.free.remove(&tile);
                return Some(tile);
            }
        }
        self.free.pop_first()
    }

    /// Takes `count` contiguous tiles within a single heap (best-fit smallest run >= `count`, tie-breaking by lowest `(heap, tile)`).
    fn take_contiguous(&mut self, count: usize) -> Option<(u32, u32)> {
        take_contiguous_from(&mut self.free, count)
    }

    /// One holder less in `frame`.
    fn let_go(&mut self, g: u64, frame: u64) {
        let Some(held) = self.held.get_mut(&g) else { return };
        *held -= 1;
        if *held == 0 {
            self.held.remove(&g);
            self.left.insert(g, frame);
            self.leaving.push_back((frame, g));
        }
    }

    /// The next granule nobody has held for [`FRAMES`] frames, since it was left for the last time.
    fn over(&mut self, now: u64) -> Option<u64> {
        while let Some(&(since, g)) = self.leaving.front()
            && since + FRAMES <= now
        {
            self.leaving.pop_front();
            if self.left.get(&g) != Some(&since) {
                continue;
            }
            self.left.remove(&g);
            // (Held again since: it leaves another time.)
            if !self.held.contains_key(&g) {
                return Some(g);
            }
        }
        None
    }
}

impl Second {
    /// `granules` from the address `from` on (0: numbers only, for tests), the last `aside` of them for memory of ours alone.
    fn new(from: u64, granules: u32, aside: u32) -> Second {
        let shared = granules - aside;
        let (free, aside) = (Stretches::of(shared.into()), Stretches::between(shared.into(), aside.into()));
        Second { from, granules, shared, of: HashMap::new(), lasting: Vec::new(), at: HashMap::new(), free, aside }
    }

    /// For memory of ours: from what is for all while there is some.
    fn for_ours(&mut self, count: u64) -> Option<u64> {
        let shared = if none_any_more() { None } else { self.free.take(count) };
        shared.or_else(|| self.aside.take(count))
    }

    /// `n` comes from [`Second::for_ours`] and was not used.
    fn not_for_ours(&mut self, n: u64, count: u64) {
        if n < u64::from(self.shared) { self.free.give(n, count) } else { self.aside.give(n, count) }
    }

    /// The memory behind a granule is gone: so are the second addresses with it. How many granules of them.
    fn forget(&mut self, granule: u64) -> u64 {
        let mut gone = 0;
        while let Some(&(_, row)) = self.at.get(&granule).and_then(|all| all.last()) {
            match self.without(row) {
                0 => {
                    self.at.remove(&granule);
                    break;
                }
                n => gone += n,
            }
        }
        gone
    }

    /// These granules in a row have none any more. How many went.
    fn without(&mut self, row: (u64, u32)) -> u64 {
        let Some((from, _)) = self.of.remove(&row) else { return 0 };
        let (first, count) = row;
        self.free.give(from.into(), count.into());
        for g in first..first + u64::from(count) {
            if let Some(all) = self.at.get_mut(&g) {
                all.retain(|&(_, other)| other != row);
                if all.is_empty() {
                    self.at.remove(&g);
                }
            }
        }
        count.into()
    }
}

impl Space {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Space, String> {
        Space::made(device, !cvv::has(device))
    }

    /// One for a card whose memory the processor cannot write in place, whatever this one can.
    #[cfg(test)]
    pub(super) fn by_copies(device: &ID3D12Device) -> Result<Space, String> {
        Space::made(device, true)
    }

    fn made(device: &ID3D12Device, copies: bool) -> Result<Space, String> {
        let second = second();
        // (A test has the small ones, whatever card it runs on, unless it says otherwise.)
        let maker = if cfg!(test) { None } else { card::maker() };
        let dealt = dealt_from(maker, std::env::var("XIAOHU_NATIVE_PC_RENDER_BUFFER_HEAP").ok().as_deref());
        if dealt != HEAP {
            tracing::info!("PC renderer: the buffers' memory comes in heaps of {} KiB", dealt >> 10);
        }
        Ok(Space {
            second_from: second.as_ref().map_or(0, |s| s.from),
            device: device.clone(),
            parts: (0..SPAN / STEP).map(|_| OnceLock::new()).collect(),
            shown: (0..SHOWS).map(|_| OnceLock::new()).collect(),
            copied_now: AtomicUsize::new(0),
            backing: Mutex::new(Backing {
                second,
                heaps: Vec::new(),
                vacant: BTreeSet::new(),
                empty: VecDeque::new(),
                gone: VecDeque::new(),
                shown: HashMap::new(),
                free: BTreeSet::new(),
                places: HashMap::new(),
                held: HashMap::new(),
                meant: HashMap::new(),
                lying: HashMap::new(),
                taken: HashSet::new(),
                leaving: VecDeque::new(),
                left: HashMap::new(),
                copied: BTreeSet::new(),
                hollow: HashSet::new(),
                hollowed: VecDeque::new(),
            }),
            mapper: if copies { Mapper::with_copies(device) } else { Mapper::new(device) }?,
            copies,
            window: copies && cvv::window_wanted(),
            dealt,
            worker: AtomicBool::new(false),
            called: Condvar::new(),
            frame: AtomicU64::new(0),
            arena: OnceLock::new(),
            parting: Mutex::new(None),
            rests: super::rests::Rests::new(),
            counts: Counts::default(),
        })
    }

    /// Who puts the memory there: queues that run lists wait for it ([`Mapper::wanted`]).
    pub(crate) fn mapper(&self) -> &Arc<Mapper> {
        &self.mapper
    }

    #[inline]
    fn part(&self, step: u64) -> Option<&Part> {
        self.parts.get(step as usize)?.get().map(|p| &**p)
    }

    /// The same, made if nothing of it was used yet. (`step` lies in the span.)
    fn part_of(&self, step: u64) -> &Part {
        self.parts[step as usize].get_or_init(|| {
            Box::new(Part {
                window: OnceLock::new(),
                earlier: Default::default(),
                in_earlier: (0..PER).map(|_| AtomicU8::new(0)).collect(),
                granules: (0..PER).map(|_| AtomicUsize::new(0)).collect(),
                also_before: (0..PER).map(|_| AtomicBool::new(false)).collect(),
                shown_at: (0..PER).map(|_| AtomicU16::new(0)).collect(),
                known: (0..PER).map(|_| AtomicU32::new(0)).collect(),
                copied: (0..PER.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
                written: (0..PER).map(|_| AtomicU32::new(0)).collect(),
                second: (0..PER).map(|_| AtomicU64::new(0)).collect(),
            })
        })
    }

    /// Where the processor finds a granule's memory (0: it has none).
    #[inline]
    fn granule(&self, g: u64) -> usize {
        self.part(g / PER).map_or(0, |p| p.granules[(g % PER) as usize].load(Acquire))
    }

    fn set_granule(&self, g: u64, cpu: usize) {
        let p = self.part_of(g / PER);
        p.granules[(g % PER) as usize].store(cpu, Release);
        p.written[(g % PER) as usize].fetch_add(1, Release);
    }

    fn is_copied(&self, g: u64) -> bool {
        self.part(g / PER).is_some_and(|p| p.copied[(g % PER / 64) as usize].load(Acquire) >> (g % 64) & 1 != 0)
    }

    /// A granule's bytes are a copy from now on, or are none any more. (Under the backing's lock.)
    fn set_copied(&self, b: &mut Backing, g: u64, is: bool) {
        if !(if is { b.copied.insert(g) } else { b.copied.remove(&g) }) {
            return;
        }
        let (bits, bit) = (&self.part_of(g / PER).copied[(g % PER / 64) as usize], 1 << (g % 64));
        if is { bits.fetch_or(bit, AcqRel) } else { bits.fetch_and(!bit, AcqRel) };
        self.copied_now.store(b.copied.len(), Release);
    }

    /// A number that changes when somebody has written one of the 64 KiB these bytes lie in ([`Self::write`]). `None`: nobody would see it (the
    /// title's own memory shown in place, the block of the frames' data), or there is no memory.
    pub(crate) fn stamp(&self, address: u64, len: u64) -> Option<u64> {
        if len == 0 || !Self::holds(address, len) || self.shown(address).is_some() || self.in_arena(address) {
            return None;
        }
        // (What is on its way there counts as written.)
        porter::nothing_in(address, len);
        let mut all = 0;
        for g in address / GRANULE..=(address + len - 1) / GRANULE {
            let (p, i) = (self.part(g / PER)?, (g % PER) as usize);
            if p.granules[i].load(Acquire) == 0 {
                return None;
            }
            all += u64::from(p.written[i].load(Acquire));
        }
        Some(all)
    }

    fn also_before(&self, g: u64) -> bool {
        self.part(g / PER).is_some_and(|p| p.also_before[(g % PER) as usize].load(Acquire))
    }

    fn set_also_before(&self, g: u64, it: bool) {
        self.part_of(g / PER).also_before[(g % PER) as usize].store(it, Release);
    }

    /// The block of the title's own memory that stands for an address.
    #[inline]
    fn shown(&self, address: u64) -> Option<&Shown> {
        match self.shown_at(address / GRANULE) & BLOCK {
            0 => None,
            n => self.shown[usize::from(n) - 1].get(),
        }
    }

    /// See [`Part::shown_at`].
    #[inline]
    fn shown_at(&self, g: u64) -> u16 {
        self.part(g / PER).map_or(0, |p| p.shown_at[(g % PER) as usize].load(Acquire))
    }

    /// The title's own memory is shown at an address, and no buffer that both use lies there: a buffer of the card's may, soon, and then it is other
    /// memory at another address of the card's.
    #[inline]
    pub(crate) fn may_go(&self, address: u64) -> bool {
        address < SPAN && self.shown_at(address / GRANULE) & (LOOSE | NAMED) != 0
    }

    /// The window an address lies in, if there is one yet.
    #[inline]
    fn window_at(&self, address: u64) -> Option<&Window> {
        self.part(address / STEP)?.window.get()
    }

    /// The buffer an address lies in and the place in it (below [`STEP`]). `None` where nothing was ever put.
    #[inline]
    pub(crate) fn place(&self, address: u64) -> Option<(&ID3D12Resource, u64)> {
        if let Some(s) = self.shown(address) {
            return Some((&s.resource, address - s.from));
        }
        Some((&self.window_at(address)?.resource, address % STEP))
    }

    /// How many bytes from an address on lie in the buffer [`Self::place`] says.
    pub(crate) fn room(&self, address: u64) -> u64 {
        self.shown(address).map_or(2 * STEP - address % STEP, |s| s.to - address)
    }

    /// How many contiguous bytes from `address` on (at most `limit`) have memory behind them in the single buffer
    /// [`Self::place`] returns for `address`, without crossing into unmapped window tiles or past a shown block.
    pub(crate) fn backed_len(&self, address: u64, limit: u64) -> u64 {
        if !Self::holds(address, 1) || limit == 0 {
            return 0;
        }
        let limit = limit.min(SPAN - address);
        if let Some(s) = self.shown(address) {
            return s.to.saturating_sub(address).min(limit);
        }
        if self.window_at(address).is_none() {
            return 0;
        }
        let limit = limit.min(2 * STEP - address % STEP);
        let own = address / STEP;
        let first = address / GRANULE;
        let last = (address + limit - 1) / GRANULE;
        for g in first..=last {
            let over = g * GRANULE / STEP != own;
            if self.granule(g) == 0 || (over && !self.also_before(g)) {
                return (g * GRANULE).saturating_sub(address);
            }
        }
        limit
    }

    /// Whether `address` currently maps through a window's card memory rather than a shown block of the title's own memory.
    pub(crate) fn is_window_backed(&self, address: u64) -> bool {
        Self::holds(address, 1) && self.shown(address).is_none() && self.granule(address / GRANULE) != 0
    }

    /// How many of `len` bytes from an address on have the same kind of memory, and lie in that buffer.
    pub(crate) fn run(&self, address: u64, len: u64) -> u64 {
        let of = |g| self.shown_at(g) & BLOCK;
        let (first, last) = (address / GRANULE, (address + len.max(1) - 1) / GRANULE);
        let end = (first + 1..=last).find(|&g| of(g) != of(first)).map_or(address + len, |g| g * GRANULE);
        (end - address).min(self.room(address))
    }

    /// The card's address of a title address (0 where nothing was ever put).
    #[inline]
    pub(crate) fn va(&self, address: u64) -> u64 {
        if let Some(s) = self.shown(address) {
            return s.va + (address - s.from);
        }
        self.window_at(address).map_or(0, |w| w.va + address % STEP)
    }

    pub(super) fn device(&self) -> &ID3D12Device {
        &self.device
    }

    /// The kinds of memory that lie behind windows and that the processor writes ([`super::alike`]).
    pub(super) fn kinds(&self) -> Vec<(&'static str, D3D12_HEAP_PROPERTIES)> {
        let cards = (!self.copies).then_some(("the card's memory", UPLOAD));
        cards.into_iter().chain([("ordinary memory", cvv::ORDINARY)]).collect()
    }

    /// Some granules of each kind of memory that the processor and the card both see ([`super::alike`]).
    pub(super) fn both(&self) -> Vec<super::alike::Both> {
        /// How many of each kind, about.
        const SOME: usize = 48;
        /// So many blocks of the title's memory.
        const BLOCKS: usize = 8;
        let mut all = Vec::new();
        let b = self.lock();
        let mut take = |g: u64, what: &dyn Fn(usize) -> &'static str| {
            let Some(&(heap, tile)) = b.places.get(&g) else { return };
            let Some(h) = b.heaps[heap as usize].heap.as_ref().filter(|h| h.cpu != 0) else { return };
            let Some((resource, at)) = self.place(g * GRANULE) else { return };
            let cpu = h.cpu + (u64::from(tile) * GRANULE) as usize;
            all.push(super::alike::Both { what: what(cpu), resource: resource.clone(), at, cpu, _holds: Some(h._whole.clone()) });
        };
        if let Some(a) = self.arena.get() {
            let first = a.address / GRANULE;
            for g in (0..a.len / GRANULE).step_by((a.len / GRANULE) as usize / (2 * SOME) + 1) {
                let own = a.cpu + g * GRANULE;
                take(first + g, &|cpu| if cpu as u64 == own { "the frames' data" } else { "its copy on the card" });
            }
        }
        let others = b.places.len() / SOME + 1;
        for g in b.places.keys().filter(|&&g| !self.in_arena(g * GRANULE)).step_by(others) {
            take(*g, &|_| "memory behind buffers");
        }
        drop(b);
        // (What was not opened when it was new came from somewhere else, and may go again.)
        for s in self.shown.iter().filter_map(OnceLock::get).filter(|s| s.opened.is_none()).take(BLOCKS) {
            let granules = (s.to - s.from) / GRANULE;
            for g in (0..granules).step_by(granules as usize / SOME + 1) {
                let from = g * GRANULE;
                all.push(super::alike::Both { what: "the title's own memory", resource: s.resource.clone(), at: from, cpu: (s.from + from) as usize, _holds: None });
            }
        }
        all
    }

    /// Where the card has all of this, for the report of a card that stopped where nobody says which address it could not read. (Under Wine the
    /// system's own log has that address, and it is of the same kind.)
    pub(crate) fn whereabouts(&self) -> String {
        let shown = self.shown.iter().filter_map(OnceLock::get).map(|s| (s.va, s.to - s.from));
        let windows = self.parts.iter().filter_map(OnceLock::get).flat_map(|p| [&p.window, &p.earlier[0], &p.earlier[1]]).filter_map(OnceLock::get);
        format!("the title's own memory at {}; windows at {}", runs(shown.collect()), runs(windows.map(|w| (w.va, 2 * STEP)).collect()))
    }

    /// What lies at one of the card's addresses, for the report of a card that stopped.
    pub(crate) fn what_is(&self, va: u64) -> Option<String> {
        if let Some(s) = self.shown.iter().filter_map(OnceLock::get).find(|s| va.wrapping_sub(s.va) < s.to - s.from) {
            return Some(format!("the title's own memory at {:#x}, shown in place ({:#x} to {:#x})", s.from + (va - s.va), s.from, s.to));
        }
        for (step, p) in self.parts.iter().enumerate().filter_map(|(step, p)| Some((step as u64, p.get()?))) {
            for (earlier, w) in [&p.window, &p.earlier[0], &p.earlier[1]].into_iter().enumerate().filter_map(|(i, w)| Some((i as u64, w.get()?))) {
                if va.wrapping_sub(w.va) >= 2 * STEP {
                    continue;
                }
                let address = (step * STEP + (va - w.va)).wrapping_sub(earlier * GRANULE);
                let g = address / GRANULE;
                // (Nobody waits for a lock when everything has stopped.)
                let books = self.backing.try_lock().ok();
                let held = books.as_ref().map_or("?".into(), |b| b.held.get(&g).copied().unwrap_or(0).to_string());
                let shows = books.as_ref().is_some_and(|b| b.shown.contains_key(&(step as u32, earlier as u8, ((va - w.va) / GRANULE) as u32)));
                return Some(format!(
                    "the title's {address:#x} in the window of {:#x} that begins {earlier} granules early: {}, held by {held}, {} there{}",
                    step * STEP,
                    if self.granule(g) == 0 { "no memory of its own" } else { "memory behind it" },
                    if shows { "a tile is shown" } else { "nothing is shown" },
                    if self.in_arena(address) { ", the frames' data" } else { "" },
                ));
            }
        }
        None
    }

    /// The same for an address nothing was put at yet: a view may name it (what has no memory reads as nothing).
    pub(crate) fn place_of_any(&self, address: u64) -> Option<(&ID3D12Resource, u64)> {
        if address >= SPAN {
            return None;
        }
        if self.shown(address).is_none() && self.window_at(address).is_none() {
            let _one = self.lock();
            self.window(address / STEP).ok()?;
        }
        self.place(address)
    }

    /// The buffer an address lies in, the byte offset within it, how many bytes lie there from it on, and the card's
    /// GPU virtual address — in a single `shown`/`window_at` lookup (equivalent to `place_of_any` + `room` + `va`).
    #[inline]
    pub(crate) fn buffer_place(&self, address: u64) -> Option<(&ID3D12Resource, u64, u64, u64)> {
        if address >= SPAN {
            return None;
        }
        if let Some(s) = self.shown(address) {
            let at = address - s.from;
            return Some((&s.resource, at, s.to - address, s.va + at));
        }
        if let Some(w) = self.window_at(address) {
            let at = address % STEP;
            return Some((&w.resource, at, 2 * STEP - at, w.va + at));
        }
        {
            let _one = self.lock();
            let _ = self.window(address / STEP).ok()?;
        }
        if let Some(s) = self.shown(address) {
            let at = address - s.from;
            return Some((&s.resource, at, s.to - address, s.va + at));
        }
        let w = self.window_at(address)?;
        let at = address % STEP;
        Some((&w.resource, at, 2 * STEP - at, w.va + at))
    }

    /// The title address of one the processor used: the engine writes its arena where the card's memory is mapped, and hands such a
    /// pointer on as the address in places.
    #[inline]
    pub(crate) fn title_address(&self, a: u64) -> u64 {
        match self.arena.get() {
            Some(b) if a.wrapping_sub(b.cpu) < b.len => b.address + (a - b.cpu),
            _ => a,
        }
    }

    /// The engine is done with a stretch of memory the processor reads too: the card is to see it ([`Cached::written_back`]). `false`: it is
    /// memory of another kind, where the card sees everything as soon as it is written.
    ///
    /// # Safety
    /// See there.
    pub(crate) unsafe fn written_back(&self, at: usize, bytes: usize) -> bool {
        let Some(c) = self.cached() else { return false };
        self.copy_there(c, at, bytes);
        // SAFETY: the caller's.
        unsafe { c.written_back(at, bytes) }
    }

    /// With [`sparse_copy`]: whatever part of the card's copy a stretch reaches into has memory from now on, for good. (Else one look.)
    #[inline]
    fn copy_there(&self, c: &Cached, at: usize, bytes: usize) {
        if c.lacks(at, bytes) {
            self.parts_for(c, at, bytes);
        }
    }

    /// The card is to write bytes at a title address itself: a copy, an update, a result of a query or a clock, rows of a texture, an unordered view. In
    /// the copy of the frames' data nobody may have been done with bytes there before, so with [`sparse_copy`] the place gets its memory now: what is
    /// written where there is none is lost. (No buffer of the engine's lay in the frames' data in any log, but a view may be placed anywhere.)
    #[inline]
    pub(crate) fn card_writes(&self, address: u64, len: u64) {
        // (What the card writes the title does not have: such vertices must not come back from the title's bytes, so they never rest.)
        self.rests.stays(address, len);
        if let Some(a) = self.arena.get()
            && let Some(c) = &a.cached
        {
            let (from, to) = (address.max(a.address), address.saturating_add(len).min(a.address + a.len));
            if from < to {
                let (at, bytes) = ((a.cpu + (from - a.address)) as usize, (to - from) as usize);
                if c.lacks(at, bytes) {
                    self.counts.copy_for_card.fetch_add(1, Relaxed);
                    self.parts_for(c, at, bytes);
                }
            }
        }
    }

    /// Gives the parts of the copy that a stretch reaches into and that have no memory theirs, all in one go.
    #[cold]
    fn parts_for(&self, c: &Cached, at: usize, bytes: usize) {
        let mut refused = self.parting.lock().unwrap_or_else(|e| e.into_inner());
        // (None: somebody was here first.)
        let wanting = c.wanting(at, bytes, GRANULE as usize);
        if wanting.is_empty() || refused.is_some_and(|when| when.elapsed() < PARTS_AGAIN) {
            return;
        }
        *refused = match self.parts_of_copy(c, &wanting) {
            Ok(()) => None,
            Err(why) => {
                // (The frame's job sends its stretches again with every frame: what is lost meanwhile comes with the first one that finds memory.)
                if self.counts.copy_refused.fetch_add(1, Relaxed) < 8 {
                    tracing::error!(why, parts = wanting.len(), "PC renderer: no memory for parts of the frames' data on the card: it reads noughts there for now");
                }
                Some(Instant::now())
            }
        };
    }

    /// Puts memory behind parts of the copy (each with its granules): rows of granules out of the heaps made ahead for buffers, which never go back, as the
    /// copy in one piece never does. A part is told of only when the card has its memory in every window that shows it: the lists that read it may be
    /// with a queue already, behind the count the frame's job writes after its copies, and no queue waits for the mapper on their behalf.
    fn parts_of_copy(&self, c: &Cached, wanting: &[(usize, usize)]) -> Result<(), String> {
        let arena = self.arena.get().ok_or("no arena")?;
        // (The copy is of the block's last granules.)
        let first = arena.address / GRANULE + arena.len.div_ceil(GRANULE) - c.len() as u64 / GRANULE;
        let begins_in = arena.address / STEP;
        let mut b = self.lock();
        let (mut found, mut runs, mut why) = (Vec::with_capacity(wanting.len()), Runs::default(), None);
        for &(part, count) in wanting {
            let from = first + (part * PART) as u64 / GRANULE;
            // (It has a row already if its mapping failed.)
            let had = b.places.get(&from).copied();
            let row = match had {
                Some(row) => row,
                None => match self.row_for_copy(&mut b, count) {
                    Ok(row) => row,
                    Err(e) => {
                        why = Some(e);
                        break;
                    }
                },
            };
            let cpu = b.heaps[row.0 as usize].there().cpu + row.1 as usize * GRANULE as usize;
            // SAFETY: granules nobody else has, of a heap that is mapped for good. (A heap whose granules are dealt out is not made nought.)
            unsafe { zero_copy_heap(cpu, count * GRANULE as usize) };
            for (g, place) in (0..count as u32).map(|t| (from + u64::from(t), (row.0, row.1 + t))) {
                b.places.insert(g, place);
                // (In the window the block begins in, in its own if that is another, and wherever else somebody looked at it before.)
                runs.add(begins_in, 0, (g - begins_in * PER) as u32, place);
                if g / PER != begins_in {
                    runs.add(g / PER, 0, (g % PER) as u32, place);
                }
                for &(n, _) in b.second.as_ref().and_then(|s| s.at.get(&g)).into_iter().flatten() {
                    runs.add(self.second_from / STEP, 0, (self.second_from % STEP / GRANULE) as u32 + n, place);
                }
                for (step, earlier, to) in self.seen_earlier(g) {
                    runs.add(step, earlier, to, place);
                }
            }
            found.push((part, cpu));
        }
        let mapped = self.map(&mut b, runs.0);
        if b.free.len() < low() && self.worker.load(Acquire) {
            self.called.notify_one();
        }
        drop(b);
        mapped?;
        self.mapper.settle();
        for &(part, cpu) in &found {
            c.part_is_at(part, cpu);
        }
        self.counts.copy_parts.fetch_add(found.len() as u64, Relaxed);
        why.map_or(Ok(()), Err)
    }

    /// A row of `count` granules for a part of that copy, counted as taken: out of a heap whose granules are dealt out, a new one if none has such a row
    /// free, and if the card has no heap left, ordinary memory, which it reads over the bus.
    fn row_for_copy(&self, b: &mut Backing, count: usize) -> Result<(u32, u32), String> {
        let bytes = count as u64 * GRANULE;
        let mut row = b.take_contiguous(count);
        if row.is_none()
            && bytes <= self.dealt
            && let Ok(heap) = self.heap_to_deal()
        {
            self.deal(b, heap);
            self.counts.at_once.fetch_add(1, Relaxed);
            row = b.take_contiguous(count);
        }
        let row = match row {
            Some(row) => row,
            None => {
                let heap = self.heap_of(bytes, cvv::ORDINARY, D3D12_HEAP_FLAG_NONE)?;
                self.counts.beside.fetch_add(bytes, Relaxed);
                self.counts.copy_beside.fetch_add(1, Relaxed);
                b.heaps.push(Tiles::whole(heap));
                (b.heaps.len() as u32 - 1, 0)
            }
        };
        b.heaps[row.0 as usize].used += count as u32;
        self.counts.backed.fetch_add(bytes, Relaxed);
        Ok(row)
    }

    /// The same for a large stretch in which others may be at work ([`Cached::written_back_whole`]).
    ///
    /// # Safety
    /// See there.
    pub(crate) unsafe fn written_back_whole(&self, at: usize, bytes: usize) {
        if let Some(c) = self.cached() {
            self.copy_there(c, at, bytes);
            // SAFETY: the caller's.
            unsafe { c.written_back_whole(at, bytes) };
        }
    }

    /// The same for the persistent lasting-data pool (`turns.rs`), using [`Cached::written_back_lasting`].
    ///
    /// # Safety
    /// See there.
    pub(crate) unsafe fn written_back_lasting(&self, at: usize, bytes: usize) {
        if let Some(c) = self.cached() {
            self.copy_there(c, at, bytes);
            // SAFETY: the caller's.
            unsafe { c.written_back_lasting(at, bytes) };
        }
    }

    /// Bytes at a title address in the block of [`Self::arena`] were written in place, and are done with.
    pub(crate) fn in_place(&self, address: u64, len: u64) {
        if self.in_arena(address)
            && let Some(at) = self.pointer(address)
        {
            // SAFETY: in the block, which is one piece for the processor.
            unsafe { self.written_back(at as usize, len as usize) };
        }
    }

    /// The part of the frames' data the processor reads too.
    pub(crate) fn cached(&self) -> Option<&Cached> {
        self.arena.get()?.cached.as_ref()
    }

    /// The bytes at a title address are in the block of [`Self::arena`].
    #[inline]
    pub(crate) fn in_arena(&self, address: u64) -> bool {
        self.arena.get().is_some_and(|b| address.wrapping_sub(b.address) < b.len)
    }

    fn lock(&self) -> MutexGuard<'_, Backing> {
        self.backing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The window of a step, made at its first use (under the backing's lock).
    fn window(&self, at: u64) -> Result<&Window, String> {
        self.window_from(at, 0)
    }

    /// The same, or the one that begins one or two granules before the step does.
    fn window_from(&self, at: u64, earlier: u32) -> Result<&Window, String> {
        if at >= SPAN / STEP {
            return Err("past the span".into());
        }
        let part = self.part_of(at);
        let cell = if earlier == 0 { &part.window } else { &part.earlier[earlier as usize - 1] };
        if let Some(w) = cell.get() {
            return Ok(w);
        }
        let desc = buffer_desc(2 * STEP, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation.
        unsafe { self.device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource) }.map_err(err("a window"))?;
        let resource = resource.ok_or("no window")?;
        // SAFETY: a name for reports; the text is copied.
        let _ = unsafe { resource.SetName(&HSTRING::from(format!("window {:#x} -{earlier}", at * STEP))) };
        // SAFETY: a plain query.
        let va = unsafe { resource.GetGPUVirtualAddress() };
        careful::lies(va, 2 * STEP, careful::WINDOW, at * STEP);
        Ok(cell.get_or_init(|| Window { resource, va }))
    }

    /// Where else a granule is shown: the windows that begin earlier (the step, how many granules), and its place in them.
    fn seen_earlier(&self, g: u64) -> impl Iterator<Item = (u64, u32, u32)> + use<> {
        let bits = self.part(g / PER).map_or(0, |p| p.in_earlier[(g % PER) as usize].load(Acquire));
        (0..4u32).filter(move |b| bits >> b & 1 != 0).map(move |b| {
            let (step, earlier) = (g / PER - u64::from(b / 2), b % 2 + 1);
            (step, earlier, (g - step * PER) as u32 + earlier)
        })
    }

    /// A place for a view of 12-byte texels that begins at an address: a buffer, the place in it, a multiple of 12, and how many bytes lie
    /// there from it on. The `len` bytes are shown there from now on, with whatever memory they have or get. `None`: the address is no
    /// multiple of 4, it lies outside, or in the first granules of a block of the title's own memory, which has nothing in front.
    pub(crate) fn on_twelve(&self, address: u64, len: u64) -> Option<(&ID3D12Resource, u64, u64)> {
        let (buffer, at) = self.place_of_any(address)?;
        let (off, room) = ((at % 12) as u32, self.room(address));
        if off == 0 {
            return Some((buffer, at, room));
        }
        if off % 4 != 0 {
            return None;
        }
        if let Some(s) = self.shown(address) {
            let later = off / 4;
            let from = u64::from(later) * GRANULE;
            if at < from {
                return None;
            }
            let cell = &s.later[later as usize - 1];
            if cell.get().is_none() {
                let made = self.over(&s.heap, from, s.to - s.from - from, s.flags).ok()?;
                let _ = cell.set(made);
            }
            return Some((cell.get()?, at - from, room));
        }
        let earlier = 3 - off / 4;
        let (step, more) = (address / STEP, u64::from(earlier) * GRANULE);
        // (The last granules of the window's second half have moved out of it.)
        let last = ((address + len.max(1) - 1) / GRANULE).min((step + 2) * PER - 1 - u64::from(earlier));
        let bit = |g: u64| 1u8 << (earlier - 1 + 2 * (g / PER - step) as u32);
        let fresh = |g: &u64| self.part(g / PER).is_none_or(|p| p.in_earlier[(g % PER) as usize].load(Acquire) & bit(*g) == 0);
        if (address / GRANULE..=last).any(|g| fresh(&g)) {
            let mut b = self.lock();
            let all: Vec<u64> = (address / GRANULE..=last).filter(fresh).collect();
            let mut runs = Runs::default();
            for g in &all {
                if let Some(&tile) = b.places.get(g) {
                    runs.add(step, earlier, (g - step * PER) as u32 + earlier, tile);
                }
            }
            self.window_from(step, earlier).ok()?;
            self.map(&mut b, runs.0).ok()?;
            for &g in &all {
                self.part_of(g / PER).in_earlier[(g % PER) as usize].fetch_or(bit(g), Release);
            }
            self.counts.earlier.fetch_add(all.len() as u64, Relaxed);
        }
        Some((&self.part(step)?.earlier[earlier as usize - 1].get()?.resource, at + more, room - more))
    }

    /// Whether the bytes lie in the span, all of them.
    #[inline]
    pub(crate) fn holds(address: u64, len: u64) -> bool {
        address != 0 && address < SPAN && len <= SPAN - address
    }

    /// The granules some bytes touch, each with whether the window the bytes begin in holds it in its second half.
    fn touched(address: u64, len: u64) -> impl Iterator<Item = (u64, bool)> {
        let own = address / STEP;
        (address / GRANULE..=(address + len.max(1) - 1) / GRANULE).map(move |g| (g, g * GRANULE / STEP != own))
    }

    /// Whether memory stands behind all of the bytes, in the window they begin in too.
    pub(crate) fn backed(&self, address: u64, len: u64) -> bool {
        if !Self::holds(address, len) {
            return false;
        }
        if let Some(s) = self.shown(address) {
            return address + len <= s.to;
        }
        Self::touched(address, len)
            .all(|(g, over)| self.granule(g) != 0 && (!over || self.also_before(g)))
    }

    /// Whether nothing is to be done for bytes that an address alone names: memory stands behind them, and where that is the title's own the books have it
    /// that they are needed. (Every draw asks this. Where the answer is no, [`Self::show`] is told once, for good.)
    #[inline]
    pub(crate) fn known(&self, address: u64, len: u64) -> bool {
        // (Beside memory of the card's nothing is shown.)
        self.backed(address, len)
            && (self.shown_at(address / GRANULE) == 0
                || self.written_down(address, len)
                || Self::touched(address, len).any(|(g, _)| self.granule(g) != 0))
    }

    /// All of the bytes are the title's own memory, shown in place, and who names them by an address alone need not say so (any more).
    fn written_down(&self, address: u64, len: u64) -> bool {
        let end = address + len.max(1);
        let (first, last) = (address / GRANULE, (end - 1) / GRANULE);
        // (Draws name whole buffers of many MiB: no more than one look at one word for each 64 KiB of them.)
        (first / PER..=last / PER).all(|step| {
            let (from, to) = (first.max(step * PER), last.min(step * PER + PER - 1));
            self.part(step).is_some_and(|p| {
                p.known[(from % PER) as usize..=(to % PER) as usize].iter().zip(from..).all(|(known, g)| {
                    let known = known.load(Acquire);
                    known == u32::MAX || {
                        let (from, to) = in_granule(g, address, end);
                        within(span(from, to), known)
                    }
                })
            })
        })
    }

    /// Shows the title's own memory at these bytes to the card in place: from now on both see what the other writes there. Where memory of
    /// the card stands behind them already it stays (`Ok(false)`).
    pub(crate) fn show(&self, address: u64, len: u64, wants: Wants) -> Result<bool, String> {
        if !Self::holds(address, len) || len > STEP {
            self.counts.outside.fetch_add(1, Relaxed);
            return Err(format!("{address:#x} and {len} bytes behind it have no window"));
        }
        // (All of it is, and that somebody needs just these bytes for good is written down.)
        let said = || match wants {
            Wants::Always(_) => self.written_down(address, len),
            Wants::Perhaps => Self::touched(address, len).all(|(g, _)| self.shown_at(g) != 0),
            Wants::Buffer => false,
        };
        let end = address + len.max(1);
        let in_one = || self.shown(address).is_some_and(|s| address + len <= s.to);
        if in_one() && said() {
            return Ok(true);
        }
        let mut b = self.lock();
        if Self::touched(address, len).any(|(g, _)| b.places.contains_key(&g)) {
            return Ok(false);
        }
        if let Err(why) = self.show_locked(address, len, &wants) {
            self.counts.not_shown.fetch_add(1, Relaxed);
            return Err(why);
        }
        if wants != Wants::Perhaps {
            for (g, _) in Self::touched(address, len) {
                let (from, to) = in_granule(g, address, end);
                if let Wants::Always(who) = wants {
                    if b.lying.get(&g).is_some_and(|all| from < all.1 && all.0 < to) {
                        b.lies(g, (from, to));
                    } else {
                        let named = b.meant.entry(g).or_default().named.get_or_insert_with(|| Named { who, from, to, frame: self.frame.load(Relaxed) });
                        (named.from, named.to) = (named.from.min(from), named.to.max(to));
                    }
                } else {
                    b.meant.entry(g).or_default().buffers += 1;
                    b.lies(g, (from, to));
                }
                self.needed(&mut b, g);
            }
        }
        if says()
            && let Wants::Always(who) = wants
        {
            tracing::info!("space: {who} names {len} bytes at {address:#x}, frame {}", self.frame.load(Relaxed));
        }
        Ok(true)
    }

    /// The buffer is gone that both used ([`Wants::Buffer`]).
    pub(crate) fn no_longer(&self, address: u64, len: u64) {
        let mut b = self.lock();
        for (g, _) in Self::touched(address, len) {
            let Some(meant) = b.meant.get_mut(&g) else { continue };
            meant.buffers = meant.buffers.saturating_sub(1);
            if meant.buffers == 0 && meant.named.is_none() {
                b.meant.remove(&g);
            }
            self.needed(&mut b, g);
        }
    }

    /// Says in the granule's own words what the books have of who needs the title's memory there, if that is shown: [`LOOSE`], [`NAMED`], or nought for
    /// buffers that both use, and which bytes are named ([`Part::known`]). As long as a buffer lies there the granule stays as it is, and most addresses in
    /// it are that buffer's: they would be in the books when it is gone, so its bytes ([`Backing::lying`]) count as known. What is named beside them is
    /// something else, and is written down. (One word has one stretch: what lies between the two is taken for known as well.)
    fn needed(&self, b: &mut Backing, g: u64) {
        // (Under the lock, as all that changes it.)
        if !b.held.contains_key(&g) && b.meant.get(&g).is_none_or(|m| m.buffers == 0) {
            b.lying.remove(&g);
        }
        let (p, i) = (self.part_of(g / PER), (g % PER) as usize);
        let at = p.shown_at[i].load(Relaxed);
        if at == 0 {
            return;
        }
        let meant = b.meant.get(&g);
        let (buffers, named) = meant.map_or((0, None), |m| (m.buffers, m.named.as_ref()));
        let bits = match named {
            _ if buffers != 0 => 0,
            Some(_) => NAMED,
            None => LOOSE,
        };
        let lies = b.lying.get(&g).copied();
        let known = match (lies, named.map(|n| (n.from, n.to))) {
            // (A buffer whose bytes nobody wrote down.)
            (None, _) if buffers != 0 || b.held.contains_key(&g) => u32::MAX,
            (Some(a), Some(b)) => span(a.0.min(b.0), a.1.max(b.1)),
            (one, other) => one.or(other).map_or(0, |(from, to)| span(from, to)),
        };
        p.known[i].store(known, Release);
        p.shown_at[i].store(at & BLOCK | bits, Release);
    }

    #[cfg(test)]
    pub(crate) fn opened_by_address(&self) -> u64 {
        self.counts.by_address.load(Relaxed)
    }

    /// The card sees the title's own memory at an address.
    #[cfg(test)]
    pub(crate) fn is_shown(&self, address: u64) -> bool {
        address < SPAN && self.shown(address).is_some()
    }

    /// `asks`: who, for the log.
    fn show_locked(&self, address: u64, len: u64, asks: &dyn std::fmt::Debug) -> Result<(), String> {
        let end = address + len.max(1);
        let blocks = self.counts.shows.load(Relaxed) as usize;
        // A heap in parts says through which of its blocks these bytes are shown ([`pieces::block`]): that one and no other, however many have them.
        let part = pieces::block(address as usize, end as usize);
        let is_it = |s: &Shown| match &part {
            Some(part) => (s.from, s.to) == (part.from as u64, part.to as u64),
            None => s.from <= address && end <= s.to,
        };
        // (Opened already, while the card had memory of its own for these bytes.)
        let n = match self.shown.iter().take(blocks).position(|s| s.get().is_some_and(|s| is_it(s))) {
            Some(n) => n,
            None => {
                let cell = self.shown.get(blocks).ok_or("too many blocks of the title's memory")?;
                let made = self.open(address, end, asks, part.as_ref())?;
                let (from, to) = (made.from, made.to);
                let _ = cell.set(made);
                self.counts.shows.fetch_add(1, Relaxed);
                self.counts.shown.fetch_add(to - from, Relaxed);
                blocks
            }
        };
        if let Some(part) = &part {
            if part.news {
                self.takes_over(n, part.from as u64, part.to as u64);
            }
            pieces::stands(part, address as usize, end as usize);
        }
        self.lies_in(n, address, end);
        Ok(())
    }

    /// Block `n` covers narrower blocks of the same memory, parts of a heap ([`pieces`]): what was shown through those between `from` and `to` is
    /// shown through it from now on. Whatever lay in one of them lies in this one, at the same bytes; so an address there leads to all of what it
    /// names as before, and what lies in two of them now has one block ([`Self::backed`] asks whether its bytes end in the block of the first). The
    /// narrower ones stay open: who has the card's address of something in them still has the same memory. (Under the lock, as all that changes it.)
    fn takes_over(&self, n: usize, from: u64, to: u64) {
        for g in from / GRANULE..to.div_ceil(GRANULE) {
            let Some(p) = self.part(g / PER) else { continue };
            let at = &p.shown_at[(g % PER) as usize];
            let now = at.load(Relaxed);
            if now & BLOCK != 0 && now & BLOCK != n as u16 + 1 {
                at.store(now & !BLOCK | (n as u16 + 1), Release);
            }
        }
    }

    /// These bytes are those of block `n` of the title's memory from now on, but for the granules the card has memory of its own for. As far as
    /// this knows nobody needs those to be that were not yet.
    fn lies_in(&self, n: usize, from: u64, to: u64) {
        for g in from / GRANULE..to.div_ceil(GRANULE) {
            if self.granule(g) == 0 {
                let loose = match self.shown_at(g) {
                    0 => LOOSE,
                    before => before & !BLOCK,
                };
                self.part_of(g / PER).shown_at[(g % PER) as usize].store((n as u16 + 1) | loose, Release);
            }
        }
    }

    /// Opens the title's memory with these bytes in it for the card. `part`: the block of a heap in parts they are shown through, which is a piece
    /// as any other here: opened when it was new, and let go until now.
    fn open(&self, address: u64, end: u64, asks: &dyn std::fmt::Debug, part: Option<&pieces::Shows>) -> Result<Shown, String> {
        let device: ID3D12Device13 = self.device.cast().map_err(err("a device that opens memory in place"))?;
        let piece = match part {
            Some(part) => Some(pieces::Piece { from: part.from, to: part.to, heap: Some(part.heap.clone()) }),
            None => pieces::around(address as usize),
        };
        let (from, to, heap, opened) = match piece {
            Some(piece) if end > piece.to as u64 => return Err(format!("bytes in two pieces of the title's memory at {address:#x}, {} bytes", end - address)),
            Some(pieces::Piece { from, to, heap: Some(heap) }) => {
                // (It was opened when it was new, and let go until somebody wants to see it.)
                let its = heap.cast::<ID3D12Pageable>().map_err(err("a heap that comes and goes"))?;
                // SAFETY: a heap over memory that stays.
                unsafe { device.MakeResident(&[Some(its)]) }.map_err(err("memory of the title's in reach of the card"))?;
                (from as u64, to as u64, heap, None)
            }
            // Memory that came from somewhere else: no more of it than somebody asks for, because of what that does to it (see [`pieces`]).
            _ => {
                /// How many are told of; with `XIAOHU_NATIVE_PC_RENDER_SPACE=1` all.
                const TOLD: u64 = 16;
                let (from, to) = Self::committed(address, end)?;
                let tell = self.counts.by_address.fetch_add(1, Relaxed) < TOLD || says();
                // SAFETY: committed memory of the title's, whole granules of one allocation.
                let heap: windows::core::Result<ID3D12Heap> = unsafe {
                    device.OpenExistingHeapFromAddress1(from as *const _, (to - from) as usize)
                };
                let opened = Instant::now();
                if tell {
                    let result = match &heap {
                        Ok(_) => "opened".to_string(),
                        Err(e) => format!("failed: {e}"),
                    };
                    tracing::warn!(
                        "space: OpenExistingHeapFromAddress1 [{from:#x}, {to:#x}): {result}, \
                         {} bytes at {address:#x} for {asks:?}",
                        end - address
                    );
                }
                let heap = heap.map_err(err("opening memory in place"))?;
                (from, to, heap, Some(opened))
            }
        };
        // Memory the processor writes combined is for the card to read only.
        let both = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER;
        let made = |flags| self.over(&heap, 0, to - from, flags).map(|r| (r, flags));
        let (resource, flags) = made(both).or_else(|_| made(D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER))?;
        // SAFETY: a plain query.
        let va = unsafe { resource.GetGPUVirtualAddress() };
        careful::lies(va, to - from, careful::SHOWN, from);
        Ok(Shown {
            resource,
            va,
            from,
            to,
            later: Default::default(),
            heap,
            opened,
            flags,
        })
    }

    /// The whole granules some bytes lie in, if there is memory behind them that was asked for at one time.
    fn committed(address: u64, end: u64) -> Result<(u64, u64), String> {
        let (from, to) = granules(address, end);
        let (mut at, mut allocation) = (from, None);
        while at < to {
            let mut m = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: a plain query into our own structure.
            let known = unsafe { VirtualQuery(Some(at as *const _), &mut m, size_of_val(&m)) } != 0;
            let good = known && m.State == MEM_COMMIT && m.Protect & (PAGE_NOACCESS | PAGE_GUARD) == PAGE_PROTECTION_FLAGS(0);
            if !good || *allocation.get_or_insert(m.AllocationBase) != m.AllocationBase {
                return Err(format!("no committed memory of the title's in one piece at {address:#x}, {} bytes ({from:#x} to {to:#x})", end - address));
            }
            at = m.BaseAddress as u64 + m.RegionSize as u64;
        }
        Ok((from, to))
    }

    /// A buffer over some of a heap that is the title's own memory. (`from` is a whole number of granules.)
    fn over(&self, heap: &ID3D12Heap, from: u64, bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, String> {
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: a plain buffer inside the heap.
        unsafe { self.device.CreatePlacedResource(heap, from, &buffer_desc(bytes, flags), D3D12_RESOURCE_STATE_COMMON, None, &mut resource) }
            .map_err(err("a buffer over memory in place"))?;
        resource.ok_or("no buffer over memory in place".into())
    }

    /// Puts memory behind the bytes where none is yet. It returns when lists on any queue may use them.
    pub(crate) fn back(&self, address: u64, len: u64) -> Result<(), String> {
        if self.backed(address, len) {
            return Ok(());
        }
        self.heaps_before(address, len);
        // (The books are free while somebody else gives memory back: [`Self::frame`] and [`Self::work`] need them for that.)
        promise::again_in_words(|| self.back_locked(&mut self.lock(), address, len, false), || ())
    }

    /// A buffer lies in the bytes from now on that only the card uses, and the processor where the engine says so: memory stands behind them until it
    /// is let go. `Ok(true)`: some of them were the title's own memory shown in place, and are the card's now, elsewhere: whatever names them by the
    /// card's address has to be told. (Also when they became that with a neighbour in the same 64 KiB, of whose bytes alone was told then.)
    pub(crate) fn hold(&self, address: u64, len: u64) -> Result<bool, String> {
        self.heaps_before(address, len);
        // (Nothing of it is in the books before there is memory.)
        promise::again_in_words(|| self.hold_once(address, len), || ())
    }

    fn hold_once(&self, address: u64, len: u64) -> Result<bool, String> {
        let mut b = self.lock();
        if !b.hollow.is_empty() && Self::holds(address, len) && len <= STEP {
            // (Who comes now gets memory like everybody.)
            for (g, _) in Self::touched(address, len) {
                if b.hollow.remove(&g) {
                    self.set_granule(g, 0);
                }
            }
        }
        let shown = Self::holds(address, len) && len <= STEP && Self::touched(address, len).any(|(g, _)| self.shown_at(g) != 0);
        // Something else may lie in the same 64 KiB that needs the title's memory there, or was given it because of such a one. What was only named by
        // addresses in this buffer was this buffer, before the engine said so, or is gone: no two things lie at one address.
        let end = address + len.max(1);
        let others = |b: &Backing, g: u64| {
            let mine = |n: &Named| address <= g * GRANULE + u64::from(n.from) && g * GRANULE + u64::from(n.to) <= end;
            self.shown_at(g) != 0
                && (b.held.contains_key(&g) || b.meant.get(&g).is_some_and(|m| m.buffers != 0 || m.named.as_ref().is_some_and(|n| !mine(n))))
        };
        let with = Self::touched(address, len).map(|(g, _)| g).find(|&g| shown && others(&b, g));
        let needed = with.is_some();
        if let Some(g) = with {
            /// How many are told of; with `XIAOHU_NATIVE_PC_RENDER_SPACE=1` all.
            const TOLD: u64 = 32;
            if says() || self.counts.with_others.load(Relaxed) < TOLD {
                let held = b.held.get(&g).copied().unwrap_or(0);
                let (buffers, named) = b.meant.get(&g).map_or((0, None), |m| (m.buffers, m.named.as_ref()));
                let named = named.map(|n| format!(", {} named its bytes {}..{} in frame {}", n.who, n.from, n.to, n.frame)).unwrap_or_default();
                tracing::info!(
                    "space: {len} bytes of the card's at {address:#x} lie with others in the title's memory, frame {}: in the 64 KiB at {:#x} are {held} \
                     others of the card's and {buffers} buffers both use{named}",
                    self.frame.load(Relaxed),
                    g * GRANULE
                );
            }
            // Then all of it is that, as far as it goes: a buffer has one address on the card. (Where that cannot be, what is left gets the card's.)
            self.counts.with_others.fetch_add(1, Relaxed);
            if self.show_locked(address, len, &"what lies there with others").is_err() {
                self.counts.not_shown.fetch_add(1, Relaxed);
            }
        }
        self.back_locked(&mut b, address, len, shown && !needed)?;
        if !b.copied.is_empty() {
            Self::touched(address, len).for_each(|(g, _)| self.set_copied(&mut b, g, false));
        }
        if needed && !self.backed(address, len) {
            /// How many are told of.
            const TOLD: u64 = 16;
            if self.counts.in_two.fetch_add(1, Relaxed) < TOLD {
                tracing::warn!("space: {len} bytes at {address:#x} begin in the card's memory and end in the title's: no address of the card's has them all");
            }
        }
        for (g, _) in Self::touched(address, len) {
            if shown && !needed {
                b.meant.remove(&g);
            }
            *b.held.entry(g).or_default() += 1;
            if self.shown_at(g) != 0 {
                b.lies(g, in_granule(g, address, end));
            }
            self.needed(&mut b, g);
        }
        Ok(Self::touched(address, len).any(|(g, _)| b.taken.contains(&g)))
    }

    /// The card gets a copy of bytes of streamed memory that no buffer is announced for (any more), for the lists of the frames until nobody reads them.
    ///
    /// Shown in place, the page would be opened by its address for good. Whatever lies there next would be the title's memory too, and a buffer that
    /// begins in the 64 KiB before it, where the card has memory of its own, would have its end nowhere.
    ///
    /// The 64 KiB around it are there from then on, with nothing but these bytes in them: see [`Self::is_copy`]. What a buffer holds is not written.
    pub(crate) fn copy_for_now(&self, address: u64, len: u64) -> Result<(), String> {
        let mut there = vec![0; len as usize];
        if !files::copied(address, &mut there) {
            return Err(format!("no memory of the title's to copy at {address:#x}, {len} bytes"));
        }
        if Self::holds(address, len) && Self::touched(address, len).any(|(g, _)| self.shown_at(g) != 0) {
            // (Some of it is the title's own memory shown in place: that is sorted out as for a buffer.)
            self.hold(address, len)?;
            // SAFETY: our own bytes.
            let done = unsafe { self.write(address, there.as_ptr(), len) };
            self.let_go(address, len);
            return done;
        }
        self.heaps_before(address, len);
        // (Nothing of it is in the books before there is memory: where Windows refuses some it is asked again.)
        let back = || {
            let (mut b, mut ours) = (self.lock(), Vec::new());
            self.back_locked(&mut b, address, len, false)?;
            for (g, _) in Self::touched(address, len) {
                let held = b.held.entry(g).or_default();
                *held += 1;
                if *held == 1 {
                    self.set_copied(&mut b, g, true);
                }
                if b.copied.contains(&g) {
                    let from = address.max(g * GRANULE);
                    ours.push((from, (address + len).min((g + 1) * GRANULE) - from));
                }
            }
            Ok(ours)
        };
        let ours = promise::again_in_words(back, || ())?;
        // SAFETY: our own bytes.
        let done = ours.iter().try_for_each(|&(from, bytes)| unsafe { self.write(from, there[(from - address) as usize..].as_ptr(), bytes) });
        self.let_go(address, len);
        done
    }

    /// Memory stands behind some of the bytes only because something in the same 64 KiB was copied: these may never have been, or the title wrote
    /// others since. (NOTICE#11, 490f6709: only the first of two inputs came.)
    pub(crate) fn is_copy(&self, address: u64, len: u64) -> bool {
        if self.copied_now.load(Acquire) == 0 || !Self::holds(address, len) {
            return false;
        }
        Self::touched(address, len).any(|(g, _)| self.is_copied(g))
    }

    /// The buffer that lay there is gone.
    pub(crate) fn let_go(&self, address: u64, len: u64) {
        if !Self::holds(address, len) {
            return;
        }
        let mut b = self.lock();
        // (Under the lock: the frames of those that leave go up from first to last.)
        let frame = self.frame.load(Relaxed);
        for (g, _) in Self::touched(address, len) {
            b.let_go(g, frame);
            self.needed(&mut b, g);
        }
    }

    /// Nobody reads what is written into these bytes, which are held: no memory stands behind them any more. What a program writes there is lost, and it
    /// reads noughts. Only granules that are this buffer's alone, and that nothing else shows. How many bytes went. (Held anew they have memory again.)
    ///
    /// Lists on their way may have been led to the tiles: those are nobody's until as many frames have ended as for any buffer that goes.
    pub(crate) fn hollow(&self, address: u64, len: u64) -> u64 {
        // (Without ReBAR the tiles lie in card-only memory that the processor cannot zero before handing them to another buffer.)
        if self.copies || !Self::holds(address, len) || self.in_arena(address) {
            return 0;
        }
        let step = address / STEP;
        let mut b = self.lock();
        let mine = |b: &Backing, g: u64| {
            g / PER == step
                && b.held.get(&g) == Some(&1)
                && b.places.contains_key(&g)
                && self.shown_at(g) == 0
                && !b.taken.contains(&g)
                && !b.copied.contains(&g)
                && self.seen_earlier(g).next().is_none()
                && !self.also_before(g)
                && b.second.as_ref().is_none_or(|second| !second.at.contains_key(&g))
        };
        let those: Vec<u64> = (address.div_ceil(GRANULE)..(address + len) / GRANULE).filter(|&g| mine(&b, g)).collect();
        if those.is_empty() {
            return 0;
        }
        let Ok(window) = self.window_from(step, 0) else { return 0 };
        let rows: Vec<Row> = those.chunk_by(|a, b| a + 1 == *b).map(|run| Row { to: (run[0] % PER) as u32, from: 0, tiles: run.len() as u32 }).collect();
        self.mapper.map(&window.resource, None, &rows);
        let frame = self.frame.load(Relaxed);
        for &g in &those {
            b.shown.remove(&(step as u32, 0, (g % PER) as u32));
            if let Some(tile) = b.places.remove(&g) {
                b.hollowed.push_back((frame, tile));
            }
            b.hollow.insert(g);
            self.set_granule(g, HOLLOW);
        }
        those.len() as u64 * GRANULE
    }

    /// How many frames there were.
    pub(crate) fn frames(&self) -> u64 {
        self.frame.load(Relaxed)
    }

    /// A frame ended: memory nobody has held for [`FRAMES`] of them is free for others.
    pub(crate) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        look_at_reserve(now);
        let mut b = self.lock();
        // (4 MiB a frame: whoever needs memory waits for these books meanwhile, and there are 128 MiB at once. The rest stay nobody's for some frames more.)
        const AT_ONCE: usize = 64;
        let mut zeroed = 0;
        while let Some(&(since, tile)) = b.hollowed.front()
            && since + FRAMES <= now
            && zeroed < AT_ONCE
        {
            b.hollowed.pop_front();
            let heap = &mut b.heaps[tile.0 as usize];
            let cpu = heap.there().cpu;
            if cpu != 0 {
                // SAFETY: the tile was unmapped `FRAMES` frames ago and is not in `b.free` yet, so nothing uses it.
                unsafe { std::ptr::write_bytes((cpu + tile.1 as usize * GRANULE as usize) as *mut u8, 0, GRANULE as usize) };
                zeroed += 1;
            }
            heap.used -= 1;
            if heap.used == 0 {
                b.empty.push_back((now, tile.0, Instant::now()));
            }
            b.free.insert(tile);
            self.counts.given_back.fetch_add(GRANULE, Relaxed);
        }
        if zeroed > 0 {
            super::cached::wc_fence();
        }
        while let Some(g) = b.over(now) {
            self.set_copied(&mut b, g, false);
            if b.hollow.remove(&g) {
                self.set_granule(g, 0);
            }
            if let Some(tile) = b.places.remove(&g) {
                let heap = &mut b.heaps[tile.0 as usize];
                heap.used -= 1;
                if heap.used == 0 {
                    b.empty.push_back((now, tile.0, Instant::now()));
                }
                // Its old place in the window still shows the tile until the address is used again: nothing reads there.
                self.set_granule(g, 0);
                self.set_also_before(g, false);
                b.taken.remove(&g);
                b.free.insert(tile);
                if let Some(second) = &mut b.second {
                    if let Some(p) = self.part(g / PER) {
                        p.second[(g % PER) as usize].store(0, Release);
                    }
                    let gone = second.forget(g);
                    self.counts.second.fetch_sub(gone, Relaxed);
                }
                self.counts.given_back.fetch_add(GRANULE, Relaxed);
            }
        }
        self.heaps_go(&mut b, now);
        if self.worker.load(Acquire) {
            let to_do = b.free.len() < low() || b.gone.front().is_some_and(|(sent, _)| *sent <= self.mapper.done());
            drop(b);
            if to_do {
                self.called.notify_one();
            }
        } else {
            let gone = self.past(&mut b, usize::MAX);
            drop(b);
            self.let_heaps_go(gone);
        }
    }

    /// Makes heaps ahead of need and gives those nothing leads to any more back to the card, until the process ends: a heap takes a millisecond
    /// or two either way, which nobody who loads or draws should wait. (Where nobody is in here it happens where it comes up.)
    pub(crate) fn work(&self) {
        self.worker.store(true, Release);
        loop {
            if let Err(why) = self.round(true) {
                // (Whoever needs one at once will say the same, and what went wrong for it.)
                tracing::warn!(why, "PC renderer: no memory of the card's ahead of need");
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        }
    }

    /// One round of that; `wait`: until there is something to do. Whether there was.
    fn round(&self, wait: bool) -> Result<bool, String> {
        // (Where the card has refused somebody memory nobody waits between two: asked anew after each sleep.)
        let paced = || paced_free() && !promise::is_in_doubt();
        let fill = fill_first();
        let (gone, more) = {
            let mut b = self.lock();
            loop {
                let (free, want) = (b.free.len(), low());
                let more = free < want;
                let has_room = fill_first_has_room(card::budget_free());
                let gone = if round_may_free(free, want, promise::is_in_doubt(), has_room, fill) {
                    self.past(&mut b, past_limit(paced()))
                } else {
                    if b.gone.front().is_some_and(|(sent, _)| *sent <= self.mapper.done()) {
                        self.counts.fill_first_waits.fetch_add(1, Relaxed);
                    }
                    Vec::new()
                };
                if more || !gone.is_empty() {
                    break (gone, more);
                }
                if !wait {
                    return Ok(false);
                }
                b = self.called.wait(b).unwrap_or_else(|e| e.into_inner());
            }
        };
        let rests = paced() && wait && !more && !gone.is_empty();
        self.let_heaps_go(gone);
        if rests {
            std::thread::sleep(PACED_FREE_BETWEEN);
        }
        if more {
            // (If the card refuses a new heap, release any deferred `gone` heaps before retrying.)
            let release = || {
                if fill {
                    let gone = {
                        let mut b = self.lock();
                        self.past(&mut b, usize::MAX)
                    };
                    self.let_heaps_go(gone);
                }
            };
            let heap = promise::again_in_words(|| self.heap_to_deal(), release)?;
            self.counts.ahead.fetch_add(1, Relaxed);
            let mut b = self.lock();
            let n = self.deal(&mut b, heap);
            if ahead_go_back() {
                // (As one whose last granule went just now. Under the lock: the frames in that row go up from first to last.)
                b.empty.push_back((self.frame.load(Relaxed), n, Instant::now()));
            }
        }
        Ok(true)
    }

    /// Heaps nothing leads to any more, out of the books: at most `most` of them.
    fn past(&self, b: &mut Backing, most: usize) -> Vec<Heap> {
        if b.gone.is_empty() {
            return Vec::new();
        }
        let done = self.mapper.done();
        let count = b.gone.iter().take(most).take_while(|(sent, _)| *sent <= done).count();
        b.gone.drain(..count).map(|(_, h)| h).collect()
    }

    fn let_heaps_go(&self, gone: Vec<Heap>) {
        self.counts.heaps.fetch_sub(self.dealt * gone.len() as u64, Relaxed);
        self.counts.heaps_gone.fetch_add(gone.len() as u64, Relaxed);
    }

    /// The granules of a heap are there for whoever needs some. Its number.
    fn deal(&self, b: &mut Backing, heap: Heap) -> u32 {
        let n = b.vacant.pop_first().unwrap_or(b.heaps.len() as u32);
        match b.heaps.get_mut(n as usize) {
            Some(t) => *t = Tiles::dealt(heap, self.dealt),
            None => b.heaps.push(Tiles::dealt(heap, self.dealt)),
        }
        b.free.extend((0..(self.dealt / GRANULE) as u32).map(|t| (n, t)));
        n
    }

    /// Heaps nothing was in for [`KEPT`] frames, or for too long by the clock ([`card::is_done_with`]), go back to the card, but for [`SPARE`]; on a Radeon
    /// only as many as somebody needs ([`keeps_heaps`]).
    fn heaps_go(&self, b: &mut Backing, now: u64) {
        let all = !keeps_heaps() || b.empty.is_empty() || promise::is_in_doubt();
        let most = if all { usize::MAX } else { heaps_wanted(card::memory_used(), b.gone.len(), self.dealt) };
        self.heaps_go_but(b, now, most);
    }

    /// (`most`: so many at once.)
    fn heaps_go_but(&self, b: &mut Backing, now: u64, most: usize) {
        let idle = |t: &Tiles| t.used == 0 && t.heap.is_some() && !t.shows.is_empty();
        let (mut going, mut spared) = (Vec::new(), Vec::new());
        // (Counted once: there are thousands of heaps, and hundreds can run empty in one frame.)
        let mut empty = None;
        let tight = tight_heaps() && !keeps_heaps();
        let small = small_rooms() && !keeps_heaps();
        let kept_frames = if tight { KEPT_TIGHT } else { KEPT };
        let mut holes = 0;
        let in_doubt = promise::is_in_doubt();
        let has_room = fill_first_has_room(card::budget_free());
        let (fill, low_tiles, heap_tiles) = (fill_first(), low(), (self.dealt / GRANULE) as usize);
        // (Not where the card has refused somebody memory: then all that is over with goes at once. Those that are left stand at the front in the next frame.)
        let paced = if paced_free() && !in_doubt { PACED_IN_A_FRAME } else { usize::MAX };
        while going.len() < paced
            && let Some(&(since, n, at)) = b.empty.front()
            && (since + kept_frames <= now || most != 0 && card::is_done_with(at))
        {
            b.empty.pop_front();
            // (Used again since: if it ran empty again, that is written down behind this one.)
            if !idle(&b.heaps[n as usize]) || b.empty.iter().any(|e| e.1 == n) {
                continue;
            }
            let empty = empty.get_or_insert_with(|| {
                let empty = b.heaps.iter().filter(|t| idle(t)).count();
                holes = (b.free.len() as u64 * GRANULE).saturating_sub(empty as u64 * self.dealt);
                empty
            });
            let excess = if tight {
                excess_tight(*empty, self.dealt, holes)
            } else if small {
                excess_beside(*empty, self.dealt, holes)
            } else {
                excess_heaps(*empty, self.dealt)
            };
            if excess == 0 || going.len() >= most {
                spared.push((now, n, Instant::now()));
                continue;
            }
            if !retire_may_go(b.free.len(), low_tiles, heap_tiles, in_doubt, has_room, fill) {
                b.empty.push_front((since, n, at));
                break;
            }
            if tight {
                let baseline = if small { excess_beside(*empty, self.dealt, holes) } else { excess_heaps(*empty, self.dealt) };
                if baseline == 0 || since + KEPT > now {
                    self.counts.tight_saved.fetch_add(self.dealt, Relaxed);
                }
            }
            *empty -= 1;
            going.extend(self.nothing_leads_to(b, n));
        }
        b.empty.extend(spared);
        if !going.is_empty() {
            let after = self.mapper.sent();
            b.gone.extend(going.into_iter().map(|h| (after, h)));
        }
    }

    /// Takes a heap with nothing in it out of the books. Every place that still shows some of it shows nothing from now on: it reads as noughts.
    fn nothing_leads_to(&self, b: &mut Backing, n: u32) -> Option<Heap> {
        let tiles = &mut b.heaps[n as usize];
        let heap = tiles.heap.take()?;
        let mut places: Vec<Place> = Vec::new();
        for (t, shows) in std::mem::take(&mut tiles.shows).into_iter().enumerate() {
            b.free.remove(&(n, t as u32));
            places.extend(shows.into_iter().filter(|p| b.shown.get(p) == Some(&(n, t as u32)) && b.shown.remove(p).is_some()));
        }
        b.vacant.insert(n);
        places.sort_unstable();
        for of_window in places.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            let (step, earlier, _) = of_window[0];
            let Ok(window) = self.window_from(step.into(), earlier.into()) else { continue };
            let rows: Vec<Row> = of_window.chunk_by(|a, b| a.2 + 1 == b.2).map(|r| Row { to: r[0].2, from: 0, tiles: r.len() as u32 }).collect();
            self.mapper.map(&window.resource, None, &rows);
        }
        Some(heap)
    }

    /// Heaps for what [`Self::back_locked`] is about to need, made while the books are free for others ([`heaps_outside`]). Nothing is promised: if others take
    /// the tiles meanwhile, or the card has no more, that finds it out under the lock as ever, and says so.
    fn heaps_before(&self, address: u64, len: u64) {
        if !heaps_outside() || !Self::holds(address, len) || len > STEP {
            return;
        }
        let tiles = Self::touched(address, len).filter(|&(g, _)| self.granule(g) == 0 && self.shown_at(g) == 0).count();
        // (No more than it takes with none free, however fast others take them.)
        for _ in 0..(tiles as u64 * GRANULE).div_ceil(self.dealt) {
            if self.lock().free.len() >= tiles {
                return;
            }
            let hurry = Instant::now();
            let Ok(heap) = self.heap_to_deal() else { return };
            let mut b = self.lock();
            let n = self.deal(&mut b, heap);
            // (In the row of the empty ones from the start, as in [`Self::round`]: if the next is refused, or others were quicker, it goes back when nobody takes of it.)
            b.empty.push_back((self.frame.load(Relaxed), n, Instant::now()));
            drop(b);
            self.counts.at_once.fetch_add(1, Relaxed);
            slow::spent(On::Heaps, hurry.elapsed());
        }
    }

    /// Makes heaps until so many tiles are free. If the card has no more, those just made go again at once: somebody else needs the memory now.
    fn tiles_for(&self, b: &mut Backing, tiles: usize) -> Result<(), String> {
        let mut made = Vec::new();
        while b.free.len() < tiles {
            let hurry = std::time::Instant::now();
            match self.heap_to_deal() {
                Ok(heap) => made.push(self.deal(b, heap)),
                Err(why) => {
                    // (No tile of them was ever mapped or dealt out.)
                    let gone = made.into_iter().filter_map(|n| self.nothing_leads_to(b, n)).collect();
                    self.let_heaps_go(gone);
                    return Err(why);
                }
            }
            self.counts.at_once.fetch_add(1, Relaxed);
            slow::spent(On::Heaps, hurry.elapsed());
        }
        Ok(())
    }

    /// (Under the backing's lock. `instead`: also behind what is shown in place, which it is no longer then.)
    fn back_locked(&self, b: &mut Backing, address: u64, len: u64, instead: bool) -> Result<(), String> {
        if !Self::holds(address, len) || len > STEP {
            self.counts.outside.fetch_add(1, Relaxed);
            return Err(format!("{address:#x} and {len} bytes behind it have no window"));
        }
        if !instead && self.backed(address, len) {
            return Ok(());
        }
        let began = std::time::Instant::now();
        // (All that can fail comes first: a granule in the books that nothing stands behind would keep the title's memory from being shown there.)
        for step in address / STEP..=(address + len.max(1) - 1) / STEP {
            self.window_from(step, 0)?;
        }
        let without = |g: u64| (instead || self.shown_at(g) == 0) && self.granule(g) == 0;
        let tiles = Self::touched(address, len).filter(|&(g, _)| without(g) && !b.places.contains_key(&g)).count();
        self.tiles_for(b, tiles)?;
        if crate::engine::parts::contiguous_tiles_on() && tiles >= 2 {
            let heap_tiles = (self.dealt / GRANULE) as usize;
            let needed: Vec<u64> = Self::touched(address, len).filter_map(|(g, _)| (without(g) && !b.places.contains_key(&g)).then_some(g)).collect();
            for run in needed.chunk_by(|a, b| a + 1 == *b) {
                for chunk in run.chunks(heap_tiles) {
                    if chunk.len() < 2 {
                        continue;
                    }
                    let got = b.take_contiguous(chunk.len()).or_else(|| {
                        let hurry = std::time::Instant::now();
                        let heap = self.heap_to_deal().ok()?;
                        self.deal(b, heap);
                        self.counts.at_once.fetch_add(1, Relaxed);
                        slow::spent(On::Heaps, hurry.elapsed());
                        b.take_contiguous(chunk.len())
                    });
                    if let Some((heap, start)) = got {
                        for (k, &g) in chunk.iter().enumerate() {
                            b.places.insert(g, (heap, start + k as u32));
                        }
                        b.heaps[heap as usize].used += chunk.len() as u32;
                    }
                }
            }
        }
        let (mut fresh, mut over_seam): (Vec<u64>, Vec<u64>) = (Vec::new(), Vec::new());
        let mut runs = Runs::default();
        for (g, over) in Self::touched(address, len) {
            // (Shown in place: that is its memory.)
            if !instead && self.shown_at(g) != 0 {
                continue;
            }
            if self.granule(g) == 0 {
                // (A mapping that failed half way left a place without a window: it is used now.)
                if !b.places.contains_key(&g) {
                    // (With `XIAOHU_NATIVE_FULLEST_HEAP_FIRST=1` or `XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1`: fullest heap first so emptier heaps drain.)
                    let tile = b.take_tile(fullest_heap_first() || tight_heaps()).ok_or("no tile")?;
                    b.heaps[tile.0 as usize].used += 1;
                    b.places.insert(g, tile);
                }
                runs.add(g / PER, 0, (g % PER) as u32, b.places[&g]);
                if let Some(second) = &b.second {
                    for &(n, _) in second.at.get(&g).into_iter().flatten() {
                        runs.add(second.from / STEP, 0, (second.from % STEP / GRANULE) as u32 + n, b.places[&g]);
                    }
                }
                for (step, earlier, to) in self.seen_earlier(g) {
                    runs.add(step, earlier, to, b.places[&g]);
                }
                fresh.push(g);
            }
            // (One with nothing behind it, [`Self::hollow`], has no place.)
            if over
                && !self.also_before(g)
                && let Some(&tile) = b.places.get(&g)
            {
                let before = address / STEP;
                runs.add(before, 0, (g - before * PER) as u32, tile);
                over_seam.push(g);
            }
        }
        self.map(b, runs.0)?;
        if b.free.len() < low() && self.worker.load(Acquire) {
            self.called.notify_one();
        }
        self.counts.backed.fetch_add(fresh.len() as u64 * GRANULE, Relaxed);
        self.counts.over_seams.fetch_add(over_seam.len() as u64, Relaxed);
        for g in fresh {
            let (heap, tile) = b.places[&g];
            let cpu = match b.heaps[heap as usize].there().cpu {
                0 => NO_ADDRESS,
                cpu => cpu + tile as usize * GRANULE as usize,
            };
            if instead && self.shown_at(g) != 0 {
                // (What else lies there and was never announced is there still. If some of it cannot be read, nobody ever wrote it.)
                if cpu == NO_ADDRESS {
                    let mut there = vec![0; GRANULE as usize];
                    files::copied(g * GRANULE, &mut there);
                    let window = self.window(g / PER)?;
                    // SAFETY: our own bytes, and a granule that was just asked to have memory.
                    unsafe { self.mapper.carry(&window.resource, g % PER * GRANULE, g * GRANULE, there.as_ptr(), GRANULE) }?;
                } else {
                    // SAFETY: memory of ours that nobody else has yet.
                    files::copied(g * GRANULE, unsafe { std::slice::from_raw_parts_mut(cpu as *mut u8, GRANULE as usize) });
                }
                self.counts.instead.fetch_add(1, Relaxed);
                b.taken.insert(g);
            }
            self.set_granule(g, cpu);
            let (p, i) = (self.part_of(g / PER), (g % PER) as usize);
            p.known[i].store(0, Release);
            p.shown_at[i].store(0, Release);
        }
        for g in over_seam {
            self.set_also_before(g, true);
        }
        self.counts.mapping_us.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Mapping, began.elapsed());
        Ok(())
    }

    /// Shows the runs' tiles in their windows. Queues that run lists wait for it ([`Mapper::before`]); nobody does here.
    fn map(&self, b: &mut Backing, mut runs: Vec<Run>) -> Result<(), String> {
        if runs.is_empty() {
            return Ok(());
        }
        // (A call takes as many as there are of one window and one heap, and costs as much as for one.)
        let of = |r: &Run| (r.window, r.earlier, r.heap);
        runs.sort_by_key(of);
        for some in runs.chunk_by(|a, b| of(a) == of(b)) {
            let w = self.window_from(some[0].window, some[0].earlier)?;
            let rows: Vec<Row> = some.iter().map(|r| Row { to: r.to, from: r.from, tiles: r.tiles }).collect();
            self.mapper.map(&w.resource, Some(&b.heaps[some[0].heap as usize].there().heap), &rows);
        }
        for r in &runs {
            for i in 0..r.tiles {
                let (place, tile) = ((r.window as u32, r.earlier as u8, r.to + i), (r.heap, r.from + i));
                b.shown.insert(place, tile);
                if let Some(shows) = b.heaps[r.heap as usize].shows.get_mut(tile.1 as usize) {
                    if shows.len() > 4 {
                        shows.retain(|p| *p != place && b.shown.get(p) == Some(&tile));
                    }
                    shows.push(place);
                }
            }
        }
        self.counts.mappings.fetch_add(runs.len() as u64, Relaxed);
        Ok(())
    }

    /// Memory of its own behind the block of the engine's frames, for good; it returns where the processor finds it, in one piece. (Once.) The
    /// first `named` bytes are the arena's pages, with constants in them. What lies before `read` the processor only writes: that is memory
    /// of the card. The rest it reads too (lists of things placed in the world, for one, some thousands a frame): that is ordinary memory for
    /// the processor and other memory for the card, which gets there what the engine is done with ([`Self::written_back`]).
    ///
    /// Windows puts the block anywhere, over the beginning of a window too: then what lies behind that is in both, as with buffers.
    pub(crate) fn arena(&self, address: u64, len: u64, named: u64, read: u64) -> Result<usize, String> {
        if address % GRANULE != 0 || !Self::holds(address, len) || len == 0 || len > STEP {
            return Err(format!("an arena of {len} bytes at {address:#x} does not begin on a granule, or has no window"));
        }
        let tiles = len.div_ceil(GRANULE);
        let mut b = self.lock();
        let (from, to) = (address / GRANULE, address / GRANULE + tiles);
        if (from..to).any(|g| b.places.contains_key(&g)) || self.arena.get().is_some() {
            return Err("something lies in the arena already".into());
        }
        // (The tile both kinds share is of the second.)
        let card = (read / GRANULE).min(tiles);
        let own = tiles - card;
        let watch_off: Option<&'static str> = if !super::cached::lasting_watch_on() {
            Some("off by default (XIAOHU_NATIVE_CACHED_LASTING_WATCH=1 turns it on)")
        } else if crate::panels::on_wine() {
            Some("off under Wine")
        } else if super::cached::checked() {
            Some("off with XIAOHU_NATIVE_PC_RENDER_CACHED_CHECK=1")
        } else if super::cached::lasting_diff_mode() != 0 {
            Some("off with XIAOHU_NATIVE_CACHED_LASTING_DIFF")
        } else if card == 0 {
            Some("whole arena in ordinary memory")
        } else {
            None
        };
        let (heaps, on_card, watched_why) = self.in_a_row(card * GRANULE, own * GRANULE, watch_off.is_none())?;
        let cpu = heaps[0].1.cpu;
        // (All of it the card's: nothing is left that would need a copy there.)
        let (card, own) = if on_card == tiles * GRANULE { (tiles, 0) } else { (card, own) };
        // (Its memory may come as it is needed: [`Self::parts_of_copy`].)
        let sparse = own != 0
            && sparse_copy()
            && match whole_copy_why(self.copies, super::cached::lasting_diff_mode() != 0, keeps_heaps())
                // (A part is one row of granules in a heap of the buffers': where those are smaller than a part, every part would lie in ordinary memory.)
                .or_else(|| (self.dealt < PART as u64).then_some("a heap for buffers is smaller than a part of it (XIAOHU_NATIVE_PC_RENDER_BUFFER_HEAP)"))
            {
                None => true,
                Some(why) => {
                    tracing::info!("PC renderer: the card's copy of the frames' data is made whole: {why} (XIAOHU_NATIVE_SPARSE_FRAMES_COPY=1)");
                    false
                }
            };
        let copy = (own != 0 && !sparse).then(|| self.heap(own * GRANULE)).transpose()?;
        // (A new heap is to be nought, but now and then the driver gives one with what lay in another of this process's before. The copy goes to the card
        // in whole lines, with what the engine said nothing of.)
        if zero_copy_heap_on()
            && let Some(c) = &copy
        {
            // SAFETY: the new heap's mapping, which is as long as that; nobody else knows it yet.
            unsafe { zero_copy_heap(c.cpu, (own * GRANULE) as usize) };
        }
        let want_watch = watch_off.is_none() && watched_why.is_none();
        // SAFETY: two mappings that stay (below), on 64 KiB each; the copy is nought, and the engine's own is what it is from the start.
        let cached = copy.as_ref().map(|c| unsafe { Cached::new_with_watch(cpu + (card * GRANULE) as usize, c.cpu, (own * GRANULE) as usize, want_watch) });
        // SAFETY: as above; the copy has no place yet, and nothing goes to a part of it before that has one.
        let in_parts = || unsafe { Cached::new_with_watch(cpu + (card * GRANULE) as usize, 0, (own * GRANULE) as usize, want_watch) }.in_parts();
        let cached = cached.or_else(|| sparse.then(in_parts));
        if sparse {
            tracing::info!("PC renderer: the card's copy of the frames' data ({} MiB) gets its memory part by part (XIAOHU_NATIVE_SPARSE_FRAMES_COPY=1)", (own * GRANULE) >> 20);
        }
        if let Some(c) = &cached {
            let mib = (own * GRANULE) >> 20;
            if c.write_watch_active() {
                crate::engine::parts::LASTING_WATCH.is_there("of the lasting data only the pages somebody wrote to go to the card");
                tracing::info!("PC renderer: lasting data uses MEM_WRITE_WATCH ({mib} MiB; XIAOHU_NATIVE_CACHED_LASTING_WATCH=1)");
            } else {
                let why = watch_off.or(watched_why).unwrap_or("ResetWriteWatch failed");
                tracing::info!("PC renderer: lasting data copied whole ({mib} MiB; {why})");
            }
        }
        let first = b.heaps.len() as u32;
        b.heaps.extend(heaps.into_iter().map(|(_, h)| Tiles::whole(h)));
        let second = b.heaps.len() as u32;
        b.heaps.extend(copy.map(Tiles::whole));
        let mut runs = Vec::new();
        let begins_in = address / STEP;
        if sparse {
            // (Nothing of a copy in parts is mapped here, and mapping is what makes a window. Behind a seam the copy's own window is asked for at once all
            // the same: [`Self::va`] and [`Self::place`] say nothing where there is none, and memory is said to stand behind these bytes.)
            for step in begins_in..=(address + len - 1) / STEP {
                self.window_from(step, 0)?;
            }
        }
        let mut over_seam = Runs::default();
        // (A copy in parts has no memory yet, so no place in the books and nothing in the windows: there the card reads noughts, as in a new copy.)
        for (heap, tile, count) in [(first, 0, card), (second, card, if sparse { 0 } else { own })].into_iter().filter(|(.., count)| *count != 0) {
            runs.push(Run { window: begins_in, earlier: 0, to: (address % STEP / GRANULE + tile) as u32, heap, from: 0, tiles: count as u32 });
            for t in 0..count {
                let (g, place) = (from + tile + t, (heap, t as u32));
                b.places.insert(g, place);
                if g / PER != begins_in {
                    over_seam.add(g / PER, 0, (g % PER) as u32, place);
                }
                runs.extend(self.seen_earlier(g).map(|(window, earlier, to)| Run { window, earlier, to, heap, from: t as u32, tiles: 1 }));
            }
        }
        runs.extend(over_seam.0);
        self.map(&mut b, runs)?;
        for g in (from..to).filter(|g| g / PER != begins_in) {
            self.set_also_before(g, true);
            self.counts.over_seams.fetch_add(1, Relaxed);
        }
        for (tile, g) in (from..to).enumerate() {
            *b.held.entry(g).or_default() += 1;
            self.set_granule(g, cpu + tile * GRANULE as usize);
        }
        drop(b);
        let short = self.short(address, named).unwrap_or(0);
        if let Some(second) = &mut self.lock().second {
            // (From here on [`Self::short`] reckons with it and asks nobody. Else it would look as if nobody wanted it.)
            second.lasting.push(Self::row(address, named));
        }
        let _ = self.arena.set(Arena { cpu: cpu as u64, address, len, named, short, on_card, cached });
        Ok(cpu)
    }

    /// Memory of ours the processor writes in place, with an address below [`SHORT`] too: what is written there the programs can name.
    pub(crate) fn near(&self, bytes: u64) -> Result<Mapped, String> {
        let count = bytes.div_ceil(GRANULE);
        // (The addresses first: with none left somebody asks again and again, and a heap is dear.)
        let (at, short) = {
            let mut b = self.lock();
            let second = b.second.as_mut().ok_or("no low addresses are to be had")?;
            self.window(second.from / STEP)?;
            let mib = u64::from(second.granules) * GRANULE >> 20;
            let at = second.for_ours(count).ok_or_else(|| format!("{mib} MiB of low addresses are too few"))?;
            (at, second.from + at * GRANULE)
        };
        let h = promise::again_in_words(|| self.heap(count * GRANULE), || ()).inspect_err(|_| {
            if let Some(second) = &mut self.lock().second {
                second.not_for_ours(at, count);
            }
        })?;
        let (resource, cpu) = (h._whole.clone(), h.cpu);
        let mut b = self.lock();
        let n = b.heaps.len() as u32;
        b.heaps.push(Tiles::whole(h));
        self.map(&mut b, vec![Run { window: short / STEP, earlier: 0, to: (short % STEP / GRANULE) as u32, heap: n, from: 0, tiles: count as u32 }])?;
        // SAFETY: a plain question.
        Ok(Mapped { va: unsafe { resource.GetGPUVirtualAddress() }, cpu, resource, bytes: count * GRANULE, short })
    }

    /// The card's address and short address (0: none) of bytes that are already backed for good in memory shown in place or in the arena.
    /// `None`: use the general backing, short and address lookups.
    pub(crate) fn known_bytes(&self, address: u64, len: u64) -> Option<(u64, u64)> {
        if len == 0 {
            return None;
        }
        let end = address.checked_add(len)?;
        if let Some(s) = self.shown(address) {
            return (end <= s.to).then(|| (s.va + (address - s.from), 0));
        }
        let b = self.arena.get()?;
        let offset = address.wrapping_sub(b.address);
        if offset >= b.len || end.wrapping_sub(b.address) > b.len {
            return None;
        }
        let va = self.window_at(address)?.va + address % STEP;
        if address % 16 != 0 {
            return Some((va, 0));
        }
        if end <= SHORT {
            return Some((va, address));
        }
        if offset < b.named && b.short != 0 {
            return Some((va, b.short + offset));
        }
        None
    }

    /// An address below [`SHORT`] that means the same bytes: the address itself where it is one. `None`: they have none (the title's own
    /// memory shown in place has one address only, and the window over that shows nothing).
    pub(crate) fn short(&self, address: u64, len: u64) -> Option<u64> {
        if self.shown(address).is_some() {
            return None;
        }
        if address + len <= SHORT {
            return Some(address);
        }
        if let Some(b) = self.arena.get()
            && address.wrapping_sub(b.address) < b.named
        {
            return (b.short != 0).then(|| b.short + (address - b.address));
        }
        let found = self.second(address, len);
        if found.is_none() {
            self.counts.no_second.fetch_add(1, Relaxed);
        }
        found
    }

    /// Which second address an address below [`SHORT`] is, if it is one: its granule, counted from the beginning of their stretch.
    pub(crate) fn second_at(&self, short: u64) -> Option<usize> {
        (self.second_from != 0 && (self.second_from..SHORT).contains(&short)).then(|| ((short - self.second_from) / GRANULE) as usize)
    }

    /// How many of the second addresses for all are taken, by granules and by memory of ours, and how many there are.
    pub(crate) fn seconds(&self) -> (u64, u64) {
        self.lock().second.as_ref().map_or((0, 0), |s| (u64::from(s.shared) - s.free.left(), s.shared.into()))
    }

    /// How many granules are taken of those that are for memory of ours alone, and how many there are.
    pub(crate) fn aside(&self) -> (u64, u64) {
        self.lock().second.as_ref().map_or((0, 0), |s| {
            let all = u64::from(s.granules - s.shared);
            (all - s.aside.left(), all)
        })
    }

    /// Few are left.
    pub(crate) fn seconds_low(&self) -> bool {
        let (taken, all) = self.seconds();
        all - taken < few_seconds().unwrap_or(all / 4)
    }

    /// They are nearly out, and somebody wants that looked after ([`hurries`]).
    pub(crate) fn seconds_scarce(&self) -> bool {
        hurries() && {
            let (taken, all) = self.seconds();
            all - taken < all / 8
        }
    }

    /// In which frame the second address of these granules in a row was asked for last. (Of a granule alone its own word knows better than the books, which
    /// have `asked`.)
    fn asked_last(&self, (g, count): (u64, u32), asked: u32) -> u32 {
        let alone = if count == 1 { self.part(g / PER).map(|p| p.second[(g % PER) as usize].load(Acquire)) } else { None };
        alone.filter(|&has| has != 0).map_or(asked, |has| (has >> 32) as u32)
    }

    /// How many granules of the second addresses somebody asked for in the last [`UNASKED`] frames. These cannot go to others: with nearly all there are, a
    /// drive runs out of them in spite of [`Self::seconds_go`].
    pub(crate) fn seconds_lately(&self) -> u64 {
        let now = self.frame.load(Relaxed) as u32;
        let b = self.lock();
        let Some(second) = &b.second else { return 0 };
        // (The engine's frames keep theirs for good, and nobody asks for those again.)
        let lately = |row: (u64, u32), asked: u32| second.lasting.contains(&row) || (now.wrapping_sub(self.asked_last(row, asked)) as i32) < UNASKED as i32;
        second.of.iter().filter(|&(&row, &(_, asked))| lately(row, asked)).map(|(&(_, count), _)| u64::from(count)).sum()
    }

    /// Second addresses nobody has asked for in [`UNASKED`] frames go to others, [`AT_ONCE`] rows at the most, and first those left alone for longest. (A granule keeps its own as long as it has memory, and a long drive names
    /// far more granules than a frame needs.) `named`: those that views show at the moment, by [`Self::second_at`], which nobody asks for again. How many went.
    pub(crate) fn seconds_go(&self, named: &[bool]) -> u64 {
        self.seconds_go_after(named, if self.seconds_scarce() { UNASKED_SOON } else { UNASKED })
    }

    fn seconds_go_after(&self, named: &[bool], unasked: u32) -> u64 {
        let now = self.frame.load(Relaxed) as u32;
        let alone_for = |asked: u32| (now.wrapping_sub(asked) as i32).max(0) as u32;
        let mut b = self.lock();
        let Some(second) = &mut b.second else { return 0 };
        let shows = |n: u32, count: u32| (n..n + count).any(|n| named.get(n as usize).is_none_or(|&named| named));
        let mut rows: Vec<(u32, (u64, u32))> = Vec::new();
        for (&row, &(n, asked)) in &second.of {
            let long = alone_for(self.asked_last(row, asked));
            if long >= unasked && !shows(n, row.1) && !second.lasting.contains(&row) {
                rows.push((long, row));
            }
        }
        if rows.len() > AT_ONCE {
            rows.select_nth_unstable_by_key(AT_ONCE - 1, |&(long, _)| std::cmp::Reverse(long));
            rows.truncate(AT_ONCE);
        }
        let mut gone = 0;
        for (_, (g, count)) in rows {
            if count == 1
                && let Some(p) = self.part(g / PER)
            {
                let a = &p.second[(g % PER) as usize];
                let has = a.load(Acquire);
                let asked = (has >> 32) as u32;
                if has != 0 && alone_for(asked) < unasked {
                    // (So that it is not looked at again the next time.)
                    if let Some(row) = second.of.get_mut(&(g, count)) {
                        row.1 = asked;
                    }
                    continue;
                }
                if has != 0 && a.compare_exchange(has, 0, AcqRel, Relaxed).is_err() {
                    continue;
                }
            }
            // (The old place still shows the granule until another has it: nothing reads there.)
            gone += second.without((g, count));
        }
        self.counts.second.fetch_sub(gone, Relaxed);
        self.counts.second_back.fetch_add(gone, Relaxed);
        gone
    }

    /// The granules some bytes lie in: the first, and how many in a row.
    fn row(address: u64, len: u64) -> (u64, u32) {
        let first = address / GRANULE;
        (first, ((address + len.max(1) - 1) / GRANULE - first + 1) as u32)
    }

    /// As after hours of play: every second address is given to somebody.
    #[cfg(test)]
    pub(super) fn none_left(&self) {
        let mut b = self.lock();
        let second = b.second.as_mut().expect("low addresses");
        second.free = Stretches::default();
    }

    fn second(&self, address: u64, len: u64) -> Option<u64> {
        if !Self::holds(address, len) || self.shown(address).is_some() {
            return None;
        }
        let (first, count) = Self::row(address, len);
        // Constants of a draw, nearly always: inside one granule that has its second address already.
        let alone = if count == 1 { self.part(first / PER).map(|p| &p.second[(first % PER) as usize]) } else { None };
        let now = self.frame.load(Relaxed) as u32;
        if let Some(a) = alone {
            let mut has = a.load(Acquire);
            while has != 0 {
                // (Said once a frame, in the same word: whoever takes it back finds that it was asked for, or this finds that it is gone.)
                if (has >> 32) as u32 != now
                    && let Err(is) = a.compare_exchange_weak(has, has & u64::from(u32::MAX) | u64::from(now) << 32, AcqRel, Acquire)
                {
                    has = is;
                    continue;
                }
                return Some(self.second_from + u64::from(has as u32 - 1) * GRANULE + address % GRANULE);
            }
        }
        let mut b = self.lock();
        let b = &mut *b;
        let second = b.second.as_mut()?;
        let (from, window) = (second.from, second.from / STEP);
        let place = |n: u32| Some(from + u64::from(n) * GRANULE + address % GRANULE);
        let known = |n: u32| {
            if let Some(a) = alone {
                a.store(asked_in(n, now), Release);
            }
        };
        if let Some((n, asked)) = second.of.get_mut(&(first, count)) {
            *asked = now;
            known(*n);
            return place(*n);
        }
        if none_any_more() {
            return None;
        }
        self.window(window).ok()?;
        // (Below the granules there are.)
        let Some(n) = second.free.take(count.into()) else {
            self.counts.second_refused.fetch_max(count.into(), Relaxed);
            self.counts.second_free_then.store(second.free.left(), Relaxed);
            return None;
        };
        let n = n as u32;
        let (mut runs, mut stale) = (Vec::new(), Vec::new());
        for (k, g) in (first..first + u64::from(count)).enumerate() {
            second.at.entry(g).or_default().push((n + k as u32, (first, count)));
            // (Without memory yet: it is shown here too as soon as it has some.)
            let to = ((from % STEP) / GRANULE) as u32 + n + k as u32;
            if let Some(&(heap, tile)) = b.places.get(&g) {
                runs.push(Run { window, earlier: 0, to, heap, from: tile, tiles: 1 });
            } else if b.shown.remove(&(window as u32, 0, to)).is_some() {
                // (Until then nothing is there, and not what somebody else had there before.)
                stale.push(Row { to, from: 0, tiles: 1 });
            }
        }
        second.of.insert((first, count), (n, now));
        self.counts.second.fetch_add(u64::from(count), Relaxed);
        if !stale.is_empty() {
            self.mapper.map(&self.window(window).ok()?.resource, None, &stale);
        }
        if self.map(b, runs).is_err() {
            let gone = b.second.as_mut().map_or(0, |second| second.without((first, count)));
            self.counts.second.fetch_sub(gone, Relaxed);
            return None;
        }
        known(n);
        place(n)
    }

    /// Memory of the card and ordinary memory behind it, in one piece for the processor. Where the first lies the driver says. The card never sees the
    /// other (it has a copy), so that needs no heap, and is asked for at the first one's end. If something lies there, both are heaps: made one after the
    /// other they are mapped in a row unless something else is mapped in between. (Until 12-26 that was the only way, and in one start of six on some
    /// versions no pair of thirteen lay so: 2 to 4 frames a second less, all the while the game ran.) (Windows gives them rising addresses, and Linux falling ones: there it is the next try's memory of the card
    /// that lies before this one's other.) Else ordinary memory for all of it: slower for the card, and right. Where it is not right
    /// ([`super::alike::ordinary_is_wrong`]), the card's for all of it: much slower for the processor. And how much from its beginning on is the card's.
    fn in_a_row(&self, card: u64, own: u64, want_watch: bool) -> Result<(Vec<(u64, Heap)>, u64, Option<&'static str>), String> {
        let ordinary = cvv::ORDINARY;
        if own == 0 {
            return Ok((vec![(card, self.heap(card)?)], if self.copies { 0 } else { card }, None));
        }
        if card != 0 && !self.copies {
            // (What does not fit is kept until the end: it fills the holes between others' addresses that the next would go to.)
            let (mut cards, mut others) = (Vec::new(), Vec::new());
            // (What is given back is not counted on.)
            let given_back = |pairs: usize| _ = self.counts.heaps.fetch_sub(pairs as u64 * (card + own), Relaxed);
            let (began, mut holes, mut filled) = (Instant::now(), 0, 0);
            let says = |tries: usize, holes: usize, filled: usize| {
                tracing::info!("PC renderer: the frames' data: {tries} tries for a place, {filled} of {holes} holes filled meanwhile, {:.0} ms", began.elapsed().as_secs_f64() * 1e3);
            };
            // (All of these are there at once: on a Radeon no more than a quarter of what Windows gives us, but one pair in any case.)
            let most = card::radeon().and_then(|_| card::memory_used()).map_or(TRIED, |[_, room]| TRIED.min(room / 4).max(card + own));
            while cards.len() < 64 && (cards.len() as u64 + 1) * (card + own) <= most {
                let free = Holes::new();
                // (`XIAOHU_NATIVE_ARENA_PLACEHOLDER=1`: keep addresses for both halves so nothing lands between them.)
                let kept = if arena_placeholder() { Kept::new(card as usize, own as usize) } else { None };
                let first = self.heap(card)?;
                let fits = match kept.map(|k| k.taken(first.cpu, want_watch)).unwrap_or(OrdinaryAt::Busy) {
                    OrdinaryAt::Busy => ordinary_at(first.cpu + card as usize, own as usize, want_watch),
                    got => got,
                };
                (holes, filled) = (holes + free.0.len(), filled + free.filled());
                drop(free);
                match fits {
                    OrdinaryAt::Watched => {
                        says(cards.len() + 1, holes, filled);
                        // (It counts with the heaps, as the block that is one does.)
                        let now = self.counts.heaps.fetch_add(own, Relaxed) + own;
                        self.counts.heaps_most.fetch_max(now, Relaxed);
                        given_back(cards.len());
                        return Ok((vec![(card, first)], card, None));
                    }
                    OrdinaryAt::Plain => {
                        says(cards.len() + 1, holes, filled);
                        // (It counts with the heaps, as the block that is one does.)
                        let now = self.counts.heaps.fetch_add(own, Relaxed) + own;
                        self.counts.heaps_most.fetch_max(now, Relaxed);
                        given_back(cards.len());
                        return Ok((vec![(card, first)], card, want_watch.then_some("MEM_WRITE_WATCH unavailable")));
                    }
                    OrdinaryAt::Busy => {}
                }
                cards.push(first);
                others.push(self.heap_of(own, ordinary, D3D12_HEAP_FLAG_NONE)?);
                let at = |all: &[Heap]| all.iter().map(|h| h.cpu).collect::<Vec<_>>();
                if let Some((a, b)) = one_after_the_other(&at(&cards), &at(&others), card as usize) {
                    says(cards.len(), holes, filled);
                    given_back(cards.len() - 1);
                    return Ok((vec![(card, cards.swap_remove(a)), (own, others.swap_remove(b))], card, Some("ordinary memory came from a heap")));
                }
            }
            says(cards.len(), holes, filled);
            let at = |all: &[Heap]| all.iter().map(|h| format!("{:#x}", h.cpu)).collect::<Vec<_>>().join(" ");
            tracing::info!("PC renderer: no memory of the card's ({} MiB) lies right before ordinary memory: at {}; and at {}", card >> 20, at(&cards), at(&others));
            given_back(cards.len());
            drop((cards, others));
            if super::alike::ordinary_is_wrong(&self.device) {
                return Ok((vec![(card + own, self.heap(card + own)?)], card + own, None));
            }
        }
        if card != 0
            && self.window
            && let Some((first, watched)) = self.in_window(card, own, want_watch)
        {
            let why = (!watched).then_some("MEM_WRITE_WATCH unavailable");
            return Ok((vec![(card, first)], card, why));
        }
        Ok((vec![(card + own, self.heap_of(card + own, ordinary, D3D12_HEAP_FLAG_NONE)?)], 0, Some("ordinary memory came from a heap")))
    }

    /// Without Resizable BAR: memory of the card's in the little that NVIDIA's driver shows the processor, with ordinary memory behind it. `None`: there is no
    /// room, or no such place, and all of it is ordinary memory as before.
    fn in_window(&self, card: u64, own: u64, want_watch: bool) -> Option<(Heap, bool)> {
        const TRIES: usize = 8;
        let (all, before) = cvv::window(&self.device, card)
            .inspect_err(|why| tracing::info!("PC renderer: the frames' data: none of it in what the driver shows of the card's memory: {why}"))
            .ok()?;
        // (There is room for one at a time. So each goes before the next is made, and something small keeps its place, or the next would come there again.)
        let (mut kept, mut found, mut watched, mut last) = (Vec::new(), None, false, 0);
        for _ in 0..TRIES {
            let free = Holes::new();
            let first = match self.heap_of(card, UPLOAD, D3D12_HEAP_FLAG_NONE) {
                Ok(first) => first,
                Err(why) => {
                    tracing::info!("PC renderer: the frames' data: the driver gives none of what it shows of the card's memory: {why}");
                    break;
                }
            };
            let fits = ordinary_at(first.cpu + card as usize, own as usize, want_watch);
            drop(free);
            if fits != OrdinaryAt::Busy {
                // (It counts with the heaps, as the block that is one does.)
                let now = self.counts.heaps.fetch_add(own, Relaxed) + own;
                self.counts.heaps_most.fetch_max(now, Relaxed);
                watched = fits == OrdinaryAt::Watched;
                found = Some(first);
                break;
            }
            let at = first.cpu;
            drop(first);
            self.counts.heaps.fetch_sub(card, Relaxed);
            if std::mem::replace(&mut last, at) == at {
                // (Addresses the driver has set aside for itself: ours cannot hold the place there, and every other one would come there too.)
                tracing::info!("PC renderer: the frames' data: the driver has only the one place for it, {at:#x}, and something lies behind");
                break;
            }
            // SAFETY: addresses nobody has are reserved, or nothing happens.
            kept.push(unsafe { VirtualAlloc(Some(at as *const _), GRANULE as usize, MEM_RESERVE, PAGE_NOACCESS) });
        }
        for at in kept.iter().filter(|at| !at.is_null()) {
            // SAFETY: what was reserved above.
            let _ = unsafe { VirtualFree(*at, 0, MEM_RELEASE) };
        }
        let after = cvv::window_left(&self.device).map(|(_, free)| free);
        tracing::info!(
            "PC renderer: the frames' data: {} MiB in what the driver shows of the card's memory ({} MiB; {} free before, {} after), {} places tried in vain",
            if found.is_some() { card >> 20 } else { 0 },
            all >> 20,
            before >> 20,
            after.unwrap_or(0) >> 20,
            kept.len()
        );
        let spilled = found.is_some() && after.is_none_or(|after| !landed_in_window(before, after, card));
        if spilled {
            if cvv::is_small_window(all) {
                tracing::warn!("PC renderer: the driver put the frames' data somewhere else than in what it shows: falling back to ordinary memory");
                if let Some(first) = found.take() {
                    let ordinary = first.cpu + card as usize;
                    drop(first);
                    // SAFETY: `ordinary_at` reserved and committed `own` bytes at `ordinary` above.
                    let _ = unsafe { VirtualFree(ordinary as *mut _, 0, MEM_RELEASE) };
                    self.counts.heaps.fetch_sub(card + own, Relaxed);
                }
            } else {
                tracing::warn!("PC renderer: the driver put the frames' data somewhere else than in what it shows: the card may read it over the bus");
            }
        }
        if found.is_some() {
            // (The card now reads what the processor wrote in place, so the crawling guard watches it too.)
            super::crawl::chosen(true);
        }
        found.map(|first| (first, watched))
    }

    /// Memory the processor writes in place: the card's, or where that cannot be, ordinary memory that the card reads over the bus.
    fn heap(&self, bytes: u64) -> Result<Heap, String> {
        if self.copies {
            let heap = self.heap_of(bytes, cvv::ORDINARY, D3D12_HEAP_FLAG_NONE)?;
            self.counts.beside.fetch_add(bytes, Relaxed);
            return Ok(heap);
        }
        self.heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_NONE)
    }

    /// Memory of the card's for buffers, whose granules are dealt out.
    fn heap_to_deal(&self) -> Result<Heap, String> {
        #[cfg(test)]
        if tests::none_left() {
            return Err("the card has no memory left for this test".into());
        }
        #[cfg(test)]
        if self.backing.try_lock().is_err() {
            tests::MADE_LOCKED.set(tests::MADE_LOCKED.get() + 1);
        }
        self.heap_of(self.dealt, if self.copies { UNSEEN } else { UPLOAD }, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)
    }

    fn heap_of(&self, bytes: u64, properties: D3D12_HEAP_PROPERTIES, flags: D3D12_HEAP_FLAGS) -> Result<Heap, String> {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: bytes,
            Properties: properties,
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | flags,
        };
        let mut whole: Option<ID3D12Resource> = None;
        // SAFETY: plain creations; the whole heap as one buffer gives the processor's address of it, mapped for good.
        unsafe {
            let heap = if properties.Type == D3D12_HEAP_TYPE_GPU_UPLOAD {
                // (Where all goes by copies only [`Self::in_window`] asks for this kind.)
                if self.copies { cvv::in_window(&self.device, &desc)? } else { cvv::heap(&self.device, &desc)? }
            } else {
                let mut heap: Option<ID3D12Heap> = None;
                self.device.CreateHeap(&desc, &mut heap).map_err(err("a heap"))?;
                heap.ok_or("no heap")?
            };
            if properties.MemoryPoolPreference != D3D12_MEMORY_POOL_L0 {
                card::stays(&self.device, &heap, false);
            }
            self.device
                .CreatePlacedResource(&heap, 0, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_RESOURCE_STATE_COMMON, None, &mut whole)
                .map_err(err("a heap's buffer"))?;
            let whole = whole.ok_or("no buffer over the heap")?;
            careful::lies(whole.GetGPUVirtualAddress(), bytes, careful::DATA, 0);
            let mut cpu = std::ptr::null_mut();
            if properties.Type != D3D12_HEAP_TYPE_DEFAULT {
                whole.Map(0, None, Some(&mut cpu)).map_err(err("a heap's mapping"))?;
            }
            let now = self.counts.heaps.fetch_add(bytes, Relaxed) + bytes;
            self.counts.heaps_most.fetch_max(now, Relaxed);
            Ok(Heap { heap, _whole: whole, cpu: cpu as usize })
        }
    }

    /// The memory behind a title address is the card's, and the processor does not see it.
    #[inline]
    fn unseen(&self, address: u64) -> bool {
        self.copies && self.granule(address / GRANULE) == NO_ADDRESS && self.shown(address).is_none()
    }

    /// The title address has no memory behind it on purpose ([`Self::hollow`]): reads are noughts and writes are dropped.
    #[inline]
    fn is_hollow(&self, address: u64) -> bool {
        self.granule(address / GRANULE) == HOLLOW && self.shown(address).is_none()
    }

    /// Where the processor finds the byte at a title address (as far as its granule goes). `None`: there is no memory, or none it sees.
    #[inline]
    pub(crate) fn pointer(&self, address: u64) -> Option<*mut u8> {
        if address >= SPAN {
            return None;
        }
        if self.shown(address).is_some() {
            return Some(address as *mut u8);
        }
        let base = self.granule(address / GRANULE);
        (base > HOLLOW).then(|| (base + (address % GRANULE) as usize) as *mut u8)
    }

    /// Whether the card has memory of its own behind all of the bytes, and the processor writes it in place: not the title's own, shown where it lies, not the
    /// block of the frames' data, and not what goes by copies.
    pub(crate) fn written_in_place(&self, address: u64, len: u64) -> bool {
        !self.copies
            && len != 0
            && Self::holds(address, len)
            && !self.in_arena(address)
            && Self::touched(address, len).all(|(g, _)| self.shown_at(g) & BLOCK == 0 && self.granule(g) > HOLLOW)
    }

    /// Where the processor finds all of the bytes in one piece, if [`Self::written_in_place`] holds for them. (Whoever writes there says so: [`Self::was_written`].)
    pub(crate) fn one_piece(&self, address: u64, len: u64) -> Option<usize> {
        if !self.written_in_place(address, len) {
            return None;
        }
        let first = address / GRANULE;
        let from = self.granule(first);
        let in_a_row = Self::touched(address, len).all(|(g, _)| self.granule(g) == from + ((g - first) * GRANULE) as usize);
        in_a_row.then(|| from + (address % GRANULE) as usize)
    }

    /// What lies in these parts of granules ([address, length], each inside one) that got their memory just now and that nobody uses yet: at up to 16 of them, four
    /// places each, whether it is nought. How many places could be looked at, and how many held something. `clean`: all of them are nought from now on.
    /// (Where the processor does not see the card's memory there is nothing to look at, and they stay as they are. To read there is slow: so few places.)
    pub(crate) fn as_it_was(&self, parts: &[[u64; 2]], clean: bool) -> [u64; 2] {
        const MOST: usize = 16;
        let (every, mut looked, mut held) = (parts.len().div_ceil(MOST).max(1), 0, 0);
        for (n, &[at, len]) in parts.iter().enumerate() {
            let Some(there) = self.pointer(at) else { continue };
            if n.is_multiple_of(every) {
                for place in [0, len / 4, len / 2, len / 4 * 3].map(|place| place & !7).into_iter().filter(|place| place + 8 <= len) {
                    // SAFETY: inside the part, which has memory the processor sees.
                    let word = unsafe { there.add(place as usize).cast::<u64>().read_unaligned() };
                    (looked, held) = (looked + 1, held + u64::from(word != 0));
                }
            }
            if clean {
                // SAFETY: as above; nobody uses these bytes yet.
                unsafe { there.write_bytes(0, len as usize) };
                self.was_written(at, len);
            }
        }
        [looked, held]
    }

    /// Somebody wrote the bytes where [`Self::one_piece`] said, and is through.
    pub(crate) fn was_written(&self, address: u64, len: u64) {
        super::cached::wc_fence();
        for (g, _) in Self::touched(address, len) {
            if let Some(p) = self.part(g / PER) {
                p.written[(g % PER) as usize].fetch_add(1, Release);
            }
        }
        self.counts.writes.fetch_add(1, Relaxed);
        self.counts.written.fetch_add(len, Relaxed);
    }

    /// Copies the bytes at a title address to `to`. `false`: there is no memory behind some of them.
    ///
    /// # Safety
    /// `to` has room for `len` bytes, and nobody writes the bytes meanwhile.
    pub(crate) unsafe fn read(&self, address: u64, to: *mut u8, len: u64) -> bool {
        // (The engine is through with these bytes, but they may still be on their way there.)
        porter::nothing_in(address, len);
        let mut done = 0;
        while done < len {
            let at = address + done;
            let n = (GRANULE - at % GRANULE).min(len - done);
            let Some(from) = self.pointer(at) else {
                if self.is_hollow(at) {
                    // (Hollowed granules read as noughts on the card too, by D3D12 Tier 2.)
                    // SAFETY: the caller's room.
                    unsafe { std::ptr::write_bytes(to.add(done as usize), 0, n as usize) };
                    done += n;
                    continue;
                }
                // (The engine writes its buffers in its own memory, from where they were copied.)
                // SAFETY: the caller's room.
                if !self.unseen(at) || !files::copied(at, unsafe { std::slice::from_raw_parts_mut(to.add(done as usize), n as usize) }) {
                    return false;
                }
                done += n;
                continue;
            };
            // SAFETY: inside one granule, which has memory; the caller's for the other side.
            unsafe { std::ptr::copy_nonoverlapping(from, to.add(done as usize), n as usize) };
            done += n;
        }
        true
    }

    /// Copies the processor's bytes at `from` to a title address on the card.
    ///
    /// # Safety
    /// `from` is readable for `len` bytes.
    pub(crate) unsafe fn write(&self, address: u64, from: *const u8, len: u64) -> Result<(), String> {
        self.back(address, len)?;
        let mut done = 0u64;
        while done < len {
            let at = address + done;
            let mut n = (GRANULE - at % GRANULE).min(len - done);
            // SAFETY: `n` bytes stay in the granule; the source is the caller's.
            let from = unsafe { from.add(done as usize) };
            if self.is_hollow(at) {
                // (Hollowed granules drop writes on the card too, by D3D12 Tier 2.)
                done += n;
                continue;
            }
            if self.pointer(at).is_none() && !self.unseen(at) {
                // (It begins in the title's memory, and nobody asked for the rest of it there.)
                self.back(at, n)?;
            }
            if self.unseen(at) {
                // (All that lies in a row in this window goes in one.)
                while n < len - done && !(at + n).is_multiple_of(STEP) && self.unseen(at + n) {
                    n += GRANULE.min(len - done - n);
                }
                let (window, place) = self.place(at).ok_or("a granule without a window")?;
                // SAFETY: the caller's bytes; memory stands behind all of these granules in their own window.
                unsafe { self.mapper.carry(window, place, at, from, n) }?;
                if let Some(p) = self.part(at / STEP) {
                    let first = (at % STEP / GRANULE) as usize;
                    p.written[first..=first + ((at % GRANULE + n - 1) / GRANULE) as usize].iter().for_each(|w| _ = w.fetch_add(1, Release));
                }
                if from as u64 != at {
                    self.counts.from_elsewhere.fetch_add(1, Relaxed);
                }
                done += n;
                continue;
            }
            let to = self.pointer(at).ok_or("a granule without memory")?;
            // (Memory shown in place is its own source.)
            if from != to {
                if crate::engine::parts::contiguous_tiles_on() {
                    while n < len - done {
                        let next_at = at + n;
                        if self.unseen(next_at) {
                            break;
                        }
                        let Some(next_to) = self.pointer(next_at) else { break };
                        // SAFETY: comparing addresses only; `n` stays within `len - done`.
                        let (expected_to, next_from) = unsafe { (to.add(n as usize), from.add(n as usize)) };
                        if next_to != expected_to || next_to == next_from.cast_mut() {
                            break;
                        }
                        n += GRANULE.min(len - done - n);
                    }
                }
                // SAFETY: all `n` bytes lie contiguously in mapped memory; source and destination do not overlap.
                unsafe { std::ptr::copy_nonoverlapping(from, to, n as usize) };
                for g in at / GRANULE..=(at + n - 1) / GRANULE {
                    if let Some(p) = self.part(g / PER) {
                        p.written[(g % PER) as usize].fetch_add(1, Release);
                    }
                }
            }
            done += n;
        }
        self.in_place(address, len);
        self.counts.writes.fetch_add(1, Relaxed);
        self.counts.written.fetch_add(len, Relaxed);
        Ok(())
    }

    /// Bytes of the heaps, without what of the frames' data lies in ordinary memory.
    pub(super) fn bytes_on_card(&self) -> u64 {
        self.counts.heaps.load(Relaxed).saturating_sub(self.arena.get().map_or(0, |b| b.len - b.on_card) + self.counts.beside.load(Relaxed))
    }

    /// Breakdown of card memory in `Space`: `(dealt_total, dealt_used, fixed_on_card, arena_ram)`.
    pub(super) fn card_breakdown(&self) -> [u64; 4] {
        let on_card = self.bytes_on_card();
        let arena_ram = self.arena.get().map_or(0, |b| b.len - b.on_card);
        let dealt_used = self.counts.backed.load(Relaxed).saturating_sub(self.counts.given_back.load(Relaxed));
        let dealt_total = {
            let b = self.lock();
            b.heaps.iter().filter(|t| t.heap.is_some() && !t.shows.is_empty()).count() as u64 * self.dealt
        };
        let fixed_on_card = on_card.saturating_sub(dealt_total);
        [dealt_total, dealt_used, fixed_on_card, arena_ram]
    }

    /// The counters in one line.
    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let mib = |v: &AtomicU64| v.load(Relaxed) >> 20;
        let (for_good, (dealt, empty, half), halves) = {
            let b = self.lock();
            let of = b.heaps.iter().filter(|t| t.heap.is_some() && !t.shows.is_empty());
            let heaps = of.fold((0, 0, 0), |(n, empty, half), t| {
                let used = u64::from(t.used) * GRANULE;
                (n + self.dealt, empty + u64::from(used == 0), half + u64::from(used != 0 && used < self.dealt / 2))
            });
            (b.meant.values().filter(|m| m.named.is_some()).count(), heaps, empty_halves(&b.free, self.dealt) >> 20)
        };
        let card_heaps = self.bytes_on_card() >> 20;
        let arena_ram = self.arena.get().map_or(0, |b| b.len - b.on_card) >> 20;
        let fixed_card = (self.bytes_on_card().saturating_sub(dealt)) >> 20;
        let dealt = dealt >> 20;
        format!(
            "space: {} MiB behind addresses, {} MiB in heaps ({card_heaps} on card = {dealt} dealt + {fixed_card} fixed, +{arena_ram} arena RAM; {dealt} of them dealt out in pieces: {empty} heaps empty, {half} not half full; {} made ahead, {} \
             when needed at once; at most {}; {} went back; {} mappings, {} ms, {} granules over a seam), {} writes with {} MiB, {} outside; title memory shown in place: {} blocks, {} MiB, {} opened by their address, {} refused; {} granules of it got the card's instead, {} are named by addresses alone, {} buffers of the card's lay there with others",
            (c.backed.load(Relaxed) - c.given_back.load(Relaxed)) >> 20,
            mib(&c.heaps),
            c.ahead.load(Relaxed),
            c.at_once.load(Relaxed),
            mib(&c.heaps_most),
            c.heaps_gone.load(Relaxed),
            c.mappings.load(Relaxed),
            c.mapping_us.load(Relaxed) / 1000,
            c.over_seams.load(Relaxed),
            c.writes.load(Relaxed),
            mib(&c.written),
            c.outside.load(Relaxed),
            c.shows.load(Relaxed),
            mib(&c.shown),
            c.by_address.load(Relaxed),
            c.not_shown.load(Relaxed),
            c.instead.load(Relaxed),
            for_good,
            c.with_others.load(Relaxed)
        ) + &format!(
            "; {halves} MiB of the holes are halves of heaps with nothing in them; {} granules with a second address, {} constants without one, {} granules in windows for texels of 12 bytes",
            c.second.load(Relaxed),
            c.no_second.load(Relaxed),
            c.earlier.load(Relaxed)
        )
            + &self.arena.get().map_or(String::new(), |b| {
                let late = match [&c.copy_parts, &c.copy_beside, &c.copy_for_card, &c.copy_refused].map(|n| n.load(Relaxed)) {
                    [0, _, _, 0] => String::new(),
                    [parts, beside, for_card, refused] => format!(
                        " ({parts} parts got memory late, {beside} of them beside the card; the card was to write {for_card} times where there was none yet; {refused} times none was to be had)"
                    ),
                };
                let cached = b.cached.as_ref().map_or(String::new(), |c| format!(", the last {} MiB with a copy on the card: {}{late}", c.len() >> 20, c.line()));
                format!("; the frames' data: {} MiB of the card's and {} MiB of ordinary memory{cached}", b.on_card >> 20, (b.len - b.on_card) >> 20)
            })
            + "; "
            + &self.mapper.line()
            + &if self.copies { format!(", {} of their writes from other memory; {} MiB beside the card in place of its own", c.from_elsewhere.load(Relaxed), mib(&c.beside)) } else { String::new() }
            + &if tight_heaps() {
                format!(
                    "; tight buffer heaps: {empty} empty kept, {} MiB returned sooner (XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1)",
                    c.tight_saved.load(Relaxed) >> 20
                )
            } else {
                String::new()
            }
            + &if fill_first() {
                format!(
                    "; fill first: {} frees held back while refilling (XIAOHU_NATIVE_SPACE_FILL_FIRST=1)",
                    c.fill_first_waits.load(Relaxed)
                )
            } else {
                String::new()
            }
            + &cvv::left(&self.device).map_or_else(String::new, |(all, free)| format!("; NVIDIA's driver shows the processor {} MiB of the card's memory, {} of them free", all >> 20, free >> 20))
    }
}

/// Whether the driver actually placed `card` bytes inside the CPU-visible window (at least half of `card` came off the free count).
fn landed_in_window(before: u64, after: u64, card: u64) -> bool {
    before.saturating_sub(after) >= card / 2
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OrdinaryAt {
    /// Something already occupies the requested address.
    Busy,
    /// Mapped at the requested address without `MEM_WRITE_WATCH`.
    Plain,
    /// Mapped at the requested address with `MEM_WRITE_WATCH`.
    Watched,
}

/// `XIAOHU_NATIVE_ARENA_PLACEHOLDER=1` (off by default): reserves adjacent placeholder addresses
/// before creating the frame arena's card heap so nothing can land between the card heap and its
/// ordinary-memory tail (found by others: native/NOTICE.md).
fn arena_placeholder_for(said: Option<&str>) -> bool {
    said.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn arena_placeholder() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = arena_placeholder_for(std::env::var("XIAOHU_NATIVE_ARENA_PLACEHOLDER").ok().as_deref());
        if on {
            tracing::info!("PC renderer: frame arena uses placeholder VA reservation (XIAOHU_NATIVE_ARENA_PLACEHOLDER=1)");
        }
        on
    })
}

/// Addresses for memory of the card's and ordinary memory right after it. The first are free, for
/// the driver to find; nobody gets the second.
struct Kept {
    at: usize,
    first: usize,
    second: usize,
}

impl Kept {
    /// `None`: Windows has no such addresses, or cannot keep any in two pieces.
    fn new(first: usize, second: usize) -> Option<Self> {
        // SAFETY: a new placeholder reservation, split in two; the first piece is released.
        unsafe {
            let at = VirtualAlloc2(None, None, first + second, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS.0, None);
            if at.is_null() {
                return None;
            }
            if VirtualFree(at, first, VIRTUAL_FREE_TYPE(MEM_RELEASE.0 | MEM_PRESERVE_PLACEHOLDER.0)).is_err() {
                let _ = VirtualFree(at, 0, MEM_RELEASE);
                return None;
            }
            let kept = Self { at: at as usize, first, second };
            VirtualFree(at, 0, MEM_RELEASE).is_ok().then_some(kept)
        }
    }

    /// Commits ordinary memory in the kept second half if the driver mapped the card heap at `self.at`.
    fn taken(self, by: usize, watch: bool) -> OrdinaryAt {
        if by != self.at {
            return OrdinaryAt::Busy;
        }
        let at = (self.at + self.first) as *const _;
        // SAFETY: replaces our own placeholder reservation with committed read-write memory.
        if watch && !unsafe { VirtualAlloc2(None, Some(at), self.second, MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER | WRITE_WATCH, PAGE_READWRITE.0, None) }.is_null() {
            std::mem::forget(self);
            return OrdinaryAt::Watched;
        }
        if !unsafe { VirtualAlloc2(None, Some(at), self.second, MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE.0, None) }.is_null() {
            std::mem::forget(self);
            return OrdinaryAt::Plain;
        }
        OrdinaryAt::Busy
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        // SAFETY: our own placeholder reservation, with nothing committed in it.
        let _ = unsafe { VirtualFree((self.at + self.first) as *mut _, 0, MEM_RELEASE) };
    }
}

/// Ordinary memory of nought at this very address, for good.
/// When `watch` is true, asks for `MEM_WRITE_WATCH` first and falls back to plain memory if the flag is refused while the address is free.
fn ordinary_at(at: usize, bytes: usize, watch: bool) -> OrdinaryAt {
    let take = |flags| {
        // SAFETY: new memory where there is none, or nothing happens. What came elsewhere (the address was rounded) goes back at once.
        unsafe {
            let got = VirtualAlloc(Some(at as *const _), bytes, flags, PAGE_READWRITE);
            if !got.is_null() && got as usize != at {
                let _ = VirtualFree(got, 0, MEM_RELEASE);
            }
            got as usize == at
        }
    };
    if watch && take(MEM_RESERVE | MEM_COMMIT | WRITE_WATCH) {
        return OrdinaryAt::Watched;
    }
    if take(MEM_RESERVE | MEM_COMMIT) {
        OrdinaryAt::Plain
    } else {
        OrdinaryAt::Busy
    }
}

/// Free addresses for what others take from Windows while a heap of the card's is made ([`Space::in_a_row`]).
///
/// The driver readies programs on a dozen threads then, and Windows' heap grows by some 30 pieces of 16 MiB a second for it. Each goes to the lowest free
/// addresses it fits, which with nothing free below is right behind our heap, where the ordinary memory is to be: in half of all starts on one PC every
/// try ended so. These holes lie lower. They are too small for the card's heap and large enough for several such pieces. Nothing but addresses is
/// taken, and only what lies between two holes. (Not under Wine, which gives addresses the other way round.)
struct Holes(Vec<usize>);

impl Holes {
    const EACH: usize = 64 << 20;
    const MANY: usize = 4;
    const BETWEEN: usize = GRANULE as usize;

    fn new() -> Holes {
        let mut all = Vec::with_capacity(Self::MANY);
        if crate::panels::on_wine() {
            return Holes(all);
        }
        // SAFETY: addresses nobody has are reserved and given back, or nothing happens.
        unsafe {
            let row = VirtualAlloc(None, Self::MANY * (Self::EACH + Self::BETWEEN), MEM_RESERVE, PAGE_NOACCESS);
            if row.is_null() || VirtualFree(row, 0, MEM_RELEASE).is_err() {
                return Holes(all);
            }
            for i in 0..Self::MANY {
                // (Somebody can have been faster: then that is one hole less.)
                let end = row as usize + i * (Self::EACH + Self::BETWEEN) + Self::EACH;
                if VirtualAlloc(Some(end as *const _), Self::BETWEEN, MEM_RESERVE, PAGE_NOACCESS) as usize == end {
                    all.push(end - Self::EACH);
                }
            }
        }
        Holes(all)
    }

    /// In how many of them something lies.
    fn filled(&self) -> usize {
        self.0.iter().filter(|at| free_at(**at) < Self::EACH).count()
    }
}

impl Drop for Holes {
    fn drop(&mut self) {
        for at in &self.0 {
            // SAFETY: what `new` reserved there.
            let _ = unsafe { VirtualFree((at + Self::EACH) as *mut _, 0, MEM_RELEASE) };
        }
    }
}

/// How many bytes are free from this address on.
fn free_at(at: usize) -> usize {
    let mut m = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: a plain question.
    let said = unsafe { VirtualQuery(Some(at as *const _), &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) };
    if said != 0 && m.State == MEM_FREE { m.RegionSize } else { 0 }
}

/// Which of `first`, each `long`, ends where one of `second` begins.
fn one_after_the_other(first: &[usize], second: &[usize], long: usize) -> Option<(usize, usize)> {
    first.iter().enumerate().find_map(|(a, at)| Some((a, second.iter().position(|b| *b == at + long)?)))
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};

    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn holes_are_free_and_apart_and_say_what_came() {
        let holes = Holes::new();
        // (Other tests take memory at the same time: what came into one of them is no fault.)
        assert!(!holes.0.is_empty() && holes.0.len() <= Holes::MANY, "{:x?}", holes.0);
        let ends: Vec<_> = holes.0.iter().map(|at| at + Holes::EACH).collect();
        assert!(ends.iter().all(|end| free_at(*end) == 0), "nothing keeps them apart");
        let one = *holes.0.iter().find(|at| free_at(**at) == Holes::EACH).expect("a free one, no longer than it is to be");
        // Ordinary memory goes there like anywhere, and is seen.
        let before = holes.filled();
        assert_ne!(ordinary_at(one, 0xfd_0000, false), OrdinaryAt::Busy);
        assert!(holes.filled() > before);
        drop(holes);
        // SAFETY: what was taken above.
        unsafe { VirtualFree(one as *mut _, 0, MEM_RELEASE) }.expect("given back");
        assert!(free_at(one) > 0);
    }

    #[test]
    fn decommit_overlaps_only_the_opened_granules() {
        let start = 2 << 20;
        let (from, to) = granules(start, start + 2_058_240);
        assert_eq!((from, to), (start, start + 32 * GRANULE));
        let shared = |at, end| overlap(from, to, at, end);
        assert_eq!(shared(from - GRANULE, from), 0);
        assert_eq!(shared(to, to + GRANULE), 0);
        assert_eq!(shared(from, to), 32 * GRANULE);
        assert_eq!(shared(to - GRANULE, to), GRANULE);
        assert_eq!(shared(from - GRANULE, from + GRANULE), GRANULE);
        assert_eq!(shared(to - GRANULE, to + GRANULE), GRANULE);
        assert_eq!(shared(from - GRANULE, to + GRANULE), 32 * GRANULE);
    }

    #[test]
    fn stretches_that_touch_are_told_as_one() {
        assert_eq!(runs(Vec::new()), "nowhere");
        assert_eq!(runs(vec![(0x3000, 0x1000), (0x1000, 0x1000), (0x2000, 0x800), (0x2400, 0x100)]), "0x1000 to 0x2800, 0x3000 to 0x4000");
        assert!(runs((0..50).map(|i| (i << 20, 1)).collect()).ends_with(", 10 more"));
    }

    /// Different bytes for every place: a command that takes a wrong one must not find the same.
    fn bytes_of(n: usize, len: u32) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(31).wrapping_add(n as u32 * 0x9e37) >> 3) as u8 ^ n as u8).collect()
    }

    #[test]
    fn the_log_names_who_has_the_low_addresses() {
        const BYTES: u64 = 8 << 20;
        // SAFETY: a plain reservation, which goes again below.
        let at = unsafe { VirtualAlloc(None, BYTES as usize, MEM_RESERVE, PAGE_NOACCESS) } as u64;
        assert_ne!(at, 0);
        assert_eq!(who_has(at, at + BYTES), format!("0 MiB of 8 are free, 0 in one piece; 1 others have the rest: 8 MiB at {at:#x} (memory)"));
        // SAFETY: the reservation above, with nothing in it.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) }.unwrap();
        assert!(who_has(LOWEST, SHORT).contains("MiB of 1791 are free"), "{}", who_has(LOWEST, SHORT));
    }

    #[test]
    fn a_granule_that_goes_takes_every_row_along_it_is_in() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let (g, end) = (6u64 << 30, (6u64 << 30) + GRANULE);
        // Alone, with the one before it, with the one after it, and that one alone.
        let rows = [(g, 64), (g - 32, 64), (end - 32, 64), (end, 64)];
        for (address, _) in rows {
            space.hold(address & !(GRANULE - 1), GRANULE).expect("held");
        }
        let short = rows.map(|(address, len)| space.short(address, len).expect("a short address"));
        assert_eq!(space.counts.second.load(Relaxed), 6);
        // (Two of them begin in it.)
        space.let_go(g, GRANULE);
        space.let_go(g, GRANULE);
        (0..FRAMES + 1).for_each(|_| space.frame());
        let b = space.lock();
        let second = b.second.as_ref().unwrap();
        assert_eq!((space.counts.second.load(Relaxed), second.of.len(), second.at.len()), (1, 1, 1));
        let rest = u64::from(second.shared);
        assert_eq!(second.free.all(), [(0, 5), (6, rest - 6)], "what went is one piece");
        drop(b);
        assert_eq!(space.short(end, 64), Some(short[3]), "the other one keeps its own");
    }

    /// A buffer nobody reads gives its memory to others, whoever shares a granule with it keeps his, and held anew it has memory again.
    #[test]
    fn a_hollow_buffer_takes_what_is_written_and_has_nothing() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        // It ends in the middle of its tenth granule, where another begins.
        let (at, len) = (6u64 << 30, 9 * GRANULE + 100);
        let (beside, bytes) = (at + 9 * GRANULE + 256, bytes_of(3, 256));
        space.hold(at, len).expect("held");
        space.hold(beside, 256).expect("held");
        // SAFETY: our own vector.
        unsafe { space.write(beside, bytes.as_ptr(), 256) }.expect("written");
        // SAFETY: our own array.
        unsafe { space.write(at, [0x5au8; 256].as_ptr(), 256) }.expect("dirty before hollow");
        let used = |space: &Space| space.lock().heaps.iter().map(|heap| heap.used).sum::<u32>();
        assert_eq!(used(&space), 10);
        if space.copies {
            assert_eq!(space.hollow(at, len), 0, "no-ReBAR cannot zero recycled tiles");
            return;
        }
        assert_eq!((space.hollow(at, len), space.hollow(at, len)), (9 * GRANULE, 0), "once");
        assert!(space.backed(at, len), "nobody looks for other memory there");
        assert!(!space.unseen(at) && space.pointer(at).is_none() && !space.written_in_place(at, 256));
        // SAFETY: our own vector.
        unsafe { space.write(at, bytes.as_ptr(), 256) }.expect("writes to hollow drop cleanly");
        let mut got = [0xaau8; 256];
        // SAFETY: our own array.
        assert!(unsafe { space.read(at, got.as_mut_ptr(), 256) });
        assert_eq!(got, [0; 256], "reads from hollow are noughts");
        // Lists on their way may still write into what it had.
        assert_eq!(used(&space), 10);
        (0..FRAMES + 1).for_each(|_| space.frame());
        assert_eq!(used(&space), 1);
        let (window, from) = space.place(at).expect("a window");
        gpu.write_buffer(window, from, &[7; 256]);
        assert!(gpu.read_buffer(window, from, 256) == [0; 256], "it keeps nothing");
        let (window, from) = space.place(beside).expect("a window");
        assert!(gpu.read_buffer(window, from, 256) == bytes, "the other one has its own");
        // The engine makes it anew.
        space.let_go(at, len);
        space.hold(at, len).expect("held");
        assert_eq!(used(&space), 10);
        let mut fresh = [0xaau8; 256];
        // SAFETY: our own array.
        assert!(unsafe { space.read(at, fresh.as_mut_ptr(), 256) });
        assert_eq!(fresh, [0; 256], "recycled hollowed tiles are zeroed");
        // SAFETY: our own vector.
        unsafe { space.write(at, bytes.as_ptr(), 256) }.expect("written");
        let (window, from) = space.place(at).expect("a window");
        assert!(gpu.read_buffer(window, from, 256) == bytes);
        // And it goes while it is hollow: nothing is left in the books.
        assert_eq!(space.hollow(at, len), 9 * GRANULE);
        space.let_go(at, len);
        (0..2 * FRAMES).for_each(|_| space.frame());
        assert!(space.lock().hollow.is_empty() && !space.backed(at, 64));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn a_second_address_nobody_asks_for_goes_to_another() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let at = |g: u64| (6u64 << 30) + g * GRANULE;
        space.hold(at(0), 5 * GRANULE).expect("held");
        // One that is asked for in every frame, one a view shows, one along two granules, and one alone.
        let short = [(at(0), 64), (at(1), 64), (at(2) - 32, 64), (at(3), 64)].map(|(address, len)| space.short(address, len).expect("a short address"));
        let mut named = vec![false; 1 << 15];
        named[space.second_at(short[1]).expect("one of ours")] = true;
        for _ in 1..UNASKED {
            space.frame();
            assert_eq!(space.short(at(0), 64), Some(short[0]));
        }
        assert_eq!((space.seconds_go(&named), space.counts.second.load(Relaxed)), (0, 5), "not yet");
        space.frame();
        assert_eq!((space.seconds_go(&named), space.counts.second.load(Relaxed)), (3, 2));
        assert_eq!([space.short(at(0), 64), space.short(at(1), 64)], [Some(short[0]), Some(short[1])]);
        // Who comes next has the place that went, with its own bytes there, and who lost it gets another.
        for (n, g) in [4, 3].into_iter().enumerate() {
            let bytes = bytes_of(n, 256);
            // SAFETY: our own vector.
            unsafe { space.write(at(g), bytes.as_ptr(), 256) }.expect("written");
            let there = space.short(at(g), 256).expect("a short address");
            let (window, from) = space.place(there).expect("a window");
            assert!(gpu.read_buffer(window, from, 256) == bytes, "granule {g}");
        }
        assert_eq!(space.counts.second.load(Relaxed), 4);
        // Without a word from the views nothing is taken from them.
        (0..2 * UNASKED).for_each(|_| space.frame());
        assert_eq!((space.seconds_go(&[]), space.seconds().0), (0, 4));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// Where they are nearly out they go sooner, and what a view shows or a frame asked for stays all the same.
    #[test]
    fn a_second_address_goes_sooner_where_they_are_nearly_out() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let at = |g: u64| (6u64 << 30) + g * GRANULE;
        space.hold(at(0), 3 * GRANULE).expect("held");
        let short = [0, 1, 2].map(|g| space.short(at(g), 64).expect("a short address"));
        let mut named = vec![false; 1 << 15];
        named[space.second_at(short[1]).expect("one of ours")] = true;
        for n in 0..UNASKED_SOON {
            assert_eq!(space.seconds_go_after(&named, UNASKED_SOON), 0, "not yet, after {n}");
            space.frame();
            assert_eq!(space.short(at(0), 64), Some(short[0]));
        }
        assert_eq!(space.seconds_go_after(&named, UNASKED), 0, "too soon for a PC that has enough");
        assert_eq!((space.seconds_go_after(&named, UNASKED_SOON), space.counts.second.load(Relaxed)), (1, 2));
        assert_eq!([0, 1].map(|g| space.short(at(g), 64)), [Some(short[0]), Some(short[1])]);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// The log says whether there were none, or none in a row.
    #[test]
    fn it_is_said_how_many_were_free_when_a_row_got_none() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let at = 6u64 << 30;
        space.hold(at, 3 * GRANULE).expect("held");
        space.lock().second.as_mut().expect("low addresses").free = Stretches::of(1);
        let said = || (space.counts.no_second.load(Relaxed), space.counts.second_refused.load(Relaxed), space.counts.second_free_then.load(Relaxed));
        assert_eq!((space.short(at, 2 * GRANULE), said()), (None, (1, 2, 1)), "one is free, and two are wanted");
        assert!(space.short(at, 64).is_some());
        assert_eq!((space.short(at + GRANULE, 64), said()), (None, (2, 2, 0)), "none is");
    }

    /// The engine's frames are named by one address for all the time, reckoned with and never asked for again. (It went to others after 600 frames: the
    /// constants of every draw would have been somebody else's bytes.)
    #[test]
    fn the_second_address_of_the_engines_frames_never_goes_to_another() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let (frames, other) = (6u64 << 30, 9u64 << 30);
        let cpu = space.arena(frames, 6 * GRANULE, 3 * GRANULE, 5 * GRANULE).expect("the arena");
        let bytes = bytes_of(5, 3 * GRANULE as u32);
        // SAFETY: the beginning of the arena's mapping, and our own vector.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), cpu as *mut u8, bytes.len()) };
        let short = space.short(frames, 64).expect("a short address");
        space.hold(other, 8 * GRANULE).expect("held");
        space.short(other, 64).expect("a short address");
        (0..UNASKED + 1).for_each(|_| space.frame());
        assert_eq!(space.seconds_go(&vec![false; 1 << 15]), 1, "the other one alone");
        // Others come, and none gets one of its three.
        for g in 1..8 {
            // SAFETY: our own vector, which is three granules long.
            unsafe { space.write(other + g * GRANULE, bytes.as_ptr().add(g as usize), GRANULE) }.expect("written");
            let theirs = space.short(other + g * GRANULE, GRANULE).expect("a short address");
            assert!(!(short..short + 3 * GRANULE).contains(&theirs), "granule {g}");
        }
        assert_eq!(space.short(frames, 64), Some(short));
        let (window, at) = space.place(short).expect("a window");
        assert!(gpu.read_buffer(window, at, 3 * GRANULE) == bytes, "other bytes at the frames' short address");
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// A place that was somebody's shows nothing to the next one until that has memory.
    #[test]
    fn a_second_address_that_comes_again_shows_nothing_of_the_one_before() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let (one, other, hot) = (6u64 << 30, 9u64 << 30, 12u64 << 30);
        let bytes = bytes_of(6, 256);
        // SAFETY: our own vector, here and below.
        unsafe { space.write(one, bytes.as_ptr(), 256) }.expect("written");
        let short = space.short(one, 256).expect("a short address");
        for _ in 0..=UNASKED {
            space.frame();
            space.short(hot, 64).expect("a short address");
        }
        assert_eq!(space.seconds_go(&vec![false; 1 << 15]), 1);
        // (The one that is asked for all the time is written down as such.)
        let now = space.frames() as u32;
        assert_eq!(space.lock().second.as_ref().and_then(|s| s.of.get(&(hot / GRANULE, 1)).map(|row| row.1)), Some(now));
        assert_eq!(space.short(other, 256), Some(short), "the place that went is the first that is free");
        let (window, at) = space.place(short).expect("a window");
        assert!(gpu.read_buffer(window, at, 256).iter().all(|b| *b == 0), "somebody else's bytes");
        unsafe { space.write(other, bytes[1..].as_ptr(), 255) }.expect("written");
        assert!(gpu.read_buffer(window, at, 255) == bytes[1..], "its own bytes");
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn what_lies_high_has_a_short_address_with_the_same_bytes() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        assert_eq!(space.short(0x2ff3_0100, 256), Some(0x2ff3_0100), "what is low is its own");
        // Written first, then named; named first, then written; over a granule's end.
        let places = [(5 * gib + 0x100, 256u64), (9 * gib + 0x2_0400, 1024), (7 * gib + GRANULE - 512, 1024)];
        let all: Vec<Vec<u8>> = places.iter().enumerate().map(|(n, p)| bytes_of(n, p.1 as u32)).collect();
        // SAFETY: our own vectors, here and below.
        unsafe { space.write(places[0].0, all[0].as_ptr(), places[0].1) }.expect("written");
        let short: Vec<u64> = places.iter().map(|&(a, n)| space.short(a, n).expect("a short address")).collect();
        for (n, &(address, len)) in places.iter().enumerate().skip(1) {
            unsafe { space.write(address, all[n].as_ptr(), len) }.expect("written");
        }
        for (n, &(address, len)) in places.iter().enumerate() {
            assert!(short[n] + len <= SHORT && short[n] % GRANULE == address % GRANULE);
            let (window, at) = space.place(short[n]).expect("a window");
            assert!(gpu.read_buffer(window, at, len) == all[n], "place {n}: other bytes at its short address");
            assert_eq!(space.short(address, len), Some(short[n]), "it stays the same");
        }
        // Another in the same granule shares it, found without the lock.
        {
            let _held = space.lock();
            assert_eq!(space.short(places[0].0 + 256, 256), Some(short[0] + 256));
        }
        assert_eq!(space.counts.second.load(Relaxed), 4);
        // Memory that goes takes its second address along, and what comes there next is seen there again.
        space.hold(places[0].0, 256).expect("held");
        space.let_go(places[0].0, 256);
        (0..FRAMES + 1).for_each(|_| space.frame());
        assert_eq!(space.counts.second.load(Relaxed), 3);
        let again = bytes_of(9, 256);
        assert_eq!(space.part(places[0].0 / STEP).unwrap().second[(places[0].0 % STEP / GRANULE) as usize].load(Relaxed), 0);
        let named = space.short(places[0].0, 256).expect("a short address");
        unsafe { space.write(places[0].0, again.as_ptr(), 256) }.expect("written");
        let (window, at) = space.place(named).expect("a window");
        assert!(gpu.read_buffer(window, at, 256) == again);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
        println!("{}", space.line());
    }

    #[test]
    fn what_the_processor_writes_the_card_reads_at_the_same_address_and_back() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        // Over a granule's end, the same places 4 GiB apart, over the seam of two windows, right behind it, and at the top.
        let places =
            [gib + 4, 5 * gib + 4, 9 * gib + 4, 5 * GRANULE - 8, 4 * gib + 12, 6 * gib - 32_768, 6 * gib + 16_384, 31 * gib, 2925 * gib + 8, SPAN - 70_000];
        let all: Vec<Vec<u8>> = (0..places.len()).map(|n| bytes_of(n, 70_000)).collect();
        for (&address, bytes) in places.iter().zip(&all) {
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), bytes.len() as u64) }.expect("written");
        }
        // The place behind the seam was written last, through the other window, and lies inside the one over it.
        let mut over = all[5].clone();
        over[49_152..].copy_from_slice(&all[6][..70_000 - 49_152]);
        for (n, &address) in places.iter().enumerate() {
            let want = if n == 5 { &over } else { &all[n] };
            let (window, at) = space.place(address).expect("a window");
            assert!(gpu.read_buffer(window, at, 70_000) == *want, "place {n} at {address:#x}: the card read something else");
        }
        // The card writes, the processor reads its bytes in place.
        for (n, &address) in places.iter().enumerate().filter(|(n, _)| *n != 6) {
            let turned: Vec<u8> = all[n].iter().map(|b| !b).collect();
            let (window, at) = space.place(address).expect("a window");
            gpu.write_buffer(window, at, &turned);
            let p = space.pointer(address).expect("memory");
            // SAFETY: the first bytes, inside the granule.
            let first = unsafe { std::slice::from_raw_parts(p, 8) }.to_vec();
            assert_eq!(first, turned[..8], "at {address:#x}, read in place");
        }
        assert!(space.counts.over_seams.load(Relaxed) == 1 && space.back(SPAN - 4, 8).is_err() && !Space::holds(0, 4));
        assert!(space.place(60 * gib).is_none() && space.va(60 * gib) == 0);
        assert!(space.place_of_any(60 * gib + 8).is_some_and(|p| p.1 == 8) && !space.backed(60 * gib, 4) && space.place_of_any(SPAN).is_none());
        println!("{}", space.line());
    }

    /// The same places where the processor cannot write the card's memory: by copies, in the order they were written in.
    #[test]
    fn without_resizable_bar_the_card_reads_what_the_processor_wrote_last() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::by_copies(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        let places = [gib + 4, 5 * gib + 4, 5 * GRANULE - 8, 6 * gib - 32_768, 6 * gib + 16_384, 2925 * gib + 8, SPAN - 70_000];
        let all: Vec<Vec<u8>> = (0..places.len()).map(|n| bytes_of(n, 70_000)).collect();
        for turn in 0..3u8 {
            for (&address, bytes) in places.iter().zip(&all) {
                // (Each is written over at once, by other bytes: the last ones are what counts. They may change as soon as they were written.)
                for add in [100 + turn, turn] {
                    let mut now: Vec<u8> = bytes.iter().map(|b| b.wrapping_add(add)).collect();
                    // SAFETY: our own vector.
                    unsafe { space.write(address, now.as_ptr(), now.len() as u64) }.expect("written");
                    now.fill(0xee);
                }
            }
            for (n, &address) in places.iter().enumerate() {
                let mut want: Vec<u8> = all[n].iter().map(|b| b.wrapping_add(turn)).collect();
                if n == 3 {
                    // (The next one lies inside it, and was written behind it, through the other window.)
                    let next = &all[4];
                    want[49_152..].iter_mut().zip(next).for_each(|(w, b)| *w = b.wrapping_add(turn));
                }
                let (window, at) = space.place(address).expect("a window");
                assert!(gpu.read_buffer(window, at, 70_000) == want, "turn {turn}, place {n} at {address:#x}: the card read something else");
                assert!(space.pointer(address).is_none() && space.backed(address, 70_000), "it is there, and the processor does not see it");
            }
        }
        let (a, b) = (space.stamp(places[0], 8), space.stamp(places[1], 8));
        // SAFETY: as above.
        unsafe { space.write(places[0], all[0].as_ptr(), 8) }.expect("written");
        assert!(space.stamp(places[0], 8) != a && space.stamp(places[1], 8) == b, "who keeps a copy sees that it is old");
        // More than one piece of memory for copies has, and more than is sent at once.
        let large: Vec<u8> = (0..40u32 << 20).map(|i| (i >> 3 ^ i >> 17) as u8).collect();
        // SAFETY: as above.
        unsafe { space.write(20 * gib + 12, large.as_ptr(), large.len() as u64) }.expect("written");
        let (window, at) = space.place(20 * gib + 12).expect("a window");
        assert!(gpu.read_buffer(window, at, large.len() as u64) == large);
        println!("{}", space.line());
    }

    #[test]
    fn a_spilled_window_heap_is_told_from_one_that_landed() {
        let card = 120 << 20;
        assert!(landed_in_window(214 << 20, 94 << 20, card));
        assert!(landed_in_window(214 << 20, 154 << 20, card));
        assert!(!landed_in_window(214 << 20, 155 << 20, card));
        assert!(!landed_in_window(214 << 20, 214 << 20, card));
        assert!(!landed_in_window(100 << 20, 150 << 20, card));
    }

    /// (Passes by where the driver shows nothing, or too little.)
    #[test]
    fn without_resizable_bar_what_the_engine_only_writes_lies_in_the_drivers_window() {
        let Some(gpu) = Gpu::get() else { return };
        // (As large as in play. A small one goes into addresses the driver has set aside for itself, and nothing of ours can lie behind it there.)
        let (frames, len, read) = (3u64 << 34, 2020 * GRANULE, 1920 * GRANULE);
        if let Err(why) = cvv::window(&gpu.device, read) {
            return println!("none here: {why}");
        }
        let mut space = Space::by_copies(&gpu.device).expect("the space");
        space.window = true;
        let cpu = space.arena(frames, len, GRANULE, read).expect("the arena");
        assert_eq!(space.arena.get().map(|a| a.on_card), Some(read), "no such place was found");
        assert_eq!(space.bytes_on_card(), read, "and the rest is counted as the PC's");
        for at in [8, read - 8, read + 8, len - 8] {
            // SAFETY: inside the block, which is mapped for good.
            unsafe {
                ((cpu + at as usize) as *mut u64).write_volatile(at ^ 0x55);
                // (Of the first part the engine never says it is done with it.)
                assert_eq!(space.written_back(cpu + at as usize, 8), at >= read);
            }
            let (window, place) = space.place(frames + at).expect("a window");
            assert_eq!(gpu.read_buffer(window, place, 8), (at ^ 0x55).to_le_bytes(), "the frames' data at {at:#x}");
        }
        println!("{}", space.line());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// There the processor reads the engine's own bytes, which the copies were made of.
    #[test]
    fn without_resizable_bar_a_buffer_is_read_in_the_titles_memory() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::by_copies(&gpu.device).expect("the space");
        let own = bytes_of(3, 200_000);
        let address = own.as_ptr() as u64;
        space.hold(address, own.len() as u64).expect("held");
        // SAFETY: our own vector.
        unsafe { space.write(address, own.as_ptr(), own.len() as u64) }.expect("written");
        let mut back = vec![0; 150_000];
        // SAFETY: the room is that long.
        assert!(unsafe { space.read(address + 100, back.as_mut_ptr(), 150_000) } && back == own[100..150_100]);
        let (window, at) = space.place(address).expect("a window");
        assert!(gpu.read_buffer(window, at, 200_000) == own);
        assert_eq!(space.counts.from_elsewhere.load(Relaxed), 0);
        // Where nobody wrote, and where the title has no memory, there is nothing to read.
        space.hold(1 << 33, 64).expect("held");
        // SAFETY: as above.
        assert!(!unsafe { space.read(1 << 33, back.as_mut_ptr(), 8) } && !unsafe { space.read(7 << 33, back.as_mut_ptr(), 8) });
        // What the processor writes all the time it still sees, and the card too: tables, and the block of the frames' data.
        let near = space.near(100_000).expect("low memory");
        // SAFETY: inside the mapping.
        unsafe { (near.cpu as *mut u32).add(5).write_volatile(77) };
        assert_eq!(gpu.read_buffer(&near.resource, 20, 4), 77u32.to_le_bytes());
        // (As large as in play. A small one goes into addresses the driver has set aside for itself, and nothing of ours can lie behind it there.)
        let (frames, len, read) = (3u64 << 34, 2020 * GRANULE, 1920 * GRANULE);
        let cpu = space.arena(frames, len, GRANULE, read).expect("the arena");
        for at in [8, read - 8, read + 8, len - 8] {
            // SAFETY: inside the block, which is mapped for good.
            unsafe {
                ((cpu + at as usize) as *mut u64).write_volatile(at ^ 0x55);
                space.written_back(cpu + at as usize, 8);
            }
            let (window, place) = space.place(frames + at).expect("a window");
            assert_eq!(gpu.read_buffer(window, place, 8), (at ^ 0x55).to_le_bytes(), "the frames' data at {at:#x}");
        }
        assert_eq!(space.bytes_on_card(), space.counts.heaps.load(Relaxed) - len - space.counts.beside.load(Relaxed));
        println!("{}", space.line());
    }

    #[test]
    fn memory_goes_with_the_last_buffer_and_serves_the_next() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let (a, b) = (3u64 << 30, 40u64 << 30);
        // Two buffers share a granule; the first one's end leaves it to the other.
        space.hold(a, 3 * GRANULE + 100).expect("held");
        space.hold(a + 3 * GRANULE + 256, 1000).expect("held");
        space.let_go(a, 3 * GRANULE + 100);
        for _ in 0..FRAMES {
            assert!(space.backed(a, 4), "lists in flight still read it");
            space.frame();
        }
        assert!(!space.backed(a, 4) && !space.backed(a + 2 * GRANULE, 4) && space.backed(a + 3 * GRANULE, 1256));
        // Held again before it left: it stays.
        space.let_go(a + 3 * GRANULE + 256, 1000);
        space.hold(a + 3 * GRANULE, 8).expect("held");
        (0..2 * FRAMES).for_each(|_| space.frame());
        assert!(space.backed(a + 3 * GRANULE, 8));
        // What was given back serves another address, and the first one gets other memory when it is used again.
        let all: Vec<Vec<u8>> = (0..2).map(|n| bytes_of(n + 40, 3 * GRANULE as u32)).collect();
        for (&address, bytes) in [b, a].iter().zip(&all) {
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), bytes.len() as u64) }.expect("written");
        }
        for (&address, bytes) in [b, a].iter().zip(&all) {
            let (window, at) = space.place(address).expect("a window");
            assert!(gpu.read_buffer(window, at, bytes.len() as u64) == *bytes, "at {address:#x}");
        }
        assert_eq!((space.counts.heaps.load(Relaxed), space.counts.given_back.load(Relaxed)), (HEAP, 3 * GRANULE));
        println!("{}", space.line());
    }

    /// Times for people: what heaps of several sizes cost.
    #[test]
    #[ignore = "a measurement"]
    fn what_a_heap_costs() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let window = space.window(9).expect("a window").resource.clone();
        for mib in [1u64, 2, 4, 8, 16, 64] {
            let (bytes, count) = (mib << 20, (512 / mib).min(128));
            let began = std::time::Instant::now();
            let heaps: Vec<Heap> = (0..count).map(|_| space.heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED).expect("a heap")).collect();
            let made = began.elapsed();
            let mut b = space.lock();
            let first = b.heaps.len() as u32;
            b.heaps.extend(heaps.into_iter().map(Tiles::whole));
            let tiles = (bytes / GRANULE) as u32;
            let began = std::time::Instant::now();
            for n in 0..count as u32 {
                space.map(&mut b, vec![Run { window: 9, earlier: 0, to: 0, heap: first + n, from: 0, tiles: tiles.min(16) }]).expect("mapped");
                space.mapper.tell().expect("told");
            }
            let mapped = began.elapsed();
            crate::render::mapper::tests::before(&gpu.device, &gpu.queue);
            gpu.run(|_| {});
            let gone: Vec<Tiles> = b.heaps.split_off(first as usize);
            drop(b);
            let began = std::time::Instant::now();
            drop(gone);
            let each = |d: std::time::Duration| d.as_secs_f64() * 1e6 / count as f64;
            println!("{mib:3} MiB, {count:3} of them: made in {:6.0} us, mapped in {:5.0} us, gone in {:5.0} us each", each(made), each(mapped), each(began.elapsed()));
        }
        // Scattered tiles one by one, and all at once.
        {
            let rows: Vec<Row> = (0..32)
                .map(|n| Row {
                    to: 2 * n,
                    from: 2 * n,
                    tiles: 1,
                })
                .collect();
            let bytes = 2 * rows.len() as u64 * GRANULE;
            let heap = space
                .heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)
                .expect("a heap");
            let took = |rows: &[Row]| {
                let began = std::time::Instant::now();
                for _ in 0..100 {
                    space.mapper.map(&window, Some(&heap.heap), rows);
                    space.mapper.tell().expect("told");
                }
                began.elapsed().as_secs_f64() * 1e4
            };
            println!("a mapping's call with its signal {:.1} us, with 32 rows {:.1} us", took(&rows[..1]), took(&rows));
            space.mapper.settle();
        }
        drop(window);
        // Memory only the card sees, alone and with textures.
        for mib in [1u64, 2, 8, 64] {
            let count = (512 / mib).min(64);
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: mib << 20,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
                ..Default::default()
            };
            let began = std::time::Instant::now();
            let all: Vec<ID3D12Heap> = (0..count)
                .map(|_| {
                    let mut h = None;
                    // SAFETY: a plain creation.
                    unsafe { gpu.device.CreateHeap(&desc, &mut h) }.unwrap();
                    h.unwrap()
                })
                .collect();
            let made = began.elapsed();
            let began = std::time::Instant::now();
            drop(all);
            let each = |d: std::time::Duration| d.as_secs_f64() * 1e6 / count as f64;
            println!("{mib:3} MiB of the card's alone: made in {:6.0} us, gone in {:5.0} us each", each(made), each(began.elapsed()));
        }
        for (name, side, format, flags) in [("1024 depth", 1024u32, 53u32, 2u32), ("2048 colour", 2048, 10, 1), ("2048 for shaders", 2048, 10, 4), ("256 for shaders", 256, 28, 4)] {
            let textures = super::super::textures::Textures::new(&gpu.device).unwrap();
            let shape = [3, 0, 0, 0, side, 0, side, 1 | 1 << 16, format, 1, 0, 0, flags, 0u32];
            let began = std::time::Instant::now();
            (0..32).for_each(|n| drop(textures.of(0x1000 * (n + 1), &shape).expect("a texture")));
            println!("{name}: {:.0} us each; {}", began.elapsed().as_secs_f64() * 1e6 / 32.0, textures.line().chars().take(40).collect::<String>());
        }
    }

    /// ... and the reserve is as large with either.
    #[test]
    fn heaps_are_larger_for_other_makers_cards_than_nvidias() {
        let [small, large] = [1 << 20, 4 << 20];
        assert_eq!([None, Some(0x10de), Some(0x1002), Some(0x8086)].map(|maker| dealt_from(maker, None)), [small, small, large, large]);
        assert_eq!([("1", 0x1002), ("4", 0x10de), ("x", 0x10de)].map(|(said, maker)| dealt_from(Some(maker), Some(said))), [small, large, small]);
        assert_eq!([small, large].map(|each| excess_heaps(50, each)), [2, 38]);
        // A trial, for those who ask.
        assert_eq!((dealt_from(None, Some(" 0.5 ")), excess_heaps(100, 512 << 10)), (512 << 10, 4));
    }

    #[test]
    fn halves_of_heaps_with_nothing_in_them_are_counted() {
        // Of heaps of 16 tiles: one is empty, one has a tile in its first half, one a tile in each, one is full, and of one both halves lack a tile alone.
        let of = |heap: u32, used: &[u32]| (0..16).filter(|t| !used.contains(t)).map(|t| (heap, t)).collect::<Vec<_>>();
        let free: BTreeSet<(u32, u32)> = [of(0, &[]), of(1, &[3]), of(2, &[0, 15]), vec![(5, 1), (5, 9)]].concat().into_iter().collect();
        assert_eq!(empty_halves(&free, HEAP), HEAP / 2);
        assert_eq!(empty_halves(&BTreeSet::new(), HEAP), 0);
        // The same for heaps of eight tiles.
        assert_eq!(empty_halves(&[(1, 0), (1, 1), (1, 2), (1, 3), (1, 5)].into(), 512 << 10), 4 * GRANULE);
    }

    /// Heaps of 4 MiB go back and come as those of 1 MiB do, and the books know how large they are.
    #[test]
    fn larger_heaps_are_dealt_out_whole() {
        let Some(gpu) = Gpu::get() else { return };
        let mut space = Space::new(&gpu.device).expect("the space");
        space.dealt = HEAP_ELSEWHERE;
        let at = 70u64 << 30;
        space.hold(at, SPARE + HEAP_ELSEWHERE + GRANULE).expect("held");
        let there = |space: &Space| (space.counts.heaps.load(Relaxed) / HEAP_ELSEWHERE, space.counts.heaps_gone.load(Relaxed));
        assert_eq!(there(&space), (SPARE / HEAP_ELSEWHERE + 2, 0));
        let far = at + SPARE + HEAP_ELSEWHERE;
        let bytes = bytes_of(5, 64);
        // SAFETY: our own vector.
        unsafe { space.write(far, bytes.as_ptr(), 64) }.expect("written");
        gpu.run(|_| {});
        let (buffer, offset) = space.place(far).expect("a place");
        assert_eq!(gpu.read_buffer(buffer, offset, 64), bytes);
        space.let_go(at, SPARE + HEAP_ELSEWHERE + GRANULE);
        (0..2 * FRAMES + 2 * KEPT).for_each(|_| space.frame());
        assert_eq!(space.lock().heaps.iter().filter(|t| t.heap.is_some()).count() as u64, SPARE / HEAP_ELSEWHERE);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn sparse_buffers_leave_one_mib_per_live_heap_and_48_mib_spare() {
        // Fill 128 MiB in order, then leave only the first granule of each 4 MiB in use.
        let mut runs = Runs::default();
        let tiles = (HEAP / GRANULE) as u32;
        for g in 0..((128 << 20) / GRANULE) as u32 {
            runs.add(0, 0, g, (g / tiles, g % tiles));
        }
        let mut empty = 0usize;
        let mut unused = 0;
        for r in runs.0 {
            let start = u64::from(r.to) * GRANULE;
            if start.is_multiple_of(4 << 20) {
                unused += (u64::from(r.tiles) - 1) * GRANULE;
            } else {
                empty += 1;
            }
        }
        assert_eq!(unused, 30 << 20);
        assert_eq!(LOW as u64 * GRANULE, 32 << 20);
        let returned = excess_heaps(empty, HEAP);
        assert_eq!(excess_heaps(empty - returned, HEAP), 0);
        assert_eq!(excess_heaps(empty - returned + 1, HEAP), 1);
        assert_eq!(returned as u64 * HEAP, 48 << 20);
        assert_eq!((empty - returned) as u64 * HEAP, 48 << 20);
    }

    #[test]
    fn the_reserve_is_larger_only_where_much_is_free() {
        let gib = |n: u64| n << 30;
        assert!(may_be_larger(false, Some([gib(8), gib(10)])) && !may_be_larger(false, Some([gib(8) + 1, gib(10)])));
        // It does not go to and fro at the border.
        assert!(may_be_larger(true, Some([gib(8) + LESS, gib(10)])) && !may_be_larger(true, Some([gib(8) + LESS + 1, gib(10)])));
        assert!(!may_be_larger(true, None) && !may_be_larger(true, Some([gib(11), gib(10)])));
        assert_eq!(reserve(false), (LOW, SPARE));
        // What is made ahead stays, or it would be made again and again.
        let (low, spare) = reserve(true);
        assert!(low == TIMES * LOW && spare > low as u64 * GRANULE);
    }

    #[test]
    fn what_is_free_in_used_heaps_is_part_of_the_reserve() {
        let mib = |n: u64| n << 20;
        // Without holes it is as before; with many a few stay.
        assert_eq!([HEAP, HEAP_ELSEWHERE].map(|each| excess_beside(50, each, 0)), [HEAP, HEAP_ELSEWHERE].map(|each| excess_heaps(50, each)));
        assert_eq!([20, 40, 46, 500].map(|holes| excess_beside(48, HEAP, mib(holes))), [20, 40, 40, 40]);
        assert_eq!(excess_beside(12, HEAP_ELSEWHERE, mib(46)), 10);
        assert_eq!(excess_beside(5, HEAP, mib(500)), 0);
        for (each, holes) in [HEAP, HEAP_ELSEWHERE].into_iter().flat_map(|each| (0..200).map(move |n| (each, mib(n)))) {
            // What stays is never so little that heaps are made ahead again, and then nothing more goes.
            let stay = 200 - excess_beside(200, each, holes);
            assert!(stay as u64 * each + holes >= SPARE && SPARE > LOW as u64 * GRANULE);
            assert_eq!(excess_beside(stay, each, holes), 0);
        }
    }

    #[test]
    fn a_radeon_gives_back_as_many_heaps_as_are_wanted() {
        let gib = |n: u64| n << 30;
        for each in [HEAP, HEAP_ELSEWHERE] {
            assert_eq!(heaps_wanted(None, 0, each), usize::MAX);
            assert_eq!([gib(8), gib(16) - FREE].map(|used| heaps_wanted(Some([used, gib(16)]), 0, each)), [0, 0]);
            assert_eq!(heaps_wanted(Some([gib(16) - FREE + 1, gib(16)]), 0, each), 1);
            assert_eq!(heaps_wanted(Some([gib(17), gib(16)]), 0, each) as u64, FREE / each);
        }
        // One byte too few is a heap; those on their way back count; and past the end all that is to be free is wanted.
        let short = Some([gib(16) - FREE + (100 << 20), gib(16)]);
        assert_eq!([0, 60, 200].map(|going| heaps_wanted(short, going, HEAP)), [100, 40, 0]);
        assert_eq!([0, 10, 50].map(|going| heaps_wanted(short, going, HEAP_ELSEWHERE)), [25, 15, 0]);
    }

    #[test]
    fn empty_heaps_do_not_hold_a_card_of_8_gb_short_of_memory() {
        let room = 7168u64 << 20;
        for each in [HEAP, HEAP_ELSEWHERE] {
            // As short as it gets before anybody looks: what goes back brings it over the line behind which it is no longer short.
            let free = card::SHORT - (16 << 20);
            let back = heaps_wanted(Some([room - free, room]), 0, each) as u64 * each;
            assert!(free + back >= card::SHORT + super::super::guard::BETWEEN, "{back}");
            // Some go before it is short, and none while the files' textures leave their gigabyte.
            assert!(heaps_wanted(Some([room - (850 << 20), room]), 0, each) > 0);
            assert_eq!(heaps_wanted(Some([room - (1 << 30), room]), 0, each), 0);
        }
    }

    /// As on a Radeon ([`keeps_heaps`]): what is empty stays and goes on being shown, until so many are wanted.
    #[test]
    fn heaps_that_stay_are_still_to_be_seen() {
        let Some(gpu) = Gpu::get() else { return };
        [HEAP, HEAP_ELSEWHERE].into_iter().for_each(|each| heaps_of_a_size_stay(&gpu, each));
    }

    fn heaps_of_a_size_stay(gpu: &Gpu, each: u64) {
        let mut space = Space::new(&gpu.device).expect("the space");
        space.dealt = each;
        let (at, heaps) = (3u64 << 30, SPARE / each + 4);
        space.hold(at, heaps * each).expect("held");
        let bytes = bytes_of(1, 64);
        // SAFETY: our own vector.
        unsafe { space.write(at, bytes.as_ptr(), 64) }.expect("written");
        gpu.run(|_| {});
        space.let_go(at, heaps * each);
        (0..FRAMES).for_each(|_| space.frame());
        let idle = |b: &Backing| b.heaps.iter().filter(|t| t.used == 0 && t.heap.is_some() && !t.shows.is_empty()).count() as u64;
        let goes = |now: u64, most: usize| {
            let mut b = space.lock();
            let before = b.gone.len();
            space.heaps_go_but(&mut b, now, most);
            (b.gone.len() - before, idle(&b))
        };
        // Long after: none of them, and they are not forgotten.
        let later = |n: u64| 1_000_000 + n * KEPT;
        assert_eq!([0, 1].map(|n| goes(later(n), 0)), [(0, heaps); 2]);
        assert_eq!(space.lock().empty.len() as u64, heaps);
        // Three are wanted, then all: the reserve stays.
        assert_eq!(goes(later(2), 3), (3, heaps - 3));
        assert_eq!(goes(later(3), usize::MAX), (1, heaps - 4));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn heaps_with_nothing_in_them_go_back_and_nothing_leads_to_them() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        // So many stay in any case: they are used by something, and let go at the end only.
        let spare = 60u64 << 30;
        space.hold(spare, SPARE).expect("held");
        let there = || (space.counts.heaps.load(Relaxed) / HEAP - SPARE / HEAP, space.counts.heaps_gone.load(Relaxed));
        let frames = |n: u64| (0..n).for_each(|_| space.frame());
        let put = |address: u64, seed: usize, len: u32| {
            space.hold(address, len.into()).expect("held");
            let bytes = bytes_of(seed, len);
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), len.into()) }.expect("written");
            bytes
        };
        let seen = |address: u64, len: u64| {
            let (window, at) = space.place(address).expect("a window");
            gpu.read_buffer(window, at, len)
        };
        // The first fills a heap. The second lies in two others, over a seam between two windows, and has a second address and one for texels
        // of twelve bytes.
        let (a, b, c) = (3u64 << 30, (40u64 << 30) - (1 << 20), 50u64 << 30);
        put(a, 1, HEAP as u32);
        let of_b = put(b, 2, (HEAP + 4 * GRANULE) as u32);
        let before = b / STEP * STEP + STEP;
        assert_eq!(before, 40 << 30);
        let short = space.short(b, 64).expect("a second address");
        assert!(seen(short, 64) == of_b[..64]);
        let (twelve, at, _) = (0..3).filter_map(|n| space.on_twelve(b + 4 * n, 24)).find(|(w, ..)| w.as_raw() != space.place(b).unwrap().0.as_raw()).expect("another window");
        assert_eq!(at % 12, 0);
        assert_eq!(there(), (3, 0));
        // Both go. The third lies in the first heap then, and takes the second address the second one had. (The spare ones are empty as well: of
        // all with nothing in them so many stay.)
        space.let_go(a, HEAP);
        space.let_go(b, HEAP + 4 * GRANULE);
        frames(FRAMES);
        let of_c = put(c, 3, 100);
        assert_eq!(space.short(c, 64), Some(short), "a second address is used again");
        assert!(seen(short, 64) == of_c[..64]);
        assert!(seen(b + GRANULE, 64) == of_b[GRANULE as usize..][..64], "nobody reads there, but it is still to be seen");
        space.let_go(spare, SPARE);
        frames(FRAMES + KEPT - 1);
        assert_eq!(there(), (3, 0));
        frames(FRAMES + 1);
        // (When the queue has come by: it is told of what was mapped when lists are submitted.)
        assert_eq!(there(), (3, 0));
        gpu.run(|_| {});
        frames(1);
        assert_eq!(there(), (1, 2), "two empty heaps above the reserve went");
        for from in [b + GRANULE, before + GRANULE] {
            assert_eq!(seen(from, 64), vec![0; 64], "nothing is behind {from:#x}");
        }
        assert_eq!(gpu.read_buffer(twelve, at, 24), vec![0; 24]);
        assert!(seen(short, 64) == of_c[..64] && seen(c, 100) == of_c, "what leads elsewhere by now stays");
        // Used again, they have memory again, and a new heap has the number of one that went.
        let more = 2 + SPARE / HEAP;
        let of_b = put(b, 4, (more * HEAP) as u32);
        assert!(seen(b, 3 * HEAP / 2) == of_b[..(3 * HEAP / 2) as usize]);
        assert!(seen(before, 1 << 20) == of_b[1 << 20..2 << 20]);
        assert!(seen(b + (more - 1) * HEAP, 64) == of_b[((more - 1) * HEAP) as usize..][..64]);
        assert!(seen(short, 64) == of_c[..64]);
        assert_eq!((there(), space.lock().heaps.len()), ((3, 2), (SPARE / HEAP) as usize + 3));
        println!("{}", space.line());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn heaps_are_made_ahead_and_let_go_by_another_thread() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        space.worker.store(true, Release);
        let c = &space.counts;
        let now = || [&c.ahead, &c.at_once, &c.heaps_gone].map(|n| n.load(Relaxed));
        // (The rounds of that thread, one by one.)
        let work = || while space.round(false).expect("a round") {};
        work();
        let low = (LOW as u64 * GRANULE).div_ceil(HEAP);
        assert_eq!(now(), [low, 0, 0]);
        // Whoever takes no more than is there makes nothing; what was taken is made up for. Who takes more makes the rest themselves.
        let a = 3u64 << 30;
        space.hold(a, low * HEAP).expect("held");
        assert_eq!(now(), [low, 0, 0]);
        work();
        assert_eq!(now(), [2 * low, 0, 0]);
        space.hold(a + (1 << 30), (low + 1) * HEAP).expect("held");
        assert_eq!(now(), [2 * low, 1, 0]);
        // Everything goes, in time; the frames only say so, and the thread does it.
        // With paced heap retirement on by default (PACED_IN_A_FRAME = 8), retiring 17 heaps spans 3 frames.
        space.let_go(a, low * HEAP);
        space.let_go(a + (1 << 30), (low + 1) * HEAP);
        (0..FRAMES + KEPT + 2).for_each(|_| space.frame());
        gpu.run(|_| {});
        std::thread::sleep(std::time::Duration::from_millis(50));
        space.frame();
        assert_eq!(now(), [2 * low, 1, 0]);
        work();
        assert_eq!(now(), [2 * low, 1, 2 * low + 1 - SPARE / HEAP]);
        assert_eq!(c.heaps.load(Relaxed), 48 << 20);
        println!("{}", space.line());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn memory_in_a_row_is_found_whichever_way_addresses_go() {
        const LONG: [usize; 2] = [0x780_0000, 0x640_0000];
        // One of each in turn: rising as on Windows, falling as on Linux, and with something else in between now and then.
        let given = |falling: bool, holes: &[usize]| {
            let (mut at, mut all) = (0x7f00_0000_0000usize, [Vec::new(), Vec::new()]);
            for n in 0..6 {
                let (long, hole) = (LONG[n % 2], if holes.contains(&n) { 0x1_0000 } else { 0 });
                at = if falling { at - long - hole } else { at + hole };
                all[n % 2].push(at);
                at += if falling { 0 } else { long };
            }
            all
        };
        let found = |[a, b]: [Vec<usize>; 2]| one_after_the_other(&a, &b, LONG[0]);
        assert_eq!((found(given(false, &[])), found(given(true, &[]))), (Some((0, 0)), Some((1, 0))));
        assert_eq!((found(given(false, &[1])), found(given(true, &[2]))), (Some((1, 1)), Some((2, 1))));
        assert_eq!((found(given(false, &[1, 3, 5])), found(given(true, &[2, 4]))), (None, None));
    }

    #[test]
    fn the_arena_is_the_cards_memory_in_one_piece() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        // The engine's own: 216 pages of 128 KiB.
        let (address, len) = (0x2ff3_0000u64, 216u64 << 17);
        // (What is read back begins inside a tile.)
        let cpu = space.arena(address, len, 40 << 17, (100 << 17) + 5000).expect("the arena");
        println!("{}", space.line());
        let bytes = bytes_of(77, 5_000_000);
        // SAFETY: inside the arena's mapping.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (cpu + 8_000_000) as *mut u8, bytes.len()) };
        let (window, at) = space.place(address + 8_000_000).expect("a window");
        assert!(gpu.read_buffer(window, at, bytes.len() as u64) == bytes, "the card read something else");
        assert!(space.in_arena(address) && space.in_arena(address + len - 1) && !space.in_arena(address + len) && !space.in_arena(address - 1));
        assert_eq!((space.title_address(cpu as u64 + 8_000_000), space.title_address(cpu as u64 + len)), (address + 8_000_000, cpu as u64 + len));
        let inside = address + 256;
        assert_eq!(space.known_bytes(inside, 64), Some((space.va(inside), space.short(inside, 64).expect("a short address"))));
        assert_eq!(space.known_bytes(inside + 4, 64), Some((space.va(inside + 4), 0)));
        let beyond = address + 8_000_000;
        assert_eq!(space.known_bytes(beyond, 64), Some((space.va(beyond), space.short(beyond, 64).expect("a low address"))));
        assert_eq!(space.known_bytes(SHORT + 4096, 64), None);
        assert_eq!(space.known_bytes(0, 64), None);
        assert_eq!((space.title_address(address), space.pointer(address + 70_000)), (address, Some((cpu + 70_000) as *mut u8)));
        assert!(space.arena(address, len, len, len).is_err() && space.arena(address + 4, 100, 100, 100).is_err());
        // Over the seam to what the processor reads too: the card sees that part when the engine says so.
        const BEFORE: usize = 3000;
        let seam = address + (100 << 17) - BEFORE as u64;
        let own = cpu + (seam - address) as usize;
        // SAFETY: inside the arena's mapping.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), own as *mut u8, 200_000) };
        let (window, at) = space.place(seam).expect("a window");
        let seen = gpu.read_buffer(window, at, 200_000);
        assert!(seen[..BEFORE] == bytes[..BEFORE] && seen[BEFORE..].iter().all(|b| *b == 0), "the card read something else before");
        // SAFETY: as above, and nobody writes there.
        assert!(unsafe { space.written_back(own, 200_000) } && !unsafe { space.written_back(cpu, 200_000) });
        assert!(gpu.read_buffer(window, at, 200_000) == bytes[..200_000], "the card read something else over the seam");
        // What is written for the engine there is seen at once.
        // SAFETY: memory of the test's.
        unsafe { space.write(seam + 50_000, bytes[7..].as_ptr(), 70_000) }.expect("written");
        assert!(gpu.read_buffer(window, at + 50_000, 70_000) == bytes[7..70_007], "the card read something else afterwards");
        // SAFETY: as above.
        assert!(unsafe { std::slice::from_raw_parts((own + 50_000) as *const u8, 70_000) } == &bytes[7..70_007], "the processor read something else");
        assert_eq!(space.arena.get().map(|b| b.on_card), Some(100 << 17), "the two heaps do not lie in a row");
        // All of it to be read, or nothing: one kind of memory.
        for read in [0, len] {
            let space = Space::new(&gpu.device).expect("the space");
            let cpu = space.arena(address, len, 1 << 17, read).expect("the arena");
            let last = cpu + len as usize - 4;
            // SAFETY: as above.
            assert_eq!(unsafe { (last as *mut u32).write(77); space.written_back(last, 4) }, read == 0);
            let (window, at) = space.place(address + len - 4).expect("a window");
            assert_eq!((gpu.read_buffer(window, at, 4), space.arena.get().map(|b| b.on_card)), (vec![77, 0, 0, 0], Some(read)));
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// Where Windows puts the engine's block, it can lie over the beginning of a window: a PC did so at nearly every start, and there was no world.
    #[test]
    fn the_arena_may_lie_over_the_border_of_two_windows() {
        let Some(gpu) = Gpu::get() else { return };
        const PAGE: u64 = 128 << 10;
        const BORDER: u64 = 0x2b_0000_0000;
        let (address, len) = (BORDER - 20 * PAGE - GRANULE, 64 * PAGE);
        assert!(address / STEP + 1 == (address + len - 1) / STEP && BORDER % STEP == 0);
        let bytes = bytes_of(5, len as u32);
        let of = |at: u64, len: u64| &bytes[(at - address) as usize..][..len as usize];
        // The border among what the processor only writes, and among what it reads too.
        for read in [50 * PAGE, 10 * PAGE] {
            let space = Space::new(&gpu.device).expect("the space");
            let cpu = space.arena(address, len, 40 * PAGE, read).expect("the arena");
            // SAFETY: the arena's mapping, all of it; and then what the engine says it is done with.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), cpu as *mut u8, bytes.len());
                assert!(space.written_back(cpu + read as usize, (len - read) as usize));
            }
            let seen = |at: u64, len: u64| {
                let (window, place) = space.place(at).expect("a window");
                assert!(space.room(at) >= len);
                gpu.read_buffer(window, place, len)
            };
            assert!(seen(address, len) == bytes, "all of it from the window it begins in");
            for at in [BORDER - 100, BORDER, BORDER + 70_004, address + len - 5000] {
                assert!(seen(at, 5000) == of(at, 5000), "{at:#x}");
                assert!(space.backed(at, 5000) && space.in_arena(at) && space.pointer(at) == Some((cpu + (at - address) as usize) as *mut u8));
            }
            assert!(space.place(BORDER - 4).unwrap().0.as_raw() != space.place(BORDER).unwrap().0.as_raw());
            // Constants there have their short address, on both sides.
            for at in [address + 256, BORDER - 256, BORDER, BORDER + 512] {
                let short = space.short(at, 256).expect("a second address");
                assert!(short < SHORT && seen(short, 256) == of(at, 256), "{at:#x}");
            }
            // Texels of twelve bytes over the border.
            let (window, at, _) = (0..3).filter_map(|n| space.on_twelve(BORDER - 24 + 4 * n, 48)).find(|(w, ..)| w.as_raw() != space.place(address).unwrap().0.as_raw()).expect("another window");
            let there = gpu.read_buffer(window, at, 48);
            assert!((0..3).any(|n| there == of(BORDER - 24 + 4 * n, 48)) && at % 12 == 0);
            assert!(space.arena(address, len, len, len).is_err());
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn an_address_and_a_view_reach_the_same_bytes() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        // SAFETY: a descriptor heap of our own, one shader-visible and one the clear reads; the buffers live to the end.
        unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                gpu.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 8, Flags: flags, NodeMask: 0 })
                    .expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let size = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for (n, address) in [3 * gib + 256, 7 * gib + 256, 8 * gib - 4096, 127 * gib].into_iter().enumerate() {
                space.back(address, 8192).expect("backed");
                let (window, at) = space.place(address).expect("a window");
                let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: at / 4,
                            NumElements: 2048,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let mut handle = plain.GetCPUDescriptorHandleForHeapStart();
                handle.ptr += n * size as usize;
                let mut shown = seen.GetCPUDescriptorHandleForHeapStart();
                shown.ptr += n * size as usize;
                gpu.device.CreateUnorderedAccessView(window, None, Some(&desc), handle);
                gpu.device.CreateUnorderedAccessView(window, None, Some(&desc), shown);
                let mut card = seen.GetGPUDescriptorHandleForHeapStart();
                card.ptr += n as u64 * u64::from(size);
                let value = 0xabcd_0000 + n as u32;
                gpu.run(|l| {
                    l.SetDescriptorHeaps(&[Some(seen.clone())]);
                    l.ClearUnorderedAccessViewUint(card, handle, window, &[value; 4], &[]);
                });
                let p = space.pointer(address).expect("memory").cast::<u32>();
                assert_eq!((p.read_volatile(), p.add(512).read_volatile()), (value, value), "a view at {address:#x}");
                gpu.run(|l| l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: space.va(address), Value: !value }, None));
                assert_eq!(p.read_volatile(), !value, "a write by address at {address:#x}");
            }
        }
    }

    /// Whatever comes first: the view, the memory, or other memory.
    #[test]
    fn texels_of_twelve_bytes_begin_on_any_four() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        // In the middle of a step, in its first granule, over a seam, high up: their windows begin on different remainders of 12.
        let all = [5 * gib + 0x1_2340, 6 * gib + 0x100, 8 * gib - GRANULE - 0x200, 3000 * gib + 0x77_7000];
        let len = 3 * GRANULE;
        let same = |n: usize, address: u64, bytes: &[u8]| {
            for more in [0, 4, 8] {
                let (buffer, at, room) = space.on_twelve(address + more, len - more).expect("a place");
                assert!(at % 12 == 0 && room >= len - more);
                let read = gpu.read_buffer(buffer, at, len - more);
                assert!(read == bytes[more as usize..], "buffer {n}, {more} bytes further on");
            }
        };
        for (n, &address) in all.iter().enumerate() {
            if n % 2 == 0 {
                // Looked at before it has memory: nothing, as a view of nothing shows.
                same(n, address, &vec![0; len as usize]);
            }
            space.hold(address, len).expect("held");
            let bytes = bytes_of(n + 70, len as u32);
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), len) }.expect("written");
            same(n, address, &bytes);
        }
        // All of it goes, others take the tiles in another order, and the first come again.
        all.iter().for_each(|&a| space.let_go(a, len));
        (0..=FRAMES).for_each(|_| space.frame());
        space.hold(50 * gib, 5 * GRANULE).expect("held");
        for (n, &address) in all.iter().enumerate().rev() {
            assert!(!space.backed(address, 4));
            space.hold(address, len).expect("held");
            let bytes = bytes_of(n + 90, len as u32);
            // SAFETY: as above.
            unsafe { space.write(address, bytes.as_ptr(), len) }.expect("written");
            same(n, address, &bytes);
        }
        assert!(space.on_twelve(5 * gib + 2, 100).is_none() && space.on_twelve(SPAN, 12).is_none());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        println!("{}", space.line());
    }

    #[test]
    fn mapping_costs_little_and_writing_is_fast() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let t = std::time::Instant::now();
        space.back(1 << 30, 256 << 20).expect("backed");
        let backed = t.elapsed();
        let from = vec![7u8; 64 << 20];
        let t = std::time::Instant::now();
        // SAFETY: our own vector.
        unsafe { space.write((1 << 30) + 4096, from.as_ptr(), from.len() as u64) }.expect("written");
        let s = t.elapsed();
        println!("256 MiB backed in {backed:?}; 64 MiB written in {s:?} ({:.1} GB/s)", from.len() as f64 / s.as_secs_f64() / 1e9);
    }

    /// Ordinary memory behind a window, between two pieces of the card's: both sides see each other's bytes, and the processor reads it at its
    /// own speed.
    #[test]
    fn ordinary_memory_lies_behind_a_window_too() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let size = 32u64 << 20;
        let own = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let heaps = [space.heap(size).expect("card"), space.heap_of(size, own, D3D12_HEAP_FLAG_NONE).expect("ordinary"), space.heap(size).expect("card")];
        let cpus = heaps.each_ref().map(|h| h.cpu);
        println!("the processor's addresses: {:x?}", cpus);
        let at = 5 * STEP;
        let mut b = space.lock();
        let tiles = (size / GRANULE) as u32;
        let first = b.heaps.len() as u32;
        b.heaps.extend(heaps.into_iter().map(Tiles::whole));
        let runs: Vec<Run> = (0..3).map(|n| Run { window: at / STEP, earlier: 0, to: n * tiles, heap: first + n, from: 0, tiles }).collect();
        space.map(&mut b, runs).expect("mapped");
        drop(b);
        let window = space.window(at / STEP).expect("a window").resource.clone();
        // What the processor writes at the seams the card reads through the window, and back.
        for n in 0..3u64 {
            let bytes = bytes_of(n as usize + 3, 4096);
            let to = (cpus[n as usize] + size as usize - 4096) as *mut u8;
            // SAFETY: the end of a mapped heap.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, 4096) };
            assert!(gpu.read_buffer(&window, (n + 1) * size - 4096, 4096) == bytes, "piece {n}");
            let turned: Vec<u8> = bytes.iter().map(|b| !b).collect();
            gpu.write_buffer(&window, (n + 1) * size - 4096, &turned);
            // SAFETY: as above.
            assert!(unsafe { std::slice::from_raw_parts(to, 4096) } == turned, "piece {n} back");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        for (n, name) in ["the card's memory", "ordinary memory"].into_iter().enumerate() {
            let began = std::time::Instant::now();
            let mut sum = 0u64;
            for i in 0..4096usize {
                // SAFETY: inside the heap.
                sum += u64::from(unsafe { ((cpus[n] + i * 64) as *const u32).read_volatile() });
            }
            let read = began.elapsed().as_nanos() / 4096;
            let mut to = vec![0u8; 1 << 18];
            let began = std::time::Instant::now();
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(cpus[n] as *const u8, to.as_mut_ptr(), to.len()) };
            println!("{name}: {read} ns a read, 256 KiB copied out of it in {} us ({})", began.elapsed().as_micros(), sum & 1);
        }
    }

    #[test]
    fn the_titles_own_memory_is_seen_from_both_sides() {
        let Some(gpu) = Gpu::get() else { return };
        // A piece as the title's heaps are made of, and memory from somewhere else: a reservation with two committed runs in it.
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let piece = pieces::new(20 << 20, 0).expect("a piece") as u64;
        let runs = 0x11_0000_0000u64;
        // SAFETY: memory of our own at a low address, as the title's is.
        unsafe {
            assert!(!VirtualAlloc(Some(runs as *const _), 64 << 20, MEM_RESERVE, PAGE_READWRITE).is_null(), "the test's addresses are taken");
            for (from, len) in [(0u64, 20usize << 20), (24 << 20, 1 << 20)] {
                assert!(!VirtualAlloc(Some((runs + from) as *const _), len, MEM_COMMIT, PAGE_READWRITE | PAGE_WRITECOMBINE).is_null());
            }
        }
        for (n, at) in [piece, runs].into_iter().enumerate() {
            let space = Space::new(&gpu.device).expect("the space");
            let a = at + (3 << 20) + 100;
            let show = |address, len| space.show(address, len, Wants::Always("a test"));
            assert!(!space.is_shown(a) && show(a, 200_000).expect("shown") && space.backed(a, 200_000) && show(a + 8, 100).expect("shown"));
            // (A piece is opened as a whole, and of the other no more than the granules the bytes lie in. Shown are those, and no others.)
            let (more, end) = (space.is_shown(at + (4 << 20)), if n == 0 { 20 << 20 } else { (3 << 20) + 4 * GRANULE });
            assert_eq!((more, space.room(a), space.counts.by_address.load(Relaxed)), (false, at + end - a, n as u64));
            let bytes = bytes_of(n + 9, 200_000);
            // SAFETY: inside the committed run.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), a as *mut u8, bytes.len()) };
            let (buffer, place) = space.place(a).expect("a buffer");
            assert!(gpu.read_buffer(buffer, place, 200_000) == bytes, "the card read something else");
            let turned: Vec<u8> = bytes.iter().map(|b| !b).collect();
            gpu.write_buffer(buffer, place, &turned);
            // SAFETY: as above.
            assert!(unsafe { std::slice::from_raw_parts(a as *const u8, 200_000) } == turned, "the processor read something else");
            assert_eq!((space.pointer(a), space.va(a + 4) - space.va(a)), (Some(a as *mut u8), 4));
            for more in [0, 4, 8] {
                let far = a + 2 * GRANULE + more;
                let (buffer, place, room) = space.on_twelve(far, 4000).expect("a place for three floats");
                assert_eq!((place % 12, room), (0, space.room(far)));
                let from = (far - a) as usize;
                assert!(gpu.read_buffer(buffer, place, 4000) == turned[from..][..4000], "{more} bytes further on it is something else");
            }
            // Bytes over the end of what is shown: more is opened, if there is more. Behind the memory: nothing.
            let over = at + (3 << 20) + 4 * GRANULE - 1000;
            assert!(show(over, 5000).expect("shown") && space.backed(over, 5000) && space.backed(a, 200_000));
            assert!(show(at + (20 << 20) - 8, 100).is_err());
            assert_eq!(space.counts.shows.load(Relaxed), 1 + n as u64);
            // What has memory of the card keeps it.
            let card = 70u64 << 30;
            space.hold(card, 100).expect("held");
            assert_eq!(show(card, 100), Ok(false));
            assert_eq!(gpu.complaints(), Vec::<String>::new());
            println!("{}", space.line());
        }
        let space = Space::new(&gpu.device).expect("the space");
        let show = |address, len| space.show(address, len, Wants::Always("a test"));
        assert!(show(runs + (20 << 20) - 8, 100).is_err() && show(runs + (30 << 20), 4).is_err());
        assert!(show(runs + (24 << 20) + 64, 4096).expect("shown"));
        let shown_at = runs + (24 << 20) + 64;
        assert_eq!(space.known_bytes(shown_at, 4096), Some((space.va(shown_at), 0)));
        assert_eq!(space.known_bytes(shown_at, 4096 + GRANULE), None);
        // A buffer with memory of the card in a piece, before the piece is opened: that comes to its place when the buffer has gone.
        let held = piece + 5 * GRANULE;
        space.hold(held, 100).expect("held");
        assert!(show(piece, 100).expect("shown") && !space.is_shown(held) && show(held, 8) == Ok(false));
        space.let_go(held, 100);
        (0..FRAMES + 1).for_each(|_| space.frame());
        assert!(!space.is_shown(held) && show(held, 8) == Ok(true) && space.is_shown(held));
        assert_eq!(space.counts.shows.load(Relaxed), 2, "a piece is opened once");
        drop(space);
        // (The driver may hold the pages for a moment longer than the heap over them is there: Windows does not take them back then.)
        let freed = (0..200).find(|&n| {
            std::thread::sleep(std::time::Duration::from_millis(u64::from(n > 0) * 10));
            // SAFETY: our own allocation, no longer used.
            unsafe { VirtualFree(runs as *mut _, 0, MEM_RELEASE) }.is_ok()
        });
        println!("freed at try {freed:?}");
        assert!(freed.is_some(), "not freed");
    }

    /// Triangles for a ray structure in streamed memory whose buffer is gone: opened in place, that page stayed the title's for good, and of the next
    /// buffer over its edge the card saw only the beginning.
    #[test]
    fn a_copy_for_now_leaves_streamed_memory_alone() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        // SAFETY: a plain allocation.
        let at = unsafe { VirtualAlloc(None, 4 * GRANULE as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(at, 0);
        let bytes = bytes_of(3, 4 * GRANULE as u32);
        // SAFETY: all of the allocation.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        let card_reads = |address: u64, len: u64| {
            let (buffer, place) = space.place(address).expect("a place");
            gpu.read_buffer(buffer, place, len)
        };
        let input = at + 2 * GRANULE + 0xa2f0;
        space.copy_for_now(input, 7220).expect("copied");
        assert!(space.backed(input, 7220) && !space.is_shown(input));
        assert!(card_reads(input, 7220) == bytes[(input - at) as usize..][..7220]);
        // Another input in the same 64 KiB, which are there for the first one: it is copied too, and again when the title wrote something else.
        let beside = at + 2 * GRANULE + 0x5000;
        space.copy_for_now(beside, 512).expect("copied");
        assert!(space.is_copy(beside, 512) && card_reads(beside, 512) == bytes[(beside - at) as usize..][..512]);
        // SAFETY: inside the allocation.
        unsafe { std::ptr::write_bytes(beside as *mut u8, 0x5a, 512) };
        assert!(space.is_copy(beside, 512) && !space.is_copy(at, 512));
        space.copy_for_now(beside, 512).expect("copied");
        assert!(card_reads(beside, 512) == [0x5a; 512] && card_reads(input, 7220) == bytes[(input - at) as usize..][..7220]);
        // What a buffer holds is the card's: a copy that reaches into it leaves it alone.
        let (held, over) = (at + 128, at + GRANULE - 256);
        assert_eq!(space.hold(held, GRANULE - 128), Ok(false));
        // SAFETY: our own bytes.
        unsafe { space.write(held, [7u8; 65408].as_ptr(), GRANULE - 128) }.expect("written");
        space.copy_for_now(over, 512).expect("copied");
        assert!(card_reads(over, 256) == [7; 256] && card_reads(at + GRANULE, 256) == bytes[GRANULE as usize..][..256]);
        assert!(!space.is_copy(over, 256) && space.is_copy(over, 512));
        // The next buffer begins in the 64 KiB before, beside another of the card's, and ends behind those bytes: the card sees all of it.
        let (first, second, len) = (at + GRANULE + 64, at + GRANULE + 0xdc00, 19376);
        assert_eq!((space.hold(first, 256), space.hold(second, len)), (Ok(false), Ok(false)));
        // SAFETY: inside the allocation.
        unsafe { space.write(second, second as *const u8, len) }.expect("written");
        assert!(space.backed(second, len) && card_reads(second, len) == bytes[(second - at) as usize..][..len as usize]);
        assert!(!space.is_copy(first, 256) && !space.is_copy(second, len), "a buffer has them now");
        assert_eq!([&space.counts.by_address, &space.counts.with_others, &space.counts.in_two].map(|n| n.load(Relaxed)), [0; 3]);
        // Windows gets the page back, and what is gone cannot be copied.
        // SAFETY: a page of our own allocation that nobody uses any more.
        unsafe { VirtualFree((at + 2 * GRANULE) as *mut _, GRANULE as usize, MEM_DECOMMIT) }.expect("the page goes back");
        assert!(space.copy_for_now(input, 7220).is_err());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        // SAFETY: our own allocation, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) }.expect("freed");
    }

    /// The engine writes a buffer's views before it says that it made it, so the title's memory can be shown where a buffer of the card's alone is
    /// about to lie. (It was shown for good, and 16 MiB around it: then the engine's largest buffers lay behind the bus, one after the other.)
    #[test]
    fn a_buffer_gets_the_cards_memory_where_nobody_needs_the_titles() {
        let Some(gpu) = Gpu::get() else { return };
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let piece = pieces::new(16 << 20, 0).expect("a piece") as u64;
        let space = Space::new(&gpu.device).expect("the space");
        let at = |granule: u64| piece + granule * GRANULE;
        // The title's processor writes a granule.
        let fill = |granule: u64, seed: usize| {
            let bytes = bytes_of(seed, GRANULE as u32);
            // SAFETY: inside the piece.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at(granule) as *mut u8, bytes.len()) };
            bytes
        };
        let card_reads = |address: u64, len: u64| {
            let (buffer, place) = space.place(address).expect("a place");
            gpu.read_buffer(buffer, place, len)
        };
        // A view of bytes nobody has said anything about: their granules are the title's memory, no others, and nobody insists.
        let (first, second) = (fill(2, 5), fill(3, 6));
        assert_eq!(space.show(at(2) + 100, GRANULE, Wants::Perhaps), Ok(true));
        assert_eq!([1, 2, 3, 4].map(|g| (space.is_shown(at(g)), space.may_go(at(g)))), [(false, false), (true, true), (true, true), (false, false)]);
        let (before, va) = (space.place(at(2)).map(|(buffer, place)| (buffer.clone(), place)).expect("a place"), space.va(at(2) + 100));
        // The buffer is announced. It has the card's memory now, somewhere else, with all that lay in those granules.
        assert_eq!(space.hold(at(2) + 100, 2 * GRANULE), Ok(true));
        assert!((2..=4).all(|g| !space.is_shown(at(g)) && !space.may_go(at(g))) && space.backed(at(2) + 100, 2 * GRANULE));
        assert_ne!(space.va(at(2) + 100), va);
        assert!(card_reads(at(2), GRANULE) == first && card_reads(at(3), GRANULE) == second);
        // (A list on its way reads on where it was told to.)
        assert!(gpu.read_buffer(&before.0, before.1, GRANULE) == first);
        // (Views of one beside it may be from before that, too.)
        assert_eq!((space.hold(at(3) + 8, 16), space.show(at(3), 8, Wants::Always("a test"))), (Ok(true), Ok(false)), "from now on it stays there");

        // Where a buffer lies that both use, one of the card's that reaches into the same 64 KiB is the title's memory too, and all of it.
        assert_eq!(space.show(at(9) + 40, 64, Wants::Buffer), Ok(true));
        assert_eq!((space.may_go(at(9)), space.hold(at(8) + 8, 2 * GRANULE)), (false, Ok(false)));
        assert!((8..=10).all(|g| space.is_shown(at(g))) && space.backed(at(8) + 8, 2 * GRANULE));
        let bytes = fill(10, 7);
        assert!(card_reads(at(8) + 8, 2 * GRANULE)[2 * GRANULE as usize - 8..] == bytes[..8], "both see it at once");
        // The one both use goes. The other has no other memory for that, nor has one that comes beside it; the next that comes alone has the card's.
        space.no_longer(at(9) + 40, 64);
        assert_eq!((space.may_go(at(9)), space.hold(at(9) + 4096, 64), space.is_shown(at(9))), (true, Ok(false), true));
        space.let_go(at(8) + 8, 2 * GRANULE);
        space.let_go(at(9) + 4096, 64);
        assert_eq!(space.hold(at(9) + 4096, 64), Ok(true));
        assert_eq!([8, 9, 10].map(|g| space.is_shown(at(g))), [true, false, true]);
        // A copy goes as far as one kind of memory does.
        assert_eq!([(7, 10), (8, 0), (9, 0), (10, 5)].map(|(g, off)| space.run(at(g) + off, 3 * GRANULE)), [GRANULE - 10, GRANULE, GRANULE, GRANULE - 5]);
        assert_eq!(space.run(at(8) + 5, 8), 8);

        // Two that both use in one granule: until the second has gone too. And what is for good is for good.
        (0..2).for_each(|n| assert_eq!(space.show(at(20) + n * 256, 64, Wants::Buffer), Ok(true)));
        space.no_longer(at(20), 64);
        assert!(!space.may_go(at(20)));
        space.no_longer(at(20) + 256, 64);
        assert!(space.may_go(at(20)));
        // (What an address alone names stays beside others ...)
        assert_eq!(space.show(at(20), 8, Wants::Always("a test")), Ok(true));
        space.no_longer(at(20), 8);
        assert_eq!((space.may_go(at(20)), space.hold(at(20) + 64, 8), space.is_shown(at(20))), (true, Ok(false), true));
        // (... but not under a buffer of the card's that lies over all of it, in every granule.)
        let named = fill(31, 9);
        assert_eq!(space.show(at(30) + 512, 3 * GRANULE, Wants::Always("a test")), Ok(true));
        assert_eq!(space.show(at(30) + 256, 64, Wants::Always("a test")), Ok(true));
        assert_eq!(space.hold(at(30) + 256, 3 * GRANULE + 256), Ok(true));
        assert!((30..=33).all(|g| !space.is_shown(at(g))) && card_reads(at(31), GRANULE) == named);
        assert_eq!(space.show(at(30) + 512, 8, Wants::Always("a test")), Ok(false));
        assert_eq!((space.show(at(40), 2 * GRANULE, Wants::Always("a test")), space.hold(at(40), GRANULE + 8)), (Ok(true), Ok(false)), "more was named");
        let c = &space.counts;
        assert_eq!([&c.instead, &c.with_others, &c.shows].map(|n| n.load(Relaxed)), [3 + 4, 3 + 1, 1], "{}", space.line());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// Bytes that only an address names are needed where they are, however many lie in one granule and whatever it was shown for first. (Of the first alone
    /// it was written down: a buffer of the card's that came in its place took the others' memory away from the processor.)
    #[test]
    fn everything_an_address_alone_names_keeps_the_titles_memory() {
        let Some(gpu) = Gpu::get() else { return };
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let space = Space::new(&gpu.device).expect("the space");
        let piece = pieces::new(1 << 20, 0).expect("a piece") as u64;
        let at = |granule: u64| piece + granule * GRANULE;
        // (As a list does it that uses them. Whether there was something to write down.)
        let names = |address: u64, len: u64| {
            let news = !space.known(address, len);
            assert!(!news || space.show(address, len, Wants::Always("a test")) == Ok(true));
            let _nobody_waits = space.lock();
            assert!(space.known(address, len), "it is news again");
            news
        };
        assert_eq!([(0, 256), (4096, 64), (4100, 8), (0, 4160)].map(|(off, len)| names(at(1) + off, len)), [true, true, false, false]);
        assert_eq!((space.hold(at(1), 256), space.is_shown(at(1) + 4096)), (Ok(false), true));
        // Shown for a view before: and what lies over the end of a granule is needed in the next one too.
        assert_eq!(space.show(at(3), GRANULE, Wants::Perhaps), Ok(true));
        assert!(names(at(4) - 8, 16));
        assert_eq!((space.hold(at(3), 256), space.hold(at(4) + 64, 256), space.may_go(at(3))), (Ok(false), Ok(false), true));
        // Alone it makes room for the buffer it was, and what the granule was needed for before is over when it is shown again.
        assert!(names(at(6), 256));
        assert_eq!((space.hold(at(6), 256), space.is_shown(at(6)), names(at(6), 256)), (Ok(true), false, false));
        space.let_go(at(6), 256);
        (0..FRAMES + 1).for_each(|_| space.frame());
        assert_eq!(space.show(at(6), 256, Wants::Perhaps), Ok(true));
        assert!(names(at(6), 256));
        // While a buffer lies there the granule stays as it is. Addresses in it are the buffer's, as a rule: they do not outlive it.
        for both in [true, false] {
            let own = if both { at(8) } else { at(1) + 512 };
            assert!(if both { space.show(own, 128, Wants::Buffer) == Ok(true) } else { space.hold(own, 128) == Ok(false) });
            assert!(!names(own, 128));
            if both { space.no_longer(own, 128) } else { space.let_go(own, 128) }
        }
        space.let_go(at(1), 256);
        assert_eq!((space.hold(at(8) + 1024, 8), space.hold(at(1), 4160)), (Ok(true), Ok(true)));
        // But what is named beside the buffer is something else. (It was not written down, and the next buffer took the memory from under it.)
        assert_eq!(space.show(at(2), 128, Wants::Buffer), Ok(true));
        assert_eq!([(1024, 8), (1024, 8), (64, 32)].map(|(off, len)| names(at(2) + off, len)), [true, false, false]);
        space.no_longer(at(2), 128);
        assert_eq!((space.hold(at(2), 256), space.is_shown(at(2))), (Ok(false), true));
        // What reaches out of the buffer was the buffer.
        assert_eq!(space.show(at(5), 128, Wants::Buffer), Ok(true));
        assert_eq!([64, 64].map(|off| names(at(5) + off, 128)), [true, false]);
        space.no_longer(at(5), 128);
        assert_eq!((space.hold(at(5), 128), space.is_shown(at(5)), space.lock().lying.contains_key(&(at(5) / GRANULE))), (Ok(true), false, false));
        // Over many granules: each has to be written down as far as it is named, those in the middle too.
        // (All five from the tenth on are, by the four before: news is only the sixth, the last of the piece.)
        let wide = [(10, 8, 3), (10, 8, 3), (11, 0, 2), (10, 0, 2), (12, 0, 3), (12, 0, 3), (10, 0, 5), (10, 0, 6), (10, 0, 6)];
        assert_eq!(wide.map(|(g, off, granules)| names(at(g) + off, granules * GRANULE)), [true, false, false, true, true, false, false, true, false]);
        // (And where one of the space's parts ends and the next begins.)
        space.part_of(1).known[PER as usize - 1].store(u32::MAX, Release);
        space.part_of(2).known[0].store(span(0, 100), Release);
        let over = [(1, GRANULE + 100), (1, GRANULE + 101), (2, 2 * GRANULE + 100), (0, 100), (0, GRANULE + 1)];
        assert_eq!(over.map(|(before, len)| space.written_down(2 * STEP - before * GRANULE, len)), [true, false, false, true, false]);
        // Beside memory of the card's nothing is shown, and nobody is asked again and again.
        assert_eq!(space.show(at(9), GRANULE, Wants::Perhaps), Ok(true));
        assert_eq!((space.known(at(9) - 8, 16), space.show(at(9) - 8, 16, Wants::Always("a test"))), (false, Ok(false)));
        assert!(space.is_shown(at(9)) && !names(at(8) + 1024, 8));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    thread_local! {
        /// So many heaps the card has yet, for what this thread asks for (nothing: as many as there are).
        static LEFT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    }

    /// Whether the card has no heap any more. One less from now on.
    pub(super) fn none_left() -> bool {
        LEFT.get().is_some_and(|left| {
            LEFT.set(Some(left.saturating_sub(1)));
            left == 0
        })
    }

    /// The card has no memory for all of a buffer. (Its first granules stayed in the books with nothing behind them: they were lost for the card, and the
    /// title's memory was not shown there either.)
    #[test]
    fn a_buffer_there_is_no_memory_for_leaves_nothing_behind() {
        let Some(gpu) = Gpu::get() else { return };
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let space = Space::new(&gpu.device).expect("the space");
        let piece = pieces::new(16 << 20, 0).expect("a piece") as u64;
        LEFT.set(Some(2));
        assert!(space.hold(piece, 3 * HEAP).is_err());
        // (Nor do the two heaps there was memory for wait for somebody.)
        assert_eq!((space.lock().free.len(), space.counts.heaps_gone.load(Relaxed), space.backed(piece, 64)), (0, 2, false));
        // Who draws from it sees the title's memory, and others get what memory there is.
        assert_eq!(space.show(piece, 3 * HEAP, Wants::Always("a test")), Ok(true));
        LEFT.set(Some(2));
        assert_eq!(space.hold(50 << 30, 2 * HEAP), Ok(false));
        assert!(space.hold(60 << 30, 8).is_err());
        space.let_go(50 << 30, 2 * HEAP);
        (0..FRAMES + 1).for_each(|_| space.frame());
        LEFT.set(Some(1));
        assert_eq!((space.hold(piece, 3 * HEAP), space.is_shown(piece)), (Ok(true), false));
        LEFT.set(None);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// A heap of the engine's in parts (`XIAOHU_NATIVE_PC_HEAP_PARTS`, [`pieces`]): the card is shown the part something lies in and no more; what lies
    /// in two parts is shown through both as one block, which takes over what either had; what no pair has room for, through the whole heap. Whatever
    /// address of the card's somebody had before still shows the same memory. (It also says whether this card opens the same memory several times.)
    #[test]
    fn a_heap_in_parts_is_shown_part_by_part_and_what_lies_in_two_through_a_wider_block() {
        const PART: u64 = pieces::PART as u64;
        let Some(gpu) = Gpu::get() else { return };
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let space = Space::new(&gpu.device).expect("the space");
        let bytes = 5 * PART + (4 << 20);
        let heap = pieces::in_parts(bytes as usize).expect("a heap") as u64;
        assert!(pieces::block(heap as usize, heap as usize + 8).is_some(), "this card does not open the same memory more than once: the heap is one piece");
        let show = |address, len| space.show(address, len, Wants::Always("a test"));
        // The card writes a word at one of its addresses, and the processor finds it in the heap.
        let written = |va: u64, address: u64, value: u32| {
            // SAFETY: a write into a live buffer over memory of this test's, which is read then.
            unsafe {
                gpu.run(|l| l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: va, Value: value }, None));
                (address as *const u32).read_volatile() == value
            }
        };
        // Something in the second part: that part alone, up to its end.
        let alone = heap + PART + 4096;
        assert_eq!((show(alone, 256), space.room(alone), space.is_shown(heap), space.is_shown(heap + 2 * PART)), (Ok(true), PART - 4096, false, false));
        let va_alone = space.va(alone);
        assert!(written(va_alone, alone, 0x1111_0001));
        // Something that begins in the second part and ends in the third: the two as one block, which has what the second had.
        let across = heap + 2 * PART - 512;
        assert!(!space.backed(across, 1024));
        assert_eq!((show(across, 1024), space.room(across), space.room(alone)), (Ok(true), PART + 512, 2 * PART - 4096));
        assert!(space.backed(across, 1024));
        let va_across = space.va(across);
        assert!(written(va_across, across, 0x2222_0002) && written(va_across + 512, across + 512, 0x2222_0003));
        // The address the card had of the part still shows the same memory, and so does the one it gets now.
        assert!(space.va(alone) != va_alone && written(va_alone, alone, 0x1111_0004) && written(space.va(alone), alone, 0x1111_0005));
        // What comes to either of the two later is shown through the pair; another part and the last, short one through themselves.
        let later = heap + 3 * PART - 64;
        assert_eq!((show(later, 64), space.room(later)), (Ok(true), 64));
        assert_eq!((show(heap + 4 * PART + 256, 8), space.room(heap + 4 * PART + 256)), (Ok(true), PART - 256));
        assert_eq!((show(heap + 5 * PART + 8, 8), space.room(heap + 5 * PART + 8)), (Ok(true), (4 << 20) - 8));
        assert_eq!(space.counts.shows.load(Relaxed), 4, "one part, the pair, two parts");
        // Something that begins in the pair and ends behind it: no pair has room for that, so the whole heap, for everything from now on.
        let wide = heap + 3 * PART - 128;
        assert_eq!((show(wide, 256), space.room(wide), space.room(alone), space.room(later)), (Ok(true), bytes - (3 * PART - 128), bytes - (PART + 4096), bytes - (3 * PART - 64)));
        assert!(written(space.va(wide) + 128, wide + 128, 0x3333_0006) && written(va_across, across, 0x2222_0007) && written(va_alone, alone, 0x1111_0008));
        assert_eq!((show(heap + 8, 8), space.room(heap + 8), space.counts.shows.load(Relaxed)), (Ok(true), bytes - 8, 5));
        assert_eq!(space.counts.by_address.load(Relaxed), 0);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// Others are at work in the title's memory while it is opened for the card. (By its address it would lose some of what they write to the
    /// first bytes of its pages just then: a hundred and more of these counts for each block.)
    #[test]
    fn nothing_written_meanwhile_is_lost() {
        use std::sync::atomic::Ordering::AcqRel;
        let Some(gpu) = Gpu::get() else { return };
        const BYTES: usize = 16 << 20;
        const PAGES: usize = BYTES / 4096;
        let space = Space::new(&gpu.device).expect("the space");
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        for block in 0..6 {
            let at = pieces::new(BYTES, 0).expect("a piece");
            // SAFETY: the first word of each page of the piece, which only counts here.
            let counter = |n: usize| unsafe { &*((at + n % PAGES * 4096) as *const AtomicU64) };
            let stop = AtomicBool::new(false);
            let counted: u64 = std::thread::scope(|s| {
                let threads: Vec<_> = (0..12)
                    .map(|n| {
                        let (stop, counter) = (&stop, &counter);
                        s.spawn(move || {
                            let mut mine = 0;
                            while !stop.load(Relaxed) {
                                (mine..mine + 64).for_each(|m| _ = counter(n * 337 + m).fetch_add(1, AcqRel));
                                mine += 64;
                            }
                            mine as u64
                        })
                    })
                    .collect();
                std::thread::sleep(std::time::Duration::from_millis(3));
                assert_eq!(space.show(at as u64 + 100, 8, Wants::Always("a test")), Ok(true));
                std::thread::sleep(std::time::Duration::from_millis(3));
                stop.store(true, Relaxed);
                threads.into_iter().map(|t| t.join().unwrap()).sum()
            });
            let arrived: u64 = (0..PAGES).map(|n| counter(n).load(Relaxed)).sum();
            assert_eq!(counted, arrived, "block {block}: {} of {counted} counts are lost", counted - arrived);
        }
        assert_eq!(space.counts.by_address.load(Relaxed), 0);
    }

    /// What the card was shown goes with the program. (Windows keeps a section for good when a heap was opened by its handle, whatever is closed: the
    /// PC then had less memory after each start of the game, until its own next one.)
    #[test]
    fn nothing_stays_behind_when_the_program_ends() {
        const ENDS: &str = "XIAOHU_NATIVE_TEST_ENDS";
        const BYTES: usize = 128 << 20;
        let Some(gpu) = Gpu::get() else { return };
        if std::env::var_os(ENDS).is_some() {
            pieces::open_with(&gpu.device).expect("a device that opens memory");
            let space = Space::new(&gpu.device).expect("the space");
            let at = pieces::new(BYTES, 0).expect("a piece") as u64;
            assert_eq!((space.show(at, 100, Wants::Always("a test")), space.room(at)), (Ok(true), BYTES as u64));
            // As the game does, with everything open.
            std::process::exit(7);
        }
        // How much memory Windows has promised to everybody.
        let promised = || {
            let mut all = PERFORMANCE_INFORMATION { cb: size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
            // SAFETY: a plain query into our own structure.
            unsafe { K32GetPerformanceInfo(&mut all, all.cb) }.expect("Windows' figures");
            all.CommitTotal * all.PageSize
        };
        let before = promised();
        let of_this = ["--exact", "render::space::tests::nothing_stays_behind_when_the_program_ends", "--test-threads=1"];
        let ended = std::process::Command::new(std::env::current_exe().unwrap()).args(of_this).env(ENDS, "1").output().unwrap();
        assert_eq!(ended.status.code(), Some(7), "{}", String::from_utf8_lossy(&ended.stdout));
        // (Others come and go meanwhile, but nobody with so much; and Windows takes a moment.)
        let left = || promised().saturating_sub(before) >> 20;
        let gone = (0..30).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            left() < BYTES >> 21
        });
        assert!(gone, "{} MiB of {} stayed behind", left(), BYTES >> 20);
    }

    /// (These three after tikD1337's pull request 1237.)
    #[test]
    fn second_addresses_that_went_are_one_piece_for_the_lasting_copies() {
        let mut s = Second::new(0, 74, 8);
        assert_eq!(s.for_ours(1), Some(0));
        let names = |s: &mut Second, g: u64, count: u32| {
            let n = s.free.take(count.into())? as u32;
            s.of.insert((g, count), (n, 0));
            (0..count).for_each(|k| s.at.entry(g + u64::from(k)).or_default().push((n + k, (g, count))));
            Some(n)
        };
        for g in 0..65 {
            assert_eq!(names(&mut s, g, 1), Some(g as u32 + 1));
        }
        assert_eq!(names(&mut s, 99, 1), None, "what is aside is not for names");
        assert_eq!((s.for_ours(8), s.for_ours(1)), (Some(66), None));
        s.not_for_ours(66, 8);
        assert_eq!((s.free.all(), s.aside.all()), (vec![], vec![(66, 8)]));
        // Every other one first: none of the holes is long enough for two.
        (0..65).step_by(2).for_each(|g| assert_eq!(s.forget(g), 1));
        assert_eq!(s.free.take(2), None);
        (1..65).step_by(2).for_each(|g| assert_eq!(s.forget(g), 1));
        assert_eq!(s.for_ours(64), Some(1));
        assert!(s.at.is_empty() && s.of.is_empty() && s.free.take(u64::MAX).is_none());
    }

    #[test]
    fn a_granule_goes_so_many_frames_after_it_was_left_for_the_last_time() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let mut b = space.lock();
        b.held.insert(7, 1);
        b.let_go(7, 10);
        b.held.insert(7, 1);
        b.let_go(7, 14);
        assert_eq!((b.over(10 + FRAMES), b.over(14 + FRAMES - 1)), (None, None));
        assert_eq!((b.over(14 + FRAMES), b.over(100)), (Some(7), None));
        // Twice in one frame: once.
        for _ in 0..2 {
            b.held.insert(8, 1);
            b.let_go(8, 110);
        }
        assert_eq!((b.over(110 + FRAMES), b.over(110 + FRAMES)), (Some(8), None));
        assert!(b.leaving.is_empty() && b.left.is_empty());
    }

    #[test]
    fn thousands_of_free_pieces_cost_no_time() {
        let mut s = Stretches::of(28_000);
        (0..28_000).for_each(|n| assert_eq!(s.take(1), Some(n)));
        (0..28_000).step_by(2).for_each(|n| s.give(n, 1));
        let began = Instant::now();
        for _ in 0..20_000 {
            let n = s.take(1).expect("one of them");
            s.give(n, 1);
        }
        assert!(began.elapsed().as_millis() < 500, "{:?}", began.elapsed());
        (1..28_000).step_by(2).for_each(|n| s.give(n, 1));
        assert_eq!(s.all(), [(0, 28_000)]);
    }

    #[test]
    fn ordinary_at_falls_back_when_address_is_busy() {
        // SAFETY: plain test reservation, released below.
        let taken = unsafe { VirtualAlloc(None, 2 * GRANULE as usize, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(taken, 0);
        assert_eq!(ordinary_at(taken, GRANULE as usize, true), OrdinaryAt::Busy);
        assert_eq!(ordinary_at(taken, GRANULE as usize, false), OrdinaryAt::Busy);
        // SAFETY: releasing the test reservation above.
        unsafe { VirtualFree(taken as *mut _, 0, MEM_RELEASE) }.expect("freed");
        let got = ordinary_at(taken, GRANULE as usize, true);
        assert!(matches!(got, OrdinaryAt::Watched | OrdinaryAt::Plain), "{got:?}");
        if got == OrdinaryAt::Watched {
            // SAFETY: valid `MEM_WRITE_WATCH` allocation from `ordinary_at`.
            assert_eq!(unsafe { windows_sys::Win32::System::Memory::ResetWriteWatch(taken as *const _, GRANULE as usize) }, 0);
        }
        // SAFETY: freeing the test allocation placed at `taken`.
        unsafe { VirtualFree(taken as *mut _, 0, MEM_RELEASE) }.expect("freed");
    }

    #[test]
    fn fullest_heap_first_packs_into_fullest_partially_used_heap() {
        if std::env::var_os("XIAOHU_NATIVE_FULLEST_HEAP_FIRST").is_none() {
            assert!(!fullest_heap_first());
        }
        // Heap 0: 1/4 used, Heap 1: 3/4 used (fullest with room), Heap 2: 4/4 full, Heap 3: 3/4 used (tie -> lower index 1 wins).
        let caps = [(1u32, 4usize), (3, 4), (4, 4), (3, 4)];
        let mut free: BTreeSet<(u32, u32)> = [(0, 1), (0, 2), (1, 3), (3, 3)].into();
        assert_eq!(pick_tile_from(&caps, &mut free, true), Some((1, 3)));
        // With fullest=false (default), pops lowest heap/tile first.
        let mut free2: BTreeSet<(u32, u32)> = [(0, 1), (1, 3), (3, 3)].into();
        assert_eq!(pick_tile_from(&caps, &mut free2, false), Some((0, 1)));
    }

    #[test]
    fn arena_placeholder_switch_defaults_off() {
        assert!(!arena_placeholder_for(None) && !arena_placeholder_for(Some("0")) && arena_placeholder_for(Some("1")));
    }

    #[test]
    fn nothing_comes_between_the_two_whose_addresses_are_kept() {
        const LONG: [usize; 2] = [88 << 20, 100 << 20];
        let state = |at: usize| {
            let mut m = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: plain query.
            assert_ne!(unsafe { VirtualQuery(Some(at as *const _), &mut m, size_of_val(&m)) }, 0);
            m.State
        };
        // SAFETY: memory of the test's, released below.
        let taken = |at: usize| unsafe { VirtualAlloc(Some(at as *const _), LONG[0], MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        // (Another test's thread may take what is free: retry up to 64 times.)
        let (at, kept) = (0..64)
            .find_map(|_| {
                let kept = Kept::new(LONG[0], LONG[1]).expect("addresses");
                let (at, second) = (kept.at, kept.at + LONG[0]);
                assert_eq!(state(second), MEM_RESERVE);
                assert_eq!(ordinary_at(second, LONG[1], false), OrdinaryAt::Busy, "somebody else got what is kept");
                (taken(at) == at).then_some((at, kept))
            })
            .expect("the first piece is free");
        assert_eq!(kept.taken(at, false), OrdinaryAt::Plain);
        let second = at + LONG[0];
        assert_eq!(state(second), MEM_COMMIT);
        // SAFETY: both pieces are committed and adjacent.
        unsafe {
            let over = std::slice::from_raw_parts_mut((second - 8) as *mut u8, 16);
            assert!(over.iter().all(|b| *b == 0));
            over.fill(7);
            assert_eq!(*((second + LONG[1] - 1) as *const u8), 0);
            VirtualFree(at as *mut _, 0, MEM_RELEASE).expect("freed");
            VirtualFree(second as *mut _, 0, MEM_RELEASE).expect("freed");
        }
        // What came elsewhere is not taken for it.
        assert_eq!(Kept::new(LONG[0], LONG[1]).expect("addresses").taken(8 << 16, false), OrdinaryAt::Busy);
    }

    #[test]
    fn zero_copy_heap_defaults_on_and_clears_buffer() {
        if std::env::var_os("XIAOHU_NATIVE_SPACE_ZERO_COPY").is_none() {
            assert!(zero_copy_heap_on());
        }
        let mut buf = vec![0xA5u8; 4096];
        // SAFETY: writable test buffer of exact length.
        unsafe { zero_copy_heap(buf.as_mut_ptr() as usize, buf.len()) };
        assert!(buf.iter().all(|&b| b == 0));
    }

    #[test]
    fn hollow_sentinel_is_distinct_from_unseen_and_cpu_pointers() {
        assert_ne!(NO_ADDRESS, 0);
        assert_ne!(HOLLOW, 0);
        assert_ne!(HOLLOW, NO_ADDRESS);
        assert!(HOLLOW < GRANULE as usize);
    }

    thread_local! {
        pub(super) static AHEAD_GO_BACK_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Heaps made ahead that nobody took a granule of: without the switch they stay whatever the reserve is; with it they go as those that ran empty do.
    #[test]
    fn heaps_made_ahead_that_were_never_used_go_back_when_asked() {
        if std::env::var_os("XIAOHU_NATIVE_SPACE_AHEAD_GO_BACK").is_none() {
            assert!(!ahead_go_back());
        }
        let Some(gpu) = Gpu::get() else { return };
        // (What is made ahead, how many are in the row of the empty ones, and how many went.)
        let run = |on: bool, tight: bool| {
            let was = (AHEAD_GO_BACK_ON.replace(on), TIGHT_HEAPS_ON.replace(tight));
            let space = Space::new(&gpu.device).expect("the space");
            space.worker.store(true, Release);
            let work = || while space.round(false).expect("a round") {};
            let frames = |n: u64| (0..n).for_each(|_| space.frame());
            work();
            let ahead = (low() as u64 * GRANULE).div_ceil(HEAP);
            if tight {
                // All that was made ahead is taken and four more, and as many are made ahead again. Then of sixteen heaps all but a granule is let go:
                // 15 MiB of holes, beside which 4 MiB of empty heaps are to stay.
                let (a, taken) = (3u64 << 30, ahead + 4);
                space.hold(a, taken * HEAP).expect("held");
                work();
                (4..taken).for_each(|heap| space.let_go(a + heap * HEAP + GRANULE, HEAP - GRANULE));
            }
            // (Long enough for one that was spared once to have its turn again, and for the queue to have come by.)
            frames(FRAMES + 3 * KEPT);
            gpu.run(|_| {});
            std::thread::sleep(std::time::Duration::from_millis(50));
            frames(1);
            work();
            let c = &space.counts;
            let found = [c.ahead.load(Relaxed), c.at_once.load(Relaxed), space.lock().empty.len() as u64, c.heaps_gone.load(Relaxed)];
            let said = gpu.complaints();
            assert!(said.is_empty(), "{said:?}");
            AHEAD_GO_BACK_ON.set(was.0);
            TIGHT_HEAPS_ON.set(was.1);
            found
        };
        // As large as ever, the reserve is more than what is made ahead: nothing goes either way, but with the switch they are in the row.
        let ahead = (LOW as u64 * GRANULE).div_ceil(HEAP);
        assert_eq!([run(false, false), run(true, false)], [[ahead, 0, 0, 0], [ahead, 0, ahead, 0]]);
        // Tight: 16 made ahead twice and never used the second time. 12 of them are too many, and go only with the switch; none is made again for them.
        let ahead = (LOW_TIGHT as u64 * GRANULE).div_ceil(HEAP);
        assert_eq!([run(false, true), run(true, true)], [[2 * ahead, 4, 0, 0], [2 * ahead, 4, 4, ahead - 4]]);
    }

    thread_local! {
        pub(super) static SPARSE_COPY_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn the_copy_of_the_frames_data_is_whole_unless_parts_are_asked_for_and_can_be() {
        if std::env::var_os("XIAOHU_NATIVE_SPARSE_FRAMES_COPY").is_none() {
            assert!(!sparse_copy());
        }
        assert_eq!(whole_copy_why(false, false, false), None);
        for (copies, compared, stays, word) in [(true, false, false, "in place"), (false, true, false, "LASTING_DIFF"), (false, false, true, "Radeon"), (true, true, true, "in place")] {
            assert!(whole_copy_why(copies, compared, stays).is_some_and(|why| why.contains(word)), "{copies} {compared} {stays}");
        }
    }

    /// With the switch memory comes behind the copy where the engine is done with bytes or the card is to write, in every window that shows the place, and
    /// nowhere else.
    #[test]
    fn the_copy_of_the_frames_data_gets_memory_part_by_part() {
        const MIB: u64 = 1 << 20;
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        if let Some(why) = whole_copy_why(space.copies, crate::render::cached::lasting_diff_mode() != 0, keeps_heaps()) {
            return println!("not here: {why}");
        }
        // What the processor only writes, then three parts of the copy and a short one. The seam of two windows lies in the middle of the second part.
        let (read, own) = (4 * MIB, 3 * MIB + 5 * GRANULE);
        let (seam, len) = (3u64 << 34, read + own);
        let address = seam - read - MIB - MIB / 2;
        let was = SPARSE_COPY_ON.replace(true);
        let made = space.arena(address, len, GRANULE, read);
        SPARSE_COPY_ON.set(was);
        let cpu = made.expect("the arena");
        if space.cached().is_none() {
            return println!("all of it is the card's here");
        }
        // No heap for the copy: the block alone, and nothing of the copy in the books.
        let copy_at = address + read;
        let in_books = || space.lock().places.keys().filter(|&&g| g * GRANULE >= copy_at).count() as u64;
        assert_eq!((space.counts.heaps.load(Relaxed), in_books()), (len, 0));
        let all = bytes_of(5, own as u32);
        // SAFETY: inside the block, which is mapped for good.
        unsafe { std::ptr::copy_nonoverlapping(all.as_ptr(), (cpu + read as usize) as *mut u8, all.len()) };
        let seen = |at: u64, n: u64| {
            let (window, place) = space.place(copy_at + at).expect("a window");
            gpu.read_buffer(window, place, n)
        };
        let is = |at: u64, n: u64| seen(at, n) == all[at as usize..(at + n) as usize];
        let parts = || space.counts.copy_parts.load(Relaxed);
        let for_card = || space.counts.copy_for_card.load(Relaxed);
        // Nobody was done with anything: the card reads noughts, as in a new copy.
        assert!([8, MIB + 100, own - 64].into_iter().all(|at| seen(at, 64) == [0u8; 64]));
        // A piece of the second part: that part has memory, with the piece in it and nothing else.
        // SAFETY: memory of the block, here and below.
        assert!(unsafe { space.written_back(cpu + (read + MIB + 100) as usize, 1000) });
        assert!(parts() == 1 && is(MIB + 100, 1000) && seen(MIB + 2000, 64) == [0u8; 64] && seen(2 * MIB - 64, 64) == [0u8; 64]);
        assert_eq!(in_books(), MIB / GRANULE);
        // All of that part, which lies over the seam: read through the window the block begins in, and behind the seam through that one's own.
        unsafe { space.written_back_whole(cpu + (read + MIB) as usize, MIB as usize) };
        assert!(parts() == 1 && is(MIB, MIB) && is(MIB + MIB / 2 + 4096, 64));
        // The lasting data, over the third part and the short one: both in one go. Before it nothing.
        unsafe { space.written_back_lasting(cpu + (read + 2 * MIB + MIB / 2) as usize, (own - 2 * MIB - MIB / 2) as usize) };
        assert!(parts() == 3 && is(2 * MIB + MIB / 2, 64) && is(own - 64, 64) && seen(2 * MIB + 8, 64) == [0u8; 64]);
        // What the card is to write elsewhere is nothing to the copy.
        space.card_writes(address + 8, 16);
        space.card_writes(address - 100, 50);
        assert_eq!((parts(), for_card()), (3, 0));
        // The card is to write into the first part, which has nothing, and has no heap left: the part lies beside the card, and what the card writes is
        // there.
        assert!(seen(8, 64) == [0u8; 64]);
        LEFT.set(Some(0));
        space.card_writes(copy_at + 8, 16);
        LEFT.set(None);
        assert_eq!([parts(), for_card(), space.counts.copy_beside.load(Relaxed), space.counts.at_once.load(Relaxed)], [4, 1, 1, 3]);
        let (window, place) = space.place(copy_at + 8).map(|(w, at)| (w.clone(), at)).expect("a window");
        gpu.write_buffer(&window, place, &[7u8; 16]);
        assert!(seen(8, 16) == [7u8; 16] && seen(24, 64) == [0u8; 64]);
        // What the engine is done with there comes beside it. And all of the copy has memory now.
        unsafe { space.written_back(cpu + (read + 4096) as usize, 64) };
        assert!(is(4096, 64) && seen(8, 16) == [7u8; 16]);
        space.card_writes(copy_at, own);
        assert_eq!((parts(), for_card(), in_books()), (4, 1, own / GRANULE));
        let said = space.line();
        println!("{said}");
        assert!(said.contains("4 of the copy's 4 parts of 1 MiB have memory, 0 were never needed"), "{said}");
        assert!(said.contains("(4 parts got memory late, 1 of them beside the card; the card was to write 1 times where there was none yet; 0 times none"), "{said}");
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    thread_local! {
        pub(super) static HEAPS_OUTSIDE_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// So many heaps this thread made while somebody had the books.
        pub(super) static MADE_LOCKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// With the switch the heaps a buffer needs at once are made while the books are free, as many as without it, and the memory behind the buffer is the same.
    #[test]
    fn heaps_that_are_needed_at_once_are_made_before_the_books_are_locked() {
        if std::env::var_os("XIAOHU_NATIVE_SPACE_HEAPS_OUTSIDE").is_none() {
            assert!(!heaps_outside());
        }
        let Some(gpu) = Gpu::get() else { return };
        let (address, len) = (5u64 << 34, 3 * HEAP + GRANULE);
        let run = |on: bool| {
            let space = Space::new(&gpu.device).expect("the space");
            let was = HEAPS_OUTSIDE_ON.replace(on);
            MADE_LOCKED.set(0);
            let held = space.hold(address, len);
            // (A second one beside it: what is free already is taken first.)
            let more = space.hold(address + len, GRANULE);
            HEAPS_OUTSIDE_ON.set(was);
            assert!(held.is_ok() && more.is_ok() && space.backed(address, len + GRANULE));
            (space.counts.at_once.load(Relaxed), MADE_LOCKED.get())
        };
        let (off, on) = (run(false), run(true));
        assert!(off.0 > 0 && off == (off.0, off.0), "{off:?}");
        assert_eq!(on, (off.0, 0));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// The card has no heap left: it is said as ever, and nothing is in the books.
    #[test]
    fn heaps_before_the_lock_leave_a_refusal_to_those_who_say_it() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let was = HEAPS_OUTSIDE_ON.replace(true);
        LEFT.set(Some(0));
        space.heaps_before(5 << 34, HEAP);
        LEFT.set(None);
        HEAPS_OUTSIDE_ON.set(was);
        assert!(!space.backed(5 << 34, HEAP) && space.lock().places.is_empty() && space.counts.at_once.load(Relaxed) == 0);
    }

    thread_local! {
        pub(super) static FILL_FIRST_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn fill_first_is_on_by_default_and_holds_frees_while_below_low() {
        if std::env::var_os("XIAOHU_NATIVE_SPACE_FILL_FIRST").is_none() {
            assert!(fill_first());
        }
        // Budget room gate: needs at least 256 MiB free under Windows' budget.
        assert!(!fill_first_has_room(None));
        assert!(!fill_first_has_room(Some(FILL_FIRST_ROOM - 1)));
        assert!(fill_first_has_room(Some(FILL_FIRST_ROOM)));
        // Off: always allows freeing and retiring.
        assert!(round_may_free(0, LOW, false, true, false));
        assert!(retire_may_go(0, LOW, 16, false, true, false));
        // On: pc-memory refills before freeing `gone`, except when the card is short (<256 MiB) or refused memory (`in_doubt`).
        assert!(!round_may_free(LOW - 1, LOW, false, true, true));
        assert!(round_may_free(LOW, LOW, false, true, true));
        assert!(round_may_free(0, LOW, false, false, true));
        assert!(round_may_free(0, LOW, true, true, true));
        // On: end-of-frame retirement never drops free tiles below `low` (e.g. `LOW_TIGHT = 256` with 1 MiB = 16 tiles), except under <256 MiB or `in_doubt`.
        assert!(!retire_may_go(LOW_TIGHT, LOW_TIGHT, 16, false, true, true));
        assert!(!retire_may_go(LOW_TIGHT + 15, LOW_TIGHT, 16, false, true, true));
        assert!(retire_may_go(LOW_TIGHT + 16, LOW_TIGHT, 16, false, true, true));
        assert!(retire_may_go(0, LOW_TIGHT, 16, false, false, true));
        assert!(retire_may_go(0, LOW_TIGHT, 16, true, true, true));
        let prev = FILL_FIRST_ON.replace(true);
        assert!(fill_first());
        FILL_FIRST_ON.set(prev);
    }

    thread_local! {
        pub(super) static TIGHT_HEAPS_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn tight_heaps_is_off_by_default_and_reduces_empty_retention_and_headroom() {
        if std::env::var_os("XIAOHU_NATIVE_SPACE_TIGHT_HEAPS").is_none() {
            assert!(!tight_heaps());
        }
        assert_eq!(excess_tight(20, HEAP, 0), 4);
        assert_eq!(excess_tight(20, HEAP, 16 << 20), 16);
        assert_eq!(excess_tight(4, HEAP, 500 << 20), 0);
        let prev = TIGHT_HEAPS_ON.replace(true);
        let tight_low = low();
        TIGHT_HEAPS_ON.set(prev);
        assert_eq!(tight_low, LOW_TIGHT);
    }

    #[test]
    fn take_contiguous_picks_best_fit_within_one_heap() {
        // Heap 0: tiles 0..1 (len 2) and 4..8 (len 5); Heap 1: tiles 0..3 (len 3); Heap 2: tiles 0..15 (len 16).
        let mut free: BTreeSet<(u32, u32)> = [(0, 0), (0, 1), (0, 4), (0, 5), (0, 6), (0, 7), (0, 8), (1, 0), (1, 1), (1, 2)]
            .into_iter()
            .chain((0..16).map(|t| (2, t)))
            .collect();
        // Request 3 tiles: picks heap 1 (exact len 3) instead of splitting heap 0 (len 5) or heap 2 (len 16).
        assert_eq!(take_contiguous_from(&mut free, 3), Some((1, 0)));
        assert!(!free.contains(&(1, 0)) && !free.contains(&(1, 1)) && !free.contains(&(1, 2)));
        // Request 4 tiles: picks heap 0 (len 5) rather than fresh heap 2 (len 16), leaving (0, 8).
        assert_eq!(take_contiguous_from(&mut free, 4), Some((0, 4)));
        assert!(free.contains(&(0, 8)) && !free.contains(&(0, 7)));
        // Request 3 tiles across non-contiguous heap 0 holes (0..2 and 8): cannot cross gap, takes from heap 2.
        assert_eq!(take_contiguous_from(&mut free, 3), Some((2, 0)));
        // Request 14 tiles: only 13 left on heap 2 -> None, leaves `free` untouched.
        let before = free.clone();
        assert_eq!(take_contiguous_from(&mut free, 14), None);
        assert_eq!(free, before);
        // Request 0 tiles -> None.
        assert_eq!(take_contiguous_from(&mut free, 0), None);
    }

    #[test]
    fn contiguous_tiles_keeps_multi_granule_buffer_in_one_piece_and_writes_identically() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let s = Space::new(&gpu.device).expect("space");
        if s.copies {
            return;
        }
        // Fragment the first heap by allocating 1-granule buffers and freeing every other one.
        let base = 0x2000_0000u64;
        for i in 0..8u64 {
            s.back(base + i * GRANULE, GRANULE).expect("back");
        }
        // With CONTIGUOUS_TILES ON, a fresh 4-granule buffer lands in one contiguous piece.
        crate::engine::parts::TEST_CONTIGUOUS_TILES.set(Some(true));
        let addr_on = base + 16 * GRANULE;
        let len = 4 * GRANULE;
        s.back(addr_on, len).expect("contiguous back");
        assert!(s.one_piece(addr_on, len).is_some(), "4-granule buffer should lie in one piece");
        let src: Vec<u8> = (0..len as usize).map(|i| (i.wrapping_mul(31) ^ (i >> 8)) as u8).collect();
        // SAFETY: `src` has `len` bytes.
        unsafe { s.write(addr_on, src.as_ptr(), len) }.expect("coalesced write");
        let stamp_on = s.stamp(addr_on, len);

        // Compare bit-for-bit with CONTIGUOUS_TILES OFF.
        crate::engine::parts::TEST_CONTIGUOUS_TILES.set(Some(false));
        let addr_off = base + 24 * GRANULE;
        s.back(addr_off, len).expect("plain back");
        // SAFETY: `src` has `len` bytes.
        unsafe { s.write(addr_off, src.as_ptr(), len) }.expect("plain write");
        let stamp_off = s.stamp(addr_off, len);
        crate::engine::parts::TEST_CONTIGUOUS_TILES.set(None);

        let (mut got_on, mut got_off) = (vec![0u8; len as usize], vec![0u8; len as usize]);
        // SAFETY: buffers match `len`.
        unsafe {
            assert!(s.read(addr_on, got_on.as_mut_ptr(), len));
            assert!(s.read(addr_off, got_off.as_mut_ptr(), len));
        }
        assert_eq!(got_on, src);
        assert_eq!(got_off, src);
        assert_eq!(stamp_on, stamp_off, "written stamps must match bit-for-bit");
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }
}

/// Picks the tightest-fitting contiguous run of at least `count` tiles in a single heap from `free` (sorted by `(heap, tile)`),
/// removes those `count` tiles, and returns `(heap, first_tile)`.
fn take_contiguous_from(free: &mut BTreeSet<(u32, u32)>, count: usize) -> Option<(u32, u32)> {
    if count == 0 {
        return None;
    }
    if count == 1 {
        return free.pop_first();
    }
    let mut best: Option<(usize, u32, u32)> = None;
    let mut run: Option<(u32, u32, usize)> = None;
    let mut finish = |r: Option<(u32, u32, usize)>| -> bool {
        if let Some((heap, start, len)) = r
            && len >= count
            && best.is_none_or(|(best_len, ..)| len < best_len)
        {
            best = Some((len, heap, start));
            return len == count;
        }
        false
    };
    for &(heap, tile) in free.iter() {
        match run {
            Some((h, start, len)) if h == heap && start + len as u32 == tile => {
                run = Some((h, start, len + 1));
            }
            other => {
                if finish(other) {
                    run = None;
                    break;
                }
                run = Some((heap, tile, 1));
            }
        }
    }
    finish(run);
    let (_, heap, start) = best?;
    for k in 0..count as u32 {
        free.remove(&(heap, start + k));
    }
    Some((heap, start))
}

/// Whether a newly allocated lasting copy heap is explicitly zeroed before `Cached` tracks diffs (`XIAOHU_NATIVE_SPACE_ZERO_COPY=0` reverts).
fn zero_copy_heap_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("XIAOHU_NATIVE_SPACE_ZERO_COPY").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")))
}

/// Zeroes `bytes` at `ptr` and orders the write-combined stores with `_mm_sfence`.
///
/// # Safety
/// `ptr` must be valid for writes of `bytes` bytes with exclusive access.
unsafe fn zero_copy_heap(ptr: usize, bytes: usize) {
    // SAFETY: caller's contract.
    unsafe {
        std::ptr::write_bytes(ptr as *mut u8, 0, bytes);
        std::arch::x86_64::_mm_sfence();
    }
}
