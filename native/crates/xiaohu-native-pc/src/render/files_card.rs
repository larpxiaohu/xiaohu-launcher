//! The card's side of the files' textures (`docs/PC_RENDER.md`, "The files' textures"): memory for them, the textures ([`Tex`]), room in which the
//! processor lays their rows out ([`Card::lay`]), and the queue that copies those ([`Worker`]).
//!
//! Nobody writes to such a texture once it can be seen. So it lies in the layout COMMON for good: the copying queue writes it there and every
//! program reads it there, without a barrier. Its memory is a stretch of a heap, in steps of 4 KiB for small textures and of 64 KiB for all
//! others. A stretch is looked for from the first heap on, so that the last ones run empty and can go. When much of the heaps is free and none is
//! empty, the textures of the emptiest move into the others ([`Card::choose`]): a texture is the same one wherever it lies ([`Tex`], [`Made`]).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::mem::ManuallyDrop;
use std::sync::atomic::{
    self, AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release, SeqCst},
};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use xiaohu_native_formats::texture::Layout;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory4};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::core::Interface;

use super::decode::{self, family, members, pc_format, typeless};
use super::files::Name;
use super::files_heat as heat;
use super::files_tiles::{self as tiles, Key, Read, Rows};
use super::guard;
use super::leave;
use super::limit;
use super::orderly::Lists;
use super::promise;
use super::slow::{self, On};
use super::space::buffer_desc;
use crate::d3d::err;
use crate::engine::parts;
use crate::system::ram;

/// Steps in which memory is dealt out: to textures whose finest level is small, and to all others.
const STEP: [u64; 2] = [4 << 10, 64 << 10];
/// So long, and no more bytes than so, wait for the next texture like them ([`Spare`]).
const SPARE_STAYS: Duration = Duration::from_millis(500);
const SPARE_BYTES: u64 = 24 << 20;
/// Bytes of a heap for either. (A larger texture gets one of its own size.)
const HEAP: [u64; 2] = [4 << 20, 32 << 20];
/// A heap with nothing in it stays so long.
const KEPT: Duration = Duration::from_secs(5);
/// Textures that move at a time, and their bytes; the same when the card is short of memory. (The next go as soon as the card is through with those.
/// What the engine stands still for waits behind them: 256 with 48 MiB at a time were ten milliseconds of it.)
const MOVES: [(usize, u64); 2] = [(48, 8 << 20), (96, 16 << 20)];
/// A heap that is not empty after so long is used again, and left alone for a while.
const STUBBORN: Duration = Duration::from_secs(3);
const REST: Duration = Duration::from_secs(20);
/// So many of the emptiest heaps are looked at for one that can become empty.
const TRIES: usize = 4;
/// Windows moved so much out of the card, and there is so much room for so long: the textures are laid into new heaps ([`Card::fetch_back`]). What that
/// came to is looked at so long after it.
const OUTSIDE: u64 = 192 << 20;
/// The same where [`super::line`] knows from where on Windows does so.
const OUTSIDE_LINE: u64 = 96 << 20;
const ROOM: u64 = 384 << 20;
const STEADY: Duration = Duration::from_secs(10);
/// Where they move seldom ([`Card::fetch_back_seldom`]), not again sooner than that after they began to. (Without it a player's session of 47 minutes had eight times.)
const APART: Duration = Duration::from_secs(300);
/// The card is short of memory when Windows lets us have less than so much more.
const SHORT: u64 = 768 << 20;
/// Textures beside the card come back when there is room for them and so much more.
const COMFORT: i64 = 512 << 20;
/// Rows are laid out in buffers of so many bytes, of which there are so many while the card is busy with some.
const CHUNK: u64 = 16 << 20;
const CHUNKS: usize = 16;
/// The same on a PC with little memory of its own.
const CHUNKS_CAREFUL: usize = 8;
/// Buffers for rows that nobody has used for a while go, but for these.
const CHUNKS_KEPT: usize = 2;
/// With [`gently`] all of them stay where the PC has so much memory left. Each new one is 4,096 pages nobody has touched yet, and a drive into another part of
/// the city wants fourteen at once: in a player's log (28 Dec 2026, RTX 5070) frames of 50 to 66 ms lie where that happened, 224 MiB in one of them.
const PLENTY: u64 = 6 << 30;
/// And ordinary memory goes back to Windows by so much at a time ([`TIDY`]): in the same log a frame of 87 ms with nothing of ours in it lies where a gigabyte
/// went at once.
const AT_A_TIME: u64 = 32 << 20;

/// Whether the ordinary memory of the files' textures comes and goes gently (`XIAOHU_NATIVE_PC_SOFT_MEMORY=1`; off by itself until a run has shown what
/// comes of it).
fn gently() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::default_on("XIAOHU_NATIVE_PC_SOFT_MEMORY"))
}

/// How many buffers for rows stay. `left`: what the PC has of its memory for others.
fn chunks_kept(gently: bool, careful: bool, left: u64) -> usize {
    if gently && !careful && left >= PLENTY { CHUNKS } else { CHUNKS_KEPT }
}

/// The first of what is to go, for `most` bytes (one at least, if there is any).
fn first_of<T>(going: &mut VecDeque<(u64, T)>, most: u64) -> Vec<T> {
    let (mut some, mut bytes) = (Vec::new(), 0u64);
    while bytes < most
        && let Some((its, one)) = going.pop_front()
    {
        bytes = bytes.saturating_add(its);
        some.push(one);
    }
    some
}

/// Ordinary memory nobody has any more.
#[allow(dead_code)]
enum Goes {
    Heap(Heap),
    Chunk(Arc<Chunk>),
}
/// Bytes of one buffer of rows kept for the RAM-VRAM cache (GPU-visible system memory).
const SNAPSHOT_CHUNK: u64 = 16 << 20;
/// Why a snapshot could not be made room for: the limit is reached, not the card or the PC.
pub(super) const SNAPSHOT_FULL: &str = "snapshot budget exhausted";
/// Bytes of rows the card gets in one go, and textures.
const AT_ONCE: u64 = 16 << 20;
const MANY: usize = 256;
/// Textures while somebody plays. Each is made while its list is written, 25 to 30 microseconds of it: 256 small ones are 6 to 8 ms, in which nothing of them
/// is on its way, and what somebody stands still for comes behind them.
const MANY_IN_PLAY: usize = 64;
/// So many lists are on their way at most; what comes meanwhile goes into the next one together. (Some drivers are through with no more than about 200
/// lists a second, however little is in them: with one for each texture thousands wait there, and textures come many seconds late.)
const FLYING: usize = 3;
/// Where the card wants a level's rows to begin.
const PLACEMENT: u64 = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64;
const PITCH: u32 = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
/// How long the worker sleeps when there is nothing to do, and how often it tidies up.
const NAP: Duration = Duration::from_millis(100);
const TIDY: Duration = Duration::from_millis(250);
/// How much the heaps count is looked at in so many parts, one at each of these times.
const PARTS: usize = 4;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How many textures a list fills now: more of them until the world is there, for thousands come then. (`XIAOHU_NATIVE_PC_SHORT_TEXTURE_LISTS=0`: always.)
fn many() -> usize {
    static SHORT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let short = *SHORT.get_or_init(|| ram::on("XIAOHU_NATIVE_PC_SHORT_TEXTURE_LISTS"));
    // (One test has the world drawn for all others in the program, and some of these count their lists.)
    if short && !cfg!(test) && super::frames::world_drawn() { MANY_IN_PLAY } else { MANY }
}

/// What nobody has of a heap (or of other things in a row), in stretches that do not touch.
#[derive(Clone, Default)]
pub(super) struct Stretches {
    free: BTreeMap<u64, u64>,
    /// The same by their length, and where they begin: there can be thousands.
    by_length: BTreeSet<(u64, u64)>,
}

impl Stretches {
    pub(super) fn of(bytes: u64) -> Stretches {
        Stretches::between(0, bytes)
    }

    pub(super) fn between(at: u64, bytes: u64) -> Stretches {
        Stretches { free: BTreeMap::from([(at, bytes)]), by_length: BTreeSet::from([(bytes, at)]) }
    }

    /// The shortest one that is long enough, or its beginning.
    pub(super) fn take(&mut self, bytes: u64) -> Option<u64> {
        let &(len, at) = self.by_length.range((bytes, 0)..).next()?;
        self.without(at);
        if len > bytes {
            self.with(at + bytes, len - bytes);
        }
        Some(at)
    }

    pub(super) fn give(&mut self, at: u64, bytes: u64) {
        let (mut at, mut len) = (at, bytes);
        if let Some((&before, &its)) = self.free.range(..at).next_back()
            && before + its == at
        {
            self.without(before);
            (at, len) = (before, its + len);
        }
        if let Some(its) = self.without(at + len) {
            len += its;
        }
        self.with(at, len);
    }

    /// All of them together.
    pub(super) fn left(&self) -> u64 {
        self.free.values().sum()
    }

    fn with(&mut self, at: u64, len: u64) {
        self.free.insert(at, len);
        self.by_length.insert((len, at));
    }

    fn without(&mut self, at: u64) -> Option<u64> {
        let len = self.free.remove(&at)?;
        self.by_length.remove(&(len, at));
        Some(len)
    }

    fn longest(&self) -> u64 {
        self.by_length.last().map_or(0, |&(len, _)| len)
    }

    #[cfg(test)]
    pub(super) fn all(&self) -> Vec<(u64, u64)> {
        self.free.iter().map(|(&at, &len)| (at, len)).collect()
    }

    /// The shortest free stretch with room for `bytes` at an offset that is a multiple of `align`.
    fn take_aligned(&mut self, bytes: u64, align: u64) -> Option<u64> {
        let (len, at) = *self.by_length.range((bytes, 0)..).find(|&(len, at)| {
            let start = at.next_multiple_of(align);
            start.checked_add(bytes).is_some_and(|end| end <= at + len) && *len >= bytes
        })?;
        let start = at.next_multiple_of(align);
        self.without(at);
        if start > at {
            self.with(at, start - at);
        }
        let end = start + bytes;
        if end < at + len {
            self.with(end, at + len - end);
        }
        Some(start)
    }
}

/// Whether a heap of `heap` bytes is to become empty for want of room: one on the card (`Some(false)`), or one beside it, for there is room again
/// (`Some(true)`). `left`: see [`Card::left`].
fn turns(wanted: bool, left: i64, comfort: i64, heap: u64) -> Option<bool> {
    if left == i64::MAX {
        None
    } else if left >= comfort + heap as i64 {
        Some(true)
    } else {
        (wanted && left < 0).then_some(false)
    }
}

/// How much a heap of the files' textures counts when the card is short of memory (`XIAOHU_NATIVE_TEXTURES_RANK=0`: all alike). Without a rank
/// Windows takes those in view as readily as those nobody has shown for minutes, and a card that reads what it draws with over the bus is half as fast (a player's
/// log, 28 Dec 2026: 16 GB, 3.7 GB of them kept for nobody). Whole heaps go, and in most lie some of both kinds. So it goes by how much of what is `used` in a
/// heap is `shown`: nothing, and it is the first to go (`MINIMUM`); anything in view, and it never ranks below `NORMAL` (what other programs have), in three
/// coarse steps up to `NORMAL + 2`. On a card with room nothing is ranked at all.
fn rank(shown: u64, used: u64) -> D3D12_RESIDENCY_PRIORITY {
    match shown {
        0 => D3D12_RESIDENCY_PRIORITY_MINIMUM,
        shown if shown < used / 2 => D3D12_RESIDENCY_PRIORITY_NORMAL,
        shown if shown < used => D3D12_RESIDENCY_PRIORITY(D3D12_RESIDENCY_PRIORITY_NORMAL.0 + 1),
        _ => D3D12_RESIDENCY_PRIORITY(D3D12_RESIDENCY_PRIORITY_NORMAL.0 + 2),
    }
}

fn has_ranks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| ram::on("XIAOHU_NATIVE_TEXTURES_RANK"))
}

/// `XIAOHU_NATIVE_VOLUMES_STAY=1`: a heap with a volume in view counts as the smallest pictures do, above all other textures of the files, whether the card is
/// short of memory or not. The march through clouds and fog may read them at each step of each ray: a player's RTX 5070 in a plane went from 39 to 63 ms from
/// one frame to the next, and 27 of 70 ms were in those programs alone, while Windows had half a gigabyte of textures in view outside (29 Dec 2026; that it
/// was the volumes the log does not say). Off by itself until a run has shown it.
fn volumes_stay() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = has_ranks() && xiaohu_native_core::switch::on("XIAOHU_NATIVE_VOLUMES_STAY");
        if on {
            tracing::info!("PC renderer: the files' volumes count as pictures do when Windows takes memory (XIAOHU_NATIVE_VOLUMES_STAY=1)");
        }
        on
    })
}

/// Heaps of so many bytes count so at the most: what is put first at the cost of all others has to stay little.
const FIRM_MOST: u64 = 256 << 20;

/// [`rank`], and what goes before it: `firm`, a heap that is to stay ([`volumes_stay`]); `short`: the card is short of memory (else all others are alike).
fn rank_with(firm: bool, short: bool, shown: u64, used: u64) -> D3D12_RESIDENCY_PRIORITY {
    match (firm && shown > 0, short) {
        (true, _) => super::card::as_a_picture(0),
        (false, true) => rank(shown, used),
        (false, false) => D3D12_RESIDENCY_PRIORITY_NORMAL,
    }
}

/// Whether a heap may count so: `firm` bytes do already, `is`: this one is among them.
fn firm_fits(firm: u64, bytes: u64, is: bool) -> bool {
    is || firm + bytes <= FIRM_MOST
}

/// Heaps of textures nobody shows get the lowest rank already where less than [`early_rank_floor`] is free, so that Windows takes those first when it takes
/// something. Nothing is given back for it, and no picture changes. Only with `XIAOHU_NATIVE_EARLY_TEXTURE_RANK=1`: on a full card it was no help (one run each: 25 frames a
/// second with it and 28 without). By itself they get it once the card is short.
fn early_rank_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_EARLY_TEXTURE_RANK");
        if on {
            tracing::info!("PC renderer: textures nobody shows get the lowest rank before the card is short (XIAOHU_NATIVE_EARLY_TEXTURE_RANK=1)");
        }
        on
    })
}

/// Free-memory floor below which cold texture heaps are ranked `MINIMUM`: a sixth of the budget (at least 1 GiB, at most a quarter).
fn early_rank_floor(room: u64) -> u64 {
    (room / 6).max(1024 << 20).min(room / 4)
}

struct Heap {
    heap: ID3D12Heap,
    /// [`rank`], as Windows was told last.
    counts: D3D12_RESIDENCY_PRIORITY,
    /// About how much the card reads of what is in it ([`heat::reads`]), and which third it belongs to ([`heat::step`]; -1: not looked at yet).
    reads: AtomicU64,
    step: AtomicI32,
    bytes: u64,
    used: u64,
    stretches: Stretches,
    /// What lies in it, by where it begins: its allocated bytes and the texture.
    of: BTreeMap<u64, (u64, Weak<Tex>)>,
    /// Nobody has anything of it since then.
    empty: Option<Instant>,
    /// It is to become empty, since then: nothing new goes into it.
    closing: Option<Instant>,
    /// That came to nothing, then.
    rests: Option<Instant>,
    /// The others had no room for what is in it then. (That holds it back only from moving together with others, not from moving away.)
    no_room: Option<Instant>,
    /// It is ordinary memory, which the card reads over the bus ([`limit`]).
    beside: bool,
    born: Instant,
}

/// How far the textures are with new heaps for those Windows moved out ([`Card::fetch_back`]).
#[derive(Clone, Copy, Default)]
enum Back {
    /// Nothing to do, or not since when there is.
    #[default]
    No,
    Wanted(Instant),
    /// Heaps from before are to become empty. So much was outside.
    Moving(Instant, u64),
    /// All did, then.
    Over(Instant, u64),
}

impl Heap {
    /// It is to become empty from now on: what is in it, the largest first (the small ones fit into what those leave).
    fn close(&mut self) -> Vec<Weak<Tex>> {
        self.closing = Some(Instant::now());
        let mut all: Vec<_> = self.of.values().collect();
        all.sort_by_key(|&&(bytes, _)| std::cmp::Reverse(bytes));
        all.into_iter().map(|(_, tex)| tex.clone()).collect()
    }

    /// It is not to become empty any more, and is left alone for a while.
    fn reopen(&mut self) {
        (self.closing, self.rests) = (None, Some(Instant::now()));
    }

    /// Its third, if it was looked at ([`heat::step`]).
    fn third(&self) -> Option<i32> {
        Some(self.step.load(Relaxed)).filter(|&s| s >= 0)
    }

    /// New textures may go into it, and it is on the card.
    fn open(&self) -> bool {
        self.closing.is_none() && !self.beside
    }

    /// Whether it goes, if nobody has anything of it. `spare`: one of this kind may still stay for what comes next. (On a full card a heap that became
    /// empty went at once, a quarter of a second later the next texture needed one again, and Windows had to put something away for that.)
    fn goes(&mut self, short: bool, spare: &mut bool) -> bool {
        let Some(empty) = self.empty else { return false };
        if empty.elapsed() >= KEPT {
            return true;
        }
        if !short {
            return self.closing.is_some();
        }
        if self.beside || !std::mem::take(spare) {
            return true;
        }
        self.closing = None;
        false
    }
}

/// Whether the other heaps have a stretch for each texture of heap `n`, dealt out as [`Card::take`] does. That much is free in all of them together says
/// little: a texture of 5 MiB does not go into holes of one. It went into a heap made for it then, which was the emptiest from there on, and the next to
/// become empty: in the log of a PC with 8 GB four heaps a second, for as long as it was played on.
fn finds_room(heaps: &[Option<Heap>], n: usize) -> bool {
    let Some(Some(from)) = heaps.get(n) else { return false };
    let mut all: Vec<u64> = from.of.values().map(|&(bytes, _)| bytes).collect();
    all.sort_unstable_by(|a, b| b.cmp(a));
    // (What is free is only copied where something would go. Into an empty one nothing goes to make another empty.)
    let mut others: Vec<(&Stretches, Option<Stretches>)> =
        heaps.iter().enumerate().filter(|&(o, _)| o != n).filter_map(|(_, h)| h.as_ref()).filter(|h| h.open() && h.used > 0).map(|h| (&h.stretches, None)).collect();
    all.into_iter().all(|bytes| {
        others.iter_mut().any(|(is, then)| {
            if then.as_ref().unwrap_or(is).longest() < bytes {
                return false;
            }
            then.get_or_insert_with(|| is.clone()).take(bytes).is_some()
        })
    })
}

/// Why a texture gets another place than it has.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Moves {
    /// So that there are fewer heaps: only into those that are there.
    Together,
    /// Its heap is in the wrong memory: into a new one where it has to be, no older than so if that is said.
    Away(Option<Instant>),
}

/// A stretch of a heap: of which kind and number, where, and how long.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    kind: usize,
    heap: usize,
    at: u64,
    bytes: u64,
}

/// Where a texture lies. Its memory goes back when the last who holds this lets go: whoever shows the resource, or has it in a list, does.
pub(super) struct Made {
    card: Arc<Card>,
    pub(super) resource: ID3D12Resource,
    place: Place,
    /// Another like it will be wanted soon: the title writes it itself ([`Tex::comes_again`]).
    like: Option<Like>,
}

/// All that tells the descriptions of two textures of ours apart: dimension, width, height, depth, levels, format. (The rest is the same for all, and
/// what else they may be read as goes by the format.)
type Like = (i32, u64, u32, u16, u16, i32);

/// A texture the title writes itself becomes a new one with every write ([`Tex::comes_again`]), hundreds a second, and each cost the driver an object
/// made and one destroyed. One that is over with waits here for the next like it, with its place in its heap, and is that one from then on.
///
/// It is over with when the last [`Made`] of it was let go: nobody shows it and no list names it, the same moment from which its memory went to the next
/// texture until now. So the card sees nothing new: bytes it is through with are written by the copying queue, in the layout they stay in. What it shows
/// until then is what a new object shows too, something older; and the title's textures are laid out whole.
struct Spare {
    like: Like,
    resource: ID3D12Resource,
    place: Place,
    since: Instant,
}

impl Drop for Made {
    fn drop(&mut self) {
        // (Letting go of many takes a while: the worker does, the resource first.)
        lock(&self.card.graves).push((self.resource.clone(), self.place, self.like));
    }
}

enum Stand {
    New,
    There(Arc<Made>),
    /// The card would not.
    Failed,
}

/// A texture of the files' on the card, with the levels from one on.
pub(super) struct Tex {
    me: Weak<Tex>,
    card: Arc<Card>,
    desc: D3D12_RESOURCE_DESC1,
    casts: Vec<DXGI_FORMAT>,
    /// Bytes of its finest level.
    finest: u64,
    /// The file's level that is its first one, the first of the file's that is filled, and how many it has.
    pub(super) base: u32,
    pub(super) held: u32,
    pub(super) levels: u32,
    made: Mutex<Stand>,
    /// Bytes of its memory since it has some: for those who have the files' books and may not wait for [`Self::made`], which is held while it is made.
    lies: AtomicU64,
    /// An upload into it failed: it must not be shown, copied into, or kept as a snapshot source.
    failed: AtomicBool,
    /// The copy queue has been told what to fill it with.
    filled: AtomicBool,
    /// The copy queue has finished filling it, so another handle can show it directly without a copy job.
    landed: AtomicBool,
    /// Nobody shows it: it is only kept for the next who wants it.
    kept: AtomicBool,
    /// The title writes it itself, and may do so again.
    again: AtomicBool,
    /// Handles that have shown it. (Some do not any more.)
    pub(super) by: Mutex<Vec<u64>>,
}

impl Tex {
    /// For the levels of `key` from `first` on. The card is asked for it when somebody needs it.
    pub(super) fn new(card: &Arc<Card>, key: &Key, layout: &Layout, first: u32) -> Arc<Tex> {
        let l = &layout.desc;
        let held = first.min(l.mips - 1);
        let top = |n: u32| (n >> held).max(1);
        // (Some cards want whole blocks in the first level.)
        let broken = l.block > 1 && (!top(l.width).is_multiple_of(l.block) || !top(l.height).is_multiple_of(l.block));
        let base = if broken && !card.broken_blocks { 0 } else { held };
        let format = pc_format(key[8]);
        let casts = if typeless(format) { Vec::new() } else { members(format).filter(|&m| m != format).map(|m| DXGI_FORMAT(m as i32)).collect() };
        let depth = if tiles::volume(layout) { (l.depth >> base).max(1) } else { l.depth.max(1) };
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION(key[0] as i32),
            Width: u64::from((l.width >> base).max(1)),
            Height: (l.height >> base).max(1),
            DepthOrArraySize: depth as u16,
            MipLevels: (l.mips - base) as u16,
            Format: DXGI_FORMAT(format as i32),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let finest = Rows::of(layout, base, 1).bytes();
        Arc::new_cyclic(|me| Tex {
            me: me.clone(),
            card: card.clone(),
            desc,
            casts,
            finest,
            base,
            held,
            levels: l.mips - base,
            made: Mutex::new(Stand::New),
            lies: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            filled: AtomicBool::new(false),
            landed: AtomicBool::new(false),
            kept: AtomicBool::new(false),
            again: AtomicBool::new(false),
            by: Mutex::default(),
        })
    }

    /// The title writes it itself: another like it is wanted with the next write. (Said before the card is asked for it.)
    pub(super) fn comes_again(&self) {
        self.again.store(true, Relaxed);
    }

    fn like(&self) -> Like {
        let d = &self.desc;
        (d.Dimension.0, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0)
    }

    pub(super) fn failed(&self) -> bool {
        self.failed.load(Acquire)
    }

    pub(super) fn mark_failed(&self) {
        self.failed.store(true, Release);
    }

    pub(super) fn is_filled(&self) -> bool {
        self.filled.load(Relaxed)
    }

    pub(super) fn mark_filled(&self) {
        self.filled.store(true, Relaxed);
    }

    pub(super) fn is_landed(&self) -> bool {
        self.landed.load(Acquire)
    }

    pub(super) fn mark_landed(&self) {
        self.landed.store(true, Release);
    }

    /// What the census counts of it, for one that `how` has ([`super::files_census`]): the longer side and the bytes of the first level it holds.
    pub(super) fn census(&self, how: super::files_census::How) -> super::files_census::Seen {
        let down = self.held.saturating_sub(self.base);
        let side = (self.desc.Width.max(u64::from(self.desc.Height)) >> down.min(31)).max(1) as u32;
        let first = self.finest >> (2 * down).min(62);
        super::files_census::Seen { how, side, first, bytes: self.bytes(), left_out: self.held, format: self.desc.Format.0 as u32 }
    }

    /// See [`heat::cold`]. (A volume is read at each step of each ray through it.)
    fn cold(&self) -> u32 {
        if self.kept.load(Relaxed) {
            heat::NOBODYS
        } else if self.desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
            0
        } else {
            heat::cold(self.held, self.finest)
        }
    }

    /// Nobody shows it from now on, or somebody does. (Its heap counts by that: [`Card::ranks`]; one at `MINIMUM` comes back to `NORMAL` at once.)
    /// Returns `true` when the worker needs waking to promote its heap from `MINIMUM` ([`Card::promotes`]).
    pub(super) fn is_kept(&self, is: bool) -> bool {
        let was = self.kept.swap(is, Relaxed);
        if was && !is && self.card.ranked_any.load(Relaxed) {
            if super::files::books_apart() {
                // (Whoever says so has the books. The worker is woken for its job in a moment.)
                let mut seen = lock(&self.card.seen_again);
                seen.push(self.me.clone());
                self.card.seen_again_pending.store(true, Release);
                return true;
            }
            let place = if let Stand::There(m) = &*lock(&self.made) { Some(m.place) } else { None };
            if let Some(place) = place {
                self.card.promote_if_minimum(place);
            }
        }
        false
    }

    /// Where it lies now; it is made if it was not. `None`: the card would not, or an upload into it failed.
    pub(super) fn there(&self) -> Option<Arc<Made>> {
        if self.failed() {
            return None;
        }
        let mut made = lock(&self.made);
        if self.failed() {
            return None;
        }
        if let Stand::New = *made {
            *made = self.make(None).map_or(Stand::Failed, Stand::There);
        }
        if let Stand::There(m) = &*made { Some(m.clone()) } else { None }
    }

    /// Bytes of its memory (0 while it has none, or after its upload failed).
    pub(super) fn bytes(&self) -> u64 {
        if self.failed() {
            return 0;
        }
        if super::files::books_apart() {
            return self.lies.load(Relaxed);
        }
        if let Stand::There(m) = &*lock(&self.made) { m.place.bytes } else { 0 }
    }

    /// `moves`: it lies somewhere already. (Where it only moves together with others there may be no room for it, which is no failure.)
    fn make(&self, moves: Option<Moves>) -> Option<Arc<Made>> {
        let began = Instant::now();
        let made = self.placed(moves).map_err(|why| self.card.failed(&format!("a texture of a file's: {why}"))).ok().flatten();
        let c = &self.card.counts;
        c.making.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Making, began.elapsed());
        if let Some(m) = &made {
            // (Wherever it moves later it is as long.)
            self.lies.store(m.place.bytes, Relaxed);
            c.made.fetch_add(1, Relaxed);
            c.alive.fetch_add(1, Relaxed);
            c.alive_bytes.fetch_add(m.place.bytes, Relaxed);
        }
        made.map(Arc::new)
    }

    fn placed(&self, moves: Option<Moves>) -> Result<Option<Made>, String> {
        let device = &self.card.device;
        // (One that only moves has an object, and wants another place.)
        let like = self.again.load(Relaxed).then(|| self.like());
        if moves.is_none()
            && let Some(like) = like
            && let Some((resource, place)) = self.card.takes_over(like, &self.me)
        {
            return Ok(Some(Made { card: self.card.clone(), resource, place, like: Some(like) }));
        }
        let ask = |alignment: u64| {
            let desc = D3D12_RESOURCE_DESC1 { Alignment: alignment, ..self.desc };
            // SAFETY: a plain query.
            (unsafe { device.GetResourceAllocationInfo2(0, 1, &desc, None) }, desc)
        };
        let small = (self.finest <= STEP[1]).then(|| ask(STEP[0])).filter(|(i, _)| i.Alignment == STEP[0] && i.SizeInBytes < HEAP[0]);
        let kind = usize::from(small.is_none());
        let (info, desc) = small.unwrap_or_else(|| ask(0));
        if info.SizeInBytes == u64::MAX {
            return Err(format!("{:?}: no texture of a card's", self.desc));
        }
        // (Heaps nothing is in go first, if there is no memory for another.)
        let had = promise::again_in_words(|| self.card.take(kind, info.SizeInBytes, &self.me, moves), || Worker::tidy_since(&self.card, Duration::ZERO))?;
        let Some((heap, place)) = had else { return Ok(None) };
        let mut made: Option<ID3D12Resource> = None;
        let casts = (!self.casts.is_empty()).then_some(&self.casts[..]);
        // SAFETY: a stretch of a heap of ours that nobody else has; the description and the list live for the call.
        let created = unsafe { device.CreatePlacedResource2(&heap, place.at, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, casts, &mut made) };
        match (created, made) {
            (Ok(()), Some(resource)) => Ok(Some(Made { card: self.card.clone(), resource, place, like })),
            (created, _) => {
                self.card.give(place);
                Err(format!("{:?}: {created:?}", self.desc))
            }
        }
    }

    /// The number the card has for a level (the file's) of a slice.
    fn part(&self, level: u32, slice: u32) -> Option<u32> {
        let own = level.checked_sub(self.base).filter(|&l| l < self.levels)?;
        let slices = if self.desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(self.desc.DepthOrArraySize) };
        (slice < slices).then_some(own + slice * self.levels)
    }

    /// A view's words (`None`: of all there is) with the levels as this texture has them. `None`: the card has no such view of it.
    pub(super) fn view(&self, words: Option<&[u32; 10]>) -> Option<[u32; 10]> {
        let (dimension, depth) = (self.desc.Dimension, u32::from(self.desc.DepthOrArraySize));
        let volume = dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let own = self.desc.Format.0 as u32;
        let mut w = words.copied().unwrap_or_else(|| {
            let mut w = [0u32; 10];
            (w[2], w[5]) = (D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, u32::MAX);
            w[1] = match dimension {
                D3D12_RESOURCE_DIMENSION_TEXTURE1D => 2,
                D3D12_RESOURCE_DIMENSION_TEXTURE3D => 8,
                _ => 4,
            };
            if depth > 1 && !volume {
                (w[1], w[7]) = (w[1] + 1, depth);
            }
            w
        });
        // (A view with other dimensions than the texture's takes the card down.)
        let clamp = match (dimension, w[1]) {
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 2) | (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 8) => 6,
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 3) => 8,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 4) => 7,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 5) => 9,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 9) if depth >= 6 => 6,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 10) if depth >= 6 => 8,
            _ => return None,
        };
        let asked = match pc_format(w[0]) {
            0 => own,
            f => f,
        };
        w[0] = (!typeless(asked) && family(asked) == family(own)).then_some(asked)?;
        let (first, count) = (w[4], w[5]);
        let begin = first.max(self.held).saturating_sub(self.base).min(self.levels - 1);
        if count != u32::MAX {
            w[5] = first.saturating_add(count).saturating_sub(self.base).saturating_sub(begin).clamp(1, self.levels - begin);
        }
        w[4] = begin;
        w[clamp] = (f32::from_bits(w[clamp]) - self.base as f32).max(0.0).to_bits();
        decode::part(&w, false, self.levels, depth, volume)?;
        Some(w)
    }
}

/// A buffer rows are laid out in: ordinary memory the card can read.
struct Chunk {
    resource: ID3D12Resource,
    cpu: usize,
    bytes: u64,
}

#[derive(Default)]
struct Room {
    /// (Whoever has rows in one holds it: one only this list holds is free.)
    all: Vec<Arc<Chunk>>,
    /// The one rows are laid out in just now, and how much of it is taken.
    now: Option<(Arc<Chunk>, u64)>,
    used: Option<Instant>,
}

/// Rows for some levels and slices of a texture, kept until the card has copied them.
pub(super) struct Upload {
    chunk: Arc<Chunk>,
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    bytes: u64,
    /// Snapshot ranges used by these parts: held until the fence is through, even if the cache drops the snapshot meanwhile.
    #[allow(dead_code)]
    blocks: Vec<Arc<SnapshotBlock>>,
}

/// One mapped GPU-visible chunk of rows kept for the RAM-VRAM cache; blocks are dealt out of these.
struct PoolChunk {
    chunk: Arc<Chunk>,
    free: Stretches,
    used: u64,
}

#[derive(Default)]
struct PoolState {
    chunks: BTreeMap<u64, PoolChunk>,
    bytes: u64,
    reserved: u64,
    limit: u64,
}

/// Persistent system-memory buffers the card can read directly, where texture snapshots live.
#[derive(Default)]
struct SnapshotPool {
    state: Mutex<PoolState>,
    next: AtomicU64,
}

/// A range of one snapshot chunk, owned by the snapshot that holds it.
pub(super) struct SnapshotBlock {
    pool: Arc<SnapshotPool>,
    chunk_id: u64,
    chunk: Arc<Chunk>,
    offset: u64,
    bytes: u64,
}

impl SnapshotBlock {
    fn chunk(&self) -> &Arc<Chunk> {
        &self.chunk
    }
    fn offset(&self) -> u64 {
        self.offset
    }
}

impl Drop for SnapshotBlock {
    fn drop(&mut self) {
        let mut state = lock(&self.pool.state);
        if let Some(c) = state.chunks.get_mut(&self.chunk_id) {
            c.free.give(self.offset, self.bytes);
            c.used = c.used.saturating_sub(self.bytes);
        }
    }
}

/// Detiled rows of one level of one slice, in a GPU-visible snapshot block.
#[derive(Clone)]
pub(super) struct HostPiece {
    pub(super) level: u32,
    pub(super) slice: u32,
    pub(super) block: Arc<SnapshotBlock>,
    /// Where the rows begin in the block.
    pub(super) at: u64,
    /// Bytes of the rows without padding.
    pub(super) bytes: u64,
    /// Bytes of the rows with pitch padding, as the copy queue moves them.
    pub(super) padded: u64,
    /// The same rows where the copy queue reads or writes them, with their place in the chunk.
    pub(super) footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

/// All rows of a whole texture kept in system memory the card reads directly.
pub(super) struct HostSnapshot {
    pub(super) pieces: Vec<HostPiece>,
    pub(super) bytes: u64,
}

impl HostSnapshot {
    fn check(layout: &Layout, first: u32, pieces: &[HostPiece]) -> Option<u64> {
        let mips = layout.desc.mips;
        let slices = tiles::slices(layout);
        let expected = mips.saturating_sub(first).saturating_mul(slices);
        if first >= mips || pieces.len() as u32 != expected {
            return None;
        }
        let mut seen = BTreeSet::new();
        let mut bytes = 0u64;
        for p in pieces {
            if p.level < first || p.level >= mips || p.slice >= slices || !seen.insert((p.level, p.slice)) {
                return None;
            }
            let r = Rows::of(layout, p.level, PITCH);
            let compact = u64::from(r.row) * u64::from(r.rows) * u64::from(r.depth);
            if p.bytes != compact || p.at > p.block.bytes || p.at.checked_add(r.bytes())? > p.block.bytes {
                return None;
            }
            bytes += compact;
        }
        (seen.len() as u32 == expected).then_some(bytes)
    }

    /// A snapshot of all pieces from level `first` on, or nothing if any piece is missing, repeated or out of its block.
    pub(super) fn new(layout: &Layout, first: u32, pieces: Vec<HostPiece>) -> Option<HostSnapshot> {
        let bytes = Self::check(layout, first, &pieces)?;
        Some(HostSnapshot { pieces, bytes })
    }

    pub(super) fn fits(&self, layout: &Layout, first: u32) -> bool {
        Self::check(layout, first, &self.pieces).is_some()
    }
}

/// A texture that left the card and whose rows are to be copied into its GPU-visible RAM snapshot.
pub(super) struct Capture {
    pub(super) name: Name,
    pub(super) key: Key,
    pub(super) tex: Arc<Tex>,
    pub(super) snap: HostSnapshot,
    pub(super) held_bytes: u64,
    /// Coarse seconds when the texture left VRAM: its TTL starts then, not when the copy ends.
    pub(super) tick: u64,
}

/// The finished copy, or why the snapshot could not be kept.
pub(super) struct Captured {
    pub(super) name: Name,
    pub(super) key: Key,
    pub(super) snap: Option<HostSnapshot>,
    pub(super) why: Option<String>,
    pub(super) held_bytes: u64,
    pub(super) tick: u64,
}

/// A texture to be filled, for a handle that shows it when it is.
pub(super) struct Job {
    pub(super) handle: u64,
    pub(super) into: Arc<Tex>,
    pub(super) uploads: Vec<Upload>,
    /// Levels it has in common with an older one: that, and the parts (its, ours).
    pub(super) kept: Option<(Arc<Tex>, Vec<(u32, u32)>)>,
    /// When its first bytes were there.
    pub(super) since: Instant,
}

/// Textures that are to be filled: those somebody stands still for ([`Card::first`]), and the rest, behind them.
#[derive(Default)]
struct Jobs {
    first: VecDeque<Job>,
    rest: VecDeque<Job>,
}

impl Jobs {
    fn none(&self) -> bool {
        self.first.is_empty() && self.rest.is_empty()
    }
}

struct Event(HANDLE);
// SAFETY: an event's handle, which any thread may use.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Result<Event, String> {
        // SAFETY: a plain creation.
        unsafe { CreateEventW(None, false, false, None) }.map(Event).map_err(err("an event"))
    }
}

#[derive(Default)]
pub(super) struct Counts {
    made: AtomicU64,
    /// Of those: took over a [`Spare`].
    again: AtomicU64,
    /// Microseconds.
    making: AtomicU64,
    failed: AtomicU32,
    alive: AtomicU64,
    alive_bytes: AtomicU64,
    lists: AtomicU64,
    uploaded: AtomicU64,
    parts: AtomicU64,
    parts_kept: AtomicU64,
    /// Times somebody had to wait for room to lay rows out in.
    waits: AtomicU64,
    read_back: AtomicU64,
    /// Textures that moved, their bytes, and heaps that were to become empty: did, did not.
    moved: AtomicU64,
    moved_bytes: AtomicU64,
    emptied: AtomicU64,
    stubborn: AtomicU64,
    /// Times a heap was told to count otherwise ([`rank`]).
    ranked: AtomicU64,
    /// Heaps that were not to become empty, because the others have no stretch for something in them.
    no_room: AtomicU64,
    /// Heaps made, how long that took in all, and the longest (microseconds): on a full card Windows puts something away for each.
    heaps: AtomicU64,
    heaps_took: AtomicU64,
    heaps_most: AtomicU64,
}

/// See the module.
pub(super) struct Card {
    device: ID3D12Device10,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// The fence's last value. (Held while a list is sent: the values go up in the lists' order.)
    sent: Mutex<u64>,
    /// Textures in blocks may begin with a level that ends within one.
    broken_blocks: bool,
    heaps: Mutex<[Vec<Option<Heap>>; 2]>,
    /// Serializes `CreateHeap` misses when `heap_mend()` releases `heaps` across heap creation.
    grow: Mutex<()>,
    graves: Mutex<Vec<(ID3D12Resource, Place, Option<Like>)>>,
    /// Objects that wait for the next texture like them, the oldest first.
    spares: Mutex<Vec<Spare>>,
    /// Textures that were only kept and are wanted again: their heaps count as others do from now on ([`Self::promotes`]).
    seen_again: Mutex<Vec<Weak<Tex>>>,
    /// Whether `seen_again` is non-empty, checked lock-free by `found_direct` so a second handle cannot miss waking `pc-files`.
    seen_again_pending: AtomicBool,
    /// Ordinary memory on its way back to Windows, and how much each is.
    going: Mutex<VecDeque<(u64, Goes)>>,
    /// Textures that are to lie elsewhere.
    moves: Mutex<VecDeque<(Weak<Tex>, Moves)>>,
    /// Windows lets us have little more than we have.
    short: AtomicBool,
    /// Some heap currently has a residency priority other than `NORMAL` ([`Self::ranks`]).
    ranked_any: AtomicBool,
    /// Less than [`early_rank_floor`] is free ([`early_rank_on`]).
    rank_early: AtomicBool,
    /// Heaps in view count by how much the card reads of them ([`heat`]).
    by_heat: AtomicBool,
    /// Wine/vkd3d-proton: keep empty texture heaps allocated for stretch reuse and skip heap compaction moves.
    keep_heaps: AtomicBool,
    /// What Windows moved out comes back, and when.
    back: Mutex<(Back, super::unseen::Moves)>,
    /// What is left until textures go beside the card ([`limit::left`]), less what was made since that was looked at.
    left: AtomicI64,
    /// [`Self::given`].
    given: AtomicU64,
    /// The card was nearly full since the textures moved into new heaps the last time ([`Self::fetch_back_seldom`]).
    was_full: AtomicBool,
    /// When they began to, the last time.
    moved: Mutex<Option<Instant>>,
    room: Mutex<Room>,
    snapshots: Arc<SnapshotPool>,
    jobs: Mutex<Jobs>,
    captures: Mutex<VecDeque<Capture>>,
    /// How many stand still for a texture just now.
    waited: AtomicU32,
    /// Set when there is something to do; set when the card has come so far.
    woken: [Event; 2],
    adapter: Option<IDXGIAdapter3>,
    failures: Mutex<Vec<String>>,
    /// Free bytes wanted while generated pictures wait to come back (0: usual [`SHORT`]).
    want_free: AtomicU64,
    pub(super) counts: Counts,
}

impl Drop for Card {
    fn drop(&mut self) {
        let sent = *lock(&self.sent);
        if sent > 0 {
            // SAFETY: our fence; without an event the call returns when it has come so far.
            let _ = unsafe { self.fence.SetEventOnCompletion(sent, HANDLE::default()) };
        }
    }
}

impl Card {
    pub(super) fn new(device: &ID3D12Device) -> Result<Arc<Card>, String> {
        // SAFETY: plain creations and queries.
        unsafe {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc).map_err(err("the files' queue"))?;
            super::cadence::made(&queue, super::cadence::Of::Files);
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS8::default();
            let asked = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS8, (&raw mut o).cast(), size_of_val(&o) as u32);
            let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).and_then(|f| f.EnumAdapterByLuid(device.GetAdapterLuid())).ok();
            Ok(Arc::new(Card {
                queue,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("the files' fence"))?,
                sent: Mutex::new(0),
                broken_blocks: asked.is_ok() && o.UnalignedBlockTexturesSupported.as_bool(),
                heaps: Mutex::default(),
                grow: Mutex::default(),
                graves: Mutex::default(),
                spares: Mutex::default(),
                seen_again: Mutex::default(),
                seen_again_pending: AtomicBool::new(false),
                going: Mutex::default(),
                moves: Mutex::default(),
                short: AtomicBool::new(false),
                ranked_any: AtomicBool::new(false),
                rank_early: AtomicBool::new(false),
                by_heat: AtomicBool::new(heat::on()),
                keep_heaps: AtomicBool::new(crate::panels::on_wine()),
                back: Mutex::default(),
                left: AtomicI64::new(i64::MAX),
                given: AtomicU64::new(0),
                was_full: AtomicBool::new(false),
                moved: Mutex::default(),
                room: Mutex::default(),
                snapshots: Arc::new(SnapshotPool::default()),
                jobs: Mutex::default(),
                captures: Mutex::default(),
            waited: AtomicU32::new(0),
                woken: [Event::new()?, Event::new()?],
                adapter,
                failures: Mutex::default(),
                want_free: AtomicU64::new(0),
                counts: Counts::default(),
                device: device.cast().map_err(err("the device is no ID3D12Device10"))?,
            }))
        }
    }

    /// Keeps GPU resources of a failed, possibly submitted list alive while the device is still there; a gone device frees them.
    fn retain_if_live<T>(&self, items: Vec<T>) {
        // SAFETY: a plain device query.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_ok() {
            std::mem::forget(items);
        }
    }

    /// Counts what the card would not do, and says the first few.
    fn failed(&self, why: &str) {
        self.counts.failed.fetch_add(1, Relaxed);
        let mut all = lock(&self.failures);
        if all.len() < 12 && !all.iter().any(|w| w == why) {
            tracing::warn!(why, "PC renderer: a file's texture");
            all.push(why.to_owned());
        }
    }

    /// A stretch of a heap of this kind for a texture, and the heap. `moves`: it has another already. `None`: there is none for what only moves together
    /// with others.
    fn take(&self, kind: usize, bytes: u64, of: &Weak<Tex>, moves: Option<Moves>) -> Result<Option<(ID3D12Heap, Place)>, String> {
        let bytes = bytes.max(1).next_multiple_of(STEP[kind]);
        let size = HEAP[kind].max(bytes);
        let since = if let Some(Moves::Away(since)) = moves { since } else { None };
        let release_lock = super::files::heap_mend();
        // (While the heaps have ranks: to its like, if there is a place. Else to any, before another heap is made.)
        let cold = self.by_heat.load(Relaxed).then(|| of.upgrade().map_or(0, |t| t.cold()));
        let like = cold.filter(|_| self.ranked_any.load(Relaxed));
        // (Not for one that has to leave its heap: a card with nothing but hot ones would never be done.)
        let lent = cold.filter(|&c| moves.is_none() && heat::is_hot(c)).map_or(0, |_| leave::lent());
        let mut growing = None;
        let (held, full) = loop {
            let mut heaps = lock(&self.heaps);
            // (What is free on the card costs nothing more. What is beside it is for when no more is to be had there.)
            let full = since.is_none() && limit::beside() && self.left.load(Relaxed).saturating_add(lent) < size as i64;
            // (An empty heap goes. What only moves together does not need it, and what leaves the card would never leave it: from one heap into the empty one, and
            // back when that one is the empty one.)
            let not_the_empty = |beside: bool| moves == Some(Moves::Together) || full && !beside && moves == Some(Moves::Away(None));
            let places = [(false, like), (false, None), (true, None)];
            for (beside, like) in places.into_iter().skip(usize::from(like.is_none())).filter(|p| full || !p.0) {
                for (n, h) in heaps[kind].iter_mut().enumerate() {
                    if let Some(h) = h
                        && h.beside == beside
                        && like.is_none_or(|cold| heat::suits(cold, h.third()))
                        && h.closing.is_none()
                        && (h.used > 0 || !not_the_empty(beside))
                        && since.is_none_or(|s| h.born >= s)
                        && let Some(at) = h.stretches.take(bytes)
                    {
                        h.empty = None;
                        h.used += bytes;
                        h.reads.fetch_add(cold.map_or(0, |c| heat::reads(c, bytes)), Relaxed);
                        h.of.insert(at, (bytes, of.clone()));
                        return Ok(Some((h.heap.clone(), Place { kind, heap: n, at, bytes })));
                    }
                }
            }
            if moves == Some(Moves::Together) {
                return Ok(None);
            }
            if !release_lock {
                break (Some(heaps), full);
            }
            if growing.is_some() {
                break (None, full);
            }
            // Drop `heaps` before serializing on `grow`, then re-search once for any new heap published meanwhile.
            drop(heaps);
            growing = Some(lock(&self.grow));
        };
        let began = Instant::now();
        let make = |properties: D3D12_HEAP_PROPERTIES| {
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: size,
                Properties: properties,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
                ..Default::default()
            };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: a plain creation.
            unsafe { self.device.CreateHeap(&desc, &mut heap) }.map(|()| heap)
        };
        let ordinary = (full && limit::ordinary_has(size) && leave::takes(size)).then(|| make(limit::ordinary()).ok().flatten()).flatten();
        let beside = ordinary.is_some();
        let heap = match ordinary {
            Some(heap) => Some(heap),
            None => {
                let heap = make(D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }).map_err(err("a heap for textures"))?;
                self.left.fetch_sub(size as i64, Relaxed);
                heap
            }
        };
        let heap = heap.ok_or("no heap for textures")?;
        let took = began.elapsed().as_micros() as u64;
        slow::extra(slow::Extra::TexHeap, Duration::from_micros(took));
        self.counts.heaps.fetch_add(1, Relaxed);
        self.counts.heaps_took.fetch_add(took, Relaxed);
        self.counts.heaps_most.fetch_max(took, Relaxed);
        let mut stretches = Stretches::of(size);
        let at = stretches.take(bytes).ok_or("a heap too short")?;
        let of = BTreeMap::from([(at, (bytes, of.clone()))]);
        let (counts, step) = like.filter(|_| !beside).map_or((D3D12_RESIDENCY_PRIORITY_NORMAL, -1), |cold| self.counts_at_once(&heap, heat::first_step(cold)));
        let (reads, step) = (AtomicU64::new(cold.map_or(0, |c| heat::reads(c, bytes))), AtomicI32::new(step));
        let new = Some(Heap { heap: heap.clone(), counts, reads, step, bytes: size, used: bytes, stretches, of, empty: None, closing: None, rests: None, no_room: None, beside, born: Instant::now() });
        let mut heaps = held.unwrap_or_else(|| lock(&self.heaps));
        let n = match heaps[kind].iter().position(Option::is_none) {
            Some(n) => {
                heaps[kind][n] = new;
                n
            }
            None => {
                heaps[kind].push(new);
                heaps[kind].len() - 1
            }
        };
        Ok(Some((heap, Place { kind, heap: n, at, bytes })))
    }

    /// A new heap among others that have ranks gets its own before anything lies in it. (It would be the first to go until [`Self::ranks`] comes by, with what has
    /// just come into view in it.) What Windows was told, and its third.
    fn counts_at_once(&self, heap: &ID3D12Heap, step: i32) -> (D3D12_RESIDENCY_PRIORITY, i32) {
        let how = heat::rank(step);
        let pageable: Option<ID3D12Pageable> = heap.cast().ok();
        // SAFETY: a live heap; both pointers live for the call.
        let told = unsafe { self.device.SetResidencyPriority(1, &pageable, &how) }.is_ok();
        if told { (how, step) } else { (D3D12_RESIDENCY_PRIORITY_NORMAL, -1) }
    }

    /// For the report of a lost card that could not read `va`: the heap Windows means by `object`, and what lies in it. Nobody says where the card has a
    /// heap for textures alone. If it begins on a multiple of its size, `va` is so far in it; what lies there then, before and behind that is told.
    pub(super) fn heap_there(&self, object: usize, va: u64) -> Option<String> {
        // (Nobody waits for a lock when everything has stopped.)
        let heaps = self.heaps.try_lock().ok()?;
        let h = heaps.iter().flatten().flatten().find(|h| super::careful::is_same(&h.heap, object))?;
        let at = va % h.bytes.max(1);
        let mut text = format!("a heap for pictures, {} bytes, {} held, {} pieces in it{}; by its size at {at}", h.bytes, h.used, h.of.len(), if h.beside { ", beside the card" } else { "" });
        let one = |found: Option<(&u64, &(u64, Weak<Tex>))>| found.map(|(from, (bytes, tex))| (*from, *bytes, tex.upgrade()));
        let last = one(h.of.range(..=at).next_back());
        let before = last.as_ref().and_then(|(from, ..)| one(h.of.range(..*from).next_back()));
        let behind = one(h.of.range(at + 1..).next());
        // (The last who has a texture gives its place back, for which the books have to be free.)
        drop(heaps);
        for (what, found) in [("there or before", last), ("before that", before), ("behind", behind)] {
            let Some((from, bytes, tex)) = found else { continue };
            text += &format!("; {what}: {bytes} bytes at {from}");
            if let Some(tex) = tex {
                let d = &tex.desc;
                text += &format!(", {} x {} x {} of kind {}", d.Width, d.Height, d.DepthOrArraySize, d.Format.0);
            }
        }
        Some(text)
    }

    /// Empty heaps go, on Wine too.
    #[cfg(test)]
    pub(super) fn heaps_go(&self) {
        self.keep_heaps.store(false, Relaxed);
    }

    fn give(&self, p: Place) {
        let mut heaps = lock(&self.heaps);
        if let Some(Some(h)) = heaps[p.kind].get_mut(p.heap) {
            h.stretches.give(p.at, p.bytes);
            h.of.remove(&p.at);
            h.used -= p.bytes;
            if h.used == 0 {
                h.empty = Some(Instant::now());
            }
        }
    }

    /// Whether the heap a texture lies in is still to become empty.
    fn closes(&self, p: Place) -> bool {
        lock(&self.heaps)[p.kind].get(p.heap).and_then(Option::as_ref).is_some_and(|h| h.closing.is_some())
    }

    /// Something in it finds no other place (others were faster): its heap goes on as before.
    fn stays(&self, p: Place) {
        if let Some(Some(h)) = lock(&self.heaps)[p.kind].get_mut(p.heap)
            && h.closing.is_some()
        {
            h.reopen();
            self.counts.stubborn.fetch_add(1, Relaxed);
        }
    }

    /// The memory of textures nobody has any more goes back into its heaps.
    fn buries(&self) {
        let graves = std::mem::take(&mut *lock(&self.graves));
        // (None stays while somebody waits for memory, or while the part is held off.)
        let some_stay = parts::textures_again_on() && self.want_free.load(Relaxed) == 0 && !promise::is_in_doubt();
        for (resource, place, like) in graves {
            self.counts.alive.fetch_sub(1, Relaxed);
            self.counts.alive_bytes.fetch_sub(place.bytes, Relaxed);
            match like.filter(|_| some_stay && self.stays_open(place, None)) {
                Some(like) => lock(&self.spares).push(Spare { like, resource, place, since: Instant::now() }),
                None => {
                    drop(resource);
                    self.give(place);
                }
            }
        }
        self.spares_go(if some_stay { SPARE_STAYS } else { Duration::ZERO });
    }

    /// Spares that have waited for so long go, and the oldest of more than [`SPARE_BYTES`].
    fn spares_go(&self, since: Duration) {
        let gone: Vec<Spare> = {
            let mut spares = lock(&self.spares);
            let mut bytes: u64 = spares.iter().map(|s| s.place.bytes).sum();
            let mut n = 0;
            while let Some(s) = spares.get(n)
                && (bytes > SPARE_BYTES || s.since.elapsed() >= since)
            {
                bytes -= s.place.bytes;
                n += 1;
            }
            spares.drain(..n).collect()
        };
        // (Behind the lock: letting go of an object takes a while.)
        for Spare { resource, place, .. } in gone {
            drop(resource);
            self.give(place);
        }
    }

    /// The object and the place of a spare like that, which are `of`'s from now on.
    fn takes_over(&self, like: Like, of: &Weak<Tex>) -> Option<(ID3D12Resource, Place)> {
        if !parts::textures_again_on() {
            return None;
        }
        // (The newest: the others grow old and go.)
        let Spare { resource, place, .. } = {
            let mut spares = lock(&self.spares);
            let n = spares.iter().rposition(|s| s.like == like)?;
            spares.remove(n)
        };
        if !self.stays_open(place, Some(of)) {
            drop(resource);
            self.give(place);
            return None;
        }
        // (Its heap may have had nothing in view meanwhile.)
        if self.ranked_any.load(Relaxed) {
            self.promote_if_minimum(place);
        }
        self.counts.again.fetch_add(1, Relaxed);
        Some((resource, place))
    }

    /// Whether the heap of a place still takes textures; the place is `of`'s then, if that is said.
    fn stays_open(&self, p: Place, of: Option<&Weak<Tex>>) -> bool {
        let mut heaps = lock(&self.heaps);
        let Some(Some(h)) = heaps[p.kind].get_mut(p.heap) else { return false };
        if !h.open() {
            return false;
        }
        if let Some(of) = of {
            h.of.insert(p.at, (p.bytes, of.clone()));
        }
        true
    }

    /// The same at once, by whoever asks, and the empty heaps go back to the card: how many bytes of it.
    pub(super) fn gives_back(&self) -> u64 {
        self.buries();
        self.spares_go(Duration::ZERO);
        if self.keep_heaps.load(Relaxed) {
            return 0;
        }
        let mut gone = Vec::new();
        for h in lock(&self.heaps).iter_mut().flatten() {
            if h.as_ref().is_some_and(|h| h.empty.is_some() && !h.beside) {
                gone.extend(h.take());
            }
        }
        // (They go outside the lock: it takes a while.)
        gone.iter().map(|h| h.bytes).sum()
    }

    /// Chooses the emptiest heap of either kind to become empty, if much of the heaps is free and the others have room for what is in it. Then all of
    /// its textures are to move.
    fn choose(&self) {
        if self.keep_heaps.load(Relaxed) {
            return;
        }
        let short = self.short.load(Relaxed);
        let since = self.moving();
        let (mut moves, mut busy) = (Vec::new(), false);
        for (kind, heaps) in lock(&self.heaps).iter_mut().enumerate() {
            let (mut all, mut free, mut closing) = (0, 0, 0);
            for h in heaps.iter_mut().flatten() {
                if h.closing.is_some_and(|c| c.elapsed() >= STUBBORN) {
                    h.reopen();
                    self.counts.stubborn.fetch_add(1, Relaxed);
                }
                closing += usize::from(h.closing.is_some());
                if !h.beside && h.used > 0 {
                    all += h.bytes;
                    free += h.bytes - h.used;
                }
            }
            let rested = |h: &Heap| h.closing.is_none() && h.used > 0 && h.rests.is_none_or(|r| r.elapsed() >= REST);
            if let Some(since) = since {
                if closing == 0
                    && let Some(h) = heaps.iter_mut().flatten().filter(|h| !h.beside && h.born < since && rested(h)).min_by_key(|h| h.born)
                {
                    closing = 1;
                    moves.extend(h.close().into_iter().map(|t| (t, Moves::Away(Some(since)))));
                }
                busy |= closing > 0;
                continue;
            }
            if closing == 0
                && let Some(from) = turns(limit::beside(), self.left.load(Relaxed), leave::comfort(COMFORT), HEAP[kind])
                && (from || limit::ordinary_has(HEAP[kind]))
                && let Some(h) = heaps.iter_mut().flatten().filter(|h| h.beside == from && rested(h) && h.bytes == HEAP[kind] && (!from || !leave::on() || h.born.elapsed() >= leave::STAYS)).min_by_key(|h| heat::turn(self.by_heat.load(Relaxed), from, h.used, h.reads.load(Relaxed)))
            {
                moves.extend(h.close().into_iter().map(|t| (t, Moves::Away(None))));
                continue;
            }
            if closing >= if short { 3 } else { 1 } || free < (2 * HEAP[kind]).max(all / if short { 16 } else { 8 }) {
                continue;
            }
            // (Some is lost where the others have it in short stretches.)
            let fits = |h: &Heap| h.used <= h.bytes / 4 * 3 && h.used + h.used / 4 <= free - (h.bytes - h.used);
            let may = |h: &&Heap| !h.beside && fits(h) && rested(h) && h.no_room.is_none_or(|r| r.elapsed() >= REST);
            let mut may: Vec<_> = heaps.iter().enumerate().filter_map(|(n, h)| h.as_ref().filter(may).map(|h| (h.used, n))).collect();
            may.sort_unstable();
            for (_, n) in may.into_iter().take(TRIES) {
                let room = finds_room(heaps, n);
                let Some(h) = &mut heaps[n] else { continue };
                if room {
                    moves.extend(h.close().into_iter().map(|t| (t, Moves::Together)));
                    break;
                }
                // (Not looked at again and again: what is free elsewhere does not change that fast.)
                h.no_room = Some(Instant::now());
                self.counts.no_room.fetch_add(1, Relaxed);
            }
        }
        lock(&self.moves).extend(moves);
        if since.is_some() && !busy {
            let mut back = lock(&self.back);
            if let (Back::Moving(_, outside), _) = *back {
                back.0 = Back::Over(Instant::now(), outside);
            }
        }
    }

    /// The heaps of what is wanted again come back to `NORMAL`. (By the worker: it waits for the heaps and for Windows, and nobody waits for it meanwhile.)
    fn promotes(&self) {
        if !self.seen_again_pending.load(Acquire) {
            return;
        }
        let some = {
            let mut seen = lock(&self.seen_again);
            self.seen_again_pending.store(false, Release);
            std::mem::take(&mut *seen)
        };
        for t in some.into_iter().filter_map(|t| t.upgrade()) {
            if t.kept.load(Relaxed) {
                continue;
            }
            let place = if let Stand::There(m) = &*lock(&t.made) { Some(m.place) } else { None };
            if let Some(place) = place {
                self.promote_if_minimum(place);
            }
        }
    }

    /// Promotes a heap back from `MINIMUM` to `NORMAL` as soon as a texture in it comes back into view.
    fn promote_if_minimum(&self, place: Place) {
        let heap = {
            let heaps = lock(&self.heaps);
            heaps[place.kind]
                .get(place.heap)
                .and_then(Option::as_ref)
                .filter(|h| !h.beside && h.counts == D3D12_RESIDENCY_PRIORITY_MINIMUM)
                .map(|h| h.heap.clone())
        };
        let Some(heap) = heap else { return };
        let how = D3D12_RESIDENCY_PRIORITY_NORMAL;
        let pageable: Option<ID3D12Pageable> = heap.cast().ok();
        // SAFETY: live heap; both pointers live for the call.
        if unsafe { self.device.SetResidencyPriority(1, &pageable, &how) }.is_ok() {
            self.counts.ranked.fetch_add(1, Relaxed);
            if let Some(Some(h)) = lock(&self.heaps)[place.kind].get_mut(place.heap)
                && h.heap.as_raw() == heap.as_raw()
            {
                h.counts = how;
            }
        }
    }

    /// Every [`PARTS`]th heap from the one numbered `part` on while the card is short of memory: whether it counts as much as it should, and Windows is
    /// told if not ([`rank`]). On a card with room nothing is done at all (any ranks set earlier are restored to `NORMAL` once).
    fn ranks(&self, part: usize) {
        // (By heat they keep their ranks as long as something is outside, however much is free by Windows' word: it takes more all the same.)
        let by_heat = self.by_heat.load(Relaxed);
        let out = by_heat && (leave::active() || super::strayed::bytes() >= super::strayed::WORTH_A_WORD);
        let (short, stay) = (out || self.short.load(Relaxed) || self.rank_early.load(Relaxed), volumes_stay());
        if !short && !stay {
            if !self.ranked_any.load(Relaxed) {
                return;
            }
            let these: Vec<_> = lock(&self.heaps)
                .iter()
                .enumerate()
                .flat_map(|(kind, list)| {
                    list.iter().enumerate().filter_map(move |(idx, h)| {
                        let h = h.as_ref().filter(|h| !h.beside && h.counts != D3D12_RESIDENCY_PRIORITY_NORMAL)?;
                        Some((kind, idx, h.heap.clone(), D3D12_RESIDENCY_PRIORITY_NORMAL))
                    })
                })
                .collect();
            if these.is_empty() {
                self.ranked_any.store(false, Relaxed);
                return;
            }
            self.apply_ranks(these);
            return;
        }
        // (Let go of behind the lock: the last who has a texture sees to its memory.)
        let (mut seen, mut these) = (Vec::new(), Vec::new());
        {
            let mut n = 0usize;
            let heaps = lock(&self.heaps);
            let is_firm = |h: &Heap| h.counts == super::card::as_a_picture(0);
            let thirds = (short && by_heat).then(|| {
                let on = heaps.iter().flatten().flatten().filter(|h| !h.beside && h.used > 0);
                heat::thirds(on.map(|h| (heat::density(h.reads.load(Relaxed), h.bytes), h.bytes)).collect())
            });
            let mut firm: u64 = if stay { heaps.iter().flatten().flatten().filter(|h| is_firm(h)).map(|h| h.bytes).sum() } else { 0 };
            for (kind, list) in heaps.iter().enumerate() {
                for (idx, h) in list.iter().enumerate() {
                    let take = n % PARTS == part % PARTS;
                    n += 1;
                    if !take {
                        continue;
                    }
                    let Some(h) = h.as_ref().filter(|h| (!h.beside || by_heat) && h.used > 0) else { continue };
                    let (mut shown, mut volume, mut reads) = (0u64, false, 0u64);
                    for &(bytes, ref tex) in h.of.values() {
                        if let Some(t) = tex.upgrade() {
                            if !t.kept.load(Relaxed) {
                                shown += bytes;
                                reads += if by_heat { heat::reads(t.cold(), bytes) } else { 0 };
                                volume |= stay && t.desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
                            }
                            seen.push(t);
                        }
                    }
                    h.reads.store(reads, Relaxed);
                    if h.beside {
                        continue;
                    }
                    volume = volume && firm_fits(firm, h.bytes, is_firm(h));
                    if volume && !is_firm(h) {
                        firm += h.bytes;
                    }
                    let counts = match thirds {
                        Some(edges) if shown > 0 && !volume => {
                            let step = heat::step(heat::density(reads, h.bytes), edges, h.third());
                            h.step.store(step, Relaxed);
                            heat::rank(step)
                        }
                        _ => rank_with(volume, short, shown, h.used),
                    };
                    if counts != h.counts {
                        these.push((kind, idx, h.heap.clone(), counts));
                    }
                }
            }
        }
        drop(seen);
        if short && by_heat {
            self.say_heat();
        }
        if these.is_empty() {
            return;
        }
        self.apply_ranks(these);
        if stay {
            self.say_firm();
        }
    }

    /// Once a minute while the heaps have an order: what of them is cold and hot, how much of the reading each third has (the less the coldest, the less it costs
    /// when Windows takes that), and how often one changed.
    fn say_heat(&self) {
        const EVERY: Duration = Duration::from_secs(60);
        static SAID: Mutex<Option<Instant>> = Mutex::new(None);
        static TOLD: AtomicU64 = AtomicU64::new(0);
        {
            let mut said = lock(&SAID);
            if said.is_some_and(|s| s.elapsed() < EVERY) {
                return;
            }
            *said = Some(Instant::now());
        }
        let mut all = [[0u64; 2]; 3];
        for h in lock(&self.heaps).iter().flatten().flatten().filter(|h| !h.beside && h.used > 0) {
            let third = &mut all[h.third().unwrap_or(0).clamp(0, heat::HOTTEST) as usize];
            *third = [third[0] + h.bytes, third[1] + h.reads.load(Relaxed)];
        }
        let reads = all.iter().map(|t| t[1]).sum::<u64>().max(1);
        let [[a, ar], [b, br], [c, cr]] = all.map(|[bytes, its]| [bytes >> 20, (its as f64 / reads as f64 * 100.0).round() as u64]);
        let told = self.counts.ranked.load(Relaxed);
        tracing::info!(
            "PC renderer: the files' textures on the card by what it reads of them, coldest first: {a} / {b} / {c} MiB of heaps with {ar} / {br} / {cr} % of the reading; \
             {} times one was told anew since the last such line; {} MiB are outside ({}=1)",
            told.saturating_sub(TOLD.swap(told, Relaxed)),
            super::strayed::bytes() >> 20,
            heat::SWITCH
        );
    }

    /// How much counts as pictures for the volumes in it, whenever that is 32 MiB more or less than was said last.
    fn say_firm(&self) {
        static SAID: AtomicU64 = AtomicU64::new(0);
        let (mut heaps, mut bytes) = (0u32, 0u64);
        for h in lock(&self.heaps).iter().flatten().flatten().filter(|h| h.counts == super::card::as_a_picture(0)) {
            (heaps, bytes) = (heaps + 1, bytes + h.bytes);
        }
        if bytes.abs_diff(SAID.load(Relaxed)) >= 32 << 20 {
            SAID.store(bytes, Relaxed);
            tracing::info!("PC renderer: {heaps} heaps with {} MiB count as pictures do, for the files' volumes in view in them (at most {} MiB)", bytes >> 20, FIRM_MOST >> 20);
        }
    }

    fn apply_ranks(&self, these: Vec<(usize, usize, ID3D12Heap, D3D12_RESIDENCY_PRIORITY)>) {
        let (heaps, how): (Vec<Option<ID3D12Pageable>>, Vec<_>) = these.iter().map(|(_, _, heap, how)| (heap.cast().ok(), *how)).unzip();
        // SAFETY: live heaps; both lists live for the call. (If it fails they count as they did.)
        if unsafe { self.device.SetResidencyPriority(heaps.len() as u32, heaps.as_ptr(), how.as_ptr()) }.is_ok() {
            self.counts.ranked.fetch_add(these.len() as u64, Relaxed);
            let mut all = lock(&self.heaps);
            for (kind, idx, heap, counts) in these {
                if let Some(Some(h)) = all[kind].get_mut(idx)
                    && h.heap.as_raw() == heap.as_raw()
                {
                    h.counts = counts;
                }
            }
            let any = all.iter().flatten().flatten().any(|h| !h.beside && h.counts != D3D12_RESIDENCY_PRIORITY_NORMAL);
            self.ranked_any.store(any, Relaxed);
        }
    }

    /// The heaps on the card by how much they count: nobody shows anything in them, and the rest. Bytes.
    pub(super) fn by_rank(&self) -> [u64; 2] {
        let mut all = [0; 2];
        for h in lock(&self.heaps).iter().flatten().flatten().filter(|h| !h.beside) {
            let i = usize::from(h.counts != D3D12_RESIDENCY_PRIORITY_MINIMUM);
            all[i] += h.bytes;
        }
        all
    }

    /// Since when the textures move out of all heaps there were, if they do.
    fn moving(&self) -> Option<Instant> {
        if let (Back::Moving(since, _), _) = *lock(&self.back) { Some(since) } else { None }
    }

    /// Windows has `outside` bytes of what counts as the card's in ordinary memory ([`super::strayed`]), and we have `used` of the `room` there is. It
    /// does not say which. So when there is room again all textures of the files, which go first, move into new heaps, a few at a time: new memory is the
    /// card's. What stays outside after that is something else, or does not fit: only when more comes to it is it tried again ([`super::unseen::Moves`]).
    pub(super) fn fetch_back(&self, outside: u64, used: u64, room: u64) {
        self.fetches_back(outside, used, room, true);
    }

    /// The same only after a moment with less than [`ROOM`] left, another one for each time, and [`APART`] ([`super::strayed::Back::Seldom`]). `room` is what
    /// Windows gives us, not the player's own limit: what comes back counted as the card's all along, and over that limit nothing would ever come back.
    /// (While a player's game started, 400 to 656 MiB counted as outside with a quarter of the card in use, three times of three, and hardly any of it came
    /// back: that was something else.)
    pub(super) fn fetch_back_seldom(&self, outside: u64, used: u64, room: u64) {
        if used + ROOM > room || super::line::free() > 0 && outside >= OUTSIDE_LINE {
            self.was_full.store(true, Relaxed);
        }
        let may = self.was_full.load(Relaxed) && lock(&self.moved).is_none_or(|m| m.elapsed() >= APART);
        self.fetches_back(outside, used, room, may);
    }

    fn fetches_back(&self, outside: u64, used: u64, room: u64, may: bool) {
        if self.keep_heaps.load(Relaxed) {
            return;
        }
        let mut back = lock(&self.back);
        let (is, moves) = &mut *back;
        let (now, free, says) = (super::unseen::now(), room.saturating_sub(used), super::unseen::says());
        // (Where it is known when Windows begins, less is worth it, and there has to be room by that.)
        let line = super::line::free();
        let usual = if line > 0 { [OUTSIDE_LINE, line.max(ROOM)] } else { [OUTSIDE, ROOM] };
        let wanted = matches!(is, Back::No | Back::Wanted(_)) && moves.wanted(now, outside, free, usual, says) && may;
        *is = match *is {
            Back::No if wanted => Back::Wanted(Instant::now()),
            Back::Wanted(_) if !wanted => Back::No,
            Back::Wanted(since) if since.elapsed() >= STEADY => {
                tracing::info!("PC renderer: Windows moved {} MiB of the card's memory out, and there is room again: the files' textures move into new memory", outside >> 20);
                self.was_full.store(false, Relaxed);
                *lock(&self.moved) = Some(Instant::now());
                Back::Moving(Instant::now(), outside)
            }
            Back::Over(at, before) if at.elapsed() >= STEADY => {
                tracing::info!("PC renderer: of {} MiB outside the card {} are left", before >> 20, outside >> 20);
                if moves.ended(now, before, outside, free, says) {
                    super::unseen::stayed(outside);
                }
                Back::No
            }
            _ => return,
        };
    }

    /// Some of the textures that are to move.
    fn next_moves(&self) -> Vec<(Arc<Tex>, Moves)> {
        let (most, mut bytes) = MOVES[usize::from(self.short.load(Relaxed))];
        let mut moves = lock(&self.moves);
        let mut some = Vec::new();
        while some.len() < most
            && bytes > 0
            && let Some((t, why)) = moves.pop_front()
        {
            if let Some(t) = t.upgrade() {
                bytes = bytes.saturating_sub(t.bytes());
                some.push((t, why));
            }
        }
        some
    }

    /// Which card it is.
    pub(super) fn luid(&self) -> windows::Win32::Foundation::LUID {
        // SAFETY: a plain question.
        unsafe { self.device.GetAdapterLuid() }
    }

    /// It has no memory of its own but the PC's (graphics inside a processor).
    pub(super) fn is_inside_the_processor(&self) -> bool {
        let mut said = D3D12_FEATURE_DATA_ARCHITECTURE::default();
        // SAFETY: a plain question, into a structure of the size that goes with it.
        let asked = unsafe { self.device.CheckFeatureSupport(D3D12_FEATURE_ARCHITECTURE, (&raw mut said).cast(), size_of_val(&said) as u32) };
        asked.is_ok() && said.UMA.as_bool()
    }

    /// Bytes of the heaps on the card, and how many of them nobody has.
    pub(super) fn memory(&self) -> (u64, u64) {
        self.memory_of(false)
    }

    /// The same of those beside it.
    pub(super) fn memory_beside(&self) -> (u64, u64) {
        self.memory_of(true)
    }

    fn memory_of(&self, beside: bool) -> (u64, u64) {
        let heaps = lock(&self.heaps);
        heaps.iter().flatten().flatten().filter(|h| h.beside == beside).fold((0, 0), |(all, free), h| (all + h.bytes, free + h.bytes - h.used))
    }

    /// Raises the short-of-memory floor while generated pictures wait for room (0: back to [`SHORT`]).
    pub(super) fn set_want_free(&self, bytes: u64) {
        self.want_free.store(bytes, Relaxed);
    }

    /// What we may have of the card's memory, and what we have.
    pub(super) fn budget(&self) -> Option<(u64, u64)> {
        // (As the renderer's card says it, which knows one that shares the PC's memory; the tests have none.)
        let asked = || {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: a plain query into our own structure.
            unsafe { self.adapter.as_ref()?.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.ok()?;
            Some([info.CurrentUsage, info.Budget])
        };
        let [used, room] = super::card::raw().or_else(asked)?;
        let given = guard::given(room);
        self.given.store(given, Relaxed);
        let room = limit::of(given);
        let floor = guard::short_line(SHORT, room).max(self.want_free.load(Relaxed));
        let free = room.saturating_sub(used);
        self.short.store(guard::is_short(free, floor, self.short.load(Relaxed)) || super::unseen::is_in_the_way(), Relaxed);
        self.rank_early.store(
            room > 0 && early_rank_on() && guard::is_short(free, early_rank_floor(room), self.rank_early.load(Relaxed)),
            Relaxed,
        );
        limit::observe([used, room]);
        let left = if leave::on() && !limit::is_asked_for() { leave::look([used, room], self.memory_beside().0) } else { limit::left([used, room]) };
        self.left.store(left, Relaxed);
        Some((room, used))
    }

    /// What Windows gave us of the card's memory when [`Self::budget`] asked last, whatever limit the player set.
    pub(super) fn given(&self) -> u64 {
        self.given.load(Relaxed)
    }

    fn chunk(&self, bytes: u64) -> Result<Arc<Chunk>, String> {
        // (Ordinary memory in the processor's caches: rows are laid out in no order the other kinds would like.)
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        let mut cpu = std::ptr::null_mut();
        // SAFETY: a plain creation, mapped for as long as it lives.
        unsafe {
            let desc = buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE);
            self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made).map_err(err("room for rows"))?;
            let resource = made.ok_or("no room for rows")?;
            resource.Map(0, None, Some(&mut cpu)).map_err(err("its mapping"))?;
            Ok(Arc::new(Chunk { resource, cpu: cpu as usize, bytes }))
        }
    }

    /// Room for rows: a buffer and where in it. `patient`: if there is none, it is waited for until the card has done some of its work. (Not by
    /// whoever has something the worker needs for that.)
    fn room(&self, bytes: u64, patient: bool) -> Result<(Arc<Chunk>, u64), String> {
        if bytes > CHUNK / 2 {
            return Ok((self.chunk(bytes)?, 0));
        }
        let mut waited = false;
        loop {
            {
                let mut room = lock(&self.room);
                room.used = Some(Instant::now());
                if let Some((chunk, taken)) = &mut room.now {
                    let at = taken.next_multiple_of(PLACEMENT);
                    if at + bytes <= chunk.bytes {
                        *taken = at + bytes;
                        return Ok((chunk.clone(), at));
                    }
                }
                room.now = None;
                let free = room.all.iter().find(|c| Arc::strong_count(c) == 1).cloned();
                // (Only for the card, and only while it has something to do.)
                let next = match free {
                    Some(c) => Some(c),
                    None if room.all.len() < if ram::is_careful() { CHUNKS_CAREFUL } else { CHUNKS } || !patient || !self.busy() => {
                        let c = self.chunk(CHUNK)?;
                        room.all.push(c.clone());
                        Some(c)
                    }
                    None => None,
                };
                if let Some(c) = next {
                    room.now = Some((c.clone(), bytes));
                    return Ok((c, 0));
                }
            }
            if !waited {
                self.counts.waits.fetch_add(1, Relaxed);
                waited = true;
            }
            std::thread::sleep(Duration::from_micros(300));
        }
    }

    /// Whether the card, or the worker, has something of ours to do.
    fn busy(&self) -> bool {
        // SAFETY: a plain query.
        !lock(&self.jobs).none() || unsafe { self.fence.GetCompletedValue() } < *lock(&self.sent)
    }

    /// Makes a snapshot of a texture that has left the card, to be filled by the copy queue. `make_room` drops old snapshots
    /// when the snapshot budget is full.
    pub(super) fn capture_snapshot(&self, tex: &Arc<Tex>, layout: &Arc<Layout>, make_room: &mut dyn FnMut() -> bool) -> Result<HostSnapshot, String> {
        if tex.there().is_none() {
            return Err("not on the card".into());
        }
        let mips = layout.desc.mips;
        let slices = tiles::slices(layout);
        let first = tex.held.min(mips.saturating_sub(1));
        if first >= mips {
            return Err("the texture has no levels to keep".into());
        }
        let mut rows = Vec::new();
        let mut bytes = 0u64;
        for level in first..mips {
            for slice in 0..slices {
                if tex.part(level, slice).is_none() {
                    return Err(format!("no place for level {level}, slice {slice}"));
                }
                let r = Rows::of(layout, level, PITCH);
                let at = bytes.next_multiple_of(PLACEMENT);
                bytes = at + r.bytes();
                rows.push((level, slice, at, r));
            }
        }
        if bytes == 0 {
            return Err("nothing to keep".into());
        }
        let mut made = self.snapshot_alloc(bytes);
        while let Err(why) = &made {
            if why != SNAPSHOT_FULL || bytes > self.snapshot_limit() || !make_room() {
                break;
            }
            made = self.snapshot_alloc(bytes);
        }
        let block = made?;
        let format = tex.desc.Format;
        let offset = block.offset();
        let pieces = rows
            .into_iter()
            .map(|(level, slice, at, r)| HostPiece {
                level,
                slice,
                block: block.clone(),
                at,
                bytes: u64::from(r.row) * u64::from(r.rows) * u64::from(r.depth),
                padded: r.bytes(),
                footprint: r.footprint(format, offset + at),
            })
            .collect();
        HostSnapshot::new(layout, first, pieces).ok_or_else(|| "a snapshot that does not fit its texture".into())
    }

    pub(super) fn snapshot_set_limit(&self, bytes: u64) {
        lock(&self.snapshots.state).limit = bytes;
    }

    pub(super) fn snapshot_limit(&self) -> u64 {
        lock(&self.snapshots.state).limit
    }

    /// A range of a persistent snapshot chunk, made on demand.
    fn snapshot_alloc(&self, bytes: u64) -> Result<Arc<SnapshotBlock>, String> {
        let bytes = bytes.max(1);
        let large = bytes > SNAPSHOT_CHUNK / 2;
        let mut state = lock(&self.snapshots.state);
        let mut found = None;
        for (&id, c) in state.chunks.iter_mut() {
            if !large
                && let Some(at) = c.free.take_aligned(bytes, PLACEMENT)
            {
                c.used += bytes;
                found = Some((id, at, c.chunk.clone()));
                break;
            }
        }
        if let Some((chunk_id, offset, chunk)) = found {
            return Ok(Arc::new(SnapshotBlock { pool: self.snapshots.clone(), chunk_id, chunk, offset, bytes }));
        }
        let chunk_bytes = if large { bytes.next_multiple_of(PLACEMENT).max(PLACEMENT) } else { SNAPSHOT_CHUNK };
        if state.bytes.saturating_add(state.reserved).saturating_add(chunk_bytes) > state.limit {
            return Err(SNAPSHOT_FULL.into());
        }
        state.reserved += chunk_bytes;
        drop(state);
        let chunk = match self.chunk(chunk_bytes) {
            Ok(c) => c,
            Err(why) => {
                let mut state = lock(&self.snapshots.state);
                state.reserved = state.reserved.saturating_sub(chunk_bytes);
                return Err(why);
            }
        };
        let mut state = lock(&self.snapshots.state);
        state.reserved = state.reserved.saturating_sub(chunk_bytes);
        // The limit may have been lowered while the chunk was being made (F1 changes it at once).
        if state.bytes.saturating_add(state.reserved).saturating_add(chunk_bytes) > state.limit {
            return Err(SNAPSHOT_FULL.into());
        }
        let chunk_id = self.snapshots.next.fetch_add(1, Relaxed) + 1;
        let mut free = Stretches::of(chunk.bytes);
        let Some(offset) = free.take_aligned(bytes, PLACEMENT) else {
            return Err("no room in a snapshot chunk".into());
        };
        state.bytes += chunk.bytes;
        state.chunks.insert(chunk_id, PoolChunk { chunk: chunk.clone(), free, used: bytes });
        Ok(Arc::new(SnapshotBlock { pool: self.snapshots.clone(), chunk_id, chunk, offset, bytes }))
    }

    /// Drops snapshot chunks nobody holds any of any more.
    pub(super) fn snapshot_trim(&self) {
        let gone: Vec<Arc<Chunk>> = {
            let mut state = lock(&self.snapshots.state);
            let empty: Vec<u64> = state.chunks.iter().filter(|(_, c)| c.used == 0 && Arc::strong_count(&c.chunk) == 1).map(|(&id, _)| id).collect();
            let mut gone = Vec::new();
            for id in empty {
                if let Some(c) = state.chunks.remove(&id) {
                    state.bytes = state.bytes.saturating_sub(c.chunk.bytes);
                    gone.push(c.chunk);
                }
            }
            gone
        };
        lock(&self.going).extend(gone.into_iter().map(|c| (c.bytes, Goes::Chunk(c))));
        if !gently() {
            self.let_go(u64::MAX);
        }
    }

    /// Gives `most` bytes of ordinary memory back to Windows. (Outside the lock: it takes a while.)
    fn let_go(&self, most: u64) {
        let some = first_of(&mut lock(&self.going), most);
        drop(some);
    }

    /// Bytes of snapshot chunks and bytes dealt out of them.
    pub(super) fn snapshot_stats(&self) -> (u64, u64) {
        let state = lock(&self.snapshots.state);
        (state.bytes, state.chunks.values().map(|c| c.used).sum())
    }

    /// Lays pieces (level, slice) of a read out for `to`, and which of them could be.
    pub(super) fn lay(&self, to: &Tex, read: &Read<'_>, pieces: &[(u32, u32)]) -> Option<(Upload, Vec<(u32, u32)>)> {
        let mut bytes = 0u64;
        let rows: Vec<(u64, Rows)> = pieces
            .iter()
            .map(|&(level, _)| {
                let r = Rows::of(read.image, level - read.shift, PITCH);
                let at = bytes.next_multiple_of(PLACEMENT);
                bytes = at + r.bytes();
                (at, r)
            })
            .collect();
        let (chunk, chunk_at) = self.room(bytes, true).map_err(|why| self.failed(&why)).ok()?;
        // SAFETY: a stretch of a mapped buffer that is this call's alone.
        let memory = unsafe { std::slice::from_raw_parts_mut((chunk.cpu + chunk_at as usize) as *mut u8, bytes as usize) };
        let laid = read.lay(pieces, &rows, memory);
        let (mut parts, mut done) = (Vec::with_capacity(pieces.len()), Vec::with_capacity(pieces.len()));
        for ((&(level, slice), (from, r)), ok) in pieces.iter().zip(&rows).zip(laid) {
            if ok && let Some(part) = to.part(level, slice) {
                parts.push((part, r.footprint(to.desc.Format, chunk_at + from)));
                done.push((level, slice));
            }
        }
        Some((Upload { chunk, parts, bytes, blocks: Vec::new() }, done))
    }

    /// Fills `to` again from a snapshot in GPU-visible system memory, without reading, detiling or copying rows with the CPU.
    pub(super) fn restore(&self, to: &Tex, snap: &HostSnapshot) -> Result<Vec<Upload>, String> {
        // (All pieces of a snapshot normally lie in one block: one upload, one block to hold.)
        let mut uploads: Vec<Upload> = Vec::with_capacity(1);
        for p in &snap.pieces {
            let part = to.part(p.level, p.slice).ok_or_else(|| format!("no place for {}/{}", p.level, p.slice))?;
            let chunk = p.block.chunk();
            let bytes = p.padded;
            if let Some(u) = uploads.iter_mut().find(|u| Arc::ptr_eq(&u.chunk, chunk) && u.blocks.len() == 1 && Arc::ptr_eq(&u.blocks[0], &p.block)) {
                u.parts.push((part, p.footprint));
                u.bytes += bytes;
            } else if let Some(u) = uploads.iter_mut().find(|u| Arc::ptr_eq(&u.chunk, chunk)) {
                if !u.blocks.iter().any(|b| Arc::ptr_eq(b, &p.block)) {
                    u.blocks.push(p.block.clone());
                }
                u.parts.push((part, p.footprint));
                u.bytes += bytes;
            } else {
                uploads.push(Upload { chunk: chunk.clone(), parts: vec![(part, p.footprint)], bytes, blocks: vec![p.block.clone()] });
            }
        }
        Ok(uploads)
    }

    /// Rows of nothing, for pieces whose bytes never came.
    pub(super) fn blank(&self, to: &Tex, layout: &Layout, pieces: &[(u32, u32)]) -> Option<Upload> {
        let most = pieces.iter().map(|&(level, _)| Rows::of(layout, level, PITCH).bytes()).max()?;
        let (chunk, at) = self.room(most, false).map_err(|why| self.failed(&why)).ok()?;
        // SAFETY: as in `lay`.
        unsafe { std::ptr::write_bytes((chunk.cpu + at as usize) as *mut u8, 0, most as usize) };
        let part = |&(level, slice): &(u32, u32)| Some((to.part(level, slice)?, Rows::of(layout, level, PITCH).footprint(to.desc.Format, at)));
        Some(Upload { chunk, parts: pieces.iter().filter_map(part).collect(), bytes: most, blocks: Vec::new() })
    }

    /// The parts of two textures of one file that hold the same level of the same slice.
    pub(super) fn common(old: &Tex, new: &Tex, level: u32, slice: u32) -> Option<(u32, u32)> {
        (level >= old.held).then(|| Some((old.part(level, slice)?, new.part(level, slice)?))).flatten()
    }

    /// Asks for a texture to be filled. Those of one handle are done in the order they were asked for.
    pub(super) fn send(&self, job: Job) {
        self.queue(job);
        self.wake();
    }

    /// The same without waking who does it, for one who has the files' books: he does that behind them ([`Self::wake`]).
    pub(super) fn queue(&self, job: Job) {
        lock(&self.jobs).rest.push_back(job);
    }

    /// Asks for a texture that left the card to be copied into its RAM snapshot.
    pub(super) fn send_capture(&self, capture: Capture) {
        lock(&self.captures).push_back(capture);
        self.wake();
    }

    /// Some snapshot copies for one list.
    fn next_captures(&self) -> Vec<Capture> {
        let mut all = lock(&self.captures);
        let (mut n, mut bytes) = (0, 0u64);
        while n < all.len().min(64) && (n == 0 || bytes < AT_ONCE) {
            bytes += all[n].snap.bytes;
            n += 1;
        }
        all.drain(..n).collect()
    }

    fn captures_empty(&self) -> bool {
        lock(&self.captures).is_empty()
    }

    pub(super) fn wake(&self) {
        // SAFETY: our event.
        let _ = unsafe { SetEvent(self.woken[0].0) };
        if crate::engine::order::stream_yield_active() && self.jobs_urgent_or_full() {
            crate::engine::order::wake_stream_yield();
        }
    }

    /// Somebody stands still for a texture of one of the handles that `wanted` says: it goes before the rest, with what it builds on (whatever comes
    /// before it for the same handle, and whatever fills a texture it takes levels from, or is). Whether there is such a one that is not on its way yet.
    pub(super) fn first(&self, mut wanted: impl FnMut(u64) -> bool) -> bool {
        let found = {
            let mut jobs = lock(&self.jobs);
            let mut goes = vec![false; jobs.rest.len()];
            let (mut handles, mut textures) = (Vec::new(), Vec::new());
            for (job, goes) in jobs.rest.iter().zip(&mut goes).rev() {
                *goes = handles.contains(&job.handle) || textures.contains(&Arc::as_ptr(&job.into)) || wanted(job.handle);
                if *goes {
                    handles.push(job.handle);
                    textures.push(Arc::as_ptr(&job.into));
                    textures.extend(job.kept.as_ref().map(|(old, _)| Arc::as_ptr(old)));
                }
            }
            if !handles.is_empty() {
                let all = std::mem::take(&mut jobs.rest);
                for (job, goes) in all.into_iter().zip(goes) {
                    if goes { &mut jobs.first } else { &mut jobs.rest }.push_back(job);
                }
            }
            !handles.is_empty() || jobs.first.iter().any(|j| wanted(j.handle))
        };
        if found {
            self.wake();
        }
        found
    }

    /// Somebody begins to stand still for a texture, until what this returns is gone.
    pub(super) fn waits(&self) -> impl Drop + '_ {
        struct Waits<'a>(&'a AtomicU32);
        impl Drop for Waits<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, SeqCst);
            }
        }
        self.waited.fetch_add(1, SeqCst);
        Waits(&self.waited)
    }

    /// Whether any thread is waiting in [`Files::wait`] right now.
    pub(super) fn has_waiters(&self) -> bool {
        atomic::fence(SeqCst);
        self.waited.load(Relaxed) > 0
    }

    /// Whether urgent jobs are waiting or regular texture jobs have reached a full in-play batch.
    pub(super) fn jobs_urgent_or_full(&self) -> bool {
        let jobs = lock(&self.jobs);
        !jobs.first.is_empty() || jobs.rest.len() >= many()
    }

    /// Whether any kept texture is waiting in `seen_again` for heap promotion from `MINIMUM` to `NORMAL`.
    pub(super) fn has_promotes(&self) -> bool {
        self.seen_again_pending.load(Acquire)
    }

    #[cfg(test)]
    pub(super) fn lists_copied(&self) -> u64 {
        self.counts.lists.load(Relaxed)
    }

    /// Jobs for one list. (Those somebody stands still for have one of their own: it is short.)
    fn next(&self) -> Vec<Job> {
        let mut jobs = lock(&self.jobs);
        let Jobs { first, rest } = &mut *jobs;
        let jobs = if first.is_empty() { rest } else { first };
        let (mut n, mut bytes) = (0, 0);
        let most = jobs.len().min(many());
        while n < most && bytes < AT_ONCE {
            bytes += jobs[n].uploads.iter().map(|u| u.bytes).sum::<u64>();
            n += 1;
        }
        jobs.drain(..n).collect()
    }

    /// Sends a flight that has ended, and says which value the fence has when it is done.
    fn execute(&self, lists: &Lists) -> Result<u64, SubmitError> {
        let mut sent = lock(&self.sent);
        // SAFETY: closed lists of our own; whoever sends them keeps them and what they name until the fence has come so far.
        unsafe {
            lists.send(&self.queue).map_err(SubmitError::Before)?;
            self.queue.Signal(&self.fence, *sent + 1).map_err(|e| SubmitError::Submitted(err("the files' signal")(e)))?;
        }
        *sent += 1;
        self.counts.lists.fetch_add(1, Relaxed);
        Ok(*sent)
    }

    /// The rows of a level (the file's) as the card has them, slice after slice without gaps. Waits for the card.
    pub(super) fn read(&self, from: &Tex, layout: &Layout, level: u32) -> Option<Vec<u8>> {
        let read = || -> Result<Vec<u8>, String> {
            let made = from.there().ok_or("no texture")?;
            let texture = &made.resource;
            let r = Rows::of(layout, level, PITCH);
            let step = r.bytes().next_multiple_of(PLACEMENT);
            let slices = tiles::slices(layout);
            let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let desc = buffer_desc(step * u64::from(slices), D3D12_RESOURCE_FLAG_NONE);
            let mut to: Option<ID3D12Resource> = None;
            // SAFETY: a buffer with room for every slice's rows, read when the list that fills it has run.
            unsafe {
                self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut to).map_err(err("a buffer to read"))?;
                let to = to.ok_or("no buffer to read")?;
                let mut lists = Lists::new(&self.device)?;
                lists.begin()?;
                for slice in 0..slices {
                    let part = from.part(level, slice).ok_or("a level it does not have")?;
                    let rows = r.footprint(from.desc.Format, step * u64::from(slice));
                    lists.list().CopyTextureRegion(&of_rows(&to, rows), 0, 0, 0, &of_part(texture, part), None);
                }
                lists.end()?;
                let value = self.execute(&lists).map_err(SubmitError::into_string)?;
                self.fence.SetEventOnCompletion(value, HANDLE::default()).map_err(err("the wait for a read"))?;
                let mut p = std::ptr::null_mut();
                to.Map(0, None, Some(&mut p)).map_err(err("the mapping of a read"))?;
                let mut all = Vec::with_capacity((u64::from(r.row) * u64::from(r.rows * r.depth * slices)) as usize);
                for slice in 0..slices as usize {
                    for row in 0..(r.rows * r.depth) as usize {
                        all.extend_from_slice(std::slice::from_raw_parts(p.cast::<u8>().add(slice * step as usize + row * r.pitch as usize), r.row as usize));
                    }
                }
                self.counts.read_back.fetch_add(1, Relaxed);
                Ok(all)
            }
        };
        read().map_err(|why| self.failed(&format!("read back: {why}"))).ok()
    }

    pub(super) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (all, free) = self.memory();
        let (beside, _) = self.memory_beside();
        let (heaps, small) = {
            let h = lock(&self.heaps);
            (h[1].iter().flatten().count(), h[0].iter().flatten().count())
        };
        let [unseen, _] = self.by_rank();
        let room = lock(&self.room).all.len();
        let (snapshot_bytes, snapshot_used) = self.snapshot_stats();
        // (Only where there were any: without the part the line is as it was.)
        let again = match n(&c.again) {
            0 => String::new(),
            again => format!("; {again} of those made took over the object one like them had left, {} wait for the next", lock(&self.spares).len()),
        };
        format!(
            "{} textures there with {} MiB in {heaps} heaps and {small} small ones ({} MiB, {} free); {} made in {:.0} ms ({} failed); {} lists copied {} MiB in {} parts and {} \
             from older textures; {room} buffers for rows, {} waits for room; {} read back; {} moved with {} MiB, {} heaps emptied so, {} not, {} left as they are for want of room elsewhere; \
             {} heaps made in {:.0} ms, the longest {:.1}; {} MiB of heaps with nothing in them that is shown, which go first when the card is short of memory ({} times one was \
             told); {} MiB of heaps beside the card, {} MiB moved out by Windows; \
             GPU-visible snapshots {} MiB ({} MiB used){}",
            n(&c.alive),
            n(&c.alive_bytes) >> 20,
            all >> 20,
            free >> 20,
            n(&c.made),
            n(&c.making) as f64 / 1000.0,
            c.failed.load(Relaxed),
            n(&c.lists),
            n(&c.uploaded) >> 20,
            n(&c.parts),
            n(&c.parts_kept),
            n(&c.waits),
            n(&c.read_back),
            n(&c.moved),
            n(&c.moved_bytes) >> 20,
            n(&c.emptied),
            n(&c.stubborn),
            n(&c.no_room),
            n(&c.heaps),
            n(&c.heaps_took) as f64 / 1000.0,
            n(&c.heaps_most) as f64 / 1000.0,
            unseen >> 20,
            n(&c.ranked),
            beside >> 20,
            super::strayed::bytes() >> 20,
            snapshot_bytes >> 20,
            snapshot_used >> 20,
            again,
        )
    }
}

fn of_part(texture: &ID3D12Resource, part: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    location(texture, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part })
}
fn of_rows(buffer: &ID3D12Resource, rows: D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> D3D12_TEXTURE_COPY_LOCATION {
    location(buffer, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: rows })
}
fn location(resource: &ID3D12Resource, kind: D3D12_TEXTURE_COPY_TYPE, what: D3D12_TEXTURE_COPY_LOCATION_0) -> D3D12_TEXTURE_COPY_LOCATION {
    // SAFETY: the interface's own pointer, borrowed for a call during which the caller's lives.
    let borrowed = unsafe { std::mem::transmute::<usize, ManuallyDrop<Option<ID3D12Resource>>>(resource.as_raw() as usize) };
    D3D12_TEXTURE_COPY_LOCATION { pResource: borrowed, Type: kind, Anonymous: what }
}

/// What the card is through with.
pub(super) enum Done {
    Filled(Job),
    /// The job's copies did not complete: its destination must not be shown or kept.
    Failed(Job),
    /// The texture lies elsewhere now: whoever shows it shows that.
    Moved(Arc<Tex>),
    /// A texture that left the card has been copied into its RAM snapshot (or could not be).
    Captured(Captured),
}

/// A list on its way: the fence's value when it is done, what it does, what it was recorded with, and all it names.
struct Flight {
    value: u64,
    jobs: Vec<Job>,
    moves: Vec<(Arc<Tex>, Arc<Made>)>,
    captures: Vec<Captured>,
    recorded: Recorded,
    _held: Vec<Arc<Made>>,
}

type Recorded = Lists;

/// Why a list could not be sent, and whether it may have been submitted before the failure.
enum SubmitError {
    Before(String),
    Submitted(String),
}

impl SubmitError {
    fn into_string(self) -> String {
        match self {
            SubmitError::Before(why) | SubmitError::Submitted(why) => why,
        }
    }
}

/// Why a recorded list is over: before submission its resources may go at once, after submission they must live on while the device does.
enum Failure {
    Before(String),
    Submitted(String, Recorded),
}

impl Failure {
    fn into_parts(self) -> (String, Option<Recorded>) {
        match self {
            Failure::Before(why) => (why, None),
            Failure::Submitted(why, recorded) => (why, Some(recorded)),
        }
    }
}

/// Records the copies of some jobs; `held`: what lists that name it need to live.
fn fill(card: &Card, lists: &mut Lists, jobs: &[Job], held: &mut Vec<Arc<Made>>) {
    let c = &card.counts;
    // Textures these lists wrote since the last order among them.
    let mut written: Vec<usize> = Vec::new();
    for job in jobs {
        let Some(into) = job.into.there() else {
            job.into.mark_failed();
            continue;
        };
        let older = match &job.kept {
            Some((old, parts)) => match old.there() {
                Some(made) => Some((made, parts)),
                None => {
                    // A destination built on a texture that failed (or vanished) cannot be complete.
                    job.into.mark_failed();
                    continue;
                }
            },
            None => None,
        };
        // SAFETY: the list names textures and buffers the jobs and `held` hold, which are kept until it has run.
        unsafe {
            if let Some((old, parts)) = older {
                // (The older one may have been filled a moment ago, in this list.)
                if lists.cheap() || written.contains(&(old.resource.as_raw() as usize)) {
                    if !lists.order(true) {
                        return;
                    }
                    written.clear();
                }
                for &(from, to) in parts {
                    lists.list().CopyTextureRegion(&of_part(&into.resource, to), 0, 0, 0, &of_part(&old.resource, from), None);
                }
                c.parts_kept.fetch_add(parts.len() as u64, Relaxed);
                held.push(old);
            }
            for u in &job.uploads {
                for (part, rows) in &u.parts {
                    lists.list().CopyTextureRegion(&of_part(&into.resource, *part), 0, 0, 0, &of_rows(&u.chunk.resource, *rows), None);
                }
                c.parts.fetch_add(u.parts.len() as u64, Relaxed);
                c.uploaded.fetch_add(u.bytes, Relaxed);
            }
        }
        written.push(into.resource.as_raw() as usize);
        held.push(into);
    }
}

/// Records the copies of textures that left the card into their GPU-visible RAM snapshots.
fn fill_captures(card: &Card, lists: &mut Lists, captures: &[(Capture, Arc<Made>)], held: &mut Vec<Arc<Made>>) {
    let c = &card.counts;
    for (cap, made) in captures {
        // (Lists before this one filled the textures, and it only reads them: where an order costs a call there is none to be had.)
        if lists.cheap() && !lists.order(true) {
            return;
        }
        // SAFETY: the list names the texture and its snapshot buffer, both held until the list has run.
        unsafe {
            let mut parts = 0u64;
            for p in &cap.snap.pieces {
                let Some(part) = cap.tex.part(p.level, p.slice) else { continue };
                lists.list().CopyTextureRegion(&of_rows(&p.block.chunk().resource, p.footprint), 0, 0, 0, &of_part(&made.resource, part), None);
                parts += 1;
            }
            c.parts.fetch_add(parts, Relaxed);
            c.uploaded.fetch_add(cap.snap.bytes, Relaxed);
        }
        held.push(made.clone());
    }
}

/// `XIAOHU_NATIVE_SKIP_UNFILLED_MOVE=1` (off by default): skip compacting/moving a texture before its fill copy has been submitted.
fn skip_unfilled_move() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_SKIP_UNFILLED_MOVE"))
}

fn may_move(filled: bool, skip_unfilled: bool) -> bool {
    !skip_unfilled || filled
}

/// The thread that sends textures to the card and says when they are there.
#[derive(Default)]
pub(super) struct Worker {
    flights: VecDeque<Flight>,
    idle: Vec<Recorded>,
    tidied: Option<Instant>,
    /// Which part of the heaps was looked at last ([`PARTS`]).
    part: usize,
}

impl Worker {
    /// Sends what is to be sent, and gives `done` every job the card is through with, in their order. Whether it tidied up.
    pub(super) fn turn(&mut self, card: &Card, done: &mut dyn FnMut(Done)) -> bool {
        // (What the card is through with makes room for more. A card that is gone says it is through with everything.)
        // SAFETY: a plain query.
        self.land(card, unsafe { card.fence.GetCompletedValue() }, done);
        card.promotes();
        while self.flights.len() < FLYING + usize::from(!lock(&card.jobs).first.is_empty()) {
            // (Snapshots of evicted textures go ahead of the rest, so their VRAM comes back soon.)
            let first_jobs = !lock(&card.jobs).first.is_empty();
            if !first_jobs && !card.captures_empty() && self.flights.len() < FLYING {
                let captures = card.next_captures();
                let mut ready = Vec::with_capacity(captures.len());
                for cap in captures {
                    match cap.tex.there() {
                        Some(made) => ready.push((cap, made)),
                        None => done(Done::Captured(Captured { name: cap.name, key: cap.key, snap: None, why: Some("not on the card".into()), held_bytes: cap.held_bytes, tick: cap.tick })),
                    }
                }
                if ready.is_empty() {
                    continue;
                }
                let mut held = Vec::new();
                match self.record(card, |lists| fill_captures(card, lists, &ready, &mut held)) {
                    Ok((value, recorded)) => {
                        let finished = ready
                            .into_iter()
                            .map(|(c, _)| Captured { name: c.name, key: c.key, snap: Some(c.snap), why: None, held_bytes: c.held_bytes, tick: c.tick })
                            .collect();
                        self.flights.push_back(Flight { value, jobs: Vec::new(), moves: Vec::new(), captures: finished, recorded, _held: held });
                    }
                    Err(failure) => {
                        let (why, recorded) = failure.into_parts();
                        let submitted = recorded.is_some();
                        card.failed(&why);
                        self.land(card, u64::MAX, done);
                        let mut made = held;
                        let mut snaps = Vec::new();
                        for (c, m) in ready {
                            made.push(m);
                            snaps.push(c.snap);
                            done(Done::Captured(Captured { name: c.name, key: c.key, snap: None, why: Some(why.clone()), held_bytes: c.held_bytes, tick: c.tick }));
                        }
                        if submitted {
                            if let Some(recorded) = recorded {
                                card.retain_if_live(vec![recorded]);
                            }
                            card.retain_if_live(made);
                            card.retain_if_live(snaps);
                        }
                    }
                }
                continue;
            }
            let jobs = card.next();
            if jobs.is_empty() {
                break;
            }
            // (What cannot be sent is over as well: its handle must not wait for it.)
            let mut held = Vec::new();
            match self.record(card, |lists| fill(card, lists, &jobs, &mut held)) {
                Ok((value, recorded)) => {
                    for j in &jobs {
                        j.into.mark_filled();
                    }
                    self.flights.push_back(Flight { value, jobs, moves: Vec::new(), captures: Vec::new(), recorded, _held: held });
                }
                Err(failure) => {
                    let (why, recorded) = failure.into_parts();
                    let submitted = recorded.is_some();
                    card.failed(&why);
                    let mut chunks = Vec::new();
                    let mut blocks = Vec::new();
                    for j in &jobs {
                        for u in &j.uploads {
                            chunks.push(u.chunk.clone());
                            blocks.extend(u.blocks.iter().cloned());
                        }
                    }
                    self.land(card, u64::MAX, done);
                    jobs.into_iter().for_each(|j| {
                        j.into.mark_failed();
                        done(Done::Failed(j));
                    });
                    if submitted {
                        if let Some(recorded) = recorded {
                            card.retain_if_live(vec![recorded]);
                        }
                        card.retain_if_live(held);
                        card.retain_if_live(chunks);
                        card.retain_if_live(blocks);
                    }
                }
            }
        }
        // (What only tidies up does not get in the way of who stands still.)
        if self.flights.len() < 2 && card.waited.load(Relaxed) == 0 {
            self.moves(card);
        }
        // SAFETY: a plain query. (A card that is gone says it is through with everything.)
        let reached = unsafe { card.fence.GetCompletedValue() };
        self.land(card, reached, done);
        card.buries();
        let tidy = self.tidied.is_none_or(|t| t.elapsed() >= TIDY);
        if tidy {
            self.tidied = Some(Instant::now());
            Self::tidy(card);
            if has_ranks() {
                self.part = self.part.wrapping_add(1);
                card.ranks(self.part);
            }
        }
        tidy
    }

    /// Whether the oldest in-flight copy batch has already completed on the GPU and is ready to be retired.
    pub(super) fn has_completed(&self, card: &Card) -> bool {
        // SAFETY: a plain fence query.
        self.flights.front().is_some_and(|f| unsafe { card.fence.GetCompletedValue() } >= f.value)
    }

    /// Whether the card has nothing to do for us.
    #[cfg(test)]
    pub(super) fn idle(&self, card: &Card) -> bool {
        self.flights.is_empty() && lock(&card.jobs).none() && lock(&card.moves).is_empty() && card.captures_empty()
    }

    /// Sends some textures to other places.
    fn moves(&mut self, card: &Card) {
        let some = card.next_moves();
        if some.is_empty() {
            return;
        }
        // (Copies of whole textures nobody writes. What was in their places before is of no interest.)
        let (mut moves, mut held) = (Vec::with_capacity(some.len()), Vec::with_capacity(some.len()));
        let skip_unfilled = skip_unfilled_move();
        for (t, why) in some {
            let Some(old) = t.there() else { continue };
            if !may_move(t.is_filled(), skip_unfilled) {
                if why == Moves::Together {
                    card.stays(old.place);
                }
                continue;
            }
            // (Its heap was given up meanwhile: then there is no reason to move.)
            if why == Moves::Together && !card.closes(old.place) {
                continue;
            }
            match t.make(Some(why)) {
                Some(new) => {
                    held.push(old);
                    moves.push((t, new));
                }
                None if why == Moves::Together => card.stays(old.place),
                None => {}
            }
        }
        if moves.is_empty() {
            return;
        }
        // SAFETY: two textures of one description each; both are held until the list has run.
        let copies = |lists: &mut Lists| held.iter().zip(&moves).for_each(|(old, (_, new))| unsafe { lists.list().CopyResource(&new.resource, &old.resource) });
        match self.record(card, copies) {
            Ok((value, recorded)) => self.flights.push_back(Flight { value, jobs: Vec::new(), moves, captures: Vec::new(), recorded, _held: held }),
            Err(failure) => {
                let (why, recorded) = failure.into_parts();
                card.failed(&why);
                if let Some(recorded) = recorded {
                    card.retain_if_live(vec![recorded]);
                    card.retain_if_live(held);
                    card.retain_if_live(moves);
                }
            }
        }
    }

    /// Everything until the fence's value `reached` is done.
    fn land(&mut self, card: &Card, reached: u64, done: &mut dyn FnMut(Done)) {
        while let Some(front) = self.flights.front() {
            if front.value > reached {
                break;
            }
            let f = self.flights.pop_front().expect("just seen");
            let Flight { value, jobs, moves, captures, recorded, _held } = f;
            if reached == u64::MAX {
                // A normal query reports UINT64_MAX after device removal; an error path forces this wait to drain prior flights.
                // Only a successful wait on a live device confirms completion.
                // SAFETY: our fence; without an event the call returns when it has come so far.
                let waited = unsafe { card.fence.SetEventOnCompletion(value, HANDLE::default()) }.is_ok();
                // SAFETY: a plain device query.
                let alive = unsafe { card.device.GetDeviceRemovedReason() }.is_ok();
                if !waited || !alive {
                    // Completion could not be confirmed: none of these copies count. Keep the GPU's allocator and resources
                    // while the device lives; a gone device frees them.
                    let mut chunks = Vec::new();
                    let mut blocks = Vec::new();
                    for j in &jobs {
                        for u in &j.uploads {
                            chunks.push(u.chunk.clone());
                            blocks.extend(u.blocks.iter().cloned());
                        }
                    }
                    let mut snaps = Vec::new();
                    for c in captures {
                        if let Some(snap) = c.snap {
                            snaps.push(snap);
                        }
                        done(Done::Captured(Captured { name: c.name, key: c.key, snap: None, why: Some("completion could not be confirmed".into()), held_bytes: c.held_bytes, tick: c.tick }));
                    }
                    jobs.into_iter().for_each(|j| {
                        j.into.mark_failed();
                        done(Done::Failed(j));
                    });
                    card.retain_if_live(vec![recorded]);
                    card.retain_if_live(snaps);
                    card.retain_if_live(_held);
                    card.retain_if_live(moves);
                    card.retain_if_live(chunks);
                    card.retain_if_live(blocks);
                    continue;
                }
            }
            jobs.into_iter().for_each(|j| done(Done::Filled(j)));
            for c in captures {
                done(Done::Captured(c));
            }
            for (t, new) in moves {
                card.counts.moved.fetch_add(1, Relaxed);
                card.counts.moved_bytes.fetch_add(new.place.bytes, Relaxed);
                *lock(&t.made) = Stand::There(new);
                done(Done::Moved(t));
            }
            self.idle.push(recorded);
        }
    }

    fn record(&mut self, card: &Card, what: impl FnOnce(&mut Lists)) -> Result<(u64, Recorded), Failure> {
        // (Of those that are idle the last run is over.)
        let mut lists = self.idle.pop().map_or_else(|| Lists::new(&card.device), Ok).map_err(Failure::Before)?;
        lists.begin().map_err(Failure::Before)?;
        what(&mut lists);
        lists.end().map_err(Failure::Before)?;
        match card.execute(&lists) {
            Ok(value) => Ok((value, lists)),
            Err(SubmitError::Before(why)) => Err(Failure::Before(why)),
            Err(SubmitError::Submitted(why)) => Err(Failure::Submitted(why, lists)),
        }
    }

    /// Gives back what nobody has used for a while.
    fn tidy(card: &Card) {
        // (What nobody uses for a moment is what the next textures come with; but not where Windows has nothing left to give.)
        Self::tidy_since(card, if promise::is_in_doubt() { KEPT / 10 } else { KEPT });
    }

    /// `since`: rows' buffers nobody has used for so long go.
    fn tidy_since(card: &Card, since: Duration) {
        card.spares_go(since.min(SPARE_STAYS));
        let mut gone = Vec::new();
        if !card.keep_heaps.load(Relaxed) {
            let refused = promise::is_in_doubt();
            let short = card.short.load(Relaxed) || refused;
            // (While the textures move into new heaps none of the old ones stays, nor while some leave the card for want of room, nor while Windows
            // has something of ours outside, refuses us memory, or somebody (generated pictures, too) waits for some.)
            let waits = since.is_zero() || card.want_free.load(Relaxed) > 0;
            let leaving = limit::beside() && card.left.load(Relaxed) < 0;
            let one_stays = card.moving().is_none() && !leaving && !super::unseen::is_in_the_way() && !refused && !waits;
            for (kind, heaps) in lock(&card.heaps).iter_mut().enumerate() {
                let mut spare = one_stays;
                for h in heaps {
                    let Some(is) = h.as_mut().filter(|h| h.empty.is_some()) else { continue };
                    let mut one = spare && is.bytes == HEAP[kind];
                    let had = one;
                    card.counts.emptied.fetch_add(u64::from(is.closing.is_some()), Relaxed);
                    if is.goes(short, &mut one) {
                        gone.extend(h.take());
                    } else if had && !one {
                        spare = false;
                    }
                }
            }
            card.choose();
        }
        let chunks = {
            let mut room = lock(&card.room);
            // (Asked for with nought, all goes that can.)
            let left = || ram::now().map_or(0, |ram| ram.free.min(ram.promise));
            let kept = if since.is_zero() { CHUNKS_KEPT } else { chunks_kept(gently(), ram::is_careful(), left()) };
            if room.used.is_some_and(|u| u.elapsed() >= since) && room.all.len() > kept {
                room.now = None;
                let (free, held): (Vec<_>, Vec<_>) = room.all.drain(..).partition(|c| Arc::strong_count(c) == 1);
                let mut free = free.into_iter();
                room.all = held;
                room.all.extend(free.by_ref().take(kept));
                free.collect()
            } else {
                Vec::new()
            }
        };
        // (What is kept in RAM has a thread of its own for that, unless somebody waits for memory now.)
        if since.is_zero() {
            card.snapshot_trim();
        }
        let (beside, gone): (Vec<_>, Vec<_>) = gone.into_iter().partition(|h: &Heap| h.beside);
        {
            let mut going = lock(&card.going);
            going.extend(beside.into_iter().map(|h| (h.bytes, Goes::Heap(h))));
            going.extend(chunks.into_iter().map(|c: Arc<Chunk>| (c.bytes, Goes::Chunk(c))));
        }
        // (Outside the locks: it takes a while. What is the card's goes at once: somebody may wait for it.)
        drop(gone);
        let at_once = !gently() || since.is_zero() || promise::is_in_doubt();
        card.let_go(if at_once { u64::MAX } else { AT_A_TIME });
    }

    /// Sleeps until there is something to do.
    pub(super) fn wait(&self, card: &Card) {
        if let Some(f) = self.flights.front() {
            // SAFETY: our fence and event.
            let _ = unsafe { card.fence.SetEventOnCompletion(f.value, card.woken[1].0) };
        }
        // SAFETY: our events.
        unsafe { WaitForMultipleObjects(&[card.woken[0].0, card.woken[1].0], false, NAP.as_millis() as u32) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::files_tiles::tests::{described, painted};
    use super::super::testgpu::Gpu;
    use super::*;

    #[test]
    fn heaps_nobody_looks_at_go_first() {
        let of = |shown_mib: u64, used_mib: u64| rank(shown_mib << 20, used_mib << 20);
        let n = D3D12_RESIDENCY_PRIORITY_NORMAL;
        let n1 = D3D12_RESIDENCY_PRIORITY(n.0 + 1);
        let n2 = D3D12_RESIDENCY_PRIORITY(n.0 + 2);
        // Only a heap with nothing in view goes to MINIMUM; anything in view never ranks below NORMAL.
        assert_eq!([of(0, 32), of(1, 32), of(15, 32), of(16, 32), of(31, 32), of(32, 32)], [D3D12_RESIDENCY_PRIORITY_MINIMUM, n, n, n1, n1, n2]);
        // Share is by used bytes, not heap size: a 32 MiB heap with 4 MiB of active textures (0 kept) ranks at the top step, never below NORMAL.
        assert_eq!([of(4, 4), of(2, 4), of(1, 4)], [n2, n1, n]);
        // (Windows reads them without a sign.)
        assert!((n2.0 as u32) < D3D12_RESIDENCY_PRIORITY_HIGH.0 as u32);
    }

    /// A full heap of far textures and one with a few near ones: Windows is to take the first one first, and what comes goes to its like.
    #[test]
    fn a_heap_of_far_textures_goes_before_one_of_near_ones() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        // 512x512 both: one that is near, and the third level of a file's four times as wide.
        let (near, far) = (described(3, 512, 512, 1, 10, 98), described(3, 2048, 2048, 1, 12, 98));
        let one = |k: &Key, first: u32| {
            let t = Tex::new(&card, k, &tiles::layout(k).expect("a layout"), first);
            assert!(t.there().is_some());
            t
        };
        let told = || lock(&card.heaps)[1].iter().flatten().map(|h| h.counts.0 - D3D12_RESIDENCY_PRIORITY_NORMAL.0).collect::<Vec<_>>();
        let look = || (0..2 * PARTS).for_each(|part| card.ranks(part));
        let mut all = vec![one(&far, 2)];
        while card.memory().1 >= all[0].bytes() {
            all.push(one(&far, 2));
        }
        (0..20).for_each(|_| all.push(one(&near, 0)));
        assert_eq!((card.memory().0, told()), (2 * HEAP[1], vec![0, 0]), "{}", card.line());
        // As it was: all of either is in view, so both count as much.
        card.by_heat.store(false, Relaxed);
        card.short.store(true, Relaxed);
        look();
        assert_eq!(told(), [2, 2]);
        card.by_heat.store(true, Relaxed);
        look();
        assert_eq!(told(), [1, 2]);
        look();
        assert_eq!(told(), [1, 2], "and it stays so");
        // Where one of the far ones went a near one does not go, but where there is no other place any one does, before a heap is made.
        all.remove(0);
        card.buries();
        lock(&card.heaps)[1][0].as_ref().expect("the first heap").step.store(0, Relaxed);
        let heap_of = |t: &Arc<Tex>| t.there().expect("a texture").place.heap;
        all.push(one(&near, 0));
        assert_eq!(heap_of(all.last().expect("one")), 1);
        all.push(one(&far, 2));
        assert_eq!(heap_of(all.last().expect("one")), 0);
        all.push(one(&far, 2));
        assert_eq!((heap_of(all.last().expect("one")), card.memory().0), (1, 2 * HEAP[1]));
        // Room again: all are alike.
        card.short.store(false, Relaxed);
        look();
        assert_eq!(told(), [0, 0]);
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0), "{:?}", lock(&card.failures));
    }

    #[test]
    fn heaps_with_a_volume_in_view_stay_and_only_so_many() {
        const MIB: u64 = 1 << 20;
        let n = D3D12_RESIDENCY_PRIORITY_NORMAL;
        // Without it all is as it was: the ranks of a short card, and none on a card with room.
        for (shown, used) in [(0, 32), (1, 32), (16, 32), (32, 32)] {
            assert_eq!(rank_with(false, true, shown * MIB, used * MIB), rank(shown * MIB, used * MIB));
            assert_eq!(rank_with(false, false, shown * MIB, used * MIB), n);
        }
        // A volume in view: above every other texture of the files, not above a larger picture; with nothing in view it is like the others.
        let firm = rank_with(true, false, MIB, 32 * MIB);
        assert_eq!(firm, rank_with(true, true, MIB, 32 * MIB));
        assert!(firm.0 as u32 > rank(32 * MIB, 32 * MIB).0 as u32 && firm.0 as u32 <= super::super::card::as_a_picture(64 * MIB).0 as u32);
        assert_eq!([rank_with(true, true, 0, 32 * MIB), rank_with(true, false, 0, 32 * MIB)], [D3D12_RESIDENCY_PRIORITY_MINIMUM, n]);
        // At most so many bytes; one that counts so already goes on.
        assert!(firm_fits(224 * MIB, 32 * MIB, false) && !firm_fits(225 * MIB, 32 * MIB, false) && firm_fits(256 * MIB, 32 * MIB, true));
        if std::env::var_os("XIAOHU_NATIVE_VOLUMES_STAY").is_none() {
            assert!(!volumes_stay());
        }
    }

    #[test]
    fn ordinary_memory_goes_a_little_at_a_time_and_buffers_stay_where_there_is_plenty() {
        let mut going: VecDeque<(u64, u32)> = (0..5).map(|n| (16 << 20, n)).collect();
        assert_eq!(first_of(&mut going, AT_A_TIME), [0, 1]);
        // One larger than that goes by itself.
        going.push_front((900 << 20, 9));
        assert_eq!(first_of(&mut going, AT_A_TIME), [9]);
        assert_eq!(first_of(&mut going, u64::MAX), [2, 3, 4]);
        assert!(first_of(&mut going, u64::MAX).is_empty());
        let kept = [(true, false, PLENTY), (true, false, PLENTY - 1), (true, true, PLENTY), (false, false, PLENTY)];
        assert_eq!(kept.map(|(gently, careful, left)| chunks_kept(gently, careful, left)), [CHUNKS, CHUNKS_KEPT, CHUNKS_KEPT, CHUNKS_KEPT]);
    }

    #[test]
    fn stretches_are_dealt_out_the_shortest_first_and_join_again() {
        let mut s = Stretches::of(100);
        assert_eq!((s.take(30), s.take(10), s.take(40), s.take(30)), (Some(0), Some(30), Some(40), None));
        s.give(0, 30);
        s.give(40, 40);
        // 0..30, 40..100: the shortest that is long enough.
        assert_eq!((s.longest(), s.take(25), s.take(5)), (60, Some(0), Some(25)));
        s.give(30, 10);
        assert_eq!((s.longest(), s.free.clone()), (70, BTreeMap::from([(30, 70)])));
        s.give(25, 5);
        s.give(0, 25);
        assert_eq!((s.longest(), s.free.clone()), (100, BTreeMap::from([(0, 100)])));
        assert_eq!(s.take(100), Some(0));
        assert_eq!((s.longest(), s.take(1)), (0, None));
        let mut a = Stretches::of(128);
        assert_eq!(a.take_aligned(30, 16), Some(0));
        assert_eq!(a.take_aligned(20, 16), Some(32));
        assert_eq!(a.take_aligned(16, 16), Some(64));
        assert_eq!((a.longest(), a.free.clone()), (48, BTreeMap::from([(30, 2), (52, 12), (80, 48)])));
        assert_eq!(a.take_aligned(40, 16), Some(80));
        assert_eq!(a.take_aligned(40, 16), None);
        a.give(0, 30);
        a.give(32, 20);
        a.give(64, 16);
        a.give(80, 40);
        assert_eq!((a.longest(), a.free.clone()), (128, BTreeMap::from([(0, 128)])));
    }

    /// An evicted texture is copied into its snapshot by the copy queue; its VRAM stays until the fence, and a block still read
    /// by a restore list is not reused.
    #[test]
    fn a_snapshot_block_lives_until_its_copy_list_is_through() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.snapshot_set_limit(64 << 20);
        let mut worker = Worker::default();
        let k = described(3, 256, 256, 1, 9, 98);
        let l = Arc::new(tiles::layout(&k).expect("a layout"));
        let (tiled, painted) = painted(&l, 31);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let t = Tex::new(&card, &k, &l, 0);
        let pieces = read.pieces((0, l.desc.mips)).0;
        let (upload, done) = card.lay(&t, &read, &pieces).expect("room");
        assert_eq!(done.len(), pieces.len());
        card.send(Job { handle: 1, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
        assert_eq!(settle(&card, &mut worker), [1]);
        // Capture its detiled rows from VRAM by the copy queue while the queue is blocked.
        let snap = card.capture_snapshot(&t, &l, &mut || false).expect("a snapshot");
        let snap_bytes = snap.bytes;
        let t_bytes = t.bytes();
        let name = Name { path: 1, index: 2, first: 0 };
        let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("a fence");
        unsafe { card.queue.Wait(&gate, 1) }.expect("a wait");
        card.send_capture(Capture { name, key: k, tex: t.clone(), snap, held_bytes: t_bytes, tick: 7 });
        let mut captured = None;
        worker.turn(&card, &mut |d| {
            if let Done::Captured(c) = d {
                captured = Some(c);
            }
        });
        assert_eq!(worker.flights.len(), 1);
        // The caller lets go of the texture before the copy finishes: the flight must keep it alive until the fence.
        drop(t);
        captured = None;
        unsafe { gate.Signal(1) }.expect("a signal");
        loop {
            worker.turn(&card, &mut |d| {
                if let Done::Captured(c) = d {
                    captured = Some(c);
                }
            });
            if worker.idle(&card) {
                break;
            }
            worker.wait(&card);
        }
        let captured = captured.expect("captured");
        assert_eq!((captured.name, captured.held_bytes, captured.tick, captured.snap.as_ref().map(|s| s.bytes)), (name, t_bytes, 7, Some(snap_bytes)));
        let snap = captured.snap.expect("snapshot");
        assert_eq!(snap.pieces.len(), pieces.len());
        // Restore it into a second texture while the copy queue is blocked, then drop the snapshot.
        let t2 = Tex::new(&card, &k, &l, 0);
        let uploads = card.restore(&t2, &snap).expect("restore");
        let first = snap.pieces[0].block.clone();
        let (first_ptr, first_at, first_len) = (first.chunk().cpu, first.offset(), first.bytes);
        let gate2: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("a fence");
        unsafe { card.queue.Wait(&gate2, 1) }.expect("a wait");
        card.send(Job { handle: 2, into: t2.clone(), uploads, kept: None, since: Instant::now() });
        worker.turn(&card, &mut |_| {});
        assert_eq!(worker.flights.len(), 1);
        drop(snap);
        drop(first);
        let second = card.snapshot_alloc(first_len).expect("another block");
        let (second_ptr, second_at) = (second.chunk().cpu, second.offset());
        assert!(second_ptr != first_ptr || second_at != first_at, "reused a range that an in-flight copy still reads");
        // SAFETY: the second block's own range.
        unsafe { std::ptr::write_bytes((second_ptr + second_at as usize) as *mut u8, 0xEE, first_len as usize) };
        // SAFETY: our fence.
        unsafe { gate2.Signal(1) }.expect("a signal");
        while !worker.idle(&card) {
            worker.wait(&card);
            worker.turn(&card, &mut |_| {});
        }
        assert_eq!(card.read(&t2, &l, 0).as_ref(), Some(&painted[&(0, 0)]));
        drop((second, t2));
        card.snapshot_trim();
        assert_eq!(card.snapshot_stats(), (0, 0));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0), "{:?}", lock(&card.failures));

    }

    fn settle(card: &Card, worker: &mut Worker) -> Vec<u64> {
        let mut done = Vec::new();
        loop {
            worker.turn(card, &mut |d| {
                if let Done::Filled(j) = d {
                    done.push(j.handle);
                }
            });
            if worker.idle(card) {
                return done;
            }
            worker.wait(card);
        }
    }

    /// Textures of the kinds there are in the files: filled by the copying queue in the layout they stay in, with levels of an older one, read back
    /// byte for byte, and their memory dealt out again; and the debug layer has nothing to say.
    #[test]
    fn textures_are_filled_and_read_back_as_they_were_painted() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        for (n, k) in [
            described(3, 512, 256, 1, 10, 98),
            described(3, 256, 256, 3, 9, 71),
            described(3, 60, 36, 1, 1, 28),
            described(3, 128, 128, 6, 8, 95),
            described(4, 64, 64, 32, 7, 28),
            described(3, 2048, 2048, 1, 12, 98),
        ]
        .into_iter()
        .enumerate()
        {
            let l = tiles::layout(&k).expect("a layout");
            let (tiled, painted) = painted(&l, 77 + n as u32);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            // The levels from 2 on by themselves (of what has as many), then all, for which those are taken over.
            let first = if l.desc.mips > 4 && !tiles::volume(&l) { 2 } else { 0 };
            let old = Tex::new(&card, &k, &l, first);
            let (upload, done) = card.lay(&old, &read, &read.pieces((first, l.desc.mips)).0).expect("room");
            assert_eq!(done.len() as u32, (l.desc.mips - first) * tiles::slices(&l));
            let now = Instant::now();
            card.send(Job { handle: 1, into: old.clone(), uploads: vec![upload], kept: None, since: now });
            let new = Tex::new(&card, &k, &l, 0);
            let kept: Vec<(u32, u32)> = (first..l.desc.mips).flat_map(|m| (0..tiles::slices(&l)).map(move |s| (m, s))).filter_map(|(m, s)| Card::common(&old, &new, m, s)).collect();
            let uploads = if first > 0 { vec![card.lay(&new, &read, &read.pieces((0, first)).0).expect("room").0] } else { Vec::new() };
            card.send(Job { handle: 2, into: new.clone(), uploads, kept: Some((old.clone(), kept)), since: now });
            assert_eq!(settle(&card, &mut worker), [1, 2]);
            for level in 0..l.desc.mips {
                let want: Vec<u8> = (0..tiles::slices(&l)).flat_map(|s| painted[&(level, s)].clone()).collect();
                assert_eq!(card.read(&new, &l, level).expect("read"), want, "level {level} of {k:?}");
                assert_eq!(card.read(&old, &l, level), (level >= first).then_some(want), "level {level} of the older one");
            }
            // Views, with the file's levels.
            let mut view = [0u32; 10];
            (view[1], view[2], view[4], view[5]) = (if tiles::volume(&l) { 8 } else { 4 }, 0x1688, 1, l.desc.mips - 1);
            if l.desc.mips > 1 {
                let w = old.view(Some(&view)).expect("a view");
                assert_eq!((w[0], w[4], w[5]), (k[8], 1u32.max(first) - first, l.desc.mips - first.max(1)));
            }
            assert!(new.view(None).is_some());
            view[1] = if tiles::volume(&l) { 4 } else { 8 };
            assert!(new.view(Some(&view)).is_none(), "other dimensions");
            view[1] = 9;
            assert_eq!(new.view(Some(&view)).is_some(), l.slices == 6 && !tiles::volume(&l), "a cube");
        }
        println!("{}", card.line());
        let (all, _) = card.memory();
        settle(&card, &mut worker);
        assert_eq!(card.memory(), (all, all), "all of it is free again");
        // (Four of the older ones were asked for the two levels they do not have.)
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 4 * 2), "{:?}", lock(&card.failures));
        println!("{:?}", card.budget());
    }

    /// While the card is behind, what comes waits for the next list and goes in it together; the order stays, and nothing is lost.
    #[test]
    fn a_card_that_is_behind_gets_few_lists_with_much_in_them() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        // SAFETY: a plain creation.
        let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("a fence");
        // SAFETY: our queue and fence.
        unsafe { card.queue.Wait(&gate, 1) }.expect("a wait");
        let k = described(3, 60, 36, 1, 1, 28);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, painted) = painted(&l, 9);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let mut textures = Vec::new();
        let mut order = Vec::new();
        let mut take = |d: Done| {
            if let Done::Filled(j) = d {
                order.push(j.handle);
            }
        };
        for n in 0..200 {
            let t = Tex::new(&card, &k, &l, 0);
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            card.send(Job { handle: n, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            worker.turn(&card, &mut take);
            textures.push(t);
        }
        assert_eq!((worker.flights.len(), lock(&card.jobs).rest.len()), (FLYING, 200 - FLYING));
        // SAFETY: our fence.
        unsafe { gate.Signal(1) }.expect("a signal");
        while !worker.idle(&card) {
            worker.wait(&card);
            worker.turn(&card, &mut take);
        }
        assert_eq!(order, (0..200).collect::<Vec<u64>>());
        assert_eq!(card.counts.lists.load(Relaxed), FLYING as u64 + 1, "the rest goes in one");
        assert!(textures.iter().all(|t| card.read(t, &l, 0).as_ref() == Some(&painted[&(0, 0)])));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// One somebody stands still for goes before the rest, behind what it builds on; everything else keeps its order, and shows what it should.
    #[test]
    fn who_is_waited_for_goes_first_with_what_he_builds_on() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        // SAFETY: a plain creation.
        let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("a fence");
        // SAFETY: our queue and fence.
        unsafe { card.queue.Wait(&gate, 1) }.expect("a wait");
        let k = described(3, 256, 256, 1, 9, 71);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, painted) = painted(&l, 21);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let mut order = Vec::new();
        let mut take = |d: Done| {
            if let Done::Filled(j) = d {
                order.push(j.handle);
            }
        };
        let send = |handle: u64, first: u32, old: Option<&Arc<Tex>>| {
            let t = Tex::new(&card, &k, &l, first);
            let end = old.map_or(l.desc.mips, |o| o.held);
            let upload = card.lay(&t, &read, &read.pieces((first, end)).0).expect("room").0;
            let kept = old.map(|o| (o.clone(), (end..l.desc.mips).filter_map(|m| Card::common(o, &t, m, 0)).collect()));
            card.send(Job { handle, into: t.clone(), uploads: vec![upload], kept, since: Instant::now() });
            t
        };
        // So many are on their way already.
        for n in 0..FLYING as u64 {
            send(100 + n, 0, None);
            worker.turn(&card, &mut take);
        }
        assert!(!card.first(|h| h == 100), "it is on its way: nothing is to be done");
        let coarse = send(1, 3, None);
        send(2, 0, None);
        // Another handle shows the same texture, and finer ones are made of it for two.
        card.send(Job { handle: 3, into: coarse.clone(), uploads: Vec::new(), kept: None, since: Instant::now() });
        send(4, 0, None);
        let finer = send(3, 1, Some(&coarse));
        send(5, 0, None);
        let finest = send(3, 0, Some(&finer));
        send(6, 0, None);
        assert!(!card.first(|h| h == 77), "nobody asked for that");
        assert!(card.first(|h| h == 3) && card.first(|h| h == 3), "found again while it waits");
        // One more list than usual, and that is theirs.
        worker.turn(&card, &mut take);
        assert_eq!((worker.flights.len(), worker.flights.back().map(|f| f.jobs.len()), lock(&card.jobs).rest.len()), (FLYING + 1, Some(4), 4));
        // SAFETY: our fence.
        unsafe { gate.Signal(1) }.expect("a signal");
        while !worker.idle(&card) {
            worker.wait(&card);
            worker.turn(&card, &mut take);
        }
        let mut want: Vec<u64> = (100..100 + FLYING as u64).collect();
        want.extend([1, 3, 3, 3, 2, 4, 5, 6]);
        assert_eq!(order, want);
        for (t, from) in [(&coarse, 3), (&finer, 1), (&finest, 0)] {
            assert!((from..l.desc.mips).all(|m| card.read(t, &l, m).as_ref() == Some(&painted[&(m, 0)])), "from level {from}");
        }
        // Nothing moves while somebody waits.
        let waits = card.waits();
        lock(&card.moves).push_back((Arc::downgrade(&finest), Moves::Away(None)));
        worker.turn(&card, &mut |_| {});
        assert_eq!(lock(&card.moves).len(), 1);
        drop(waits);
        settle(&card, &mut worker);
        assert_eq!((card.counts.moved.load(Relaxed), card.read(&finest, &l, 0).as_ref()), (1, Some(&painted[&(0, 0)])));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// How long somebody stands still for the last texture of a burst, while others move together. (A measurement: `--ignored --nocapture`.)
    #[test]
    #[ignore = "a measurement"]
    fn how_long_one_is_waited_for_in_a_burst() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(false, Relaxed);
        let mut worker = Worker::default();
        let kinds = [described(3, 1024, 1024, 1, 11, 98), described(3, 512, 512, 1, 10, 98), described(3, 128, 128, 1, 8, 28)];
        let laid: Vec<_> = kinds.iter().map(|k| tiles::layout(k).expect("a layout")).collect();
        let bytes: Vec<_> = laid.iter().map(|l| painted(l, 5).0).collect();
        let kind = |n: u64| if n % 8 == 0 { 0 } else if n % 2 == 0 { 1 } else { 2 };
        let make = |n: u64, handle: u64| {
            let (k, l) = (&kinds[kind(n)], &laid[kind(n)]);
            let t = Tex::new(&card, k, l, 0);
            let read = Read { bytes: &bytes[kind(n)], offset: 0, image: l, shift: 0 };
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            (t.clone(), Job { handle, into: t, uploads: vec![upload], kept: None, since: Instant::now() })
        };
        for moving in [false, true] {
            let (mut most, mut all, mut whole) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
            const ROUNDS: u32 = 12;
            for _ in 0..ROUNDS {
                let mut old: Vec<Arc<Tex>> = Vec::new();
                for n in 0..if moving { 1200 } else { 0 } {
                    let (t, job) = make(n, n);
                    card.send(job);
                    old.push(t);
                    if n % 200 == 199 {
                        settle(&card, &mut worker);
                    }
                }
                let burst: Vec<_> = (0..430).map(|n| make(n, 10_000 + n).1).collect();
                let mut n = 0;
                old.retain(|_| {
                    n += 1;
                    n % 4 == 0
                });
                card.short.store(moving, Relaxed);
                lock(&card.moves).extend(old.iter().map(|t| (Arc::downgrade(t), Moves::Away(None))));
                let began = Instant::now();
                burst.into_iter().for_each(|j| card.send(j));
                let waits = card.waits();
                assert!(card.first(|h| h == 10_429));
                let mut came = None;
                while came.is_none() {
                    worker.turn(&card, &mut |d| {
                        if matches!(&d, Done::Filled(j) if j.handle == 10_429) {
                            came = Some(began.elapsed());
                        }
                    });
                    if came.is_none() {
                        worker.wait(&card);
                    }
                }
                drop(waits);
                let came = came.expect("just seen");
                (most, all) = (most.max(came), all + came);
                settle(&card, &mut worker);
                whole += began.elapsed();
            }
            let ms = |t: Duration| t.as_secs_f64() * 1000.0;
            println!("while others move: {moving}: {:.1} ms on the whole, {:.1} at the most; all of it done after {:.1}; {}", ms(all / ROUNDS), ms(most), ms(whole / ROUNDS), card.line());
        }
    }

    /// With no room left on the card textures go beside it, and come back when there is room; they are the same everywhere.
    #[test]
    fn what_the_card_has_no_room_for_lies_beside_it() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(false, Relaxed);
        let mut worker = Worker::default();
        let k = described(3, 1024, 1024, 1, 11, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, painted) = painted(&l, 5);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let mut textures = Vec::new();
        let mut fill = |worker: &mut Worker, n: u64| {
            let t = Tex::new(&card, &k, &l, 0);
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            card.send(Job { handle: n, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            settle(&card, worker);
            textures.push(t);
        };
        limit::set_beside(true);
        card.left.store(i64::MAX, Relaxed);
        fill(&mut worker, 0);
        assert_eq!((card.memory().0, card.memory_beside().0), (HEAP[1], 0));
        // (What is free of a heap on the card is taken first.)
        card.left.store(0, Relaxed);
        (1..40).for_each(|n| fill(&mut worker, n));
        assert_eq!(card.memory().0, HEAP[1]);
        assert!(card.memory_beside().0 >= HEAP[1], "{}", card.line());
        // More than the card is to have: what is left there goes as well.
        card.left.store(-1, Relaxed);
        let mut until = |so: &dyn Fn() -> bool| {
            let began = Instant::now();
            while !so() && began.elapsed() < Duration::from_secs(5) {
                worker.turn(&card, &mut |_| ());
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(so(), "{}", card.line());
        };
        until(&|| card.memory().0 == 0);
        // The same with two heaps on a card that is full: they do not go to and fro between them.
        limit::set_beside(false);
        card.left.store(1 << 40, Relaxed);
        until(&|| card.memory_beside().0 == 0);
        // (Those that are to be there next: one heap each.)
        let lone: Vec<_> = [40, 41].into_iter().map(|_| card.take(1, HEAP[1], &Weak::new(), None).expect("asked").expect("a heap").1).collect();
        limit::set_beside(true);
        card.left.store(-1, Relaxed);
        card.short.store(true, Relaxed);
        lone.into_iter().for_each(|p| card.give(p));
        until(&|| card.memory().0 == 0);
        card.short.store(false, Relaxed);
        for t in &textures {
            assert_eq!(card.read(t, &l, 0).expect("read"), painted[&(0, 0)]);
        }
        // Room again.
        card.left.store(1 << 40, Relaxed);
        until(&|| card.memory_beside().0 == 0);
        limit::set_beside(false);
        for t in &textures {
            assert_eq!(card.read(t, &l, 0).expect("read"), painted[&(0, 0)]);
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0), "{:?}", lock(&card.failures));
    }

    /// Many textures, most of which go again: those that are left move together, are the same as before, and the memory goes back.
    #[test]
    fn what_is_left_in_many_heaps_moves_into_few() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(false, Relaxed);
        let mut worker = Worker::default();
        let kinds = [described(3, 1024, 1024, 1, 11, 98), described(3, 128, 128, 1, 8, 28)];
        let mut all = Vec::new();
        for n in 0..960u32 {
            let k = kinds[usize::from(n >= 160)];
            let l = tiles::layout(&k).expect("a layout");
            let t = Tex::new(&card, &k, &l, 0);
            // (A few are looked into later.)
            let shown = n % 40 == 7;
            let mut painted_ = BTreeMap::new();
            let mut uploads = Vec::new();
            if shown {
                let (tiled, pieces) = painted(&l, n);
                let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
                uploads.push(card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0);
                painted_ = pieces;
            }
            card.send(Job { handle: u64::from(n), into: t.clone(), uploads, kept: None, since: Instant::now() });
            all.push((t, l, painted_));
        }
        settle(&card, &mut worker);
        let (before, _) = card.memory();
        let was: Vec<Arc<Made>> = all.iter().filter(|(.., p)| !p.is_empty()).filter_map(|(t, ..)| t.there()).collect();
        // One of eight stays, among them those that are looked into.
        let mut n = 0;
        all.retain(|(.., p)| {
            n += 1;
            n % 8 == 0 || !p.is_empty()
        });
        let began = Instant::now();
        let mut moved = 0;
        while began.elapsed() < Duration::from_secs(8) {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
            // (What was shown is held for some frames in the game.)
            let (all, free) = card.memory();
            if was.is_empty() && all < before / 3 && free < all / 2 {
                break;
            }
            if began.elapsed() > Duration::from_secs(1) && !was.is_empty() {
                break;
            }
        }
        drop(was);
        while began.elapsed() < Duration::from_secs(8) && card.memory().0 >= before / 3 {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
        }
        println!("{} -> {} MiB, {moved} moved: {}", before >> 20, card.memory().0 >> 20, card.line());
        assert!(moved > 20 && card.memory().0 < before / 3, "{}", card.line());
        settle(&card, &mut worker);
        for (t, l, pieces) in all.iter().filter(|(.., p)| !p.is_empty()) {
            for level in 0..l.desc.mips {
                assert!(card.read(t, l, level).expect("read") == pieces[&(level, 0)], "level {level}");
            }
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Windows moved something out: when there is room all textures move into heaps of their own time, and are the same as before. Only when more is outside
    /// than was left the last time do they move again.
    #[test]
    fn what_windows_moved_out_comes_back_in_new_heaps() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(false, Relaxed);
        let mut worker = Worker::default();
        let kinds = [described(3, 1024, 1024, 1, 11, 98), described(3, 128, 128, 1, 8, 28)];
        let mut all = Vec::new();
        for n in 0..120u32 {
            let k = kinds[usize::from(n >= 60)];
            let l = tiles::layout(&k).expect("a layout");
            let t = Tex::new(&card, &k, &l, 0);
            let (tiled, pieces) = painted(&l, n);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            let uploads = vec![card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0];
            card.send(Job { handle: u64::from(n), into: t.clone(), uploads, kept: None, since: Instant::now() });
            all.push((t, l, pieces));
            settle(&card, &mut worker);
        }
        let (before, _) = card.memory();
        let (much, room) = (900 << 20, 8 << 30);
        let state = |card: &Card| lock(&card.back).0;
        // (What Windows gives is known, and no limit of the player's makes it less.)
        let (within, _) = card.budget().expect("the card's memory");
        assert!(card.given() >= within && card.given() > 0);
        // Seldom: the card was never full, so that is something else.
        card.fetch_back_seldom(much, 0, room);
        assert!(matches!(state(&card), Back::No));
        // No room; then too little outside; then room, but not for long yet.
        card.fetch_back(much, room, room);
        card.fetch_back(OUTSIDE - 1, 0, room);
        assert!(matches!(state(&card), Back::No));
        card.fetch_back(much, 0, room);
        card.fetch_back(much, 0, room);
        assert!(matches!(state(&card), Back::Wanted(_)));
        let long_ago = Instant::now() - STEADY;
        lock(&card.back).0 = Back::Wanted(long_ago);
        card.fetch_back(much, 0, room);
        let since = card.moving().expect("they move");
        let (began, mut moved) = (Instant::now(), 0);
        while card.moving().is_some() && began.elapsed() < Duration::from_secs(20) {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
        }
        settle(&card, &mut worker);
        assert!(matches!(state(&card), Back::Over(..)), "{}", card.line());
        assert_eq!(moved, all.len(), "{}", card.line());
        assert!(lock(&card.heaps).iter().flatten().flatten().all(|h| h.born >= since), "{}", card.line());
        assert!(card.memory().0 <= before + 2 * HEAP[1], "{} -> {}", before >> 20, card.memory().0 >> 20);
        for (t, l, pieces) in &all {
            assert!((0..l.desc.mips).all(|level| card.read(t, l, level).expect("read") == pieces[&(level, 0)]));
        }
        // Something else stays outside: that is no reason to do it again, more than that is.
        lock(&card.back).0 = Back::Over(long_ago, much);
        card.fetch_back(500 << 20, 0, room);
        card.fetch_back(500 << 20, 0, room);
        assert!(matches!(state(&card), Back::No));
        card.fetch_back(much, 0, room);
        assert!(matches!(state(&card), Back::Wanted(_)));
        // Seldom: not until the card was full once more, nor so soon after the last time.
        lock(&card.back).0 = Back::No;
        card.fetch_back_seldom(much, 0, room);
        assert!(matches!(state(&card), Back::No));
        card.fetch_back_seldom(much, room, room);
        card.fetch_back_seldom(much, 0, room);
        assert!(matches!(state(&card), Back::No), "so soon after the last time");
        *lock(&card.moved) = Instant::now().checked_sub(APART);
        card.fetch_back_seldom(much, 0, room);
        assert!(matches!(state(&card), Back::Wanted(_)));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Much is free, but only in holes that are too short for the one texture of the emptiest heap: it stays where it is. (It went into a new heap, four
    /// times a second.) What does fit still moves together.
    #[test]
    fn a_heap_stays_when_the_others_have_no_stretch_for_what_is_in_it() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(false, Relaxed);
        card.short.store(true, Relaxed);
        let mut worker = Worker::default();
        let kinds = [described(3, 1024, 1024, 1, 11, 98), described(3, 2048, 2048, 1, 12, 98)];
        let of = |n: usize| Tex::new(&card, &kinds[n], &tiles::layout(&kinds[n]).expect("a layout"), 0);
        let mut small: Vec<Arc<Tex>> = (0..12 * 23).map(|_| of(0)).collect();
        assert!(small.iter().all(|t| t.there().is_some()));
        let full = |h: &&Heap| h.used > h.bytes / 4 * 3;
        // Every fifth goes: the heaps stay fuller than what is emptied, and no hole is longer than one of these.
        let mut n = 0;
        small.retain(|_| {
            n += 1;
            n % 5 != 0
        });
        worker.tidied = Some(Instant::now());
        worker.turn(&card, &mut |_| {});
        let large = of(1);
        let lies = large.there().expect("a texture").place;
        let (_, free) = card.memory();
        assert!(free >= 3 * HEAP[1], "{}", card.line());
        assert!(lock(&card.heaps)[1].iter().flatten().filter(full).count() >= 9, "{}", card.line());
        let made = card.counts.heaps.load(Relaxed);
        let turns = |worker: &mut Worker, times: u32| {
            for _ in 0..times {
                worker.tidied = None;
                worker.turn(&card, &mut |_| {});
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        turns(&mut worker, 60);
        assert_eq!((card.counts.heaps.load(Relaxed) - made, card.counts.emptied.load(Relaxed)), (0, 0), "{}", card.line());
        assert_eq!(large.there().expect("a texture").place, lies);
        assert!(card.counts.no_room.load(Relaxed) >= 1);
        // (Only from this: when all move away into new memory, it has its turn like the others.)
        let held_back = lock(&card.heaps)[1][lies.heap].as_ref().map(|h| (h.rests.is_some(), h.no_room.is_some()));
        assert_eq!(held_back, Some((false, true)));
        // It was thought to fit, and somebody was faster: the heap is given up at once, and is there for new textures again.
        let moves = {
            let mut heaps = lock(&card.heaps);
            heaps[1][lies.heap].as_mut().expect("its heap").close()
        };
        assert!(card.closes(lies));
        lock(&card.moves).extend(moves.into_iter().map(|t| (t, Moves::Together)));
        turns(&mut worker, 1);
        assert_eq!((card.closes(lies), card.counts.stubborn.load(Relaxed), card.counts.heaps.load(Relaxed) - made), (false, 1, 0), "{}", card.line());
        // With a hole that is long enough it moves, and its heap goes.
        let neighbours = small[..5].iter().map(|t| t.there().expect("a texture").place).collect::<Vec<_>>();
        assert!(neighbours.iter().all(|p| p.heap == neighbours[0].heap));
        small.drain(..5);
        // (Given back, and nothing chosen yet.)
        worker.tidied = Some(Instant::now());
        worker.turn(&card, &mut |_| {});
        if let Some(h) = &mut lock(&card.heaps)[1][lies.heap] {
            (h.rests, h.no_room) = (None, None);
        }
        let began = Instant::now();
        while card.counts.emptied.load(Relaxed) == 0 && began.elapsed() < Duration::from_secs(5) {
            turns(&mut worker, 1);
        }
        assert_eq!((card.counts.emptied.load(Relaxed), card.counts.heaps.load(Relaxed) - made), (1, 0), "{}", card.line());
        assert_ne!(large.there().expect("a texture").place, lies);
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    #[test]
    fn a_full_card_keeps_one_empty_heap_for_a_moment() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(false, Relaxed);
        let whole = || card.take(1, HEAP[1], &Weak::new(), None).expect("asked").expect("a heap").1;
        // Two heaps nobody has anything of; the first `closing` of them were to become empty.
        let two = |closing: usize| {
            let places = [whole(), whole()];
            assert_eq!(places.map(|p| p.heap), [0, 1]);
            places.into_iter().for_each(|p| card.give(p));
            lock(&card.heaps)[1].iter_mut().flatten().take(closing).for_each(|h| h.closing = Some(Instant::now()));
        };
        let there = || lock(&card.heaps)[1].iter().map(|h| h.as_ref().map(|h| h.closing.is_some())).collect::<Vec<_>>();
        two(2);
        card.short.store(true, Relaxed);
        Worker::tidy_since(&card, KEPT);
        assert_eq!(there(), [Some(false), None], "one stays and may be used again, the other goes");
        Worker::tidy_since(&card, KEPT);
        assert_eq!((there(), card.counts.emptied.load(Relaxed)), (vec![Some(false), None], 2));
        // What only moves together does not go into it, what is new does.
        assert!(card.take(1, 1 << 20, &Weak::new(), Some(Moves::Together)).expect("asked").is_none());
        let place = card.take(1, 1 << 20, &Weak::new(), None).expect("asked").expect("a place").1;
        assert_eq!(place.heap, 0);
        card.give(place);
        // Somebody waits for memory: none stays.
        Worker::tidy_since(&card, Duration::ZERO);
        assert_eq!(there(), [None, None]);
        // Nobody wanted it for long: it goes as well.
        two(0);
        Worker::tidy_since(&card, KEPT);
        lock(&card.heaps)[1][0].as_mut().expect("the heap").empty = Instant::now().checked_sub(2 * KEPT);
        Worker::tidy_since(&card, KEPT);
        assert_eq!(there(), [None, None]);
        // A card with room lets go what was chosen for it, and keeps the rest for a while.
        card.short.store(false, Relaxed);
        two(1);
        Worker::tidy_since(&card, KEPT);
        assert_eq!(there(), [None, Some(false)]);
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Of an sRGB texture and one without a kind of numbers, views of every kind its bits are read as.
    #[test]
    fn a_texture_shows_as_any_of_its_family() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        for (format, views, not) in [(99, vec![98, 99, 0], 71), (70, vec![71, 72], 0), (29, vec![28, 29, 30], 24)] {
            let k = described(3, 64, 64, 1, 7, format);
            let t = Tex::new(&card, &k, &tiles::layout(&k).expect("a layout"), 1);
            let made = t.there().expect("a texture");
            let heap: ID3D12DescriptorHeap = {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() };
                // SAFETY: a plain creation.
                unsafe { gpu.device.CreateDescriptorHeap(&desc) }.expect("a heap")
            };
            let view = |f: u32| t.view(Some(&[f, 4, 0x1688, 0, 0, 7, 0, 0, 0, 0]));
            for f in views {
                let w = view(f).unwrap_or_else(|| panic!("{format} as {f}"));
                assert_eq!((w[4], w[5]), (0, 6));
                let desc = super::super::textures::as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&w);
                // SAFETY: a view of a live texture in a heap of ours.
                unsafe { gpu.device.CreateShaderResourceView(&made.resource, Some(&desc), heap.GetCPUDescriptorHandleForHeapStart()) };
            }
            assert!(view(not).is_none(), "{format} as {not}");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// A texture the title writes again takes over the card's object of one like it that is over with, where it lies, and is read back as it was painted
    /// last; any other texture gets an object of its own. Nothing waits while somebody wants memory or the part is held off, nor for long; and the debug
    /// layer has nothing to say.
    #[test]
    fn a_texture_the_title_writes_again_takes_over_what_one_like_it_left() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        parts::TEST_TEXTURES_AGAIN.set(Some(true));
        let (k, other) = (described(3, 128, 128, 1, 8, 28), described(3, 64, 64, 1, 7, 28));
        let (l, lo) = (tiles::layout(&k).expect("a layout"), tiles::layout(&other).expect("a layout"));
        let again = |k: &Key, l: &Layout| {
            let t = Tex::new(&card, k, l, 0);
            t.comes_again();
            t
        };
        // Which object of the card's a texture is, and where it lies.
        let lies = |t: &Arc<Tex>| {
            let made = t.there().expect("a texture");
            (made.resource.as_raw() as usize, made.place)
        };
        let waiting = || lock(&card.spares).len();
        // Fills one with what `seed` paints, and reads it back.
        let mut filled = |t: &Arc<Tex>, handle: u64, seed: u32| {
            let (tiled, painted) = painted(&l, seed);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            let (upload, _) = card.lay(t, &read, &read.pieces((0, l.desc.mips)).0).expect("room");
            card.send(Job { handle, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            assert_eq!(settle(&card, &mut worker), [handle]);
            for level in 0..l.desc.mips {
                assert_eq!(card.read(t, &l, level).expect("read"), painted[&(level, 0)], "level {level} of the texture {handle}");
            }
        };
        // One the title wrote is over with: its object waits, and its place is still taken.
        let first = again(&k, &l);
        filled(&first, 1, 40);
        let (was, lay) = lies(&first);
        let free = card.memory().1;
        drop(first);
        card.buries();
        assert_eq!((waiting(), card.memory().1, card.counts.alive.load(Relaxed)), (1, free, 0));
        // One of another size and one the title did not write get objects of their own.
        let (small, plain) = (again(&other, &lo), Tex::new(&card, &k, &l, 0));
        assert!(lies(&small).0 != was && lies(&plain).0 != was && waiting() == 1);
        // The next like it is that object from now on, where it lay, and shows what it was filled with, not what the one before had.
        let second = again(&k, &l);
        assert_eq!((lies(&second), waiting(), card.counts.again.load(Relaxed), card.counts.alive.load(Relaxed)), ((was, lay), 0, 1, 3));
        let whose = lock(&card.heaps)[lay.kind][lay.heap].as_ref().expect("its heap").of[&lay.at].1.upgrade();
        assert!(whose.is_some_and(|t| Arc::ptr_eq(&t, &second)));
        filled(&second, 2, 41);
        // While somebody waits for memory none waits; nor while the part is held off, when those that wait go too; nor for longer than it says.
        let taken = card.memory().1;
        drop(second);
        card.set_want_free(1);
        card.buries();
        assert_eq!((waiting(), card.memory().1), (0, taken + lay.bytes));
        card.set_want_free(0);
        // (Made, let go of and buried: how many wait then.)
        let leaves = |t: Arc<Tex>| {
            lies(&t);
            drop(t);
            card.buries();
            waiting()
        };
        // One waits; the next takes it over, and waits in its turn.
        assert_eq!((leaves(again(&k, &l)), leaves(again(&k, &l)), card.counts.again.load(Relaxed)), (1, 1, 2));
        parts::TEST_TEXTURES_AGAIN.set(Some(false));
        card.buries();
        assert_eq!((waiting(), leaves(again(&k, &l)), card.counts.again.load(Relaxed)), (0, 0, 2));
        parts::TEST_TEXTURES_AGAIN.set(Some(true));
        assert_eq!(leaves(again(&k, &l)), 1);
        lock(&card.spares)[0].since = Instant::now().checked_sub(2 * SPARE_STAYS).expect("a moment ago");
        card.buries();
        assert_eq!(waiting(), 0);
        // And all of them go when the card's memory is asked back.
        assert_eq!(leaves(again(&k, &l)), 1);
        drop((small, plain));
        card.gives_back();
        assert_eq!(waiting(), 0);
        let (all, free) = card.memory();
        assert_eq!(all, free, "all of it is free again: {}", card.line());
        assert!(card.line().contains("; 2 of those made took over the object one like them had left, 0 wait for the next"), "{}", card.line());
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
        parts::TEST_TEXTURES_AGAIN.set(None);
    }

    /// With `keep_heaps` enabled (Wine/vkd3d-proton), `tidy` neither queues compaction moves nor drops empty heaps,
    /// while freed texture stretches are still reclaimed and reused in-place.
    #[test]
    fn keep_heaps_skips_compaction_and_retains_empty_heaps_for_reuse() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        card.keep_heaps.store(true, Relaxed);
        card.short.store(true, Relaxed);
        let mut worker = Worker::default();
        let k = described(3, 128, 128, 1, 8, 28);
        let l = tiles::layout(&k).expect("a layout");
        let mut all: Vec<Arc<Tex>> = (0..120).map(|_| Tex::new(&card, &k, &l, 0)).collect();
        for t in &all {
            assert!(t.there().is_some());
        }
        let (before_all, _) = card.memory();
        assert!(before_all >= 2 * HEAP[0], "expected multiple small heaps, got {}", card.line());
        // Drop most textures so at least one heap becomes empty or eligible for compaction.
        all.truncate(10);
        let mut moved = 0;
        for _ in 0..4 {
            worker.tidied = None;
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
        }
        let (after_all, after_free) = card.memory();
        assert_eq!(moved, 0, "keep_heaps must not compact/move textures: {}", card.line());
        assert_eq!(card.counts.emptied.load(Relaxed), 0, "keep_heaps must not empty heaps: {}", card.line());
        assert_eq!(after_all, before_all, "keep_heaps must retain allocated heaps: {}", card.line());
        assert!(after_free > 0, "freed stretches must return to heap free lists: {}", card.line());
        // Re-allocating textures reuses existing heap stretches without growing total heap bytes.
        let reused: Vec<Arc<Tex>> = (0..60).map(|_| Tex::new(&card, &k, &l, 0)).collect();
        for t in &reused {
            assert!(t.there().is_some());
        }
        assert_eq!(card.memory().0, before_all, "reused allocations should fit in retained heaps: {}", card.line());
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    #[test]
    fn early_rank_floor_scales_across_card_sizes_and_is_off_by_default() {
        const MIB: u64 = 1 << 20;
        if std::env::var_os("XIAOHU_NATIVE_EARLY_TEXTURE_RANK").is_none() {
            assert!(!early_rank_on());
        }
        assert_eq!(early_rank_floor(0), 0);
        assert_eq!(early_rank_floor(4_096 * MIB), 1_024 * MIB);
        assert_eq!(early_rank_floor(7_083 * MIB), 7_083 * MIB / 6);
        assert_eq!(early_rank_floor(10_936 * MIB), 10_936 * MIB / 6);
        assert_eq!(early_rank_floor(14_913 * MIB), 14_913 * MIB / 6);
        assert_eq!(early_rank_floor(22_300 * MIB), 22_300 * MIB / 6);
    }

    /// While a texture is being made, and while the heaps are held for a new one, whoever has the files' books learns how large it is and says that it is
    /// wanted again, from several threads, without waiting; its heap counts again as soon as the worker comes by.
    #[test]
    fn who_has_the_books_waits_for_no_texture_and_no_heap() {
        if !super::super::files::books_apart() {
            return;
        }
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let k = described(3, 256, 256, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let t = Tex::new(&card, &k, &l, 0);
        assert_eq!(t.bytes(), 0, "it has no memory yet");
        let place = t.there().expect("a place").place;
        assert_eq!(t.bytes(), place.bytes);
        t.is_kept(true);
        card.ranked_any.store(true, Relaxed);
        lock(&card.heaps)[place.kind][place.heap].as_mut().expect("its heap").counts = D3D12_RESIDENCY_PRIORITY_MINIMUM;
        let through = std::thread::scope(|s| {
            let held = (lock(&t.made), lock(&card.heaps));
            let all: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(|| {
                        let bytes = t.bytes();
                        t.is_kept(false);
                        bytes
                    })
                })
                .collect();
            let began = Instant::now();
            while began.elapsed() < Duration::from_secs(2) && !all.iter().all(|a| a.is_finished()) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let through = all.iter().all(|a| a.is_finished());
            // (Before anybody complains: they would wait for ever.)
            drop(held);
            assert!(all.into_iter().all(|a| a.join().expect("he asked") == place.bytes));
            through
        });
        assert!(through, "somebody waited");
        let counts = || lock(&card.heaps)[place.kind][place.heap].as_ref().map(|h| h.counts);
        assert_eq!(counts(), Some(D3D12_RESIDENCY_PRIORITY_MINIMUM), "not by those who asked");
        card.promotes();
        assert_eq!(counts(), Some(D3D12_RESIDENCY_PRIORITY_NORMAL));
        t.mark_failed();
        assert_eq!(t.bytes(), 0);
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    #[test]
    fn unfilled_texture_move_is_skipped_only_with_the_switch() {
        if std::env::var_os("XIAOHU_NATIVE_SKIP_UNFILLED_MOVE").is_none() {
            assert!(!skip_unfilled_move());
        }
        assert!(may_move(false, false));
        assert!(may_move(true, false));
        assert!(!may_move(false, true));
        assert!(may_move(true, true));
    }
}
