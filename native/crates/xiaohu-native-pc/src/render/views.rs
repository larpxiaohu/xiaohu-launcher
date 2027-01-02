//! Every view the game's programs can ask for, by the number they ask with (`docs/PC_RENDER.md`, "Views").
//!
//! The engine keeps its persistent views in one heap and names a view by its place there; the finished programs index the card's heap
//! with the same number. So slot `n` here is record `n` there, written when the engine writes the record ([`Views::record`], from the one
//! function every creator ends in). Behind the title's slots lie ours: the arena as one raw view, the four views every signature has
//! (tables, shifts, a null, strides), and a ring for the views of one draw ([`Blocks`]).
//!
//! Two heaps hold the same slots: the one programs see and a plain one that runs of views are copied from (reading the seen one is slow).
//!
//! A program gets its views by a table of **words**, one for each entry: the slot's number, for a raw view with its shift, or the short
//! address of constants. The engine's ready tables are runs of its persistent records, so the words of all of those, in their order, are
//! those tables' words already ([`Views::table`]): nothing is copied for them, and a record written anew is right in every table.
//!
//! What the engine puts into a ready table is as a rule a copy of another persistent record, once a frame each. The place in the table has
//! no view of its own then: its words name the other's ([`Views::entry`], [`Places`]). A persistent view itself is always in the slot with its
//! place's number, for programs that find that number in the game's data.
//!
//! A texture of the game's files can take milliseconds to be there: its slot holds nothing until it is. All of them are ours ([`Files`], which
//! tells the slots when something has come, [`Shows`]): those the engine streams, those it loads with a resource, and those it writes itself into
//! memory of its own. A texture the game draws or computes is made when it first does ([`Textures::of`]): its slots hold nothing until then
//! ([`Views::born`]).

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release, fence};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::apart::Apart;
use super::cvv;
use super::decode::{self, BufferView, Form, Why};
use super::fast::Map;
use super::files::{self, FileTexture, Files, For, Seen, Shows};
use super::kept_runs::{self, KeptRuns};
use super::kept_views::{self, KeptViews};
use super::places::Places;
use super::rays::Rays;
use super::records::{self, SHAPES, Says, Shapes, Words};
use super::resources::{self, Hears, Name, What};
use super::samplers::{self, Samplers};
use super::slow::{self, On};
use super::room_left::Limit;
use super::space::{Space, Wants};
use super::textures::{self, Shape, Tex, Textures, as_desc};
use crate::d3d::err;
use crate::engine::parts::{SECONDS_BACK, fast_stage_on, kept_runs_on, kept_runs_wanted, kept_views_on, kept_views_wanted, lists_once_on, lists_once_wanted, record_lean_on};
use crate::system::pieces;
use crate::title::get;

/// Slots of the title's records (`view_heap_layout.hlsli`: the numbers are built into the programs).
pub(crate) const TITLE: u32 = 606_782;
/// A view of nothing.
pub(crate) const NULL: u32 = 606_782;
/// The first 2 GiB of the title's space as one raw view: the arena, whose pieces are named by their address in the table's word.
pub(crate) const ARENA: u32 = 606_783;
/// t252..t255 of every root signature.
pub(crate) const SYSTEM: u32 = 606_784;
const RING: u32 = SYSTEM + 4;
pub(crate) const SLOTS: u32 = 1_000_000;
/// Views a recorder takes at a time.
pub(crate) const BLOCK: u32 = 256;
/// Bytes the arena's view shows.
pub(crate) const ARENA_BYTES: u64 = 0x7fff_0000;
/// Entries of the shift and stride lists.
const LISTED: u32 = 1 << 21;
/// Samplers of the title's heap.
pub(crate) const SAMPLERS: u32 = 128;
/// Samplers of ours: programs name them by number too, some with a number of up to eleven bits.
const SAMPLER_SLOTS: u32 = 2048;

/// Initial words for a sampler slot before the engine writes one: linear, and clamped past the engine's own 128 slots so shaders indexing an
/// unwritten slot do not wrap the opposite texture edge. `clamp`: unless `XIAOHU_NATIVE_PC_SAMPLER_CLAMP=0`; then every slot wraps.
fn fallback_sampler_words(slot: u32, clamp: bool) -> [u32; 13] {
    let mode = if clamp && slot >= SAMPLERS { D3D12_TEXTURE_ADDRESS_MODE_CLAMP.0 as u32 } else { D3D12_TEXTURE_ADDRESS_MODE_WRAP.0 as u32 };
    [D3D12_FILTER_MIN_MAG_MIP_LINEAR.0 as u32, mode, mode, mode, 0, 1, 0, 0, 0, 0, 0, 0, f32::MAX.to_bits()]
}

/// Frames after which no list reads a view that was written over, or a place that was given back.
pub(super) const FRAMES: u64 = 6;
/// The same for a block of the ring: as many frames as [`super::ends::BEHIND`] waits for the card, so a block is given back only
/// after the card is known to be through every list that could name it. (Keeping one frame more made the ring overflow on heavy
/// frames: four frames of ~370 blocks did not fit in its 1,535 blocks.)
const RING_FRAMES: usize = super::ends::BEHIND;
/// How long after a buffer's views the engine has said that it made the buffer.
const ANNOUNCED: Duration = Duration::from_micros(200);
/// The bytes of the persistent records' words at the beginning of the tables' buffer: once plain, once with the shifts of raw views.
pub(crate) const WORDS: u64 = (2 * 4 * TITLE as u64).next_multiple_of(65536);
/// A word with this bit names bytes: the rest is a short address divided by 16.
pub(crate) const BYTES: u32 = 1 << 31;

/// The word that names constants or raw bytes at a short address.
#[inline]
pub(crate) fn short_word(short: u64) -> u32 {
    BYTES | (short / 16) as u32
}

/// The unsigned format with the layout of a 16-bit float or signed one.
fn unsigned_twin(format: u32) -> Option<u32> {
    match format {
        10 | 14 => Some(12),
        34 | 38 => Some(36),
        54 | 59 => Some(57),
        _ => None,
    }
}

/// Whether views of structures for rays in the heap are counted and the first ones named: `XIAOHU_NATIVE_SAY_LAMP_RAYS=1` (off by itself). The shadows of
/// lamps by rays ("Ray-traced local shadows" above Low) take the structure of a light from the heap where its record names a slot, and trace only a slot
/// with the mark [`xiaohu_native_shader::emit::SHIFT_STRUCTURE`]. Without [`shows_lamp_structures`] nothing here
/// writes that mark, so such rays find nothing (what else shades those lamps stays).
fn says_lamp_rays() -> bool {
    static SAYS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SAYS.get_or_init(|| {
        const SWITCH: &str = "XIAOHU_NATIVE_SAY_LAMP_RAYS";
        let on = xiaohu_native_core::switch::on(SWITCH);
        if on {
            tracing::info!("PC renderer: structures for rays in the heap are counted ({SWITCH}=1)");
        }
        on
    })
}

/// Whether views of structures for rays in the heap show them, with the mark: `XIAOHU_NATIVE_LAMP_STRUCTURES=1` (off by itself). Without it the lamps that
/// "Ray-traced local shadows" above Low gives structures of their own shine through walls, and what is built for them is built for nothing.
///
/// Without a word of that switch's own they are shown where the player's settings ask for such lamps and `XIAOHU_NATIVE_LAMPS_BY_SETTING=1` says that this
/// is enough ([`lamps_by_setting`]; after pull request 32, where that was so by itself): on an NVIDIA card alone, by the number of the card that draws. A
/// mark left standing over memory nothing was built in can stop an RX 6000 for good ([`Traced`]), and no run has shown them on any card yet.
pub(crate) fn shows_lamp_structures() -> bool {
    static SHOWS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    #[cfg(test)]
    if TEST_LAMPS.get() {
        return true;
    }
    *SHOWS.get_or_init(|| {
        const SWITCH: &str = "XIAOHU_NATIVE_LAMP_STRUCTURES";
        let own = std::env::var_os(SWITCH).is_some().then(|| xiaohu_native_core::switch::on(SWITCH));
        let on = lamps_shown(own, LAMPS_BY_SETTING.load(Relaxed), super::card::is_nvidias());
        if on {
            let why = if own.is_some() { format!("{SWITCH}=1") } else { format!("rt_local_shadows is above low and {BY_SETTING}=1; {SWITCH}=0: not") };
            tracing::info!("PC renderer: the lamps' own structures for rays are shown to the programs that trace their shadows ({why})");
        }
        on
    })
}

const BY_SETTING: &str = "XIAOHU_NATIVE_LAMPS_BY_SETTING";

/// The player's settings have lamps with structures of their own (`rt_local_shadows` above `low`, with rays), and [`BY_SETTING`] is on.
static LAMPS_BY_SETTING: AtomicBool = AtomicBool::new(false);

/// Said by `settings::load`, before the renderer comes up and anybody asks [`shows_lamp_structures`]: what was chosen at the start counts for the run.
pub(crate) fn lamps_by_setting(asked: bool) {
    LAMPS_BY_SETTING.store(asked, Relaxed);
}

/// Whether they are shown: the switch's own word goes first, on any card as ever; without one, where the settings ask and the card is NVIDIA's.
fn lamps_shown(own: Option<bool>, by_setting: bool, nvidia: bool) -> bool {
    own.unwrap_or(by_setting && nvidia)
}

#[cfg(test)]
thread_local! {
    /// [`shows_lamp_structures`] on this thread.
    static TEST_LAMPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What the list of shifts has for a slot that shows a structure for rays (`xiaohu_native_shader::emit::SHIFT_STRUCTURE`; `shows_structure` in
/// `shaders/replace/trace_shadow_rays.hlsli`): rays begin in no other slot.
const STRUCTURE_MARK: u32 = 0x80;

/// Nothing is known of what the two lists have for a slot ([`Views::list`]).
const UNLISTED: u64 = u64::MAX;

/// Which of a slot's two words have to be written, the shift and the stride, where the lists were last given `was` of it; and what they have then, the
/// stride above. `once`: only what is another than before ([`crate::engine::parts::LISTS_ONCE`]).
#[inline]
fn listing(was: u64, shift: u32, stride: u32, once: bool) -> (bool, bool, u64) {
    let now = u64::from(shift) | u64::from(stride) << 32;
    debug_assert_ne!(now, UNLISTED);
    // (Half of nothing known is no stride of all ones.)
    if !once || was == UNLISTED {
        return (true, true, now);
    }
    (was as u32 != shift, (was >> 32) as u32 != stride, now)
}

/// The address of the structure for rays the record shows, if it shows one.
fn structure_shown(says: &Says) -> Option<u64> {
    match says {
        Says::Shader { desc, .. } => structure_in(desc.as_ref()),
        Says::Placed { unordered: false, desc, .. } => structure_in(desc.first_chunk::<10>()),
        _ => None,
    }
}

/// A persistent slot whose record shows a structure for rays.
///
/// A program reads the slot's mark, and where it is there it begins a ray in what the view shows. A ray that begins in a view of nothing, or in memory
/// nothing was built in, can stop the card for good (AMD's RX 6000 do). So the view is written while there is no mark, and the mark comes when no list
/// from before the build or the view can be under way; when the structure goes only the mark does, for its memory outlasts those lists.
struct Traced {
    turn: u32,
    at: u64,
    /// Not before this frame may the view be written: the slot had a mark, and lists under way may go by it still.
    from: u64,
    viewed: bool,
    /// Since which frame both the view and a structure are there.
    since: Option<u64>,
    marked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Nothing,
    View,
    Mark,
    Unmark,
}

impl Traced {
    /// What is to be done with the slot at the end of a frame. `stands`: a structure of instances is there; `hangs`: frames say nothing of what the card
    /// is through with ([`Views::hangs`]).
    fn step(&mut self, stands: bool, hangs: bool, now: u64) -> Step {
        if !stands {
            self.since = None;
            return if std::mem::take(&mut self.marked) { Step::Unmark } else { Step::Nothing };
        }
        if self.marked {
            return Step::Nothing;
        }
        if hangs {
            (self.since, self.from) = (None, now + FRAMES);
            return Step::Nothing;
        }
        if !self.viewed {
            if now < self.from {
                return Step::Nothing;
            }
            (self.viewed, self.since) = (true, Some(now));
            return Step::View;
        }
        if *self.since.get_or_insert(now) + FRAMES > now {
            return Step::Nothing;
        }
        self.marked = true;
        Step::Mark
    }
}

/// The address of the structure for rays a view's description shows, if it shows one.
fn structure_in(desc: Option<&[u32; 10]>) -> Option<u64> {
    let d = desc?;
    let at = u64::from(d[4]) | u64::from(d[5]) << 32;
    (d[1] == D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32 && at != 0).then_some(at)
}

/// A buffer of ours the processor writes in place.
pub(crate) struct Mapped {
    pub(crate) resource: ID3D12Resource,
    pub(crate) va: u64,
    pub(crate) cpu: usize,
    pub(crate) bytes: u64,
    /// Its address in the title's space, below [`super::space::SHORT`] (0: it has none).
    pub(crate) short: u64,
}

impl Mapped {
    pub(crate) fn new(device: &ID3D12Device, bytes: u64) -> Result<Mapped, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        let heap = D3D12_HEAP_DESC {
            SizeInBytes: bytes.next_multiple_of(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT.into()),
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT.into(),
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let placed = if cvv::by_windows(device) { None } else { Some(cvv::heap(device, &heap)?) };
        // SAFETY: a plain creation, mapped for good.
        unsafe {
            match &placed {
                None => device.CreateCommittedResource(&heap.Properties, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r),
                // (The buffer keeps its heap.)
                Some(heap) => device.CreatePlacedResource(heap, 0, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r),
            }
            .map_err(err("a mapped buffer"))?;
            let resource = r.ok_or("no buffer")?;
            // (Every draw reads these, and they are small: they are not to lie outside when the card is full.)
            if let Some(heap) = &placed {
                super::card::stays(device, heap, false);
            } else {
                super::card::stays(device, &resource, false);
            }
            let mut cpu = std::ptr::null_mut();
            resource.Map(0, None, Some(&mut cpu)).map_err(err("its mapping"))?;
            Ok(Mapped { va: resource.GetGPUVirtualAddress(), cpu: cpu as usize, resource, bytes, short: 0 })
        }
    }

    /// What is there. (Slow: the card's memory, read by the processor.)
    fn word(&self, entry: u32) -> u32 {
        debug_assert!(u64::from(entry) * 4 < self.bytes);
        // SAFETY: as [`Self::put`].
        unsafe { (self.cpu as *const u32).add(entry as usize).read_volatile() }
    }

    #[inline]
    pub(crate) fn put(&self, entry: u32, word: u32) {
        debug_assert!(u64::from(entry) * 4 < self.bytes);
        // SAFETY: inside the mapping, which lives as long as we do.
        unsafe { (self.cpu as *mut u32).add(entry as usize).write_volatile(word) }
    }
}

// SAFETY: the resource is free-threaded, the rest numbers.
unsafe impl Send for Mapped {}
// SAFETY: as above.
unsafe impl Sync for Mapped {}

/// A heap by its numbers.
struct Heap {
    heap: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: usize,
}

impl Heap {
    fn new(device: &ID3D12Device, kind: D3D12_DESCRIPTOR_HEAP_TYPE, count: u32, seen: bool) -> Result<Heap, String> {
        let flags = if seen { D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE } else { D3D12_DESCRIPTOR_HEAP_FLAG_NONE };
        // SAFETY: plain creations and queries.
        unsafe {
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: count, Flags: flags, NodeMask: 0 })
                .map_err(err("a descriptor heap"))?;
            let gpu = if seen { heap.GetGPUDescriptorHandleForHeapStart().ptr } else { 0 };
            Ok(Heap { cpu: heap.GetCPUDescriptorHandleForHeapStart().ptr, gpu, step: device.GetDescriptorHandleIncrementSize(kind) as usize, heap })
        }
    }
    #[inline]
    fn at(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + slot as usize * self.step }
    }
    #[inline]
    fn card(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + u64::from(slot) * self.step as u64 }
    }
}

// SAFETY: descriptor heaps are free-threaded; writes to one slot at a time are the caller's to order.
unsafe impl Send for Heap {}
// SAFETY: as above.
unsafe impl Sync for Heap {}

/// Blocks of something used round and round, each for some frames.
pub(crate) struct Blocks {
    /// So many go round.
    count: u64,
    /// Behind them the first of some nobody reads, and how many: who gets no block writes there ([`Self::waste`]).
    waste: (u64, u64),
    next: AtomicU64,
    /// Blocks before this one are free again.
    done: AtomicU64,
    /// How many were taken when each of the last frames ended, and when that was.
    ends: Mutex<VecDeque<(u64, Instant)>>,
    /// How often somebody got none.
    pub(crate) over: AtomicU64,
    pub(crate) most: AtomicU64,
    /// The most that lists had at a time, how often somebody waited for one, and the longest that took (microseconds).
    pub(crate) in_use: AtomicU64,
    pub(crate) waited: AtomicU64,
    pub(crate) longest: AtomicU64,
    /// A wait was in vain: nobody else waits until some come free. (For draws, for what [`Self::take`] has to get, and at the end of frames.)
    in_vain: [AtomicBool; 3],
    /// It was said that somebody's own list held all of them. (For draws, and for what has to get one.)
    said: [AtomicBool; 2],
}

/// So long somebody waits at the most for a block the card still reads. After that there is none: what wanted it is left out. (A block that is taken all the
/// same shows a list on its way what is another's: wrong pictures, or the card is lost.)
const FOR_A_BLOCK: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 250 });
/// The same where nothing may be left out: only a card that stands still takes longer.
const FOR_WHAT_MUST_BE: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 2_000 });
/// So many at the most are kept for what may not be left out, and never more than a fourth.
const KEPT_BACK: u64 = 32;
/// So many at the most are nobody's: one for each recorder there can be, and more.
const WASTE: u64 = 32;

/// A number a run may have in the variable `name`, for what comes to an end otherwise only after hours.
pub(super) fn asked_for(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok())
}

impl Blocks {
    /// `all`: so many there are. `most`: no more than these go round.
    pub(crate) fn new(all: u64, most: Option<u64>) -> Blocks {
        let n = || AtomicU64::new(0);
        let waste = (all / 8).clamp(1, WASTE);
        let there = all - waste;
        Blocks {
            count: most.map_or(there, |most| most.clamp(1, there)),
            waste: (there, waste),
            next: n(),
            done: n(),
            ends: Mutex::new(VecDeque::new()),
            over: n(),
            most: n(),
            in_use: n(),
            waited: n(),
            longest: n(),
            in_vain: Default::default(),
            said: Default::default(),
        }
    }

    /// So many are for draws.
    fn for_draws(&self) -> u64 {
        self.count - (self.count / 4).min(KEPT_BACK)
    }

    /// How many lists have, of how many.
    pub(super) fn limit(&self, name: &'static str) -> Limit {
        let now = self.next.load(Relaxed).saturating_sub(self.done.load(Relaxed)).min(self.count);
        Limit::new(name, now, self.in_use.load(Relaxed), self.count)
    }

    /// The next block. With all of them in lists it waits until the card is through with the oldest; `through`: whether it is with every list that was
    /// begun before a time. `mine`: since when the one who asks has a list open, which ends no sooner than this returns. `None`: there is none to be had, and
    /// what it is for has to be left out. `must`: that would do harm for longer than a frame, as what programs of computing write is read by many after them
    /// (numbers of what is drawn, the exposure, what is kept from frame to frame). It gets the last ones too, and waits longer.
    pub(crate) fn take(&self, must: bool, mine: Option<Instant>, through: impl Fn(Instant) -> bool) -> Option<u64> {
        let of = if must { self.count } else { self.for_draws() };
        loop {
            let n = self.next.load(Acquire);
            let in_use = (n + 1).saturating_sub(self.done.load(Relaxed));
            if in_use <= of {
                if self.next.compare_exchange_weak(n, n + 1, AcqRel, Relaxed).is_ok() {
                    self.in_use.fetch_max(in_use, Relaxed);
                    return Some(n % self.count);
                }
            } else if !self.comes_free(n, of, must, mine, &through) {
                self.over.fetch_add(1, Relaxed);
                return None;
            }
        }
    }

    /// Where number `whose` writes what is left out. No list reads there.
    pub(crate) fn waste(&self, whose: u64) -> u64 {
        self.waste.0 + whose % self.waste.1
    }

    /// Behind [`Self::frame`], where nobody has a list open that others wait for: waits until the next frame will have one block more than the last one took. (If
    /// it needs more than that it waits in the middle, [`Self::comes_free`]. Not for what it may need: heavy scenes would wait for nothing.) The card has to come through with older frames for that, so the game runs less far ahead of it: slower, and nothing is wrong. How long that
    /// took, `longest` at the most (none: nobody waited). The frame that has just ended is not waited for: its lists may not all be on their way yet. Where
    /// a wait gave nothing the next frames look only, until something comes free: a list that is on no way yet would hold each of them as long.
    pub(crate) fn makes_room(&self, longest: Duration, through: impl Fn(Instant) -> bool) -> Option<Duration> {
        let ends: Vec<_> = self.ends.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect();
        let (&(taken, _), older) = ends.split_last()?;
        let last = taken.saturating_sub(older.last().map_or(0, |e| e.0));
        let of = self.for_draws();
        let wanted = (last + 1).min(of);
        let has = || (self.done.load(Relaxed) + of).saturating_sub(self.next.load(Acquire));
        if has() >= wanted {
            return None;
        }
        let (began, mut waited) = (Instant::now(), false);
        loop {
            if let Some(&(taken, _)) = older.iter().rev().find(|(_, when)| through(*when)) {
                self.is_done(taken);
            }
            let took = began.elapsed();
            let is_all = older.last().is_none_or(|e| self.done.load(Relaxed) >= e.0);
            if is_all || has() >= wanted || self.in_vain[2].load(Relaxed) {
                return waited.then_some(took);
            }
            if took >= longest {
                self.in_vain[2].store(true, Relaxed);
                return Some(took);
            }
            std::thread::sleep(Duration::from_micros(100));
            waited = true;
        }
    }

    /// Those before number `taken` are free.
    fn is_done(&self, taken: u64) {
        if self.done.fetch_max(taken, Relaxed) < taken {
            self.in_vain.iter().for_each(|v| v.store(false, Relaxed));
        }
    }

    /// Waits until nobody reads the block that number `n` is, with no more than `of` in use. (The end of a frame says so too, but may not come before the one who asks goes on. The
    /// card is asked itself: what was taken before a frame's end belongs to lists that were begun before it.)
    #[cold]
    fn comes_free(&self, n: u64, of: u64, must: bool, mine: Option<Instant>, through: &impl Fn(Instant) -> bool) -> bool {
        let (longest, in_vain) = if must { (FOR_WHAT_MUST_BE, &self.in_vain[1]) } else { (FOR_A_BLOCK, &self.in_vain[0]) };
        let what = if must { "programs of computing" } else { "draws" };
        let began = Instant::now();
        self.waited.fetch_add(1, Relaxed);
        loop {
            let ends: Vec<_> = self.ends.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect();
            if let Some(&(taken, _)) = ends.iter().rev().find(|(_, when)| through(*when)) {
                self.is_done(taken);
            }
            let took = began.elapsed();
            self.longest.fetch_max(took.as_micros() as u64, Relaxed);
            if n < self.done.load(Relaxed) + of {
                return true;
            }
            // Nobody waits for a list of his own: the block goes with the first end behind it, and if his list was there before that, it holds the block.
            let end = ends.iter().find(|(taken, _)| n < taken + of);
            if mine.is_some_and(|mine| end.is_none_or(|(_, when)| *when >= mine)) {
                if !self.said[usize::from(must)].swap(true, Relaxed) {
                    tracing::warn!("PC renderer: all {of} blocks are in lists as old as the one that wants another: {what} are left out");
                }
                return false;
            }
            if in_vain.load(Relaxed) || took > longest {
                if !in_vain.swap(true, Relaxed) {
                    tracing::warn!("PC renderer: all {of} blocks are in lists the card is not through with after {} ms: {what} are left out", took.as_millis());
                }
                return false;
            }
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    /// How many were taken so far. Asked before the engine's frame is counted on ([`super::ends::Ends::ended`]), for [`Self::frame`].
    pub(crate) fn taken(&self) -> u64 {
        self.next.load(Acquire)
    }

    /// The engine ended a frame, and it is counted on. Recorders let go of what is left of their block with the next list they begin from then on. So no list
    /// begun after this has one of the first `taken`; one that was begun in between can have a later one, which belongs to the next frame.
    pub(crate) fn frame(&self, taken: u64, through: impl Fn(Instant) -> bool) {
        /// Ends that are kept at the most. (There is a list that does not end.)
        const ENDS: usize = 64;
        let mut ends = self.ends.lock().unwrap_or_else(|e| e.into_inner());
        self.most.fetch_max(taken.saturating_sub(ends.back().map_or(0, |e| e.0)), Relaxed);
        ends.push_back((taken, Instant::now()));
        while ends.len() > RING_FRAMES
            && let Some(&(taken, when)) = ends.front()
            && through(when)
        {
            self.is_done(taken);
            ends.pop_front();
        }
        if ends.len() > ENDS {
            // (Its blocks go with the next one's.)
            ends.pop_front();
        }
    }
}

/// Copies of constants that lie where the programs cannot name them, each as long as a slot shows it.
struct Copies {
    memory: Option<Mapped>,
    /// Places that are free, by size (256 bytes and its doubles), and where nothing was ever put.
    free: [Vec<u64>; 9],
    next: u64,
    /// The copy a slot shows: its size and its place.
    of: HashMap<u32, (usize, u64)>,
    /// Copies no slot shows any more, and since when.
    old: VecDeque<(u64, usize, u64)>,
    /// Some of the frame's: where they are from and a sum of what was there, to see whether the engine still writes there.
    look: Vec<(u64, u32, u64)>,
}

/// `XIAOHU_NATIVE_LAZY_COPIES=1` (off by default): defer allocating the 32 MiB (8 MiB with `FIXED_ROOM_SMALL`)
/// constant-copy upload buffer until a constant view actually lacks a short address (in practice 0 bytes are used).
fn lazy_copies() -> bool {
    #[cfg(test)]
    if tests::LAZY_COPIES_ON.get() {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_LAZY_COPIES");
        if on {
            tracing::info!("PC renderer: constant-copy buffer is allocated lazily on first use ({} MiB deferred; XIAOHU_NATIVE_LAZY_COPIES=1)", copies_bytes() >> 20);
        }
        on
    })
}

/// Bytes for all of them. (Of 32 MiB none was used in any log, up to 36 minutes long: the second addresses did not run out.)
fn copies_bytes() -> u64 {
    if super::space::small_rooms() { 8 << 20 } else { 32 << 20 }
}
/// Copies of a frame that are looked at again.
const LOOKS: usize = 64;

impl Copies {
    /// A place for `size` bytes that `slot` shows from now on.
    fn place(&mut self, slot: u32, size: u32, frame: u64) -> Option<u64> {
        let cap = self.memory.as_ref()?.bytes;
        let class = (size.next_power_of_two().max(256) / 256).trailing_zeros() as usize;
        let at = match self.free.get_mut(class)?.pop() {
            Some(at) => at,
            None if self.next + (256 << class) <= cap => {
                self.next += 256 << class;
                self.next - (256 << class)
            }
            None => return None,
        };
        if let Some((class, at)) = self.of.insert(slot, (class, at)) {
            self.old.push_back((frame, class, at));
        }
        Some(at)
    }

    /// `slot` does not show the copy at `at` any more. (If it has another one by now, that one stays.)
    fn release(&mut self, slot: u32, at: u64, frame: u64) {
        if let Entry::Occupied(its) = self.of.entry(slot)
            && its.get().1 == at
        {
            let (class, at) = its.remove();
            self.old.push_back((frame, class, at));
        }
    }

    /// The place `slot` was just given holds nothing: nobody has seen it.
    fn not_placed(&mut self, slot: u32) {
        if let Some((class, at)) = self.of.remove(&slot) {
            self.free[class].push(at);
        }
    }

    /// Bytes that slots show or that lists may still read.
    fn in_use(&self) -> u64 {
        self.next - self.free.iter().enumerate().map(|(class, all)| (all.len() as u64) << (8 + class)).sum::<u64>()
    }

    fn frame(&mut self, now: u64) {
        while self.old.front().is_some_and(|(since, ..)| since + FRAMES <= now) {
            let (_, class, at) = self.old.pop_front().expect("just seen");
            self.free[class].push(at);
        }
    }
}

/// A sum over the title's bytes.
///
/// # Safety
/// They are readable.
unsafe fn sum(address: u64, size: u32) -> u64 {
    // SAFETY: the caller's.
    let bytes = unsafe { std::slice::from_raw_parts(address as *const u8, size as usize) };
    bytes.chunks(8).fold(0xcbf2_9ce4_8422_2325, |sum, c| {
        let mut w = [0; 8];
        w[..c.len()].copy_from_slice(c);
        (sum ^ u64::from_le_bytes(w)).wrapping_mul(0x100_0000_01b3).rotate_left(23)
    })
}

/// What a slot's view of a texture of ours was asked for with, for when that one goes though its object stays ([`Views::wait_again`]).
#[derive(Clone, Copy)]
struct Asked {
    object: Name,
    shape: [u32; 14],
    words: Option<[u32; 10]>,
    unordered: bool,
}

/// The name of the object at `object`. (Tests name objects by small numbers of their own, at which there is no memory.)
fn named(object: usize) -> Name {
    if cfg!(test) && object < 1 << 20 { Name { object, turn: 0 } } else { Name::of(object) }
}

/// What a slot's view shows, alive as long as the slot says so.
#[derive(Clone)]
enum Keep {
    /// (The second only where such ones may go at all; the third how the slot shows it.)
    Ours(Arc<Tex>, Option<Box<Asked>>, How),
    File(FileTexture),
}

/// How a slot shows a texture of ours: the view's words as the card takes them, and which plane they are of.
#[derive(Clone, Copy)]
struct How {
    words: [u32; 10],
    plane: u32,
    unordered: bool,
}

/// How long work that is done only once waits for a texture whose bytes are on their way ([`Views::bring`]).
const BRING: Duration = Duration::from_millis(if cfg!(test) { 2_000 } else { 50 });
/// And how long for one the title writes again and again (a film's picture, its own small map of depths): the slot shows the one before, which
/// is a frame old, and the next frame has it.
const BRING_AGAIN: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 8 });

/// What a slot waits for ([`Views::waits`]): a texture of the files is on its way to it, that is worth waiting for (nobody has in vain), and it is one
/// the title writes itself, or has written [`COUNTED`] times since the slot shows it. Above these the slot counts what came to it.
const COMING: u8 = 1;
const WORTH: u8 = 2;
const WRITTEN: u8 = 4;
const OFTEN: u8 = 8;
const CAME: u8 = 16;
const COUNTED: u8 = u8::MAX / CAME + 1;

/// A slot that shows a texture of the files' kind.
/// A view of a texture of ours nothing was done with yet: the slot shows nothing, in its turn `turn`.
struct Unborn {
    slot: u32,
    turn: u32,
    /// The object, where another may have its address by the time a texture is made ([`Views::wait_again`]).
    name: Option<Name>,
    /// What the view was asked for with ([`Views::own`]).
    shape: [u32; 14],
    words: Option<[u32; 10]>,
    unordered: bool,
}

struct Shown {
    /// Its object, or its address where the view has no object.
    what: u64,
    says: Says,
    turn: u32,
}

#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) records: Apart,
    buffers: Apart,
    constants: Apart,
    ours: Apart,
    files: Apart,
    files_shown: AtomicU64,
    /// Views of textures of the files that have no memory yet. (The engine writes them anew when they do.)
    empty: AtomicU64,
    /// Waited for, for work that may be done only once ([`Views::bring`]): came, did not, microseconds in all, the longest.
    brought: AtomicU64,
    without: AtomicU64,
    bringing: AtomicU64,
    bringing_most: AtomicU64,
    samplers: Apart,
    /// Records past the title's slots, and the highest number seen.
    beyond: AtomicU64,
    highest: AtomicU64,
    /// Typed views that begin between two texels of the buffer they lie in.
    between: AtomicU64,
    /// Views of one draw, and those of memory nobody had said a buffer lies in.
    transient: Apart,
    loose: AtomicU64,
    /// Views written again because their buffer got other memory ([`Views::moved`]).
    moved: AtomicU64,
    /// Constants without a short address: programs that take them for raw bytes read nothing.
    long: AtomicU64,
    /// Constants that begin between two multiples of 256 bytes.
    off: Apart,
    /// Places of ready tables the engine wrote, and those of them that hold a copy of another place's record.
    entries: Apart,
    same: Apart,
    /// Places that borrowed a view and got their own because the other place was written anew.
    given: AtomicU64,
    /// Textures of ours nobody held any more but a place that was given back, and their bytes.
    ended: AtomicU64,
    ended_bytes: AtomicU64,
    /// Records the emulation wrote because ours have no room for what the title said.
    no_room: AtomicU64,
    /// Constants copied to where programs can name them, their bytes, and of those looked at again the ones that had changed.
    copied: AtomicU64,
    copied_bytes: AtomicU64,
    changed: AtomicU64,
    /// Slots with the mark of a structure for rays now, the most there were, and how often one got it ([`Views::structures`]).
    marked: AtomicU64,
    marked_most: AtomicU64,
    marks: AtomicU64,
}

/// The decoded outcome of [`Views::raw_view`]: a draw's own buffer view, or one the old path describes.
pub(crate) enum RawView {
    Buffer(BufferView),
    /// Definitely no raw bytes.
    None,
    /// Needs the legacy translation in [`Views::raw_bytes`].
    Other,
}

/// See [`Views::samplers_follow`] and [`Views::turn_samplers`].
#[derive(Default)]
struct Following {
    /// How much of the output's width they were last made for (`None`: they are as the engine made them).
    part: Option<f32>,
    /// By the slot: the engine's record, and what stands there.
    slots: HashMap<u32, (samplers::Record, [u32; 13])>,
    /// How many the log has told of ([`Samplers::says`]).
    told: u32,
}

/// Which descriptor heaps a view write targets.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeapTarget {
    Both,
    SeenOnly,
    PlainOnly,
}

/// The live sampler parts that work just now ([`samplers::CAP`] and the others).
#[inline]
fn sampler_parts_mask() -> u8 {
    use crate::engine::parts::{ANISO_AT_SPEED, ANISO_CAP, ANISO_SEEN, ANISO_SPEED_FREE, CALM_MIP, NATIVE_SAMPLERS};
    let mut mask: u8 = [
        (&ANISO_CAP, samplers::CAP),
        (&CALM_MIP, samplers::CALM),
        (&ANISO_SEEN, samplers::SEEN),
        (&NATIVE_SAMPLERS, samplers::NATIVE),
    ]
    .iter()
    .filter(|(part, _)| part.works())
    .map(|(_, bit)| *bit)
    .sum();
    if ANISO_AT_SPEED.is_in_place() && ANISO_AT_SPEED.works() && samplers::is_fast() {
        mask |= samplers::SPEED;
    }
    if ANISO_SPEED_FREE.is_in_place() && ANISO_SPEED_FREE.works() && samplers::is_fast() {
        mask |= samplers::SPEED_FREE;
    }
    mask
}

/// See the module.
pub(crate) struct Views {
    device: ID3D12Device,
    seen: Heap,
    plain: Heap,
    samplers: Heap,
    /// The samplers once more, from the first time on that a live part turns ([`Views::turn_samplers`]): lists read one heap while the other is written.
    samplers_too: OnceLock<Heap>,
    /// Which of the two lists set that begin now, and the frame it has been so since.
    samplers_now: AtomicUsize,
    samplers_since: AtomicU64,
    /// Whether every slot past the title's own clamps ([`fallback_sampler_words`]).
    clamps: bool,
    /// Formats the card reads buffers in, and those shaders write them in: a bit for each. (A view in another takes the card down.)
    texels: [u128; 2],
    shifts: Mapped,
    strides: Mapped,
    /// What these two were last given of each slot ([`listing`]): they lie in the card's memory, which the processor does not read. Empty without
    /// [`crate::engine::parts::LISTS_ONCE`].
    listed: Box<[AtomicU64]>,
    /// The draws' tables (t252), the persistent records' words first.
    pub(crate) tables: Arc<Mapped>,
    /// The shift of each slot in dwords, for the processor.
    shift_of: Box<[AtomicU8]>,
    /// The word that stands for the slot's constants by a short address (0: there is none).
    short_of: Box<[AtomicU32]>,
    /// The card's address of the first byte of a slot's buffer view or constants (0: it shows none).
    va_of: Box<[AtomicU64]>,
    /// Bitset of ring slots (`slot >= RING`) whose `plain` descriptor heap currently mirrors `seen` (`RING_SEEN_ONLY`).
    plain_ready: Box<[AtomicU64]>,
    /// The words tables have for a persistent place, as they were written last: plain, and packed above.
    told: Box<[AtomicU64]>,
    places: Places,
    shapes: Shapes,
    described: Samplers,
    /// Those of the engine's samplers that go by the size that is drawn ([`Views::samplers_follow`]) or live parts ([`Views::turn_samplers`]).
    following: Mutex<Following>,
    /// Last applied [`sampler_parts_mask`] (0xff before first sync).
    sampler_parts: AtomicU8,
    /// The slots that show textures of the files' kind. Such a texture is ours as soon as something is copied into it.
    shows: Box<[Mutex<HashMap<u32, Shown>>]>,
    /// Views of textures of ours nothing was done with so far, by the object: their slots show nothing.
    unborn: Mutex<Map<usize, Vec<Unborn>>>,
    /// Counts each slot's writes: what a thread brings for an older one is let go.
    turns: Box<[AtomicU32]>,
    /// Which slots wait for a texture of the files ([`COMING`]). Whoever writes one has [`Places::making`] of the slot.
    waits: Box<[AtomicU8]>,
    keeps: Box<[Mutex<HashMap<u32, Keep>>]>,
    /// What was written over, until no list reads it.
    old: Mutex<VecDeque<(u64, Keep)>>,
    frame: AtomicU64,
    /// [`Views::let_go_of`].
    went: AtomicU64,
    pub(crate) blocks: Blocks,
    /// Places behind the ring's blocks for draws' own views of buffers, where [`crate::engine::parts::KEPT_VIEWS`] is put in place.
    kept: Option<KeptViews>,
    /// Places behind the ring's blocks for copied multi-view runs of persistent slots, where [`crate::engine::parts::KEPT_RUNS`] is put in place.
    kept_runs: Option<KeptRuns>,
    /// Odd/even seqlock revisions of persistent descriptor slots (`0..TITLE`), allocated only when [`crate::engine::parts::KEPT_RUNS`] is wanted.
    rev: Box<[AtomicU32]>,
    copies: Mutex<Copies>,
    /// Frames count only because a list does not end ([`super::ends::Ends::hangs`]): what it reads must not go.
    pub(super) hangs: AtomicBool,
    /// Which second addresses slots showed when that was last looked at ([`Views::seconds_go`]), and incremental sweep state (`XIAOHU_NATIVE_VIEWS_NAMED_PORTIONS=1`).
    named_before: Mutex<(Vec<bool>, NamedSweep)>,
    /// Whether an incremental [`NamedSweep`] is currently in progress (avoids locking `named_before` on idle frames).
    named_active: AtomicBool,
    /// The card's address of their memory, and the short one (`0` until lazily allocated under `XIAOHU_NATIVE_LAZY_COPIES=1`).
    copies_at: (AtomicU64, AtomicU64),
    pub(crate) space: Arc<Space>,
    pub(crate) textures: Arc<Textures>,
    /// Who has the textures of the game's files.
    pub(crate) files: Arc<Files>,
    /// Buffer views of memory nothing stood behind when they were written: the slot, its turn, and what the record says.
    bare: Mutex<Vec<(Instant, u32, u32, Says)>>,
    any_bare: AtomicBool,
    /// Views of the title's own memory where that may be another soon ([`Space::may_go`]): the bytes, the slot, its turn, and what the record says.
    loose: Mutex<Vec<([u64; 2], u32, u32, Says)>>,
    /// Slots that show structures for rays, or are to ([`Views::structures`]). (Whoever has [`Places::making`] of a slot may lock it, never the other way.)
    traced: Mutex<HashMap<u32, Traced>>,
    pub(crate) counts: Counts,
    nulls: Mutex<HashMap<String, u64>>,
}

const SHARDS: usize = 64;

impl Views {
    /// `tables`: the buffer the draws' tables are written to (t252), longer than [`WORDS`].
    pub(crate) fn new(
        device: &ID3D12Device,
        space: Arc<Space>,
        textures: Arc<Textures>,
        tables: Arc<Mapped>,
        files: Arc<Files>,
    ) -> Result<Arc<Views>, String> {
        let copies = if lazy_copies() { None } else { Some(space.near(copies_bytes())?) };
        let (copies_va, copies_short) = copies.as_ref().map_or((0, 0), |m| (m.va, m.short));
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // (Kept views and kept runs have the last blocks of the ring's, which never go round then: 32 and 256 of 1,535.)
        let all = u64::from((SLOTS - 1 - RING) / BLOCK);
        let keeps = kept_views_wanted();
        let keeps_runs = kept_runs_wanted();
        let view_blocks = if keeps { u64::from(kept_views::PLACES.div_ceil(BLOCK)) } else { 0 };
        let run_blocks = if keeps_runs { u64::from(kept_runs::SLOTS.div_ceil(BLOCK)) } else { 0 };
        let round = all - view_blocks - run_blocks;
        let v = Arc::new(Views {
            device: device.clone(),
            seen: Heap::new(device, kind, SLOTS, true)?,
            plain: Heap::new(device, kind, SLOTS, false)?,
            samplers: Heap::new(device, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, SAMPLER_SLOTS, true)?,
            samplers_too: OnceLock::new(),
            samplers_now: AtomicUsize::new(0),
            samplers_since: AtomicU64::new(0),
            clamps: crate::system::ram::on("XIAOHU_NATIVE_PC_SAMPLER_CLAMP"),
            texels: texels(device),
            shifts: Mapped::new(device, u64::from(LISTED) * 4)?,
            strides: Mapped::new(device, u64::from(LISTED) * 4)?,
            // (What the card's memory holds at first nobody knows: each slot's first words are written.)
            listed: if lists_once_wanted() { (0..SLOTS).map(|_| AtomicU64::new(UNLISTED)).collect() } else { Box::default() },
            tables,
            shift_of: (0..SLOTS).map(|_| AtomicU8::new(0)).collect(),
            short_of: (0..SLOTS).map(|_| AtomicU32::new(0)).collect(),
            va_of: (0..SLOTS).map(|_| AtomicU64::new(0)).collect(),
            plain_ready: (0..((SLOTS - RING) as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            told: (0..TITLE).map(|_| AtomicU64::new(0)).collect(),
            places: Places::new(TITLE),
            shapes: Shapes::new(SHAPES),
            described: Samplers::new(),
            following: Mutex::default(),
            sampler_parts: AtomicU8::new(0xff),
            shows: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
            unborn: Mutex::default(),
            turns: (0..TITLE).map(|_| AtomicU32::new(0)).collect(),
            waits: (0..TITLE).map(|_| AtomicU8::new(0)).collect(),
            keeps: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
            old: Mutex::new(VecDeque::new()),
            frame: AtomicU64::new(0),
            went: AtomicU64::new(0),
            blocks: Blocks::new(round, asked_for("XIAOHU_NATIVE_PC_RING_BLOCKS")),
            kept: keeps.then(|| KeptViews::new(Self::ring_slot(round, 0))),
            kept_runs: keeps_runs.then(|| KeptRuns::new(Self::ring_slot(round + view_blocks, 0))),
            rev: if keeps_runs { (0..TITLE).map(|_| AtomicU32::new(0)).collect() } else { Box::default() },
            copies_at: (AtomicU64::new(copies_va), AtomicU64::new(copies_short)),
            hangs: AtomicBool::new(false),
            named_before: Mutex::new((Vec::new(), NamedSweep::new())),
            named_active: AtomicBool::new(false),
            copies: Mutex::new(Copies {
                memory: copies,
                free: Default::default(),
                next: 0,
                of: HashMap::new(),
                old: VecDeque::new(),
                look: Vec::new(),
            }),
            space,
            textures,
            files,
            bare: Mutex::new(Vec::new()),
            any_bare: AtomicBool::new(false),
            loose: Mutex::new(Vec::new()),
            traced: Mutex::default(),
            counts: Counts::default(),
            nulls: Mutex::new(HashMap::new()),
        });
        let me: Weak<Self> = Arc::downgrade(&v);
        v.files.shown_by(me);
        for slot in 0..SLOTS {
            v.null(slot, 4);
        }
        for s in 0..SAMPLER_SLOTS {
            v.sampler(s, &fallback_sampler_words(s, v.clamps));
        }
        let (window, at) = v.space.place_of_any(0).ok_or("the space has no first window")?;
        debug_assert_eq!(at, 0);
        v.raw(ARENA, window, 0, (ARENA_BYTES / 4) as u32);
        for (n, m) in [(0, &*v.tables), (1, &v.shifts), (3, &v.strides)] {
            v.raw(SYSTEM + n, &m.resource, 0, (m.bytes / 4) as u32);
        }
        v.says(ARENA, 0, 0, 0, 1);
        Ok(v)
    }

    /// The whole texture of the files that the title has a handle of, for a list that is recorded now.
    pub(crate) fn whole_file(&self, handle: u64) -> Option<FileTexture> {
        let t = self.files.now(handle, None, BRING)?;
        self.past(Keep::File(t.clone()));
        Some(t)
    }

    /// The same of a texture the title fills itself, by its memory. `known`: only one that was asked for before.
    pub(crate) fn whole_in_memory(&self, address: u64, shape: &[u32; 14], known: bool) -> Option<FileTexture> {
        self.whole_file(if known { self.files.known(address, shape) } else { self.files.plain(address, shape) }?)
    }

    /// Keeps something until no list reads it.
    fn past(&self, k: Keep) {
        self.old.lock().unwrap_or_else(|e| e.into_inner()).push_back((self.frame.load(Relaxed), k));
    }

    /// The heaps every list of ours sets.
    #[cfg(test)]
    pub(crate) fn heaps(&self) -> [Option<ID3D12DescriptorHeap>; 2] {
        self.heaps_now().0
    }

    /// The heaps a list of ours sets that begins now, and which of the two of samplers that is, for [`Self::sampler_card`].
    pub(crate) fn heaps_now(&self) -> ([Option<ID3D12DescriptorHeap>; 2], usize) {
        let which = self.samplers_now.load(Acquire);
        ([Some(self.seen.heap.clone()), Some(self.samplers_in(which).heap.clone())], which)
    }

    fn samplers_in(&self, which: usize) -> &Heap {
        if which == 0 { &self.samplers } else { self.samplers_too.get().unwrap_or(&self.samplers) }
    }

    /// Card memory held by shader-visible descriptor heaps and the shifts/strides buffers (excludes `tables` and `copies`, which live in `Space`).
    pub(crate) fn bytes_on_card(&self) -> [u64; 2] {
        let descriptors = u64::from(SLOTS) * self.seen.step as u64 + u64::from(SAMPLER_SLOTS) * self.samplers.step as u64;
        let buffers = self.shifts.bytes + self.strides.bytes;
        [descriptors, buffers]
    }
    #[inline]
    pub(crate) fn card(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        self.seen.card(slot)
    }
    #[inline]
    pub(crate) fn sampler_card(&self, which: usize, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        self.samplers_in(which).card(slot)
    }
    /// Where an address the card could not read lies beside the heaps, on a card whose places are addresses (AMD's): a program that opens a
    /// place outside a heap reads there.
    pub(crate) fn beside(&self, va: u64) -> Option<String> {
        let of = |heap: &Heap, count: u32, what: &str| {
            let (from, step) = (heap.gpu, heap.step as u64);
            // (The heaps lie in one stretch of 4 GiB, and so does whatever a place of 32 bits comes to.)
            if from == 0 || from >> 32 == 0 || from >> 32 != va >> 32 || step == 0 {
                return None;
            }
            Some(match va.checked_sub(from) {
                None => format!("{:#x} bytes before the heap of {what}", from - va),
                Some(at) if at / step < count.into() => format!("in the heap of {what}, place {}", at / step),
                Some(at) => format!("behind the end of the heap of {what}, as place {} of {count}", at / step),
            })
        };
        let all: Vec<_> = [of(&self.seen, SLOTS, "views"), of(&self.samplers, SAMPLER_SLOTS, "samplers")].into_iter().flatten().collect();
        (!all.is_empty()).then(|| all.join("; "))
    }
    /// A slot of the ring's block.
    #[inline]
    pub(crate) fn ring_slot(block: u64, n: u32) -> u32 {
        RING + block as u32 * BLOCK + n
    }

    /// Whether `slot` is an allocated ring slot (`slot >= RING`), distinct from persistent and system slots (`NULL`, `ARENA`, `SYSTEM..RING`).
    #[inline]
    fn in_ring(slot: u32) -> bool {
        slot >= RING
    }

    #[inline]
    fn plain_bit(slot: u32) -> Option<(usize, u64)> {
        slot.checked_sub(RING).map(|i| ((i / 64) as usize, 1u64 << (i % 64)))
    }

    /// Whether `self.plain` currently holds the up-to-date descriptor for `slot`. Always `true` for persistent and system slots.
    #[inline]
    pub(crate) fn has_plain(&self, slot: u32) -> bool {
        match Self::plain_bit(slot) {
            None => true,
            Some((word, bit)) => self.plain_ready[word].load(Acquire) & bit != 0,
        }
    }

    /// Fills a writable unsigned-integer view at `slot` of `resource` with `bits` in every channel. `false` if the plain heap has no copy of `slot`.
    ///
    /// # Safety
    /// An open list with [`Self::heaps`] set; `slot` holds a writable unsigned-integer view of `resource`, which lies in `UNORDERED_ACCESS`.
    pub(crate) unsafe fn fill(&self, list: &ID3D12GraphicsCommandList7, slot: u32, resource: &ID3D12Resource, bits: u32) -> bool {
        if !self.has_plain(slot) {
            return false;
        }
        // SAFETY: the caller's list, heaps and layout; `slot` is present in both heaps.
        unsafe { list.ClearUnorderedAccessViewUint(self.card(slot), self.plain.at(slot), resource, &[bits; 4], &[]) };
        true
    }

    /// Fills a writable floating-point or normalized view at `slot` of `resource` with `values`. `false` if the plain heap has no copy of `slot`.
    ///
    /// # Safety
    /// An open list with [`Self::heaps`] set; `slot` holds a writable float/UNORM/SNORM view of `resource`, which lies in `UNORDERED_ACCESS`.
    pub(crate) unsafe fn clear_float(&self, list: &ID3D12GraphicsCommandList7, slot: u32, resource: &ID3D12Resource, values: [f32; 4]) -> bool {
        if !self.has_plain(slot) {
            return false;
        }
        // SAFETY: the caller's list, heaps and layout; `slot` is present in both heaps.
        unsafe { list.ClearUnorderedAccessViewFloat(self.card(slot), self.plain.at(slot), resource, &values, &[]) };
        true
    }

    #[inline]
    fn set_plain(&self, slot: u32, ready: bool) {
        if let Some((word, bit)) = Self::plain_bit(slot) {
            let cell = &self.plain_ready[word];
            let cur = cell.load(Relaxed);
            if ready {
                if cur & bit == 0 {
                    cell.fetch_or(bit, Release);
                }
            } else if cur & bit != 0 {
                cell.fetch_and(!bit, Release);
            }
        }
    }

    #[inline]
    fn ring_target(&self, slot: u32) -> HeapTarget {
        if Self::in_ring(slot) && crate::engine::parts::ring_seen_only_on() {
            HeapTarget::SeenOnly
        } else {
            HeapTarget::Both
        }
    }

    #[inline]
    fn for_heaps(&self, slot: u32, target: HeapTarget, mut write: impl FnMut(&Heap)) {
        let rev = self.rev.get(slot as usize);
        if let Some(r) = rev {
            r.fetch_add(1, AcqRel);
        }
        match target {
            HeapTarget::Both => {
                write(&self.plain);
                write(&self.seen);
                self.set_plain(slot, true);
            }
            HeapTarget::SeenOnly => {
                write(&self.seen);
                self.set_plain(slot, false);
            }
            HeapTarget::PlainOnly => {
                write(&self.plain);
                self.set_plain(slot, true);
            }
        }
        if let Some(r) = rev {
            r.fetch_add(1, Release);
        }
    }

    /// A slot of ours that shows nothing.
    pub(crate) fn null(&self, slot: u32, dimension: u32) {
        self.null_in(slot, dimension, self.ring_target(slot));
    }

    fn null_in(&self, slot: u32, dimension: u32, target: HeapTarget) {
        if target != HeapTarget::PlainOnly {
            self.says(slot, 0, 0, 0, 0);
        }
        let mut w = [0u32; 10];
        (w[0], w[1], w[2]) = (28, dimension, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING);
        match dimension {
            decode::BUFFER => (w[0], w[8]) = (39, 1),
            3 | 5 => (w[5], w[7]) = (1, 1),
            7 => w[5] = 1,
            10 => (w[5], w[7]) = (1, 1),
            _ => w[5] = 1,
        }
        self.for_heaps(slot, target, |h| {
            // SAFETY: a view of nothing in our own heap.
            unsafe { self.device.CreateShaderResourceView(None, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&w)), h.at(slot)) };
        });
    }

    /// Returns the internal `Tex::id` behind a descriptor slot, if it points to one of the engine's textures.
    pub(crate) fn tex_id(&self, slot: u32) -> Option<u32> {
        let guard = self.keeps[slot as usize % self.keeps.len()].lock().unwrap_or_else(|e| e.into_inner());
        match guard.get(&slot)? {
            Keep::Ours(t, _, _) => Some(t.id),
            Keep::File(_) => None,
        }
    }

    /// Creates a plain 2D texture SRV in `slot` (both plain and shader-visible heaps) for internal passes.
    pub(crate) fn srv_texture(&self, slot: u32, tex: &ID3D12Resource, format: DXGI_FORMAT) {
        self.says(slot, 0, 0, 0, 0);
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
            },
        };
        self.for_heaps(slot, HeapTarget::Both, |h| {
            // SAFETY: live 2D texture in our own descriptor heap.
            unsafe { self.device.CreateShaderResourceView(tex, Some(&desc), h.at(slot)) };
        });
    }

    fn raw(&self, slot: u32, buffer: &ID3D12Resource, first: u64, dwords: u32) {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV { FirstElement: first, NumElements: dwords, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW },
            },
        };
        for h in [&self.plain, &self.seen] {
            // SAFETY: a view of a live buffer in our own heap.
            unsafe { self.device.CreateShaderResourceView(buffer, Some(&desc), h.at(slot)) };
        }
    }

    /// Writes a slot's shift and stride for the programs; with [`crate::engine::parts::LISTS_ONCE`] only what is another than the list has. Whether
    /// that is on.
    ///
    /// The lists hold at all times what they held without it: a word is left out only where the same one stands. That is known because a slot has one
    /// writer at a time: who has [`Places::making`] of a persistent one, the recorder that has the ring's block, who makes a kept place
    /// ([`KeptViews::slot`]). The next one comes behind a lock or after frames. (A block nobody reads, [`Blocks::waste`], can have two; no program looks
    /// its slots up.)
    #[inline]
    fn list(&self, slot: u32, shift: u32, stride: u32) -> bool {
        let Some(listed) = self.listed.get(slot as usize) else {
            self.shifts.put(slot, shift);
            self.strides.put(slot, stride);
            return false;
        };
        // (While it is held off both are written, and what is there is known when it is let go again.)
        let once = lists_once_on();
        let (shifts, strides, now) = listing(listed.load(Relaxed), shift, stride, once);
        if shifts {
            self.shifts.put(slot, shift);
        }
        if strides {
            self.strides.put(slot, stride);
        }
        if shifts || strides {
            listed.store(now, Relaxed);
        }
        once
    }

    /// Writes a slot's shift alone: the mark of a structure for rays, or its end. What [`Self::list`] knows of the slot is nothing from then on, so
    /// whoever writes a view there next writes both words, and takes a mark away whatever stood there before it.
    fn list_mark(&self, slot: u32, shift: u32) {
        self.shifts.put(slot, shift);
        if let Some(listed) = self.listed.get(slot as usize) {
            listed.store(UNLISTED, Relaxed);
        }
    }

    /// What programs and the recorder are told of the slot beside its view: the card's address of its bytes, the word with their short
    /// address, and its entries in the shift and stride lists.
    fn says(&self, slot: u32, va: u64, short: u32, shift: u32, stride: u32) {
        let once = self.list(slot, shift, stride);
        let at = slot as usize;
        self.va_of[at].store(va, Relaxed);
        let was = if once || record_lean_on() || fast_stage_on() {
            // (Ring slots belong to one recorder and always have `short == 0`; persistent slots hold `places.making(slot)`.
            // Checking first avoids a `LOCK XCHG` immediately behind the two WC stores above.)
            let cur = self.short_of[at].load(Relaxed);
            if cur == short { cur } else { self.short_of[at].swap(short, Relaxed) }
        } else {
            self.short_of[at].swap(short, Relaxed)
        };
        if was != short && was & BYTES != 0 {
            let copies_short = self.copies_at.1.load(Acquire);
            if copies_short != 0
                && let Some(copy) = (u64::from(was & !BYTES) * 16).checked_sub(copies_short)
                && copy < copies_bytes()
            {
                self.copies.lock().unwrap_or_else(|e| e.into_inner()).release(slot, copy, self.frame.load(Relaxed));
            }
        }
        self.shift_of[at].store((shift / 4) as u8, Release);
        if slot < TITLE {
            self.tell(slot);
        }
    }

    /// Writes the words with which tables name the view of persistent place `place`. (Whoever does so has [`Places::making`] of it.)
    fn tell(&self, place: u32) {
        let of = self.of(place);
        let (plain, packed) = (self.word(of, false), self.word(of, true));
        let both = u64::from(plain) | u64::from(packed) << 32;
        let changed = if record_lean_on() || fast_stage_on() {
            let cur = self.told[place as usize].load(Relaxed);
            if cur == both {
                false
            } else {
                self.told[place as usize].store(both, Release);
                true
            }
        } else {
            self.told[place as usize].swap(both, Release) != both
        };
        if changed {
            self.tables.put(place, plain);
            self.tables.put(place + TITLE, packed);
        }
    }

    /// The table word for persistent place `place` (`plain` or `packed`), read in one load from [`Self::told`] instead of chasing `places.of`,
    /// `short_of` and `shift_of` separately.
    #[inline]
    pub(crate) fn told_word(&self, place: u32, packed: bool) -> u32 {
        let both = self.told[place as usize].load(Acquire);
        if packed { (both >> 32) as u32 } else { both as u32 }
    }

    /// The slot with the view of persistent place `place`: its own, or that of the record it holds a copy of.
    #[inline]
    pub(crate) fn of(&self, place: u32) -> u32 {
        self.places.of(place)
    }

    /// Slot `slot` has been written: whoever borrows it has the same words for it.
    fn tell_borrowers(&self, slot: u32) {
        for place in self.places.borrowers(slot) {
            let _making = self.places.making(place);
            self.tell(place);
        }
    }

    /// How many dwords behind a multiple of 16 bytes the bytes of a slot's raw view begin.
    #[inline]
    pub(crate) fn shift(&self, slot: u32) -> u32 {
        u32::from(self.shift_of[slot as usize].load(Acquire))
    }

    /// The word that names the slot itself; `packed`: the program takes a raw view's shift from it.
    #[inline]
    pub(crate) fn slot_word(&self, slot: u32, packed: bool) -> u32 {
        if packed { slot | u32::from(self.shift_of[slot as usize].load(Acquire)) << 28 } else { slot }
    }
    /// The word a table has for the slot: a short address where its constants have one.
    #[inline]
    pub(crate) fn word(&self, slot: u32, packed: bool) -> u32 {
        match self.short_of[slot as usize].load(Relaxed) {
            0 => self.slot_word(slot, packed),
            short => short,
        }
    }
    /// Whether the slot's constants are named by a short address in tables.
    #[inline]
    pub(crate) fn is_short(&self, slot: u32) -> bool {
        self.short_of[slot as usize].load(Relaxed) != 0
    }
    /// The card's address of the first byte the title's view shows (0: it is no view of bytes).
    #[inline]
    pub(crate) fn va(&self, slot: u32) -> u64 {
        self.va_of[slot as usize].load(Relaxed)
    }

    /// Whether `slot` still points at the live card address of `v`.
    #[inline]
    pub(crate) fn same_buffer(&self, slot: u32, v: &BufferView) -> bool {
        let va = self.space.va(v.address);
        va != 0 && self.va(slot) == va + u64::from(v.shift)
    }
    /// Where the words of a ready table of the engine's that begins at a persistent record lie in the tables' buffer, in bytes.
    #[inline]
    pub(crate) fn table(first: u32, packed: bool) -> u64 {
        4 * (u64::from(first) + if packed { u64::from(TITLE) } else { 0 })
    }

    /// Writes a buffer view into a slot of either region. `false`: the card has no such view, the slot holds none.
    pub(crate) fn buffer(&self, slot: u32, v: &BufferView) -> bool {
        self.buffer_in(slot, v, self.ring_target(slot))
    }

    fn buffer_in(&self, slot: u32, v: &BufferView, target: HeapTarget) -> bool {
        let lean = record_lean_on();
        let (mut window, mut at, mut room, base_va) = if lean {
            let Some(found) = self.space.buffer_place(v.address) else {
                if target != HeapTarget::PlainOnly {
                    self.why_of("a buffer outside the title's space", || format!("slot {slot}: {v:?}"));
                }
                self.null_in(slot, decode::BUFFER, target);
                return false;
            };
            found
        } else {
            let Some((window, at)) = self.space.place_of_any(v.address) else {
                if target != HeapTarget::PlainOnly {
                    self.why_of("a buffer outside the title's space", || format!("slot {slot}: {v:?}"));
                }
                self.null_in(slot, decode::BUFFER, target);
                return false;
            };
            (window, at, self.space.room(v.address), 0)
        };
        let (format, element, raw) = match v.form {
            Form::Raw => (DXGI_FORMAT_R32_TYPELESS, 4, true),
            Form::Typed { format, texel } => (DXGI_FORMAT(format as i32), u64::from(texel), false),
        };
        if element == 12
            && at % 12 != 0
            && let Some(other) = self.space.on_twelve(v.address, 12 * u64::from(v.count))
        {
            (window, at, room) = other;
        }
        if at % element != 0 {
            if target != HeapTarget::PlainOnly {
                self.counts.between.fetch_add(1, Relaxed);
                self.why(&format!("a view of format {} that begins {} bytes behind a texel of its window", format.0, at % element));
            }
            self.null_in(slot, decode::BUFFER, target);
            return false;
        }
        if !raw && self.texels[usize::from(v.unordered)] >> format.0 & 1 == 0 {
            if target != HeapTarget::PlainOnly {
                self.why_of("a buffer in a format the card does not have for them", || format!("slot {slot}: {v:?}"));
            }
            self.null_in(slot, decode::BUFFER, target);
            return false;
        }
        let count = u64::from(v.count).min(room / element) as u32;
        if v.unordered {
            // (The card writes through it: in the copy of the frames' data the place has memory before it does.)
            self.space.card_writes(v.address, u64::from(count) * element);
        }
        self.for_heaps(slot, target, |h| {
            // SAFETY: a view inside a live window, in our own heap.
            unsafe {
                if v.unordered {
                    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                FirstElement: at / element,
                                NumElements: count,
                                Flags: if raw { D3D12_BUFFER_UAV_FLAG_RAW } else { D3D12_BUFFER_UAV_FLAG_NONE },
                                ..Default::default()
                            },
                        },
                    };
                    self.device.CreateUnorderedAccessView(window, None, Some(&desc), h.at(slot));
                } else {
                    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_SRV {
                                FirstElement: at / element,
                                NumElements: count,
                                StructureByteStride: 0,
                                Flags: if raw { D3D12_BUFFER_SRV_FLAG_RAW } else { D3D12_BUFFER_SRV_FLAG_NONE },
                            },
                        },
                    };
                    self.device.CreateShaderResourceView(window, Some(&desc), h.at(slot));
                }
            }
        });
        if target != HeapTarget::PlainOnly {
            let va = if lean { base_va } else { self.space.va(v.address) };
            self.says(slot, va + u64::from(v.shift), 0, v.shift, v.stride);
        }
        true
    }

    fn constants(&self, slot: u32, address: u64, size: u32, says: &Says, last: bool) {
        let (mut va, mut short, mut its_own) = (0, 0, 0);
        let mut desc = D3D12_CONSTANT_BUFFER_VIEW_DESC::default();
        // (The engine empties records of its pools with constants of nothing.)
        if address == 0 || size == 0 {
        } else if address % 16 == 0 && self.space.place_of_any(address).is_some() {
            self.stands(slot, address, u64::from(size), says, last);
            va = self.space.va(address);
            let own = self.space.short(address, u64::from(size));
            short = own.map_or(0, short_word);
            // (Only one that may go to others has to be looked at again.)
            its_own = own.filter(|&at| SECONDS_BACK.on() && self.space.second_at(at).is_some()).map_or(0, short_word);
            if short == 0 && self.space.backed(address, u64::from(size)) {
                match self.copy_constants(slot, address, size) {
                    Some(at) => (va, short) = (self.copies_at.0.load(Acquire) + at, short_word(self.copies_at.1.load(Acquire) + at)),
                    None => {
                        self.counts.long.fetch_add(1, Relaxed);
                        self.why("constants the programs cannot name");
                    }
                }
            }
            // A card of a PC takes constants from multiples of 256 bytes only. For those between them (in the game's files they begin on 16) the
            // recorder makes copies, where a program wants more than their short address.
            if va % 256 == 0 {
                desc = D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: va, SizeInBytes: size.min(65536).next_multiple_of(256) };
            } else {
                self.counts.off.fetch_add(1, Relaxed);
            }
        } else {
            self.why_of("constants where none can be", || format!("slot {slot}: {size} bytes at {address:#x}"));
        }
        self.for_heaps(slot, self.ring_target(slot), |h| {
            // SAFETY: a view inside a live window (or of nothing), in our own heap.
            unsafe { self.device.CreateConstantBufferView(Some(&desc), h.at(slot)) };
        });
        self.says(slot, va, short, 0, 0);
        // (Once more now that [`Self::named`] finds it: no list has to be open here, so frames can go by between the two, and the address go to others.)
        if its_own != 0 && self.space.short(address, u64::from(size)).map_or(0, short_word) != its_own {
            self.constants(slot, address, size, says, last);
        }
    }

    /// Copies constants out of the title's own memory, for as long as `slot` shows them: where the copy lies.
    fn copy_constants(&self, slot: u32, address: u64, size: u32) -> Option<u64> {
        let size = size.min(65536);
        let mut c = self.copies.lock().unwrap_or_else(|e| e.into_inner());
        if c.memory.is_none() {
            let mem = self.space.near(copies_bytes()).ok()?;
            self.copies_at.0.store(mem.va, Release);
            self.copies_at.1.store(mem.short, Release);
            c.memory = Some(mem);
        }
        let at = c.place(slot, size, self.frame.load(Relaxed))?;
        let cpu = c.memory.as_ref()?.cpu;
        // SAFETY: a place of its own for this many bytes; the title's bytes are there, as their record says.
        unsafe {
            if !self.space.read(address, (cpu + at as usize) as *mut u8, u64::from(size)) {
                c.not_placed(slot);
                return None;
            }
            if c.look.len() < LOOKS && self.space.pointer(address) == Some(address as *mut u8) {
                c.look.push((address, size, sum(address, size)));
            }
        }
        self.counts.copied.fetch_add(1, Relaxed);
        self.counts.copied_bytes.fetch_add(u64::from(size), Relaxed);
        Some(at)
    }

    /// Shows constants of ours in a slot of the ring.
    pub(crate) fn copied(&self, slot: u32, va: u64, size: u32) {
        let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: va, SizeInBytes: size.min(65536).next_multiple_of(256) };
        // SAFETY: a view of a buffer of ours that stays, in our own heap.
        unsafe { self.device.CreateConstantBufferView(Some(&desc), self.seen.at(slot)) };
        self.va_of[slot as usize].store(va, Relaxed);
        self.set_plain(slot, false);
    }

    /// Sees to it that memory stands behind bytes a slot shows: the title's own where nobody says that a buffer lies there.
    fn stands(&self, slot: u32, address: u64, len: u64, says: &Says, last: bool) {
        let ring = Self::of_ring(slot);
        // Vertices that rest ([`super::rests`]): a draw's own view brings them back as any draw does; one that lasts is named by tables nobody looks
        // into, so what it shows stays from now on.
        if self.space.rests.watching() {
            let rests = if ring { self.space.rests.reached(address, len) } else { self.space.rests.viewed(address, len) };
            if rests {
                super::buffers::wakes(&self.space, address, len);
            }
        }
        if last && !ring && !self.space.backed(address, len) && pieces::around(address as usize).is_none() {
            // Not streamed memory: whoever puts a buffer there says so, if late, and the view shows its place already. (To be shown now, the page would
            // have to be opened by its address, while others write into it. See [`pieces`].)
            self.why_of("a view of streamed memory nobody has said anything about yet", || format!("slot {slot}: {len} bytes at {address:#x}"));
            return;
        }
        let missing = if ring { !self.space.known(address, len) } else { last && !self.space.backed(address, len) };
        if missing {
            // (What a draw names has no buffer, or nobody will say so any more.)
            let wants = if ring { Wants::Always("a draw's view") } else { Wants::Perhaps };
            if let Err(why) = self.space.show(address, len, wants) {
                self.why(&format!("memory that cannot be shown: {}", why.split(" at ").next().unwrap_or(&why)));
                return;
            }
        }
        if self.space.backed(address, len) {
            if !ring && self.space.may_go(address) {
                /// When there are so many, those that were written over since go.
                const MANY: usize = 1024;
                let mut loose = self.loose.lock().unwrap_or_else(|e| e.into_inner());
                if loose.len() >= MANY && loose.len().is_power_of_two() {
                    loose.retain(|(_, slot, turn, _)| self.turns[*slot as usize].load(Relaxed) == *turn);
                }
                loose.push(([address, len], slot, self.turns[slot as usize].load(Relaxed), says.clone()));
            }
        } else if !ring && !last {
            // (The engine writes a buffer's views before it says that it made it.)
            let turn = self.turns[slot as usize].load(Relaxed);
            self.bare.lock().unwrap_or_else(|e| e.into_inner()).push((Instant::now(), slot, turn, says.clone()));
            self.any_bare.store(true, Relaxed);
        }
    }

    fn texture(&self, slot: u32, resource: &ID3D12Resource, words: Option<&[u32; 10]>, unordered: bool) {
        self.texture_in(slot, resource, words, unordered, self.ring_target(slot));
    }

    fn texture_in(&self, slot: u32, resource: &ID3D12Resource, words: Option<&[u32; 10]>, unordered: bool, target: HeapTarget) {
        self.for_heaps(slot, target, |h| {
            // SAFETY: a view of a live texture (the slot keeps it), in our own heap.
            unsafe {
                if unordered {
                    let d = words.map(as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>);
                    self.device.CreateUnorderedAccessView(resource, None, d.as_ref().map(std::ptr::from_ref), h.at(slot));
                } else {
                    let d = words.map(as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>);
                    self.device.CreateShaderResourceView(resource, d.as_ref().map(std::ptr::from_ref), h.at(slot));
                }
            }
        });
        if target != HeapTarget::PlainOnly {
            self.says(slot, 0, 0, 0, 0);
        }
    }

    /// Backfills `self.plain` for a ring slot that was originally written to `self.seen` alone (`RING_SEEN_ONLY`),
    /// right before `copy_run` copies from `slot`.
    ///
    /// # Safety
    /// As [`Self::read`].
    pub(crate) unsafe fn ensure_plain(&self, slot: u32, record: u64, is_half: bool) {
        if !Self::in_ring(slot) || self.has_plain(slot) {
            return;
        }
        let target = HeapTarget::PlainOnly;
        if record == 0 {
            self.null_in(slot, 4, target);
            return;
        }
        // SAFETY: the caller's.
        let Some(mut r) = (unsafe { self.read(record) }) else {
            self.null_in(slot, 4, target);
            return;
        };
        if is_half {
            let words = match &mut r {
                Says::Shader { desc: Some(d), .. } | Says::Unordered { desc: Some(d), .. } => Some(&mut d[..]),
                Says::Placed { desc, .. } => Some(&mut desc[..]),
                _ => None,
            };
            if let Some(words) = words
                && words[1] == decode::BUFFER
                && let Some(unsigned) = unsigned_twin(words[0])
            {
                words[0] = unsigned;
            }
        }
        match r {
            Says::Constant { size, .. } => {
                let va = self.va(slot);
                let desc = if va != 0 && va % 256 == 0 && size != 0 {
                    D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: va, SizeInBytes: size.min(65536).next_multiple_of(256) }
                } else {
                    D3D12_CONSTANT_BUFFER_VIEW_DESC::default()
                };
                self.for_heaps(slot, target, |h| {
                    // SAFETY: a view in our own heap.
                    unsafe { self.device.CreateConstantBufferView(Some(&desc), h.at(slot)) };
                });
            }
            Says::Shader { resource, desc } | Says::Unordered { resource, desc } => {
                let unordered = matches!(r, Says::Unordered { .. });
                match resource.what() {
                    Some(What::Buffer { address, bytes }) => {
                        let words = desc.unwrap_or_else(|| whole_buffer(bytes, unordered));
                        match decode::buffer(&words, unordered, address) {
                            Ok(v) => {
                                self.buffer_in(slot, &v, target);
                            }
                            Err(_) => self.null_in(slot, decode::BUFFER, target),
                        }
                    }
                    Some(What::Texture { desc: shape, address }) => {
                        if let Some(tex) = self.textures.fitting(resource.object, &shape)
                            && let Some((view, part)) = tex.view(desc.as_ref(), unordered)
                        {
                            self.texture_in(slot, tex.viewed(unordered, part.plane), Some(&view), unordered, target);
                            self.past(Keep::Ours(tex, None, How { words: view, plane: part.plane, unordered }));
                        } else if !unordered {
                            let handle = if files::is_handle(address) { Some(address) } else { self.files.plain(address, &shape) };
                            if let Some(t) = handle.and_then(|h| self.files.now(h, desc.as_ref(), BRING)) {
                                self.texture_in(slot, t.resource(), Some(&t.words), false, target);
                                self.past(Keep::File(t));
                            } else {
                                self.null_in(slot, desc.map_or(4, |w| w[1].clamp(2, 10)), target);
                            }
                        } else {
                            self.null_in(slot, desc.map_or(4, |w| w[1].clamp(2, 10)), target);
                        }
                    }
                    None => self.null_in(slot, 4, target),
                }
            }
            Says::Placed { unordered, resource, desc } => {
                let address = self.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                let words: [u32; 10] = desc[..10].try_into().expect("ten");
                if resource[0] == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 {
                    match decode::buffer(&words, unordered, address) {
                        Ok(v) => {
                            self.buffer_in(slot, &v, target);
                        }
                        Err(_) => self.null_in(slot, decode::BUFFER, target),
                    }
                } else if let Some(object) = self.textures.target_at(address)
                    && let Some(What::Texture { desc: shape, .. }) = resources::what(object)
                    && let Some(tex) = self.textures.fitting(object, &shape)
                    && let Some((view, part)) = tex.view(Some(&words), unordered)
                {
                    self.texture_in(slot, tex.viewed(unordered, part.plane), Some(&view), unordered, target);
                    self.past(Keep::Ours(tex, None, How { words: view, plane: part.plane, unordered }));
                } else if !unordered && address != 0 {
                    let handle = if files::is_handle(address) { Some(address) } else { self.files.plain(address, &resource) };
                    if let Some(t) = handle.and_then(|h| self.files.now(h, Some(&words), BRING)) {
                        self.texture_in(slot, t.resource(), Some(&t.words), false, target);
                        self.past(Keep::File(t));
                    } else {
                        self.null_in(slot, words[1].clamp(2, 10), target);
                    }
                } else {
                    self.null_in(slot, words[1].clamp(2, 10), target);
                }
            }
        }
    }

    /// Writes the title's sampler into its slot.
    fn sampler(&self, slot: u32, words: &[u32; 13]) {
        if slot < SAMPLER_SLOTS {
            for heap in [Some(&self.samplers), self.samplers_too.get()].into_iter().flatten() {
                self.sampler_in(heap, slot, words);
            }
        }
    }

    fn sampler_in(&self, heap: &Heap, slot: u32, words: &[u32; 13]) {
        // SAFETY: a sampler in our own heap, which has `SAMPLER_SLOTS` (the callers').
        unsafe { self.device.CreateSampler(&as_desc::<D3D12_SAMPLER_DESC, 13>(words), heap.at(slot)) };
    }

    /// The slot shows something else from now on: what it showed goes when no list reads it. Its turn.
    fn turn(&self, slot: u32, keep: Option<Keep>) -> u32 {
        // (A draw's view is gone before any texture it can show.)
        if Self::of_ring(slot) {
            return 0;
        }
        let mut shard = self.keeps[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner());
        let turn = self.turns.get(slot as usize).map_or(0, |t| t.fetch_add(1, Relaxed) + 1);
        if let Some(w) = self.waits.get(slot as usize) {
            w.store(0, Release);
        }
        let before = match keep {
            Some(k) => shard.insert(slot, k),
            None => shard.remove(&slot),
        };
        drop(shard);
        if let Some(k) = before {
            self.old.lock().unwrap_or_else(|e| e.into_inner()).push_back((self.frame.load(Relaxed), k));
        }
        turn
    }

    /// What the record at `record` says; `None`: nothing (one that was never written).
    ///
    /// # Safety
    /// `record` is a view record of the engine's, readable for 32 bytes, that nobody writes meanwhile.
    pub(crate) unsafe fn read(&self, record: u64) -> Option<Says> {
        // SAFETY: the caller's.
        records::read(&self.shapes, &unsafe { get::<Words>(record as usize) })
    }

    /// The address and size of the constants the record at `record` is of, if it is of constants.
    ///
    /// # Safety
    /// As [`Self::read`].
    #[inline]
    pub(crate) unsafe fn constants_at(record: u64) -> Option<(u64, u32)> {
        // SAFETY: the caller's.
        records::constants_of(&unsafe { get::<Words>(record as usize) })
    }

    /// The engine put a record into one of its ready tables: at `record`, which is its persistent place `place`.
    ///
    /// # Safety
    /// As [`Self::read`].
    pub(crate) unsafe fn entry(&self, place: u32, record: u64) {
        self.counts.entries.fetch_add(1, Relaxed);
        // SAFETY: the caller's.
        let w = unsafe { get::<Words>(record as usize) };
        if place < TITLE
            && let Some(lender) = records::origin(&w)
        {
            let sum = records::sum(&w);
            if record_lean_on() && self.places.already_borrows(place, lender, sum) {
                self.counts.same.fetch_add(1, Relaxed);
                return;
            }
            let making = self.places.making(place);
            if let Some(anew) = self.places.borrow(place, lender, sum) {
                self.counts.same.fetch_add(1, Relaxed);
                if anew {
                    self.tell(place);
                    // (As long as nobody else makes the place a view: that one's texture would be let go here. Its own slot stays as it is until
                    // then, for lists that read it still: what it showed is kept for them.)
                    self.turn(place, None);
                    drop(making);
                    // (It shows nothing new any more: neither to those that borrowed that.)
                    // SAFETY: the caller's.
                    unsafe { self.give_views(place, 0, record) };
                }
                return;
            }
        }
        // SAFETY: the caller's.
        unsafe { self.record(place, record) };
    }

    /// The engine wrote its persistent record `place`, at `record`.
    ///
    /// # Safety
    /// As [`Self::read`].
    pub(crate) unsafe fn record(&self, place: u32, record: u64) {
        self.counts.records.fetch_add(1, Relaxed);
        self.counts.highest.fetch_max(u64::from(place), Relaxed);
        if place >= TITLE {
            self.counts.beyond.fetch_add(1, Relaxed);
            return;
        }
        // SAFETY: the caller's.
        unsafe {
            self.give_views(place, records::sum(&get::<Words>(record as usize)), record);
            self.own_view(place, record);
        }
    }

    /// The own view of `place`, at `record`, is made from words with this sum from now on: places that hold others and borrowed it get their own.
    ///
    /// # Safety
    /// As [`Self::read`], for every record of the heap.
    unsafe fn give_views(&self, place: u32, sum: u64, record: u64) {
        for borrower in self.places.written(place, sum) {
            self.counts.given.fetch_add(1, Relaxed);
            // SAFETY: the caller's. (If the engine writes it just now, it says so afterwards, and the view is made again.)
            unsafe { self.own_view(borrower, record - 32 * u64::from(place) + 32 * u64::from(borrower)) };
        }
    }

    /// The engine gave back `place`, with its record at `record`, and no list reads it any more: what it showed is kept alive for it no longer.
    ///
    /// # Safety
    /// As [`Self::read`], for every record of the heap.
    pub(crate) unsafe fn given_back(&self, place: u32, record: u64) {
        // (Most show buffers, or a file's texture that is gone already.)
        match self.keeps[place as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner()).get(&place) {
            // (Constants keep a second address from going to others for as long as they are shown.)
            None if !self.is_short(place) || !SECONDS_BACK.on() => return,
            None => {}
            Some(Keep::Ours(t, ..)) if Arc::strong_count(t) == 1 => {
                self.counts.ended.fetch_add(1, Relaxed);
                self.counts.ended_bytes.fetch_add(t.bytes, Relaxed);
            }
            Some(_) => {}
        }
        // (A ready table with a copy of the record goes on showing what that says.)
        // SAFETY: the caller's.
        unsafe { self.give_views(place, 0, record) };
        let _making = self.places.making(place);
        self.turn(place, None);
        self.null(place, 4);
    }

    /// These textures of ours (by their numbers) go now: what still shows one, a place whose record speaks of an object that is gone, shows nothing.
    /// (No list is begun that the card is not through with, and none begins until this returns.)
    pub(crate) fn let_go_of(&self, these: &HashSet<u32>) {
        // Copies of views that were made for a draw may show them too.
        self.went.fetch_add(1, Release);
        let is = |k: &Keep| matches!(k, Keep::Ours(t, ..) if these.contains(&t.id));
        let shard = |slot: u32| self.keeps[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner());
        let slots: Vec<u32> = (0..SHARDS as u32).flat_map(|n| shard(n).iter().filter(|(_, k)| is(k)).map(|(&slot, _)| slot).collect::<Vec<_>>()).collect();
        for slot in slots {
            let _making = self.places.making(slot);
            // (Somebody may have written another view there meanwhile.)
            if shard(slot).get(&slot).is_some_and(is) {
                self.turn(slot, None);
                self.null(slot, 4);
            }
        }
        let gone: VecDeque<_> = {
            let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
            let (gone, others) = old.drain(..).partition(|(_, k)| is(k));
            *old = others;
            gone
        };
        // (Released outside the lock.)
        drop(gone);
    }

    /// These textures of ours (by their numbers) have others in their places, which are like them: what showed one shows the other from now on.
    /// (Lists that still run may read the old one: it goes with the frames.)
    pub(crate) fn took_places(&self, these: &HashMap<u32, Arc<Tex>>) {
        if these.is_empty() {
            return;
        }
        // Copies of views that were made for a draw show the old ones.
        self.went.fetch_add(1, Release);
        let new = |k: &Keep| match k {
            Keep::Ours(t, asked, how) => these.get(&t.id).map(|new| (new.clone(), asked.clone(), *how)),
            Keep::File(_) => None,
        };
        let shard = |slot: u32| self.keeps[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner());
        let slots: Vec<u32> = (0..SHARDS as u32).flat_map(|n| shard(n).iter().filter(|(_, k)| new(k).is_some()).map(|(&slot, _)| slot).collect::<Vec<_>>()).collect();
        for slot in slots {
            let updated = {
                let _making = self.places.making(slot);
                // (Somebody may have written another view there meanwhile.)
                let shows = shard(slot).get(&slot).and_then(new);
                if let Some((tex, asked, how)) = shows {
                    self.turn(slot, Some(Keep::Ours(tex.clone(), asked, how)));
                    self.texture(slot, tex.viewed(how.unordered, how.plane), Some(&how.words), how.unordered);
                    true
                } else {
                    false
                }
            };
            if updated {
                self.tell_borrowers(slot);
            }
        }
    }

    /// Re-binds every persistent descriptor slot still pointing at a texture widened by [`Textures::widen`].
    /// Must be called without holding any [`Places::making`] slot lock.
    pub(crate) fn flush_widened(&self) {
        if !self.textures.has_widen_rebinds() {
            return;
        }
        let moved = self.textures.take_widen_rebinds();
        if !moved.is_empty() {
            self.took_places(&moved);
        }
    }

    /// These textures of ours (by their numbers) go though their objects stay ([`Textures::dead_go`]): the slots that show one show nothing, and wait for the
    /// next one of the object as if there had been none yet. Lists that are under way may still read what a slot showed, so nothing goes here.
    pub(crate) fn wait_again(&self, these: &HashSet<u32>) {
        let shard = |slot: u32| self.keeps[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner());
        let asked = |k: &Keep| match k {
            Keep::Ours(t, Some(asked), _) if these.contains(&t.id) => Some(**asked),
            _ => None,
        };
        let slots: Vec<u32> =
            (0..SHARDS as u32).flat_map(|n| shard(n).iter().filter(|(_, k)| asked(k).is_some()).map(|(&slot, _)| slot).collect::<Vec<_>>()).collect();
        for slot in slots {
            {
                let _making = self.places.making(slot);
                // (Somebody may have written another view there meanwhile.)
                let its = shard(slot).get(&slot).and_then(asked);
                let Some(a) = its else { continue };
                let turn = self.turn(slot, None);
                self.null(slot, a.words.map_or(4, |w| w[1].clamp(2, 10)));
                self.waits_for_birth(&mut self.unborn(), a.object.object, Unborn { slot, turn, name: Some(a.object), shape: a.shape, words: a.words, unordered: a.unordered });
            }
            self.tell_borrowers(slot);
        }
        // (Behind the last of them: whoever copies views and does not know of this yet has a list that was begun before.)
        self.went.fetch_add(1, Release);
    }

    /// `object` now aliases another texture in place of `old_id` ([`Textures::share`]): re-bind every slot still showing `old_id`.
    pub(crate) fn shares(&self, object: usize, old_id: u32) {
        let shard = |slot: u32| self.keeps[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner());
        let asked = |k: &Keep| match k {
            Keep::Ours(t, Some(asked), _) if t.id == old_id && asked.object.object == object => Some(**asked),
            _ => None,
        };
        let slots: Vec<u32> =
            (0..SHARDS as u32).flat_map(|n| shard(n).iter().filter(|(_, k)| asked(k).is_some()).map(|(&slot, _)| slot).collect::<Vec<_>>()).collect();
        for slot in slots {
            {
                let _making = self.places.making(slot);
                let its = shard(slot).get(&slot).and_then(asked);
                let Some(a) = its else { continue };
                self.own(slot, object, &a.shape, a.words.as_ref(), a.unordered);
            }
            self.tell_borrowers(slot);
            self.flush_widened();
        }
        self.born(object);
        self.went.fetch_add(1, Release);
    }

    /// A slot waits for the texture of `object`.
    fn waits_for_birth(&self, unborn: &mut Map<usize, Vec<Unborn>>, object: usize, one: Unborn) {
        let its = unborn.entry(object).or_default();
        if its.len() > 64 {
            its.retain(|v| self.turns[v.slot as usize].load(Relaxed) == v.turn);
        }
        its.push(one);
    }

    /// Writes the view the record of `place` speaks of, at `record`, into the place's own slot.
    ///
    /// # Safety
    /// As [`Self::read`].
    unsafe fn own_view(&self, place: u32, record: u64) {
        {
            let _making = self.places.making(place);
            self.places.own(place);
            // SAFETY: the caller's.
            match unsafe { self.read(record) } {
                Some(r) => self.describe(place, &r),
                None => {
                    self.turn(place, None);
                    self.null(place, 4);
                }
            }
            self.tell(place);
        }
        self.tell_borrowers(place);
        self.flush_widened();
    }

    /// Writes what `r` describes into the slot (a file texture later).
    pub(crate) fn describe(&self, slot: u32, r: &Says) {
        self.describe_with(slot, r, false);
    }

    fn describe_with(&self, slot: u32, r: &Says, last: bool) {
        // (A draw's own is bound by its address: [`super::recorder`], `structure_of`.)
        if shows_lamp_structures() && !Self::of_ring(slot) {
            if let Some(at) = structure_shown(r) {
                return self.structure(slot, at);
            }
            if matches!(r, Says::Constant { address: 0, .. } | Says::Constant { size: 0, .. }) && self.structure_ends(slot) {
                return;
            }
        }
        match r {
            Says::Constant { address, size } => {
                self.counts.constants.fetch_add(1, Relaxed);
                self.turn(slot, None);
                self.constants(slot, self.space.title_address(*address), *size, r, last);
            }
            Says::Shader { resource, desc } | Says::Unordered { resource, desc } => {
                let unordered = matches!(r, Says::Unordered { .. });
                match resource.what() {
                    Some(What::Buffer { address, bytes }) => {
                        self.turn(slot, None);
                        // (No description: the whole buffer, raw.)
                        let words = desc.unwrap_or_else(|| whole_buffer(bytes, unordered));
                        self.described_buffer(slot, &words, unordered, address, r, last);
                    }
                    Some(What::Texture { desc: shape, .. }) if Shape::of(&shape).drawn() || unordered => {
                        self.own(slot, resource.object, &shape, desc.as_ref(), unordered);
                    }
                    Some(What::Texture { desc: shape, address }) => {
                        // (Said first: whoever makes the texture ours looks for it after that.)
                        self.note(slot, resource.object as u64, r);
                        if self.textures.get(resource.object).is_some() {
                            self.own(slot, resource.object, &shape, desc.as_ref(), false);
                        } else if files::is_handle(address) {
                            self.streamed(slot, address, desc.as_ref());
                        } else {
                            self.in_memory(slot, address, &shape, desc.as_ref());
                        }
                    }
                    None => {
                        self.turn(slot, None);
                        // (Without an object it is one of the engine's views of nothing.)
                        if resource.object != 0 {
                            self.why_of("a view of an object that is gone", || format!("slot {slot}: {:#x} as {desc:?}", resource.object));
                        } else if says_lamp_rays()
                            && let Some(at) = structure_in(desc.as_ref())
                        {
                            self.why_of("a structure for rays in the heap: the rays of lamps that name it find nothing", || format!("slot {slot}: {at:#x}"));
                        }
                        self.null(slot, 4);
                    }
                }
            }
            Says::Placed { unordered, resource, desc } => {
                let address = self.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                let words: [u32; 10] = desc[..10].try_into().expect("ten");
                if resource[0] == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 {
                    self.turn(slot, None);
                    self.described_buffer(slot, &words, *unordered, address, r, last);
                } else if let Some(object) = self.textures.target_at(address)
                    && let Some(What::Texture { desc: shape, .. }) = resources::what(object)
                {
                    self.own(slot, object, &shape, Some(&words), *unordered);
                } else if *unordered {
                    self.turn(slot, None);
                    self.why("a texture shaders write in memory without an object");
                    self.null(slot, 4);
                } else if address == 0 {
                    self.turn(slot, None);
                    self.counts.empty.fetch_add(1, Relaxed);
                    self.null(slot, words[1].clamp(2, 10));
                } else {
                    self.note(slot, address, r);
                    match self.textures.copied_at(address).map(|o| (o, resources::what(o))) {
                        Some((object, Some(What::Texture { desc: shape, .. }))) => self.own(slot, object, &shape, Some(&words), false),
                        _ if files::is_handle(address) => self.streamed(slot, address, Some(&words)),
                        _ => self.in_memory(slot, address, resource, Some(&words)),
                    }
                }
            }
        }
    }

    fn traced(&self) -> MutexGuard<'_, HashMap<u32, Traced>> {
        self.traced.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The persistent slot is to show the structure for rays at `at`: it does as soon as one stands there ([`Self::structures`]).
    fn structure(&self, slot: u32, at: u64) {
        let turn = self.turns[slot as usize].load(Relaxed);
        let before = self.traced().get(&slot).filter(|t| t.turn == turn).map(|t| (t.at, t.marked, t.from));
        // (The same once more: what is there stays.)
        if before.is_some_and(|(was, ..)| was == at) {
            return;
        }
        let turn = self.turn(slot, None);
        let now = self.frame.load(Relaxed);
        let mut from = 0;
        match before {
            // (What it shows stays until no list goes by the mark any more.)
            Some((_, true, _)) => {
                self.list_mark(slot, 0);
                from = now + FRAMES;
            }
            Some((_, false, until)) if until > now => from = until,
            _ => self.null(slot, 4),
        }
        self.traced().insert(slot, Traced { turn, at, from, viewed: false, since: None, marked: false });
    }

    /// The engine empties the record of a slot. One with the mark of a structure loses that alone: lists under way may have read it, and are to find the view
    /// it stands for. Whether it had one.
    fn structure_ends(&self, slot: u32) -> bool {
        let turn = self.turns[slot as usize].load(Relaxed);
        if self.traced().get(&slot).is_none_or(|t| t.turn != turn || !t.marked) {
            return false;
        }
        self.list_mark(slot, 0);
        self.turn(slot, None);
        self.traced().remove(&slot);
        true
    }

    /// Once a frame: what the slots of structures for rays show, and which have the mark ([`Traced`]).
    pub(super) fn structures(&self, rays: &Rays) {
        if !shows_lamp_structures() {
            return;
        }
        let (now, hangs) = (self.frame.load(Relaxed), self.hangs.load(Relaxed));
        let slots: Vec<u32> = self.traced().keys().copied().collect();
        let mut marked = 0;
        for slot in slots {
            let _making = self.places.making(slot);
            let mut all = self.traced();
            let Some(t) = all.get_mut(&slot) else { continue };
            // (It shows something else by now, and whoever wrote that took the mark away. Only a place that borrows from now on left its own slot as it was.)
            if self.turns[slot as usize].load(Relaxed) != t.turn {
                if t.marked && self.shifts.word(slot) == STRUCTURE_MARK {
                    self.list_mark(slot, 0);
                }
                all.remove(&slot);
                continue;
            }
            match t.step(rays.stands(t.at), hangs, now) {
                Step::Nothing => {}
                Step::View => self.structure_view(slot, t.at),
                // (Not [`Self::says`]: to every other program this is no view of bytes, and has no shift.)
                Step::Mark => {
                    self.list_mark(slot, STRUCTURE_MARK);
                    if self.counts.marks.fetch_add(1, Relaxed) == 0 {
                        tracing::info!("PC renderer: the first structure for rays in the heap is shown to programs, at {:#x} in slot {slot}", t.at);
                    }
                }
                Step::Unmark => self.list_mark(slot, 0),
            }
            marked += u64::from(t.marked);
        }
        self.counts.marked.store(marked, Relaxed);
        self.counts.marked_most.fetch_max(marked, Relaxed);
    }

    fn structure_view(&self, slot: u32, at: u64) {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV { Location: at },
            },
        };
        self.for_heaps(slot, HeapTarget::Both, |h| {
            // SAFETY: a view of a structure that stands, by its address, in our own heap.
            unsafe { self.device.CreateShaderResourceView(None, Some(&desc), h.at(slot)) };
        });
    }

    /// The slot's next turn shows `what`, a texture of the files' kind.
    fn note(&self, slot: u32, what: u64, says: &Says) {
        if !Self::of_ring(slot) {
            let turn = self.turns[slot as usize].load(Relaxed) + 1;
            let shown = Shown { what, says: says.clone(), turn };
            self.shows[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner()).insert(slot, shown);
        }
    }

    /// Whether `became_ours` re-checks that a slot still holds the same turn before rewriting it (`XIAOHU_NATIVE_VIEWS_RACE_FIX=1`, off by default).
    fn race_fix() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| Self::race_fix_for(std::env::var("XIAOHU_NATIVE_VIEWS_RACE_FIX").ok().as_deref()))
    }

    fn race_fix_for(said: Option<&str>) -> bool {
        said.is_some_and(|v| v.trim() == "1")
    }

    /// A texture of the files' kind is ours from now on: the slots that show it are written anew. How many were.
    pub(crate) fn became_ours(&self, object: usize, address: u64) -> usize {
        let guard = Self::race_fix();
        let mut n = 0;
        for shard in &self.shows {
            let slots: Vec<(u32, u32, Says)> = {
                let mut shard = shard.lock().unwrap_or_else(|e| e.into_inner());
                // (Slots that show something else by now are forgotten on the way.)
                shard.retain(|&slot, s| s.turn.wrapping_sub(self.turns[slot as usize].load(Relaxed)) < 1 << 31);
                shard.iter().filter(|(_, s)| s.what != 0 && (s.what == object as u64 || s.what == address)).map(|(&slot, s)| (slot, s.turn, s.says.clone())).collect()
            };
            for (slot, turn, r) in &slots {
                {
                    let _making = self.places.making(*slot);
                    // (The engine may have written another view there meanwhile: that one stays.)
                    if guard && !self.there(*slot, *turn) {
                        continue;
                    }
                    self.describe(*slot, r);
                    n += 1;
                }
                self.tell_borrowers(*slot);
                self.flush_widened();
            }
        }
        n
    }

    /// Something is done with the texture of an object for the first time: the slots that were to show it do from now on.
    pub(crate) fn born(&self, object: usize) {
        let Some(all) = self.unborn().remove(&object) else { return };
        for v in all {
            // (It waited for another object, which is gone.)
            if v.name.is_some_and(|n| n != named(object)) {
                continue;
            }
            {
                let _making = self.places.making(v.slot);
                if self.turns[v.slot as usize].load(Relaxed) != v.turn {
                    continue;
                }
                self.own(v.slot, object, &v.shape, v.words.as_ref(), v.unordered);
            }
            self.tell_borrowers(v.slot);
            self.flush_widened();
        }
        if textures::dead_may_go() || textures::twins_wait() {
            // Copies that were made of these slots in this frame show nothing.
            self.went.fetch_add(1, Release);
        }
    }

    fn unborn(&self) -> MutexGuard<'_, Map<usize, Vec<Unborn>>> {
        self.unborn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The engine wrote a view for one draw at `record`: into `slot` of the ring. `false`: the slot shows nothing.
    ///
    /// # Safety
    /// As [`Self::record`].
    pub(crate) unsafe fn transient(&self, slot: u32, record: u64) -> bool {
        self.counts.transient.fetch_add(1, Relaxed);
        // SAFETY: the caller's.
        match unsafe { self.read(record) } {
            Some(r) => {
                self.describe(slot, &r);
                true
            }
            None => {
                self.null(slot, 4);
                false
            }
        }
    }

    /// The bytes a view made for one draw shows, if it is one of raw bytes for shaders to read: their address and number.
    ///
    /// # Safety
    /// As [`Self::record`].
    pub(crate) unsafe fn raw_bytes(&self, record: u64) -> Option<(u64, u64)> {
        // SAFETY: the caller's.
        let (words, memory) = match unsafe { self.read(record) }? {
            Says::Shader { resource, desc } => match resource.what()? {
                What::Buffer { address, bytes } => (desc.unwrap_or_else(|| whole_buffer(bytes, false)), address),
                What::Texture { .. } => return None,
            },
            Says::Placed { unordered: false, resource, desc } if resource[0] == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 => {
                (desc[..10].try_into().expect("ten"), u64::from(desc[10]) | u64::from(desc[11]) << 32)
            }
            _ => return None,
        };
        let v = decode::buffer(&words, false, self.space.title_address(memory)).ok()?;
        (v.form == Form::Raw).then(|| (v.address + u64::from(v.shift), v.bytes() - u64::from(v.shift)))
    }

    /// What a record at `record` is, for a draw's own buffer view to be decoded once for both its short address and its
    /// descriptor.
    ///
    /// # Safety
    /// As [`Self::record`].
    pub(crate) unsafe fn raw_view(&self, record: u64) -> RawView {
        // SAFETY: the caller's.
        let words = unsafe { get::<Words>(record as usize) };
        self.raw_view_of(&words)
    }

    /// The same from the record's words, read once.
    pub(crate) fn raw_view_of(&self, record: &Words) -> RawView {
        let Some(says) = records::read(&self.shapes, record) else { return RawView::None };
        let (words, memory, unordered) = match says {
            Says::Shader { resource, desc } => match resource.what() {
                Some(What::Buffer { address, bytes }) => (desc.unwrap_or_else(|| whole_buffer(bytes, false)), address, false),
                _ => return RawView::None,
            },
            Says::Unordered { resource, desc } => match resource.what() {
                Some(What::Buffer { address, bytes }) => (desc.unwrap_or_else(|| whole_buffer(bytes, true)), address, true),
                _ => return RawView::None,
            },
            Says::Placed { unordered, resource, desc } if resource[0] == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 => {
                let address = self.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                (desc[..10].try_into().expect("ten"), address, unordered)
            }
            _ => return RawView::None,
        };
        // (The old path translated Shader memory once more in `raw_bytes`: leave those to it.)
        if self.space.title_address(memory) != memory {
            return RawView::Other;
        }
        match decode::buffer(&words, unordered, memory) {
            Ok(v) => RawView::Buffer(v),
            Err(_) => RawView::None,
        }
    }

    /// Writes a decoded buffer view into a slot of the ring with the backing check a transient view needs.
    pub(crate) fn buffer_ring(&self, slot: u32, v: &BufferView) {
        self.counts.buffers.fetch_add(1, Relaxed);
        let len = v.own_bytes();
        if self.space.rests.reached(v.address, len) {
            super::buffers::wakes(&self.space, v.address, len);
        }
        if !self.space.known(v.address, len) {
            if let Err(why) = self.space.show(v.address, len, Wants::Always("a draw's view")) {
                self.why(&format!("memory that cannot be shown: {}", why.split(" at ").next().unwrap_or(&why)));
            }
        }
        self.buffer(slot, v);
    }

    /// The slot that shows a draw's own view of a buffer from frame to frame, if it can have one ([`KeptViews`]): written now if no place has it yet.
    /// Whoever gets one may name it in the list he has open, and writes nothing there.
    ///
    /// Two views with the same key are the same view, and tell the lists the same: the card's address says which buffer and where in it (windows and
    /// blocks of the title's memory stay until the end, and how much room a view has behind an address stays with them), the rest is what the view is
    /// made of.
    pub(crate) fn kept_view(&self, v: &BufferView) -> Option<u32> {
        let kept = self.kept.as_ref()?;
        if !kept_views_on() {
            return None;
        }
        let (format, texel) = match v.form {
            Form::Raw => (u32::MAX, 0),
            // (Those lie in windows of their own, which are told of each view's tiles: [`Space::on_twelve`].)
            Form::Typed { texel: 12, .. } => return None,
            Form::Typed { format, texel } => (format, texel),
        };
        // (The frames' data lies elsewhere in the next one: each such view would take a place for nothing.)
        if self.space.in_arena(v.address) {
            kept.left_out();
            return None;
        }
        // (Vertices that rest come back first: a place of these is named from frame to frame with nothing written.)
        if self.space.rests.reached(v.address, v.own_bytes()) {
            super::buffers::wakes(&self.space, v.address, v.own_bytes());
        }
        // (What the space has to be told of first goes the ring's way, which does that: [`Self::buffer_ring`].)
        if !self.space.known(v.address, v.own_bytes()) {
            return None;
        }
        let va = self.space.va(v.address);
        if va == 0 {
            return None;
        }
        debug_assert!(v.shift < 256 && texel < 1 << 16);
        let key = [va, u64::from(v.count) | u64::from(v.stride) << 32, u64::from(v.shift) | u64::from(v.unordered) << 8 | u64::from(texel) << 16 | u64::from(format) << 32];
        // (The frame first, then whether frames only count: so a place never goes by a frame that came while a list did not end.)
        let now = self.now();
        let may_go = !self.hangs.load(Relaxed);
        kept.slot(key, now, may_go, |slot| {
            self.counts.buffers.fetch_add(1, Relaxed);
            // Into both heaps, whatever the ring's slots get: runs of views are copied from these, too. And only if it shows what the key says: a buffer
            // can get other memory between the two looks ([`Self::moved`]).
            self.buffer_in(slot, v, HeapTarget::Both) && self.va(slot) == va + u64::from(v.shift)
        })
    }

    /// The bytes a view shows, whatever its kind and format: their address and number. None of a texture.
    ///
    /// # Safety
    /// As [`Self::record`].
    pub(crate) unsafe fn bytes_shown(&self, record: u64) -> Option<(u64, u64)> {
        // SAFETY: the caller's.
        let (words, memory, unordered) = match unsafe { self.read(record) }? {
            Says::Constant { address, size } => return Some((self.space.title_address(address), size.into())),
            Says::Shader { resource, desc } => (desc, resource, false),
            Says::Unordered { resource, desc } => (desc, resource, true),
            Says::Placed { unordered, resource, desc } if resource[0] == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 => {
                let memory = self.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                let v = decode::buffer(&desc[..10].try_into().expect("ten"), unordered, memory).ok()?;
                return Some((v.address, v.own_bytes()));
            }
            _ => return None,
        };
        let What::Buffer { address, bytes } = memory.what()? else { return None };
        let v = decode::buffer(&words.unwrap_or_else(|| whole_buffer(bytes, unordered)), unordered, self.space.title_address(address)).ok()?;
        Some((v.address, v.own_bytes()))
    }

    /// The texture a slot's view really shows, for people. (A slot of the ring does not say.)
    pub(crate) fn shown(&self, slot: u32) -> Option<String> {
        if Self::of_ring(slot) {
            return None;
        }
        let shard = self.keeps[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner());
        shard.get(&slot).map(|k| match k {
            Keep::Ours(t, ..) => format!("tex{}", t.id),
            Keep::File(t) => super::listing::file(t),
        })
    }

    /// The view at `record` as a program that moves 16-bit halves of it is shown it: a buffer view in a 16-bit float or signed format in
    /// the unsigned one of the same layout, in `slot` of the ring. `false`: it is no such view, its own slot serves.
    ///
    /// # Safety
    /// As [`Self::record`].
    pub(crate) unsafe fn twin(&self, slot: u32, record: u64) -> bool {
        // SAFETY: the caller's.
        let Some(mut r) = (unsafe { self.read(record) }) else { return false };
        let words = match &mut r {
            Says::Shader { desc: Some(d), .. } | Says::Unordered { desc: Some(d), .. } => &mut d[..],
            Says::Placed { desc, .. } => &mut desc[..],
            _ => return false,
        };
        let Some(unsigned) = unsigned_twin(words[0]).filter(|_| words[1] == decode::BUFFER) else { return false };
        words[0] = unsigned;
        self.describe(slot, &r);
        true
    }

    /// Whether the slot is one of the ring's.
    #[inline]
    fn of_ring(slot: u32) -> bool {
        slot >= TITLE
    }

    /// Changes whenever textures went from under the views, or came back.
    pub(crate) fn went(&self) -> u64 {
        self.went.load(Acquire)
    }

    /// The number of the frame.
    pub(crate) fn now(&self) -> u64 {
        self.frame.load(Relaxed)
    }

    /// Buffer views whose memory nobody has said anything about since they were written show the title's own memory from now on.
    pub(crate) fn settle(&self) {
        if !self.any_bare.swap(false, Relaxed) {
            return;
        }
        let bare = {
            let mut bare = self.bare.lock().unwrap_or_else(|e| e.into_inner());
            // (The buffer of the newest ones may be about to be announced.)
            let (old, new): (Vec<_>, Vec<_>) = bare.drain(..).partition(|b| b.0.elapsed() >= ANNOUNCED);
            if !new.is_empty() {
                self.any_bare.store(true, Relaxed);
            }
            *bare = new;
            old
        };
        for (_, slot, turn, says) in bare {
            {
                let _making = self.places.making(slot);
                if self.turns[slot as usize].load(Relaxed) != turn {
                    continue;
                }
                self.counts.loose.fetch_add(1, Relaxed);
                self.describe_with(slot, &says, true);
            }
            self.tell_borrowers(slot);
            self.flush_widened();
        }
    }

    /// A buffer has got memory of the card's where the title's own was shown ([`Space::hold`]): its views, which were written before the engine said
    /// that it made it, are written again.
    pub(crate) fn moved(&self, address: u64, len: u64) {
        let of: Vec<_> = {
            let mut loose = self.loose.lock().unwrap_or_else(|e| e.into_inner());
            loose.extract_if(.., |([at, bytes], ..)| *at < address + len && address < *at + (*bytes).max(1)).collect()
        };
        for (_, slot, turn, says) in of {
            {
                let _making = self.places.making(slot);
                if self.turns[slot as usize].load(Relaxed) != turn {
                    continue;
                }
                self.counts.moved.fetch_add(1, Relaxed);
                self.describe_with(slot, &says, false);
            }
            self.tell_borrowers(slot);
            self.flush_widened();
        }
    }

    fn described_buffer(&self, slot: u32, words: &[u32; 10], unordered: bool, memory: u64, says: &Says, last: bool) {
        self.counts.buffers.fetch_add(1, Relaxed);
        match decode::buffer(words, unordered, memory) {
            Ok(v) => {
                self.stands(slot, v.address, v.own_bytes(), says, last);
                self.buffer(slot, &v);
            }
            Err(why) => {
                if why != Why::Empty {
                    self.why(&format!("a buffer view: {why:?}, format {}", words[0]));
                }
                self.null(slot, decode::BUFFER);
            }
        }
    }

    /// A view of a texture the game draws into.
    pub(super) fn own(&self, slot: u32, object: usize, shape: &[u32; 14], words: Option<&[u32; 10]>, unordered: bool) {
        self.counts.ours.fetch_add(1, Relaxed);
        let mut tex = self.textures.fitting(object, shape);
        if tex.is_none() {
            let nothing = || self.null(slot, words.map_or(4, |w| w[1].clamp(2, 10)));
            if !Self::of_ring(slot) {
                let turn = self.turn(slot, None);
                nothing();
                let mut unborn = self.unborn();
                // (Whoever makes it now puts it into the books first and looks here after that.)
                tex = self.textures.fitting(object, shape);
                if tex.is_none() {
                    if let Some(w) = words {
                        self.textures.note_cast(object, shape, w[0], unordered);
                    }
                    let name = textures::dead_may_go().then(|| named(object));
                    self.waits_for_birth(&mut unborn, object, Unborn { slot, turn, name, shape: *shape, words: words.copied(), unordered });
                    return;
                }
            } else if unordered {
                if let Some(w) = words {
                    self.textures.note_cast(object, shape, w[0], unordered);
                }
                // (The draw this view is for writes it.)
                tex = self.textures.of(object, shape);
            } else {
                return nothing();
            }
        }
        if unordered && let Some(t) = tex.as_ref().filter(|t| t.lacks_twins()) {
            if Self::of_ring(slot) {
                // (The draw this view is for writes it.)
                self.textures.twin(object, t);
            } else {
                // (As for one nothing was done with: the slot shows nothing until shaders write it.)
                let turn = self.turn(slot, None);
                self.null(slot, words.map_or(4, |w| w[1].clamp(2, 10)));
                let mut unborn = self.unborn();
                if t.lacks_twins() {
                    let name = textures::dead_may_go().then(|| named(object));
                    self.waits_for_birth(&mut unborn, object, Unborn { slot, turn, name, shape: *shape, words: words.copied(), unordered });
                    return;
                }
            }
        }
        let mut resolved = tex.as_ref().and_then(|t| t.view(words, unordered));
        let mut widened = false;
        if resolved.is_none()
            && let Some(asked) = words.map(|w| w[0])
            && let Some(t) = tex.as_ref()
            && t.missing_cast(asked, unordered)
            && let Some(wide) = self.textures.widen(object, t, asked)
        {
            resolved = wide.view(words, unordered);
            tex = Some(wide);
            widened = true;
            self.went.fetch_add(1, Release);
        }
        match resolved {
            Some((view, part)) => {
                let tex = tex.expect("it has a view");
                let lasts = !Self::of_ring(slot) && textures::dead_may_go();
                let asked = lasts.then(|| Box::new(Asked { object: named(object), shape: *shape, words: words.copied(), unordered }));
                self.turn(slot, Some(Keep::Ours(tex.clone(), asked, How { words: view, plane: part.plane, unordered })));
                // (It has gone since it was found above. Either this is seen here, or [`Self::wait_again`] finds the slot: that looks through the shard behind
                // saying so, and the slot was written into it just now under the same lock.)
                if lasts && tex.is_dead() {
                    return self.own(slot, object, shape, words, unordered);
                }
                self.texture(slot, tex.viewed(unordered, part.plane), Some(&view), unordered);
                if widened && Self::of_ring(slot) {
                    self.flush_widened();
                }
            }
            None => {
                self.turn(slot, None);
                self.why(&format!(
                    "a view the texture does not have: unordered {unordered}, words {:?} of {:?}",
                    words.map(|w| &w[..6]),
                    tex.map(|t| (t.title, t.format))
                ));
                self.null(slot, words.map_or(4, |w| w[1].clamp(2, 10)));
            }
        }
    }

    /// A view of a texture the title streams or loads, by its handle: what there is of it now, and what comes. (Whoever writes a persistent slot has
    /// [`Places::making`] of it, and whoever brings a texture waits for that.)
    fn streamed(&self, slot: u32, handle: u64, words: Option<&[u32; 10]>) {
        self.counts.files.fetch_add(1, Relaxed);
        let no_view = || self.why_of("a view the file's texture does not have", || format!("slot {slot}: {words:?} of {handle:#x}"));
        if Self::of_ring(slot) {
            match self.files.now(handle, words, BRING) {
                Some(t) => {
                    self.texture(slot, t.resource(), Some(&t.words), false);
                    self.past(Keep::File(t));
                }
                None => {
                    no_view();
                    self.null(slot, words.map_or(4, |w| w[1].clamp(2, 10)));
                }
            }
            return;
        }
        let turn = self.turns[slot as usize].fetch_add(1, Relaxed) + 1;
        // (What came is counted anew: another texture, as a rule.)
        self.waits[slot as usize].fetch_and(COMING | WORTH, Release);
        let now = self.files.view(handle, slot, turn, words);
        if matches!(now, Seen::Here { what: None, .. }) {
            no_view();
        }
        if matches!(now, Seen::Coming) && !self.shows_a_file_as(slot, words) {
            self.null(slot, words.map_or(4, |w| w[1].clamp(2, 10)));
            // (What it showed is not there any more: neither for the next view of this kind, nor to be kept.)
            let before = self.keeps[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner()).remove(&slot);
            if let Some(k) = before {
                self.past(k);
            }
        }
        self.see(slot, now);
    }

    /// The slot shows a texture of the files, as a picture of the kind these words describe. It may go on with it until another one is there. What else
    /// was in the place before, a buffer or constants, is no picture for a program that reads one.
    fn shows_a_file_as(&self, slot: u32, words: Option<&[u32; 10]>) -> bool {
        let shard = self.keeps[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner());
        matches!(shard.get(&slot), Some(Keep::File(t)) if words.is_none_or(|w| w[1] == t.words[1]))
    }

    /// The slot shows what there is of its texture just now, or waits for it.
    fn see(&self, slot: u32, now: Seen) {
        match now {
            Seen::Here { what, coming } => self.show(slot, what, coming),
            // (Until then it shows what it did: as a rule the same texture with fewer levels, or nothing.)
            Seen::Coming => self.waits_for(slot, true),
            Seen::Nothing => self.show(slot, None, false),
        }
    }

    /// Something came to the slot: whether it waits for more.
    fn waits_for(&self, slot: u32, coming: bool) {
        let waits = &self.waits[slot as usize];
        let w = waits.load(Relaxed);
        let came = (w / CAME + 1) % COUNTED * CAME;
        let often = if came == 0 && w & WRITTEN != 0 { OFTEN } else { w & OFTEN };
        waits.store(came | often | if coming { COMING | WORTH | w & WRITTEN } else { 0 }, Release);
    }

    /// A view of a texture the title fills itself, in memory of its own.
    fn in_memory(&self, slot: u32, address: u64, shape: &[u32; 14], words: Option<&[u32; 10]>) {
        match self.files.plain(address, shape) {
            Some(handle) => self.streamed(slot, handle, words),
            None => {
                self.turn(slot, None);
                self.why_of("a texture in the title's memory that nobody can lay out", || format!("slot {slot}: {address:#x}, {shape:x?}"));
                self.null(slot, words.map_or(4, |w| w[1].clamp(2, 10)));
            }
        }
    }

    /// A slot shows this texture of the files from now on (`None`: nothing). `coming`: one it waits for is on its way.
    fn show(&self, slot: u32, what: Option<FileTexture>, coming: bool) {
        match &what {
            Some(t) => self.texture(slot, t.resource(), Some(&t.words), false),
            None => self.null(slot, 4),
        }
        let before = {
            let mut shard = self.keeps[slot as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner());
            match what {
                Some(t) => shard.insert(slot, Keep::File(t)),
                None => shard.remove(&slot),
            }
        };
        self.waits_for(slot, coming);
        if let Some(k) = before {
            self.past(k);
        }
    }

    /// Whether the slot waits for a texture of the files that is worth waiting for ([`Self::bring`]).
    #[inline]
    pub(crate) fn is_coming(&self, slot: u32) -> bool {
        self.waits.get(slot as usize).is_some_and(|w| w.load(Acquire) & WORTH != 0)
    }

    /// The view in `slot` is about to be read by work the engine may do only once: it copies a tile of a map out of a texture it has just loaded, and
    /// lets go of that one. (On the console the bytes are there by then; here they go to the card first.) So a texture whose bytes are on their way
    /// is waited for, up to [`BRING`] and by one alone; one that is not there at all is not. One the title keeps writing is no such work: it is waited
    /// for no longer than [`BRING_AGAIN`].
    pub(crate) fn bring(&self, slot: u32) {
        let began = Instant::now();
        let waits = &self.waits[slot as usize];
        let now = waits.load(Acquire);
        let (first, limit) = (now / CAME, if now & OFTEN != 0 { BRING_AGAIN } else { BRING });
        // (One the title writes itself may be written faster than it is brought. The next to come may have been read before the last write, the one
        // behind it was not: nobody waits for a third.)
        let there = |w: u8| w & COMING == 0 || w & WRITTEN != 0 && (w / CAME + COUNTED - first) % COUNTED >= 2;
        let came = self.files.wait(limit, &For::Slot(slot), || there(waits.load(Acquire)));
        let took = began.elapsed().as_micros() as u64;
        let c = &self.counts;
        let n = if came { &c.brought } else { &c.without }.fetch_add(1, Relaxed);
        c.bringing.fetch_add(took, Relaxed);
        c.bringing_most.fetch_max(took, Relaxed);
        slow::spent(On::Textures, began.elapsed());
        if !came {
            let w = waits.fetch_and(!WORTH, Release);
            if n < 12 {
                tracing::info!("PC renderer: slot {slot} ({w:#x}) was waited for in vain: {}", self.files.said_of(slot));
            }
        }
    }

    /// The engine wrote sampler `slot`.
    ///
    /// # Safety
    /// `record` is a sampler record of the engine's heap, readable for 16 bytes.
    pub(crate) unsafe fn sampler_record(&self, slot: u32, record: u64) {
        self.counts.samplers.fetch_add(1, Relaxed);
        // SAFETY: the caller's.
        let record = unsafe { get::<samplers::Record>(record as usize) };
        match self.described.read(&record) {
            Some(words) if slot < SAMPLERS && self.described.has_live() => {
                let mut all = self.following.lock().unwrap_or_else(|e| e.into_inner());
                // (As those around it are: the next turn comes to all of them.)
                let stands = self.sampler_parts.load(Relaxed);
                let mask = if !self.described.has_parts() { 0 } else if stands == 0xff { sampler_parts_mask() } else { stands };
                // (A record of the start says what was right for the size of the start and any active live parts.)
                let words = self.described.live(slot, &record, all.part, mask).unwrap_or(*words);
                // (Each once, and no more than so many, should the title write them over and over.)
                if all.told < 2 * SAMPLERS
                    && all.slots.get(&slot).is_none_or(|(before, _)| *before != record)
                    && let Some(says) = self.described.says(slot, &record)
                {
                    all.told += 1;
                    tracing::info!("PC renderer: {says}");
                }
                self.sampler(slot, &words);
                if record[2] == 0 && record[3] == 0 {
                    all.slots.remove(&slot);
                } else {
                    all.slots.insert(slot, (record, words));
                }
                if self.described.has_native() {
                    self.note_native_slots(&all, false);
                }
                if self.described.has_parts() && stands == 0xff {
                    self.sampler_parts.store(mask, Relaxed);
                }
            }
            Some(words) if slot < SAMPLERS => self.sampler(slot, words),
            _ => self.why("a sampler record that is none"),
        }
    }

    /// `part` of the output's width is drawn from here on: the engine's samplers become what they would be after a start in that size. How many were
    /// written, and how many go by the size at all; nothing where they were seen to for it, or are not to follow (`XIAOHU_NATIVE_LIVE_MIP_BIAS`).
    ///
    /// Only while the card is through with every list there was, and none is begun ([`Lists::still`](super::submit)): lists read the heap itself.
    pub(super) fn samplers_follow(&self, part: f32) -> Option<[usize; 2]> {
        if !self.described.follows() {
            return None;
        }
        // (Never waited for here. The next such moment will do.)
        let mut all = self.following.try_lock().ok()?;
        if all.part == Some(part) {
            return None;
        }
        all.part = Some(part);
        let mask = if self.described.has_parts() { sampler_parts_mask() } else { 0 };
        let mut written = 0;
        for (&slot, (record, stands)) in &mut all.slots {
            if let Some(words) = self.described.live(slot, record, Some(part), mask)
                && words != *stands
            {
                self.sampler(slot, &words);
                *stands = words;
                written += 1;
            }
        }
        if self.described.has_native() {
            self.note_native_slots(&all, false);
        }
        if self.described.has_parts() {
            self.sampler_parts.store(mask, Relaxed);
        }
        Some([written, all.slots.len()])
    }

    /// Updates `NATIVE_SAMPLERS` slot classification counters for the periodic log.
    fn note_native_slots(&self, all: &Following, swapped: bool) {
        let (mut capped, mut reverted, mut calmed) = (0u32, 0u32, 0u32);
        for (record, _) in all.slots.values() {
            let (r, c, m) = self.described.native_effect(record, all.part);
            reverted += u32::from(r);
            capped += u32::from(c);
            calmed += u32::from(m);
        }
        samplers::native_note_slots(all.slots.len() as u32, capped, reverted, calmed, swapped);
    }

    /// At a frame's end: when live sampler parts turned since, the samplers as they are now go into the heap no list reads, and the lists that begin from then on
    /// set that one. How many are another than before, and how many there are; nothing where there is nothing to do, or not yet.
    ///
    /// (The one heap used to be written again while the card stood still. At a frame's end there is always a list begun already, so that never came, each frame
    /// of such a turn waited 20 ms for it, and the samplers stayed as they were: what such runs said of `aniso_cap` and `calm_mip` up to 1 January 2027 is void.)
    pub(super) fn turn_samplers(&self) -> Option<[usize; 2]> {
        if self.described.has_speed() || self.described.has_speed_free() || samplers::tracks_speed() {
            samplers::frame();
        }
        if self.described.has_native() {
            samplers::native_frame(crate::engine::parts::NATIVE_SAMPLERS.works());
        }
        if self.described.has_speed_free() {
            samplers::speed_free_frame(crate::engine::parts::ANISO_SPEED_FREE.works() && samplers::is_fast());
        }
        let (stands, mask) = (self.sampler_parts.load(Relaxed), sampler_parts_mask());
        if !self.described.has_parts() || stands == mask || stands == 0xff {
            return None;
        }
        // (Lists of the turn before may read the other one still.)
        let now = self.frame.load(Relaxed);
        if self.samplers_too.get().is_some() && now < self.samplers_since.load(Relaxed) + FRAMES {
            return None;
        }
        let mut all = self.following.try_lock().ok()?;
        let to = 1 - self.samplers_now.load(Relaxed);
        if self.samplers_too.get().is_none() {
            match Heap::new(&self.device, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, SAMPLER_SLOTS, true) {
                Ok(heap) => {
                    (0..SAMPLER_SLOTS).for_each(|s| self.sampler_in(&heap, s, &fallback_sampler_words(s, self.clamps)));
                    all.slots.iter().for_each(|(&slot, (_, stands))| self.sampler_in(&heap, slot, stands));
                    let _ = self.samplers_too.set(heap);
                }
                Err(why) => {
                    self.why(&why);
                    return None;
                }
            }
        }
        let heap = self.samplers_in(to);
        let (part, mut written) = (all.part, 0);
        for (&slot, (record, stands)) in &mut all.slots {
            if let Some(words) = self.described.live(slot, record, part, mask) {
                written += usize::from(words != *stands);
                *stands = words;
            }
            self.sampler_in(heap, slot, stands);
        }
        self.sampler_parts.store(mask, Relaxed);
        self.samplers_since.store(now, Relaxed);
        self.samplers_now.store(to, Release);
        if self.described.has_native() {
            self.note_native_slots(&all, true);
        }
        Some([written, all.slots.len()])
    }

    /// Copies views into a row of the ring that programs see.
    #[inline]
    pub(crate) fn copy(&self, to: u32, from: u32, count: u32) {
        // SAFETY: slots of our own heaps, the source the plain one. (A call for each view of a run is as fast as one for them all: `how_long_runs_of_views_take`.)
        unsafe { self.device.CopyDescriptorsSimple(count, self.seen.at(to), self.plain.at(from), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    }

    /// Copies the views at `from` into a run of the ring beginning at `to`, batching fragmented source ranges.
    pub(crate) fn copy_run(&self, to: u32, from: &[u32]) {
        if from.is_empty() {
            return;
        }
        if from.len() == 1 || from.windows(2).all(|w| w[1] == w[0] + 1) {
            self.copy(to, from[0], from.len() as u32);
            return;
        }
        let mut at = 0;
        while at < from.len() {
            let start = at;
            let mut src = [D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0 }; 16];
            let mut sizes = [0u32; 16];
            let mut n = 0;
            while at < from.len() && n < 16 {
                let same = (1..from.len() - at).take_while(|&k| from[at + k] == from[at] + k as u32).count() + 1;
                src[n] = self.plain.at(from[at]);
                sizes[n] = same as u32;
                n += 1;
                at += same;
            }
            let dst = self.seen.at(to + start as u32);
            let total = (at - start) as u32;
            // SAFETY: slots of our own heaps, the source the plain one; the destination range is contiguous and matches `sum(sizes[..n])`.
            unsafe {
                self.device.CopyDescriptors(
                    1,
                    std::ptr::from_ref(&dst),
                    Some(std::ptr::from_ref(&total)),
                    n as u32,
                    src.as_ptr(),
                    Some(sizes.as_ptr()),
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                );
            }
        }
    }

    /// Reuses or populates a cached copy of a persistent multi-view run (`KEPT_RUNS`).
    /// Returns `Some((first_slot, hit))` where `hit` is `true` if reused without calling `CopyDescriptors`,
    /// or `false` if copied into the kept place just now. Returns `None` to fall back to the ring path.
    pub(crate) fn kept_run(&self, from: &[u32]) -> Option<(u32, bool)> {
        let kept = self.kept_runs.as_ref()?;
        if !kept_runs_on() {
            return None;
        }
        if from.len() < 2 || from.len() > kept_runs::MAX_LEN {
            kept.note_left();
            return None;
        }
        let mut key = [0u64; kept_runs::MAX_LEN];
        for (dst, &slot) in key.iter_mut().zip(from) {
            if slot > NULL {
                kept.note_left();
                return None;
            }
            let r = if slot < TITLE {
                let r = self.rev[slot as usize].load(Acquire);
                if r & 1 != 0 {
                    kept.note_busy();
                    return None;
                }
                r
            } else {
                0
            };
            *dst = u64::from(slot) | u64::from(r) << 32;
        }
        let key = &key[..from.len()];
        let now = self.now();
        let may_go = !self.hangs.load(Relaxed);
        kept.slot(key, now, may_go, |first| {
            self.copy_run(first, from);
            fence(Acquire);
            from.iter().zip(key).all(|(&slot, &word)| slot == NULL || self.rev[slot as usize].load(Acquire) == (word >> 32) as u32)
        })
    }

    pub(crate) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        self.places.frame();
        self.seconds_go(now);
        {
            let mut c = self.copies.lock().unwrap_or_else(|e| e.into_inner());
            c.frame(now);
            // SAFETY: bytes that were there when they were copied in this frame; the title keeps its frames' heaps for good.
            let changed = c.look.drain(..).filter(|&(address, size, was)| unsafe { sum(address, size) } != was).count();
            self.counts.changed.fetch_add(changed as u64, Relaxed);
        }
        let mut done = Vec::new();
        {
            let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
            while old.front().is_some_and(|(since, _)| since + FRAMES <= now) {
                done.extend(old.pop_front());
            }
        }
        // (Released outside the lock: the last holder of a texture frees it.)
        drop(done);
        self.files.frame();
    }

    /// Counts why something shows nothing, and says the first few whole.
    fn why_of(&self, why: &'static str, what: impl FnOnce() -> String) {
        let first = self.nulls.lock().unwrap_or_else(|e| e.into_inner()).get(why).is_none_or(|n| *n < 4);
        if first {
            tracing::info!(what = what(), why, "PC renderer: a view that shows nothing (counted from here on)");
        }
        self.why(why);
    }

    /// Counts why something shows nothing.
    pub(crate) fn why(&self, why: &str) {
        let mut n = self.nulls.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = n.get_mut(why) {
            *c += 1;
        } else if n.len() < 200 {
            n.insert(why.to_owned(), 1);
        }
    }

    #[cfg(test)]
    pub(crate) fn transient_count(&self) -> u64 {
        self.counts.transient.load(Relaxed)
    }

    /// How many slots name something by a short address now, and how many granules of the second addresses they do name: with those that are given
    /// out ([`Space::line`]) it says how many could be taken back.
    fn named(&self) -> (usize, Vec<bool>) {
        // (What a slot of the ring shows was asked for in the frame it was made, and is over long before that is long ago.)
        named_in(&self.short_of[..TITLE as usize], |addr| self.space.second_at(addr))
    }

    /// What there is only so much of here, and what happened for want of it.
    pub(super) fn limits(&self, all: &mut Vec<Limit>, counts: &mut Vec<(&'static str, u64)>) {
        let c = self.copies.lock().unwrap_or_else(|e| e.into_inner()).in_use();
        all.extend([
            self.blocks.limit("ring_blocks"),
            Limit::new("view_slots", self.counts.highest.load(Relaxed), 0, TITLE.into()),
            Limit::new("view_copies_kib", c >> 10, 0, copies_bytes() >> 10),
        ]);
        counts.extend([
            ("ring_waited", self.blocks.waited.load(Relaxed)),
            ("ring_longest_us", self.blocks.longest.load(Relaxed)),
            ("ring_over", self.blocks.over.load(Relaxed)),
            ("constants_nobody_can_name", self.counts.long.load(Relaxed)),
        ]);
    }

    /// With few second addresses left, those no view shows and nobody asks for go to others ([`Space::seconds_go`]).
    fn seconds_go(&self, now: u64) {
        /// So often it is looked at, in frames: much longer than a list reads what a view showed that is written over.
        const OFTEN: u64 = 128;
        /// The same where they are nearly out ([`Space::seconds_scarce`]).
        const SOON: u64 = 32;
        if !SECONDS_BACK.on() {
            return;
        }
        let due = now % SOON == 0 && (now % OFTEN == 0 || self.space.seconds_scarce());
        if named_portions() {
            if !due && !self.named_active.load(Relaxed) {
                return;
            }
            let mut state = self.named_before.lock().unwrap_or_else(|e| e.into_inner());
            let (before, sweep) = &mut *state;
            if self.hangs.load(Relaxed) || !self.space.seconds_low() {
                before.clear();
                sweep.reset();
                self.named_active.store(false, Relaxed);
                return;
            }
            if !sweep.active(TITLE as usize) {
                if !due {
                    self.named_active.store(false, Relaxed);
                    return;
                }
                sweep.begin();
                self.named_active.store(true, Relaxed);
            }
            let began = Instant::now();
            if let Some((_, named)) = sweep.step(&self.short_of[..TITLE as usize], NAMED_PORTION, now, |addr| self.space.second_at(addr)) {
                self.named_active.store(false, Relaxed);
                // (One that was shown the last time may still be read. So the first time says only what is.)
                if before.len() == named.len() {
                    before.iter_mut().zip(&named).for_each(|(before, now)| *before |= now);
                    self.space.seconds_go(before);
                }
                *before = named;
            }
            self.space.counts.second_longest.fetch_max(began.elapsed().as_micros() as u64, Relaxed);
            return;
        }
        if !due {
            return;
        }
        let mut state = self.named_before.lock().unwrap_or_else(|e| e.into_inner());
        let before = &mut state.0;
        if self.hangs.load(Relaxed) || !self.space.seconds_low() {
            before.clear();
            return;
        }
        let began = Instant::now();
        let (_, named) = self.named();
        // (One that was shown the last time may still be read. So the first time says only what is.)
        if before.len() == named.len() {
            before.iter_mut().zip(&named).for_each(|(before, now)| *before |= now);
            self.space.seconds_go(before);
        }
        *before = named;
        self.space.counts.second_longest.fetch_max(began.elapsed().as_micros() as u64, Relaxed);
    }

    pub(crate) fn line(&self) -> String {
        let (naming, named) = if named_portions()
            && let Some(cached) = self.named_before.lock().unwrap_or_else(|e| e.into_inner()).1.recent(self.frame.load(Relaxed))
        {
            cached
        } else {
            let (naming, named) = self.named();
            (naming, named.iter().filter(|&&there| there).count())
        };
        let c = &self.counts;
        let mut n: Vec<(String, u64)> = self.nulls.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), *v)).collect();
        n.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
        n.truncate(12);
        let lamps = if shows_lamp_structures() {
            let n = |v: &AtomicU64| v.load(Relaxed);
            format!("; {} of {} slots of structures for rays have the mark, {} at the most, given {} times", n(&c.marked), self.traced().len(), n(&c.marked_most), n(&c.marks))
        } else {
            String::new()
        };
        let lazy = if lazy_copies() {
            let allocated = self.copies_at.1.load(Acquire) != 0;
            let saved = if allocated { 0 } else { copies_bytes() >> 20 };
            format!("; lazy constant copies: {saved} MiB saved ({}; XIAOHU_NATIVE_LAZY_COPIES=1)", if allocated { "allocated on demand" } else { "unallocated" })
        } else {
            String::new()
        };
        let kept = self.kept.as_ref().map_or(String::new(), KeptViews::line);
        let kept_runs = self.kept_runs.as_ref().map_or(String::new(), KeptRuns::line);
        let (unborn, its, written) = self.unborn().values().fold((0, 0, 0), |(n, all, uav), v| (n + 1, all + v.len(), uav + usize::from(v.iter().any(|v| v.unordered))));
        format!(
            "views: {} textures ({} MiB) ended with a place that was given back; {unborn} textures nothing was done with yet have {its} ({written} have some for shaders to write); {} records written (highest number {}, {} past the title's slots; {} by the emulation, for want of room; {} kinds of placed textures), {} places of ready tables ({} of them another record's, {} given views of their own when that one changed): {} of buffers, {} of constants ({} off 256 bytes; {} copied, {} KiB, {} of some looked at again had changed), {} of our textures, {} of file textures without memory, {} of others ({} shown; {} waited for by the work that reads them, {} of them in vain, {:.1} ms in all, the longest {:.1}), {} samplers, {} for one draw, {} of memory without a buffer, {} constants without a short address; ring: at most {} of {} blocks in a frame, {} too many; showing nothing: {n:?}; {naming} slots name something by a short address, in {named} granules of the second ones{lamps}{lazy}{kept}{kept_runs}",
            c.ended.load(Relaxed),
            c.ended_bytes.load(Relaxed) >> 20,
            c.records.load(Relaxed),
            c.highest.load(Relaxed),
            c.beyond.load(Relaxed),
            c.no_room.load(Relaxed),
            self.shapes.len(),
            c.entries.load(Relaxed),
            c.same.load(Relaxed),
            c.given.load(Relaxed),
            c.buffers.load(Relaxed),
            c.constants.load(Relaxed),
            c.off.load(Relaxed),
            c.copied.load(Relaxed),
            c.copied_bytes.load(Relaxed) >> 10,
            c.changed.load(Relaxed),
            c.ours.load(Relaxed),
            c.empty.load(Relaxed),
            c.files.load(Relaxed),
            c.files_shown.load(Relaxed),
            c.brought.load(Relaxed) + c.without.load(Relaxed),
            c.without.load(Relaxed),
            c.bringing.load(Relaxed) as f64 / 1000.0,
            c.bringing_most.load(Relaxed) as f64 / 1000.0,
            c.samplers.load(Relaxed),
            c.transient.load(Relaxed),
            c.loose.load(Relaxed),
            c.long.load(Relaxed),
            self.blocks.most.load(Relaxed),
            self.blocks.count,
            self.blocks.over.load(Relaxed),
        )
    }
}

impl Shows for Views {
    fn there(&self, slot: u32, turn: u32) -> bool {
        self.turns[slot as usize].load(Relaxed) == turn
    }

    fn arrived(&self, slot: u32, turn: u32, now: &dyn Fn() -> Seen) {
        {
            let _making = self.places.making(slot);
            if !self.there(slot, turn) {
                return;
            }
            let now = now();
            if matches!(now, Seen::Here { what: None, .. }) {
                self.why("a view the file's texture does not have, now that it is there");
            }
            self.see(slot, now);
        }
        self.counts.files_shown.fetch_add(1, Relaxed);
        self.tell_borrowers(slot);
    }

    fn left(&self, slot: u32, turn: u32) {
        {
            let _making = self.places.making(slot);
            if !self.there(slot, turn) {
                return;
            }
            self.turn(slot, None);
            self.null(slot, 4);
        }
        self.tell_borrowers(slot);
    }

    fn awaited(&self, slot: u32, turn: u32, now: &dyn Fn() -> bool) {
        let _making = self.places.making(slot);
        if self.there(slot, turn) && now() {
            self.waits[slot as usize].fetch_or(COMING | WORTH | WRITTEN, Release);
        }
    }
}

/// What the engine does with its textures is told to the books of ours.
impl Hears for Views {
    fn made(&self, object: usize, address: u64, drawn: bool) {
        if drawn {
            self.textures.make_room();
            self.textures.made_at(address, object);
        }
        if !files::is_handle(address) {
            self.files.memory_written(address);
        }
    }

    fn written(&self, object: usize, address: u64) {
        if self.textures.get(object).is_some() {
            self.why_of("a texture of ours that the title writes itself", || format!("{object:#x}: {:?}", resources::what(object)));
        }
        self.files.memory_written(address);
    }

    fn asked(&self, object: usize) {
        self.textures.asked(object);
    }

    fn gone(&self, object: usize, address: u64, _: bool) {
        self.unborn().remove(&object);
        self.textures.let_go(object, address);
        if files::is_handle(address) {
            self.files.object_gone(address);
        } else {
            self.files.memory_left(address);
        }
    }
}

/// Writes the engine's records of views and samplers for its device ([`super::device`]).
pub(crate) struct Writer {
    views: Arc<Views>,
    /// Where the engine keeps the address of its first persistent record.
    first: usize,
}

impl Writer {
    pub(crate) fn new(views: Arc<Views>, first: usize) -> Writer {
        Writer { views, first }
    }

    /// `record`: the 32 bytes the engine has for the view (0: none).
    fn write(&self, record: u64, words: impl FnOnce(u32) -> Option<Words>) {
        if record == 0 {
            return;
        }
        // SAFETY: a variable of the engine's.
        let first = unsafe { get::<u64>(self.first) };
        let place = record.wrapping_sub(first) / 32;
        let origin = if first != 0 && place < u64::from(TITLE) { place as u32 } else { records::NOWHERE };
        // (There is no room for what it says: then it says nothing, and not what stood there before.)
        let words = words(origin).unwrap_or_else(|| {
            self.views.counts.no_room.fetch_add(1, Relaxed);
            [0; 8]
        });
        // SAFETY: as said above.
        unsafe { (record as *mut Words).write_unaligned(words) };
    }

    pub(super) fn constants(&self, record: u64, address: u64, size: u32) {
        self.write(record, |origin| Some(records::constants(address, size, origin)));
    }

    /// A view of the object at `resource` (0: of nothing).
    pub(super) fn of_object(&self, record: u64, unordered: bool, resource: usize, desc: Option<&[u32; 10]>) {
        self.write(record, |origin| records::of_object(unordered, Name::of(resource), desc, origin));
    }

    /// A view of memory without an object: `resource` describes what lies there, its address stands behind the ten words of `desc`.
    pub(super) fn placed(&self, record: u64, unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) {
        self.write(record, |origin| records::placed(&self.views.shapes, unordered, resource, desc, origin));
    }

    /// A sampler, for which the engine has 16 bytes.
    pub(super) fn sampler(&self, record: u64, desc: &[u32; 27]) {
        if record == 0 {
            return;
        }
        let words = self.views.described.record(desc).unwrap_or_else(|| {
            self.views.why("a sampler for which there is no room");
            [0; 4]
        });
        // SAFETY: the engine's place for it.
        unsafe { (record as *mut samplers::Record).write_unaligned(words) };
    }

    pub(super) fn copied(&self, to: u64, from: u64, count: u32) {
        // SAFETY: records of the engine's, as many as it says; what lies in its persistent heap is told as if it had been written there.
        unsafe {
            std::ptr::copy(from as *const Words, to as *mut Words, count as usize);
            let first = get::<u64>(self.first);
            for record in (0..u64::from(count)).map(|i| to + 32 * i) {
                let place = record.wrapping_sub(first) / 32;
                if first != 0 && place < u64::from(TITLE) {
                    self.views.entry(place as u32, record);
                }
            }
        }
    }
}

/// See [`Views::texels`].
fn texels(device: &ID3D12Device) -> [u128; 2] {
    let read = D3D12_FORMAT_SUPPORT1_BUFFER;
    let mut can = [0; 2];
    for format in 1..128 {
        let mut s = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT(format), ..Default::default() };
        let size = size_of_val(&s) as u32;
        // SAFETY: a plain question, with room for the answer. (It is refused for numbers that are no formats.)
        if unsafe { device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut s).cast(), size) }.is_ok() {
            for (can, needs) in can.iter_mut().zip([read, read | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW]) {
                *can |= u128::from(s.Support1.0 & needs.0 == needs.0) << format;
            }
        }
    }
    can
}

/// A whole buffer as raw bytes, in a view's words.
fn whole_buffer(bytes: u64, unordered: bool) -> [u32; 10] {
    let mut w = [0u32; 10];
    (w[0], w[1], w[8]) = (39, decode::BUFFER, 1);
    w[if unordered { 4 } else { 6 }] = (bytes / 4).min(u64::from(u32::MAX)) as u32;
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static LAZY_COPIES_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// What a run of 20 views from all over costs, asked for one by one and at once. (`--ignored --nocapture`)
    #[test]
    #[ignore = "a measurement"]
    fn how_long_runs_of_views_take() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let heap = |flags| {
            let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 400_000, Flags: flags, NodeMask: 0 };
            // SAFETY: a plain creation.
            unsafe { gpu.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&desc) }.unwrap()
        };
        let (plain, seen) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE));
        // SAFETY: slots of the two heaps, each made before it is copied.
        unsafe {
            let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let [from, to] = [&plain, &seen].map(|h| h.GetCPUDescriptorHandleForHeapStart().ptr);
            let at = |start: usize, slot: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + slot * step };
            let none = D3D12_CONSTANT_BUFFER_VIEW_DESC::default();
            (0..400_000).for_each(|i| gpu.device.CreateConstantBufferView(Some(&none), at(from, i)));
            const RUNS: usize = 10_000;
            let slot = |run: usize, i: usize| (run * 7919 + i * 104_729) % 400_000;
            for _ in 0..4 {
                let began = std::time::Instant::now();
                for run in 0..RUNS {
                    (0..20).for_each(|i| gpu.device.CopyDescriptorsSimple(1, at(to, run * 20 + i), at(from, slot(run, i)), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV));
                }
                let single = began.elapsed();
                let began = std::time::Instant::now();
                for run in 0..RUNS {
                    let starts: [_; 20] = std::array::from_fn(|i| at(from, slot(run, i)));
                    let sizes = [1; 20];
                    gpu.device.CopyDescriptors(1, &at(to, run * 20), Some(&20), 20, starts.as_ptr(), Some(sizes.as_ptr()), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                }
                eprintln!("a run of 20: {:.2} us one by one, {:.2} us at once", single.as_secs_f64() * 1e6 / RUNS as f64, began.elapsed().as_secs_f64() * 1e6 / RUNS as f64);
            }
        }
    }
    use crate::render::testgpu::Gpu;

    const NOTHING: Says = Says::Constant { address: 0, size: 0 };

    #[test]
    fn a_structure_for_rays_is_known_by_its_view() {
        let mut desc = [0u32; 10];
        (desc[1], desc[4], desc[5]) = (11, 0x4000_0100, 3);
        assert_eq!(structure_in(Some(&desc)), Some(0x3_4000_0100));
        assert_eq!(structure_in(Some(&[0, 11, 0, 0, 0, 0, 0, 0, 0, 0])), None, "a view of nothing");
        desc[1] = 4;
        assert_eq!(structure_in(Some(&desc)), None, "a texture");
        assert_eq!(structure_in(None), None);
    }

    /// The mark comes when both the view and the structure have been there for as long as a list may be under way, and goes with the structure; the view
    /// of a slot that had a mark is not written over sooner either.
    #[test]
    fn a_slot_has_the_mark_only_where_no_list_can_go_wrong_by_it() {
        let new = |from| Traced { turn: 1, at: 0x100, from, viewed: false, since: None, marked: false };
        let mut t = new(0);
        assert_eq!((t.step(false, false, 10), t.step(true, false, 11)), (Step::Nothing, Step::View));
        for now in 12..11 + FRAMES {
            assert_eq!(t.step(true, false, now), Step::Nothing);
        }
        assert_eq!((t.step(true, false, 11 + FRAMES), t.step(true, false, 12 + FRAMES)), (Step::Mark, Step::Nothing));
        // It goes, and another is built at its address: the view is the right one still, the mark has to wait.
        assert_eq!((t.step(false, false, 40), t.step(false, false, 41), t.step(true, false, 42)), (Step::Unmark, Step::Nothing, Step::Nothing));
        assert_eq!((t.step(true, false, 41 + FRAMES), t.step(true, false, 42 + FRAMES)), (Step::Nothing, Step::Mark));
        // One that had a mark for another structure.
        let mut t = new(20);
        assert_eq!((t.step(true, false, 19), t.step(true, false, 20), t.step(true, false, 21)), (Step::Nothing, Step::View, Step::Nothing));
        // A list does not end: frames say nothing then, and count from when it did.
        assert_eq!((t.step(true, true, 25), t.step(true, false, 26), t.step(true, false, 25 + FRAMES)), (Step::Nothing, Step::Nothing, Step::Nothing));
        assert_eq!(t.step(true, false, 26 + FRAMES), Step::Mark);
        assert_eq!(t.step(true, true, 27 + FRAMES), Step::Nothing, "what has it keeps it");
    }

    #[test]
    fn a_slot_shows_a_lamps_structure_while_one_stands() {
        use crate::render::rays::Built;
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space, textures, tables, Files::new(&gpu.device).expect("the books")).expect("views");
        let rays = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("structures for rays");
        let (a, b) = (rays.take(4096).expect("memory"), rays.take(4096).expect("memory"));
        let view = |at: u64| Says::Shader { resource: Name { object: 0, turn: 0 }, desc: Some([0, 11, 0x1688, 0, at as u32, (at >> 32) as u32, 0, 0, 0, 0]) };
        let mark = |slot: u32| v.shifts.word(slot);
        let frames = |n: u64| {
            for _ in 0..n {
                v.frame();
                rays.frame();
                v.structures(&rays);
            }
        };
        let is = Built { flags: 0, sum: 0, small: false, update_scratch: 0 };
        TEST_LAMPS.set(true);
        rays.built(a, is, 0, Some(u64::MAX - 3));
        v.describe(60, &view(a));
        v.describe(61, &view(b));
        frames(FRAMES);
        assert_eq!(mark(60), 0, "lists from before may be under way");
        frames(1);
        assert_eq!((mark(60), mark(61), v.shift(60), v.word(60, true)), (0x80, 0, 0, 60), "nothing is built at the other");
        // One of geometry is nothing a ray may begin in.
        rays.built(b, is, 0, None);
        frames(2 * FRAMES);
        assert_eq!(mark(61), 0);
        // The same view once more changes nothing; another structure has to wait for the view and then for the mark.
        v.describe(60, &view(a));
        frames(1);
        assert_eq!(mark(60), 0x80);
        rays.built(b, is, 0, Some(u64::MAX - 4));
        v.describe(60, &view(b));
        assert_eq!(mark(60), 0);
        frames(2 * FRAMES - 1);
        assert_eq!((mark(60), mark(61)), (0, 0x80));
        frames(1);
        assert_eq!(mark(60), 0x80);
        // The one slot shows something else, and the other's structure goes.
        v.describe(61, &NOTHING);
        assert_eq!((mark(61), v.traced().len()), (0, 1), "emptied: the mark goes at once");
        rays.given_back(b, "");
        frames(1);
        assert_eq!((mark(60), v.traced().len()), (0, 1));
        // A place that borrows another's view from now on leaves its own slot as it was: not with the mark.
        v.describe(62, &view(a));
        frames(FRAMES + 1);
        assert_eq!(mark(62), 0x80);
        v.turn(62, None);
        frames(1);
        assert_eq!((mark(62), v.traced().len()), (0, 1));
        TEST_LAMPS.set(false);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// What the settings ask for shows the lamps' structures on an NVIDIA card alone; the switch's own word is as ever, on any card.
    #[test]
    fn lamps_by_the_settings_are_shown_on_an_nvidia_card_alone() {
        assert!(lamps_shown(None, true, true));
        assert!(!lamps_shown(None, true, false), "a Radeon, an Arc: a mark left standing can stop an RX 6000");
        assert!(!lamps_shown(None, false, true), "nobody asked");
        assert!(!lamps_shown(Some(false), true, true), "its own word leaves them out");
        assert!(lamps_shown(Some(true), false, false), "its own word shows them, as before");
        // (Nobody has said anything in this thread's run: off by itself.)
        assert!(!LAMPS_BY_SETTING.load(Relaxed));
    }

    #[test]
    fn blocks_go_round_and_say_when_they_are_too_few() {
        let b = Blocks::new(5, None);
        let (busy, idle) = (|_: Instant| false, |_: Instant| true);
        assert_eq!([(); 4].map(|()| b.take(true, None, busy)), [Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!((b.over.load(Relaxed), b.waited.load(Relaxed)), (0, 0));
        // All of them are this frame's, whose lists are open: nothing the card could be through with gives one back.
        assert_eq!((b.take(true, Some(Instant::now()), idle), b.over.load(Relaxed)), (None, 1));
        // A frame's blocks are free again when the frames after it have passed, and the card is through with it.
        (0..=RING_FRAMES).for_each(|_| b.frame(b.taken(), busy));
        assert_eq!(b.done.load(Relaxed), 0);
        b.frame(b.taken(), idle);
        assert_eq!((b.take(true, None, busy), b.over.load(Relaxed), b.most.load(Relaxed)), (Some(0), 1, 4));
        assert_eq!((b.waited.load(Relaxed), b.in_use.load(Relaxed)), (1, 4));
        // With a list that never ends there are not ever more of them.
        (0..200).for_each(|_| b.frame(b.taken(), busy));
        assert_eq!(b.ends.lock().unwrap().len(), 64);
    }

    #[test]
    fn a_block_the_card_still_reads_is_waited_for() {
        let b = Blocks::new(5, None);
        let busy = |_: Instant| false;
        (0..3).for_each(|n| assert_eq!(b.take(true, None, busy), Some(n)));
        b.frame(b.taken(), busy);
        assert_eq!(b.take(true, None, busy), Some(3));
        // The card gets through with the first frame's lists while somebody asks, whose own list is younger.
        let asked = AtomicU64::new(0);
        assert_eq!(b.take(true, Some(Instant::now() + Duration::from_secs(1)), |_| asked.fetch_add(1, Relaxed) >= 2), Some(0));
        assert_eq!((b.over.load(Relaxed), b.waited.load(Relaxed), asked.load(Relaxed)), (0, 1, 3));
        // The other two of them are free with that.
        assert_eq!([(); 2].map(|()| b.take(true, None, busy)), [Some(1), Some(2)]);
        assert_eq!((b.over.load(Relaxed), b.waited.load(Relaxed)), (0, 1));
        // The next is of a frame that has not ended: nobody gets it, and nobody waits like that again before some come free.
        assert_eq!([(); 2].map(|()| b.take(true, None, busy)), [None, None]);
        assert_eq!((b.over.load(Relaxed), b.waited.load(Relaxed)), (2, 3));
        b.frame(b.taken(), busy);
        assert!(b.done.load(Relaxed) == 3 && b.in_vain[1].load(Relaxed));
        (0..RING_FRAMES).for_each(|_| b.frame(b.taken(), |_| true));
        assert!(b.done.load(Relaxed) == 7 && !b.in_vain[1].load(Relaxed));
    }

    /// A list begun while a frame ends has what it takes until the next one, and so has the recorder's next list: it fills up the same block.
    #[test]
    fn what_is_taken_while_a_frame_ends_belongs_to_the_next() {
        let b = Blocks::new(5, None);
        let taken = b.taken();
        assert_eq!(b.take(true, None, |_| true), Some(0));
        b.frame(taken, |_| true);
        (1..4).for_each(|n| assert_eq!(b.take(true, None, |_| true), Some(n)));
        // The card is through with all that was begun before that end: the block is not free by that.
        assert_eq!(b.take(true, Some(Instant::now()), |_| true), None);
        assert_eq!((b.done.load(Relaxed), b.over.load(Relaxed)), (0, 1));
        // By the next end it is.
        b.frame(b.taken(), |_| true);
        assert_eq!((b.take(true, None, |_| true), b.done.load(Relaxed), b.over.load(Relaxed)), (Some(0), 4, 1));
    }

    #[test]
    fn nobody_waits_for_his_own_list() {
        let b = Blocks::new(5, None);
        let mine = Instant::now();
        (0..4).for_each(|n| assert_eq!(b.take(true, Some(mine), |_| false), Some(n)));
        // The frame ends while the list is open.
        b.frame(b.taken(), |_| false);
        let asked = Instant::now();
        assert_eq!(b.take(true, Some(mine), |when| when < mine), None);
        assert!(asked.elapsed() < FOR_A_BLOCK && !b.in_vain[1].load(Relaxed));
        assert_eq!((b.over.load(Relaxed), b.waited.load(Relaxed)), (1, 1));
    }

    #[test]
    fn what_gets_no_block_goes_where_nobody_reads() {
        let b = Blocks::new(64, Some(10));
        let all: HashSet<_> = (0..10).filter_map(|_| b.take(true, None, |_| false)).collect();
        assert!(all.len() == 10 && (0..100).map(|n| b.waste(n)).all(|w| (56..64).contains(&w) && !all.contains(&w)));
        assert_eq!((0..8).map(|n| b.waste(n)).collect::<HashSet<_>>().len(), 8);
        // Nobody can ask for more than there are, or for none.
        assert_eq!([Some(10_000), Some(1000), Some(0), None].map(|most| Blocks::new(1535, most).count), [1503, 1000, 1, 1503]);
    }

    /// What programs of computing write is read for many frames: draws leave them the last ones.
    #[test]
    fn draws_leave_the_last_ones_to_what_must_be() {
        let (b, mine) = (Blocks::new(64, Some(13)), Some(Instant::now()));
        let of_draws = (0..13).filter(|_| b.take(false, mine, |_| false).is_some()).count();
        assert_eq!((of_draws, b.over.load(Relaxed)), (10, 3));
        assert!(b.said[0].load(Relaxed) && !b.said[1].load(Relaxed));
        assert_eq!([(); 4].map(|()| b.take(true, mine, |_| false)), [Some(10), Some(11), Some(12), None]);
        assert!(b.said[1].load(Relaxed), "that is said by itself, whatever was said of draws");
        // Where draws waited in vain, what must be still waits.
        let b = Blocks::new(64, Some(4));
        (0..3).for_each(|_| assert!(b.take(false, None, |_| false).is_some()));
        b.frame(b.taken(), |_| false);
        assert!(b.take(true, None, |_| false).is_some() && b.take(false, None, |_| false).is_none());
        assert_eq!([0, 1].map(|i| b.in_vain[i].load(Relaxed)), [true, false]);
        assert_eq!((b.take(true, None, |_| true), b.in_vain[0].load(Relaxed)), (Some(0), false));
        // A single one is for everybody.
        assert_eq!(Blocks::new(64, Some(0)).take(false, None, |_| false), Some(0));
    }

    /// The game runs less far ahead where the next frame would not have enough.
    #[test]
    fn a_frame_waits_at_its_end_for_what_the_next_one_needs() {
        let (busy, idle, long) = (|_: Instant| false, |_: Instant| true, Duration::from_secs(5));
        // (Ten of them for draws.)
        let b = Blocks::new(64, Some(13));
        let four = |b: &Blocks| {
            (0..4).for_each(|_| assert!(b.take(false, None, busy).is_some()));
            b.frame(b.taken(), busy);
        };
        four(&b);
        assert_eq!(b.makes_room(long, busy), None, "six are left, and five are wanted");
        four(&b);
        // Two are left. The card is not through with the frame before in time; then it is.
        let short = Duration::from_millis(5);
        assert!(b.makes_room(short, busy).is_some_and(|took| took >= short) && b.done.load(Relaxed) == 0);
        // That was in vain: the next one looks only.
        let asked = Instant::now();
        assert!(b.makes_room(long, busy).is_none() && asked.elapsed() < long);
        assert!(b.makes_room(long, idle).is_none() && !b.in_vain[2].load(Relaxed), "it was through at once, and nobody waited");
        // (Not the one that has just ended, whatever the card says.)
        assert_eq!((b.done.load(Relaxed), b.makes_room(long, busy)), (4, None));
        // It gets through while the frame waits.
        four(&b);
        let asked = AtomicU64::new(0);
        assert!(b.makes_room(long, |_| asked.fetch_add(1, Relaxed) >= 4).is_some_and(|took| took < long));
        // One frame alone took all there are: there is nothing to wait for, and nobody is told of a wait.
        let b = Blocks::new(64, Some(5));
        four(&b);
        assert_eq!((b.makes_room(long, busy), b.in_vain[2].load(Relaxed)), (None, false));
    }

    #[test]
    fn a_copy_goes_with_what_its_slot_shows() {
        let Some(gpu) = Gpu::get() else { return };
        let memory = Mapped::new(&gpu.device, 4096).expect("memory");
        let mut c = Copies { memory: Some(memory), free: Default::default(), next: 0, of: HashMap::new(), old: VecDeque::new(), look: Vec::new() };
        assert_eq!((c.place(7, 300, 1), c.place(8, 100, 1), c.in_use()), (Some(0), Some(512), 768));
        // Another copy in its place, and then what is said of the first one: the second stays.
        assert_eq!(c.place(7, 300, 1), Some(768));
        c.release(7, 0, 1);
        assert_eq!((c.of.get(&7), c.old.len()), (Some(&(1, 768)), 1));
        // The slot shows something else: the place is free once no list reads it.
        c.release(7, 768, 2);
        c.release(7, 768, 2);
        assert!(!c.of.contains_key(&7) && c.old.len() == 2);
        c.frame(2 + FRAMES);
        assert_eq!((c.old.len(), c.in_use()), (0, 256));
        assert_eq!([c.place(9, 512, 9), c.place(10, 512, 9)], [Some(768), Some(0)]);
        // One nothing could be written into is free at once.
        c.not_placed(10);
        assert_eq!((c.place(11, 512, 9), c.in_use()), (Some(0), 1280));
    }

    #[test]
    fn ring_blocks_wait_for_the_same_frames_as_the_cards_check() {
        // `Ends::frame` only counts a frame once the card is through with lists begun `ends::BEHIND` counted frames ago;
        // keeping blocks for more counted frames than that lets the ring hand out blocks earlier lists may still read.
        assert_eq!(RING_FRAMES, super::super::ends::BEHIND);
    }

    #[test]
    fn a_texture_record_is_definitely_no_raw_bytes() {
        use crate::render::resources::tests::plain;
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space, textures, tables, Files::new(&gpu.device).expect("the books")).expect("views");
        let depth = [3, 0, 0, 0, 64, 0, 64, 1 | 1 << 16, 20, 1, 0, 0, 2, 0];
        let words = [22, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0];
        let object = plain(depth, 0x5000_0000);
        let record = records::of_object(false, Name::of(object), Some(&words), 60).expect("room");
        let at = record.as_ptr() as u64;
        // SAFETY: a record of the test's.
        assert!(matches!(unsafe { v.raw_view(at) }, RawView::None));
    }

    /// The heaps, the views every signature has, and buffer views of every kind, with the debug layer's agreement.
    #[test]
    fn the_heap_holds_views_the_card_accepts() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let began = Instant::now();
        let v = Views::new(&gpu.device, space.clone(), textures, tables.clone(), Files::new(&gpu.device).expect("the books")).expect("views");
        println!("the heaps stand after {:?}", began.elapsed());
        let address = (9u64 << 30) + 0x1_2340;
        space.hold(address, 65536).expect("held");
        for (slot, words, unordered) in [
            (3, [0, 1, 0x1688, 0, 3, 0, 10, 20, 0, 0], false),
            (4, [39, 1, 1, 0, 100, 0, 0, 0, 1, 0], true),
            (5, [10, 1, 0x1688, 0, 2, 0, 100, 0, 0, 0], false),
            (6, [42, 1, 2, 0, 100, 0, 0, 0, 0, 0], true),
            (7, whole_buffer(65536, false), false),
        ] {
            v.described_buffer(slot, &words, unordered, address, &NOTHING, false);
        }
        v.constants(8, address & !255, 300, &NOTHING, false);
        v.constants(9, address + 4, 300, &NOTHING, false);
        v.described_buffer(10, &[71, 1, 0, 0, 0, 0, 5, 0, 0, 0], false, address, &NOTHING, false);
        assert_eq!((v.word(3, true), v.word(3, false), v.word(5, true)), (3 | 3 << 28, 3, 5));
        assert_eq!((v.va(3), v.va(9), v.va(10)), (space.va(address) + 3 * 20, 0, 0));
        // Constants up high are named by an address the short form has room for, and can still be named by their slot.
        let short = space.short(address & !255, 300).expect("a short address");
        assert!(v.is_short(8) && !v.is_short(9) && !v.is_short(3));
        let (slots, granules) = v.named();
        assert_eq!((slots, granules.iter().filter(|&&there| there).count()), (1, 1));
        assert_eq!((v.word(8, false), v.word(8, true), v.slot_word(8, true), v.va(8)), (short_word(short), short_word(short), 8, space.va(address & !255)));
        // The words of a ready table that begins at record 3, as programs read them.
        for packed in [false, true] {
            let read = gpu.read_buffer(&tables.resource, Views::table(3, packed), 6 * 4);
            let words: Vec<u32> = read.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
            assert_eq!(words, (3..9).map(|n| v.word(n, packed)).collect::<Vec<_>>());
        }
        v.copy(Views::ring_slot(2, 7), 3, 5);
        v.sampler(127, &[0x55, 1, 2, 3, 0, 16, 1, 0, 0, 0, 0, 0, 0x4480_0000]);
        gpu.run(|l| {
            // SAFETY: heaps of ours on a list of ours.
            unsafe { l.SetDescriptorHeaps(&v.heaps()) };
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
        println!("{}", v.line());
    }

    /// The engine keeps copies of a view's record for longer than what it is a view of, and the object's place has another one by then: a buffer in
    /// place of a depth texture's stencil took the card down, a buffer in place of a buffer would be shown as it.
    #[test]
    fn a_record_shows_nothing_of_what_came_after_its_object() {
        use crate::render::resources::tests::{another_at, buffer, plain};
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space.clone(), textures.clone(), tables, Files::new(&gpu.device).expect("the books")).expect("views");
        let memory = 9u64 << 30;
        space.hold(memory, 65536).expect("held");
        let depth = [3, 0, 0, 0, 64, 0, 64, 1 | 1 << 16, 20, 1, 0, 0, 2, 0];
        let (stencil, texels) = ([22, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0], [41, 1, 0x1688, 0, 0, 0, 16, 0, 0, 0]);
        for (object, words) in [(plain(depth, 0x5000_0000), stencil), (buffer(memory, 4096), texels)] {
            let record = records::of_object(false, Name::of(object), Some(&words), 60).expect("room");
            let at = record.as_ptr() as u64;
            textures.of(object, &depth).expect("a texture").depth();
            // SAFETY: a record of the test's.
            unsafe { v.record(60, at) };
            let shown = (v.shown(60).is_some(), v.va(60));
            assert_eq!(shown, if words == stencil { (true, 0) } else { (false, space.va(memory)) });
            textures.let_go(object, 0x5000_0000);
            assert_eq!(crate::render::objects::tests::call!(object, 0x10), 0);
            // Gone, and then with a buffer in its place.
            for next in [false, true] {
                if next {
                    another_at(object, memory, 4096);
                    assert!(resources::what(object).is_some());
                }
                // SAFETY: as above.
                unsafe {
                    v.record(60, at);
                    assert_eq!((v.shown(60), v.va(60), v.raw_bytes(at), v.bytes_shown(at)), (None, 0, None, None));
                }
            }
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        // SAFETY: a plain question.
        unsafe { gpu.device.GetDeviceRemovedReason() }.expect("the card is there");
    }

    /// The engine gives up all its pictures and makes others in one frame: the old ones go first, though places still show them and frames would
    /// have to pass, if the card is through with the lists that may use them.
    #[test]
    fn what_was_given_up_makes_room_for_what_is_made() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space, textures.clone(), tables, Files::new(&gpu.device).expect("the books")).expect("views");
        // Whether the lists are through, and how many were to go each time that was asked.
        let asked = Arc::new(Mutex::new((false, Vec::new())));
        let (of, who) = (Arc::downgrade(&v), asked.clone());
        textures.on_want_of_room(Box::new(move |these| {
            let mut asked = who.lock().unwrap();
            asked.1.push(these.len());
            if !asked.0 {
                return Err([0, 1]);
            }
            of.upgrade().expect("the views").let_go_of(these);
            Ok(())
        }));
        let times = || asked.lock().unwrap().1.clone();
        // The engine makes an object for another one.
        let another = || v.made(0xf000, 0x5000_0000, true);
        let shape = [3, 0, 0, 0, 64, 0, 64, 1 | 1 << 16, 28, 1, 0, 0, 1, 0];
        let make = |object: usize| Arc::downgrade(&textures.of(object, &shape).expect("a texture"));
        let there = |all: &[&std::sync::Weak<Tex>]| all.iter().map(|t| t.strong_count() > 0).collect::<Vec<_>>();
        let (first, second, had, stays) = (make(0x7000), make(0x8000), make(0xa000), make(0x9000));
        // One is shown in two places, one in a place that showed the other before, and one goes on being used.
        for (slot, object) in [(101, 0x7000), (102, 0x7000), (103, 0x7000), (103, 0x8000), (104, 0x9000)] {
            v.own(slot, object, &shape, None, false);
        }
        textures.let_go(0x7000, 0);
        textures.let_go(0x8000, 0);
        // It is not much, so frames may pass.
        another();
        assert_eq!((times(), there(&[&first, &second])), (vec![], vec![true; 2]));
        // It is, but the card is not through: they stay, and in this frame nobody waits again.
        textures.enough.store(1, Relaxed);
        another();
        another();
        assert_eq!((times(), there(&[&first, &second])), (vec![2], vec![true; 2]));
        assert!(v.shown(101).is_some());
        // In the next one it is, and one more was given up, which somebody else has: the others are gone before anything is made, what showed them
        // shows nothing, and copies of views from before are none any more.
        textures.frame();
        let has = had.upgrade();
        textures.let_go(0xa000, 0);
        asked.lock().unwrap().0 = true;
        let went = v.went();
        another();
        assert_eq!((times(), there(&[&first, &second, &had, &stays])), (vec![2, 3], vec![false, false, true, true]));
        assert_eq!([101, 102, 103, 104].map(|slot| v.shown(slot).is_some()), [false, false, false, true]);
        assert_ne!(v.went(), went);
        // That one waits for its frames, whether it is had until then or not.
        assert_eq!(textures.waiting.load(Relaxed), 0);
        drop(has);
        another();
        assert_eq!((times().len(), there(&[&had]), textures.given_up() > 0), (2, vec![true], true));
        (0..=FRAMES).for_each(|_| textures.frame());
        assert_eq!((times().len(), textures.waiting.load(Relaxed), there(&[&had]), textures.given_up()), (2, 0, vec![false], 0));
        // By frames alone it goes as before.
        textures.enough.store(u64::MAX, Relaxed);
        textures.let_go(0x9000, 0);
        (0..=FRAMES).for_each(|_| textures.frame());
        assert_eq!((there(&[&stays]), textures.waiting.load(Relaxed)), (vec![true], 0));
        v.turn(104, None);
        (0..=FRAMES).for_each(|_| v.frame());
        assert_eq!(there(&[&stays]), [false]);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// A dead texture goes though views show it: those show nothing until something is done with its object again.
    #[test]
    fn views_of_a_dead_texture_wait_for_the_next_one() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space, textures.clone(), tables, Files::new(&gpu.device).expect("the books")).expect("views");
        let of = Arc::downgrade(&v);
        textures.on_birth(Box::new(move |object| of.upgrade().expect("the views").born(object)));
        let shape = [3, 0, 0, 0, 64, 0, 64, 1 | 1 << 16, 28, 1, 0, 0, 5, 0];
        let (first, stays) = (textures.of(0x7000, &shape).expect("a texture"), textures.of(0x8000, &shape).expect("a texture"));
        let (id, other, alive) = (first.id, format!("tex{}", stays.id), Arc::downgrade(&first));
        drop(first);
        for (slot, object, unordered) in [(101, 0x7000, false), (102, 0x7000, true), (103, 0x7000, false), (104, 0x8000, false)] {
            v.own(slot, object, &shape, None, unordered);
        }
        let shown = || [101, 102, 103, 104].map(|slot| v.shown(slot));
        let its = Some(format!("tex{id}"));
        assert_eq!(shown(), [its.clone(), its.clone(), its, Some(other.clone())]);
        // It goes. A slot that comes to show it afterwards waits as the others do.
        let went = v.went();
        assert!(textures.dead_goes_now(0x7000, |these| v.wait_again(these)));
        assert_ne!(v.went(), went);
        v.own(105, 0x7000, &shape, None, false);
        assert_eq!((shown(), v.shown(105)), ([None, None, None, Some(other.clone())], None));
        assert!(alive.strong_count() > 0, "a list may read it");
        // One of the places gets another view meanwhile.
        v.own(103, 0x8000, &shape, None, false);
        (0..=FRAMES).for_each(|_| v.frame());
        (0..=FRAMES).for_each(|_| textures.frame_with(|_| false, false, |_| {}));
        assert_eq!(alive.strong_count(), 1);
        textures.frame_with(|_| true, false, |_| {});
        assert_eq!(alive.strong_count(), 0);
        // Something is drawn into the object again.
        let went = v.went();
        let next = Some(format!("tex{}", textures.of(0x7000, &shape).expect("another").id));
        assert_ne!(v.went(), went, "copies of the views from before show nothing");
        assert_eq!((shown(), v.shown(105)), ([next.clone(), next.clone(), Some(other.clone()), Some(other)], next));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// What is said to be a format for buffers is one, and what is none is refused before the card hears of it.
    #[test]
    fn a_buffer_is_shown_in_the_formats_there_are_for_it() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space.clone(), textures, tables, Files::new(&gpu.device).expect("the books")).expect("views");
        let address = (9u64 << 30) + 0x1_0000;
        space.hold(address, 65536).expect("held");
        let shown = |format: u32, unordered: bool| {
            let mut words = [0; 10];
            (words[0], words[1], words[if unordered { 4 } else { 6 }]) = (format, 1, 16);
            v.described_buffer(70, &words, unordered, address, &NOTHING, false);
            v.va(70) != 0
        };
        // Plain numbers and decimals, as the game's programs read and write them; a depth, a stencil, a compressed one.
        for format in [2, 6, 10, 16, 24, 26, 28, 34, 36, 41, 42, 54, 56, 57, 61, 62] {
            assert!(shown(format, false) && (format == 6 || shown(format, true)), "{format}");
        }
        for format in [19, 20, 21, 22, 40, 44, 45, 46, 47, 55, 71] {
            assert!(!shown(format, false) && !shown(format, true), "{format}");
        }
        (0..128).for_each(|format| _ = (shown(format, false), shown(format, true)));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        // SAFETY: a plain question.
        unsafe { gpu.device.GetDeviceRemovedReason() }.expect("the card is there");
    }

    #[test]
    fn a_clear_of_a_written_typed_view_leaves_what_lies_behind_it() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space.clone(), textures, tables, Files::new(&gpu.device).expect("the books")).expect("views");
        let address = (9u64 << 30) + 0x1_0000;
        space.hold(address, 65536).expect("held");
        let (window, at) = space.place_of_any(address).expect("a window");
        gpu.write_buffer(window, at, &[0xaa; 8192]);
        // 256 numbers of format 42, to be written.
        v.described_buffer(70, &[42, 1, 0, 0, 256, 0, 0, 0, 0, 0], true, address, &NOTHING, false);
        gpu.run(|l| {
            // SAFETY: our own heaps and the view just written, over a buffer that is there.
            unsafe {
                l.SetDescriptorHeaps(&v.heaps());
                l.ClearUnorderedAccessViewUint(v.card(70), v.plain.at(70), window, &[0; 4], &[]);
            }
        });
        let read = gpu.read_buffer(window, at, 8192);
        assert_eq!(read.iter().position(|&byte| byte != 0), Some(1024));
        assert!(read[1024..].iter().all(|&byte| byte == 0xaa));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn fill_writes_every_texel_of_a_16_bit_unsigned_texture() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space, textures.clone(), tables, Files::new(&gpu.device).expect("the books")).expect("views");
        // 2D 16x16 R16_UINT (format 57), writable by compute (UNORDERED = 4).
        let shape = [3, 0, 0, 0, 16, 0, 16, 1 | 1 << 16, 57, 1, 0, 0, 4, 0];
        let tex = textures.of(0x9000, &shape).expect("a texture");
        v.own(70, 0x9000, &shape, None, true);
        let out = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, 16 * 256, D3D12_RESOURCE_FLAG_NONE);
        let tex_bar = |sync_before, sync_after, acc_before, acc_after, lay_before, lay_after| D3D12_TEXTURE_BARRIER {
            SyncBefore: sync_before,
            SyncAfter: sync_after,
            AccessBefore: acc_before,
            AccessAfter: acc_after,
            LayoutBefore: lay_before,
            LayoutAfter: lay_after,
            pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        };
        gpu.run(|l| {
            // SAFETY: our own heaps, texture and UAV view; layout moved to UNORDERED_ACCESS for the clear, COPY_SOURCE for readback, then COMMON.
            unsafe {
                let mut to_uav = tex_bar(
                    D3D12_BARRIER_SYNC_NONE, D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
                    D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                    D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                );
                let mut to_copy = tex_bar(
                    D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW, D3D12_BARRIER_SYNC_COPY,
                    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_COPY_SOURCE,
                    D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_COPY_SOURCE,
                );
                let mut to_home = tex_bar(
                    D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_SYNC_NONE,
                    D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_ACCESS_NO_ACCESS,
                    D3D12_BARRIER_LAYOUT_COPY_SOURCE, D3D12_BARRIER_LAYOUT_COMMON,
                );
                let group = |b: &D3D12_TEXTURE_BARRIER| D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_TEXTURE,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b },
                };
                l.SetDescriptorHeaps(&v.heaps());
                l.Barrier(&[group(&to_uav)]);
                assert!(v.fill(l, 70, &tex.resource, 255));
                l.Barrier(&[group(&to_copy)]);
                Gpu::records_rows(l, &tex.resource, &out, DXGI_FORMAT_R16_UINT, [16, 16], 256, false);
                l.Barrier(&[group(&to_home)]);
                std::mem::ManuallyDrop::drop(&mut to_uav.pResource);
                std::mem::ManuallyDrop::drop(&mut to_copy.pResource);
                std::mem::ManuallyDrop::drop(&mut to_home.pResource);
            }
        });
        let mut p = std::ptr::null_mut();
        // SAFETY: readback buffer mapped after `gpu.run` completed.
        let bytes = unsafe {
            out.Map(0, None, Some(&mut p)).expect("mapped");
            std::slice::from_raw_parts(p.cast::<u8>(), 16 * 256).to_vec()
        };
        for row in 0..16 {
            let line = &bytes[row * 256..row * 256 + 32];
            assert!(line.chunks_exact(2).all(|px| u16::from_le_bytes([px[0], px[1]]) == 255), "row {row}");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// A slot whose texture the engine streams shows what there is of it, then what comes, and nothing when the engine has given it up. The card
    /// reads the texels through the slot.
    #[test]
    fn a_slot_shows_what_its_handle_has() {
        use crate::render::files_tiles::{self as tiles, tests as painted};
        use crate::render::files::Landing;
        use crate::render::handles::{Kind, Range};
        const READS: &str = "Texture2D<float4> of : register(t0); RWByteAddressBuffer o : register(u0);
            [RootSignature(\"DescriptorTable(SRV(t0)), UAV(u0)\")] [numthreads(4, 1, 1)] void main(uint i : SV_DispatchThreadID) {
                uint4 c = uint4(of.Load(int3(i, 3, 0)) * 255.0 + 0.5); o.Store(4 * i, c.x | c.y << 8 | c.z << 16 | c.w << 24); }";
        let (Some(gpu), Some(code)) = (Gpu::get(), crate::render::pipelines::tests::compiled("cs_6_6", READS)) else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let files = Files::new(&gpu.device).expect("the books");
        let v = Views::new(&gpu.device, space.clone(), textures, tables, files.clone()).expect("views");
        let port = files.clone();
        let key = painted::described(3, 256, 256, 1, 9, 28);
        let layout = tiles::layout(&key).expect("a layout");
        let (tiled, pieces) = painted::painted(&layout, 3);
        let brought = |first: u32| {
            let size = layout.bytes_from(first);
            let of = Range { kind: Kind::Whole, desc: key, first, cpu_read: false, shifted: false, content: None };
            let handle = port.hand_out(&of);
            let at = port.read_into(handle, 0, size) as usize;
            // SAFETY: memory of the read.
            unsafe { std::ptr::copy_nonoverlapping(tiled.as_ptr(), at as *mut u8, size as usize) };
            let Landing::Texture(memory, 0) = port.landing(at, size as usize) else { panic!("no place") };
            port.bytes_landed(&memory, 0, size as usize, true);
            port.issued(handle);
            handle
        };
        let record = |handle: u64, first: u32| {
            let mut desc = [0; 16];
            (desc[0], desc[1], desc[2], desc[4], desc[5]) = (28, 4, 0x1688, first, u32::MAX);
            (desc[10], desc[11]) = (handle as u32, (handle >> 32) as u32);
            Says::Placed { unordered: false, resource: key, desc }
        };
        let out = 20u64 << 30;
        space.hold(out, 4096).expect("held");
        let signature: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &code) }.expect("a signature");
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        // SAFETY: a program of ours with its own signature.
        let state: ID3D12PipelineState = unsafe { gpu.device.CreateComputePipelineState(&desc) }.expect("a pipeline");
        // The fourth row of the first level a slot shows.
        let reads = |slot: u32| -> Vec<u8> {
            // SAFETY: heaps, views and memory that live until the list has run.
            gpu.run(|l| unsafe {
                l.SetDescriptorHeaps(&v.heaps());
                l.SetComputeRootSignature(&signature);
                l.SetPipelineState(&state);
                l.SetComputeRootDescriptorTable(0, v.card(slot));
                l.SetComputeRootUnorderedAccessView(1, space.va(out));
                l.Dispatch(1, 1, 1);
            });
            let (buffer, at) = space.place(out).expect("memory");
            gpu.read_buffer(buffer, at, 16)
        };
        let row = |level: u32| pieces[&(level, 0)][3 * 4 * (256 >> level) as usize..][..16].to_vec();
        let counts = || [&v.counts.brought, &v.counts.without].map(|c| c.load(Relaxed));

        // On its way: whoever needs it waits.
        let coarse = brought(3);
        v.describe(50, &record(coarse, 3));
        assert!(v.is_coming(50));
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(5));
                files.settle();
            });
            v.bring(50);
        });
        assert_eq!((v.is_coming(50), counts(), reads(50)), (false, [1, 0], row(3)));
        // A finer one is on its way: until it is there the slot shows what it did.
        let fine = brought(0);
        v.describe(50, &record(fine, 0));
        assert_eq!((v.is_coming(50), reads(50)), (true, row(3)));
        files.settle();
        assert_eq!((v.is_coming(50), reads(50)), (false, row(0)));
        // It is there: seen at once, by a draw's own view as well, from the level each asks for.
        v.describe(51, &record(fine, 2));
        v.describe(Views::ring_slot(0, 0), &record(fine, 1));
        assert_eq!((v.is_coming(51), reads(51), reads(Views::ring_slot(0, 0))), (false, row(2), row(1)));
        // One that is not there, nor on its way, and one without memory.
        port.release(coarse);
        v.describe(52, &record(coarse, 3));
        v.describe(53, &record(0, 0));
        assert_eq!((v.is_coming(52), v.is_coming(53), reads(52), reads(53)), (false, false, vec![0; 16], vec![0; 16]));
        // Given up: the frames that may still read it have it.
        port.release(fine);
        (0..FRAMES - 1).for_each(|_| v.frame());
        assert_eq!(reads(50), row(0));
        v.frame();
        assert_eq!((v.shown(50), reads(50), counts()), (None, vec![0; 16], [1, 0]));
        // One the title writes itself, and faster than it is brought: whoever needs it waits for what was written before he came, and no longer.
        let at = tiled.as_ptr() as u64;
        v.describe(54, &record(at, 0));
        assert!(v.is_coming(54));
        files.settle();
        assert_eq!((v.is_coming(54), reads(54)), (false, row(0)));
        files.memory_written(at);
        assert!(v.is_coming(54));
        std::thread::scope(|s| {
            let waits = s.spawn(|| v.bring(54));
            std::thread::sleep(Duration::from_millis(2));
            for _ in 0..2 {
                files.memory_written(at);
                files.once();
            }
            // (Nothing is on its way now: what nobody had begun to read is fetched once. So one more, that he does not wait for.)
            files.memory_written(at);
            waits.join().expect("he goes on");
        });
        assert_eq!((v.is_coming(54), counts()), (true, [2, 0]));
        files.settle();
        assert_eq!((v.is_coming(54), reads(54)), (false, row(0)));
        // One written again and again is waited for a short time only, and the slot shows the one before.
        let often = || v.waits[54].load(Acquire) & OFTEN != 0;
        assert!(!often());
        for _ in 0..COUNTED {
            files.memory_written(at);
            files.settle();
        }
        assert!(often());
        files.memory_written(at);
        let began = Instant::now();
        v.bring(54);
        assert!((BRING_AGAIN..BRING).contains(&began.elapsed()), "{:?}", began.elapsed());
        assert_eq!((v.is_coming(54), counts(), reads(54)), (false, [2, 1], row(0)));
        files.settle();
        // Another texture in its place: from the beginning.
        v.describe(54, &record(at, 1));
        files.settle();
        assert_eq!((often(), reads(54)), (false, row(1)));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// Corners' positions begin on any four bytes of the game's buffers. A program reads two of them through each view.
    #[test]
    fn three_floats_are_read_wherever_they_begin() {
        const READS: &str = "Buffer<float3> of : register(t0); RWByteAddressBuffer o : register(u0);
            [RootSignature(\"DescriptorTable(SRV(t0)), UAV(u0)\")] [numthreads(1, 1, 1)] void main() { o.Store3(0, asuint(of[0])); o.Store3(12, asuint(of[1])); }";
        let (Some(gpu), Some(code)) = (Gpu::get(), crate::render::pipelines::tests::compiled("cs_6_6", READS)) else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space.clone(), textures, tables, Files::new(&gpu.device).expect("the books")).expect("views");
        let out = (20u64 << 30) + 0x4000;
        space.hold(out, 4096).expect("held");
        let base = (160u64 << 30) + 0x55_0010;
        space.hold(base, 4096).expect("held");
        let all: Vec<f32> = (0..64).map(|n| n as f32 + 0.5).collect();
        // SAFETY: our own numbers.
        unsafe { space.write(base, all.as_ptr().cast(), 256) }.expect("written");
        let begins = [0u32, 1, 2, 3, 7, 20];
        for (slot, first) in (30..).zip(begins) {
            let view = BufferView { unordered: false, form: Form::Typed { format: 6, texel: 12 }, address: base + 4 * u64::from(first), count: 2, shift: 0, stride: 12 };
            assert!(v.buffer(slot, &view), "a view of floats from number {first} on");
        }
        // SAFETY: a program of ours with its own signature; heaps, views and memory that live until the list has run.
        unsafe {
            let signature: ID3D12RootSignature = gpu.device.CreateRootSignature(0, &code).expect("a signature");
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let state: ID3D12PipelineState = gpu.device.CreateComputePipelineState(&desc).expect("a pipeline");
            gpu.run(|l| {
                l.SetDescriptorHeaps(&v.heaps());
                l.SetComputeRootSignature(&signature);
                l.SetPipelineState(&state);
                for (n, slot) in (0..begins.len() as u32).map(|n| (n, 30 + n)) {
                    l.SetComputeRootDescriptorTable(0, v.card(slot));
                    l.SetComputeRootUnorderedAccessView(1, space.va(out) + 32 * u64::from(n));
                    l.Dispatch(1, 1, 1);
                }
            });
        }
        let (buffer, at) = space.place(out).expect("memory");
        for (n, first) in begins.into_iter().enumerate() {
            let read: Vec<f32> = gpu.read_buffer(buffer, at + 32 * n as u64, 24).as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            assert_eq!(read, all[first as usize..][..6], "from number {first} on");
        }
        assert_eq!((v.counts.between.load(Relaxed), gpu.complaints()), (0, Vec::new()));
    }

    /// The engine takes the place that was given back last, whatever that was. (The slot went on showing the buffer or the constants until the texture was
    /// there, to programs that read a picture.)
    #[test]
    fn a_texture_on_its_way_to_a_buffers_place_is_a_picture_of_nothing() {
        use crate::render::files_tiles::{self as tiles, tests as painted};
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let files = Files::new(&gpu.device).expect("the books");
        let v = Views::new(&gpu.device, space.clone(), textures, tables, files.clone()).expect("views");
        let address = 20u64 << 30;
        space.hold(address, 4096).expect("held");
        let key = painted::described(3, 256, 256, 1, 9, 28);
        let (tiled, _) = painted::painted(&tiles::layout(&key).expect("a layout"), 9);
        let mut desc = [0; 16];
        (desc[0], desc[1], desc[2], desc[5], desc[10], desc[11]) = (28, 4, 0x1688, u32::MAX, tiled.as_ptr() as u32, (tiled.as_ptr() as u64 >> 32) as u32);
        let texture = Says::Placed { unordered: false, resource: key, desc };
        let mut desc = [0; 16];
        (desc[0], desc[1], desc[2], desc[6], desc[8]) = (39, 1, 0x1688, 16, 1);
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        let buffer = Says::Placed { unordered: false, resource: [1; 14], desc };
        v.describe(60, &buffer);
        v.describe(61, &Says::Constant { address, size: 256 });
        assert_eq!([60, 61].map(|slot| (v.va(slot) != 0, v.is_coming(slot))), [(true, false); 2]);
        for slot in [60, 61] {
            v.describe(slot, &texture);
            assert_eq!((v.va(slot) != 0, v.is_coming(slot)), (false, true));
        }
        files.settle();
        assert_eq!([60, 61].map(|slot| (v.shows_a_file_as(slot, Some(&[28, 4, 0, 0, 0, 0, 0, 0, 0, 0])), v.is_coming(slot))), [(true, false); 2]);
        assert!(!v.shows_a_file_as(60, Some(&[28, 9, 0, 0, 0, 0, 0, 0, 0, 0])), "a cube is another kind");
        // A cube is asked for next: the place shows nothing then, and whoever wants a flat one there after it does not get the empty cube for one.
        let cube = tiled.clone();
        let mut desc = [0; 16];
        (desc[0], desc[1], desc[2], desc[5], desc[10], desc[11]) = (28, 9, 0x1688, u32::MAX, cube.as_ptr() as u32, (cube.as_ptr() as u64 >> 32) as u32);
        v.describe(60, &Says::Placed { unordered: false, resource: key, desc });
        assert!(v.is_coming(60) && !v.shows_a_file_as(60, None), "it still counts as the flat one");
        files.settle();
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// The engine writes a buffer's views before it says that it made it. When it takes its time they show the title's memory until then.
    #[test]
    fn a_view_follows_its_buffer_to_the_cards_memory() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(gpu) = Gpu::get() else { return };
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let piece = pieces::new(16 << 20, 0).expect("a piece") as u64;
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space.clone(), textures, tables.clone(), Files::new(&gpu.device).expect("the books")).expect("views");
        let memory = vec![0u64; 4 * TITLE as usize];
        let heap = memory.as_ptr() as u64;
        let device = Writer::new(v.clone(), (&raw const heap) as usize);
        let at = |slot: u32| heap + 32 * u64::from(slot);
        let write = |slot: u32, address: u64| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1], desc[2], desc[4], desc[6], desc[8]) = (39, 1, 0x1688, 0, 16, 1);
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            device.placed(at(slot), false, &[1; 14], &desc);
            // SAFETY: a record in memory of this test's.
            unsafe { v.record(slot, at(slot)) };
        };
        let words = |slot: u32| gpu.read_buffer(&tables.resource, Views::table(slot, true), 4);
        // Two buffers in different 64 KiB, and somebody has a copy of the first one's record.
        let (a, b) = (piece + 5 * 65536 + 256, piece + 9 * 65536 + 4);
        write(100, a);
        write(101, b);
        // SAFETY: as above.
        unsafe {
            std::ptr::copy_nonoverlapping(at(100) as *const Words, at(5000) as *mut Words, 1);
            v.entry(5000, at(5000));
        }
        assert_eq!(v.of(5000), 100);
        std::thread::sleep(2 * ANNOUNCED);
        v.settle();
        let shown = [a, b].map(|a| space.va(a));
        assert_eq!((space.may_go(a), space.may_go(b), [100, 101].map(|s| v.va(s))), (true, true, shown));
        // The first is announced: its view shows the card's memory now. Nothing happens to the other's, which has another view by then.
        assert_eq!(space.hold(a, 1024), Ok(true));
        v.moved(a, 1024);
        assert_eq!((v.va(100), v.va(100) != shown[0], v.of(5000)), (space.va(a), true, 100));
        assert!(words(5000) == words(100));
        // (Not either where the title's memory was shown before, to somebody who had an address alone. The view is written, and then comes the buffer.)
        let c = piece + 20 * 65536;
        assert_eq!(space.show(c + 512, 8, Wants::Always("a test")), Ok(true));
        write(102, c);
        let before = space.va(c);
        assert_eq!((v.va(102), space.hold(c, 4096)), (before, Ok(true)));
        v.moved(c, 4096);
        assert!(v.va(102) != before && v.va(102) == space.va(c));
        write(101, a + 16);
        assert_eq!(space.hold(b, 1024), Ok(true));
        v.moved(b, 1024);
        v.moved(a, 1024);
        assert_eq!((v.va(101), v.counts.moved.load(Relaxed), v.loose.lock().unwrap().len()), (space.va(a + 16), 2, 0));
        // Two buffers in one 64 KiB. The first takes the memory along: when the second is announced its view follows. (It stayed where it was.)
        let [d, e] = [256, 4096].map(|off| piece + 30 * 65536 + off);
        write(104, d);
        write(105, e);
        std::thread::sleep(2 * ANNOUNCED);
        v.settle();
        assert_eq!([(104, d), (105, e)].map(|(slot, at)| (space.is_shown(at), v.va(slot) == space.va(at))), [(true, true); 2]);
        for (slot, at) in [(104, d), (105, e)] {
            if space.hold(at, 1024).expect("memory") {
                v.moved(at, 1024);
            }
            assert_eq!((space.is_shown(at), v.va(slot) == space.va(at)), (false, true), "slot {slot}");
        }
        // Streamed memory is never shown for such a view. It names the buffer's place on the card from the beginning, however late that is announced.
        // SAFETY: a plain reservation of this test's.
        let streamed = unsafe { VirtualAlloc(None, 1 << 20, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64 + 3 * 65536;
        write(103, streamed);
        std::thread::sleep(2 * ANNOUNCED);
        v.settle();
        assert_eq!((space.is_shown(streamed), space.opened_by_address(), space.hold(streamed, 1024)), (false, 0, Ok(false)));
        assert_eq!(v.va(103), space.va(streamed));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// The engine's persistent heap as its device and its tables' writers leave it: a copy of a record needs no view, unless its original
    /// is another by now.
    #[test]
    fn a_ready_tables_place_names_the_view_it_has_a_copy_of() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space.clone(), textures, tables.clone(), Files::new(&gpu.device).expect("the books")).expect("views");
        let memory = vec![0u64; 4 * TITLE as usize];
        let heap = memory.as_ptr() as u64;
        let device = Writer::new(v.clone(), (&raw const heap) as usize);
        let at = |slot: u32| heap + 32 * u64::from(slot);
        let address = 9u64 << 30;
        space.hold(address, 65536).expect("held");
        let buffer = |slot: u32, first: u32| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1], desc[2], desc[4], desc[6], desc[8]) = (39, 1, 0x1688, first, 16, 1);
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            device.placed(at(slot), false, &[1; 14], &desc);
        };
        let words = |slot: u32| {
            let read = |packed| gpu.read_buffer(&tables.resource, Views::table(slot, packed), 4);
            [false, true].map(|packed| u32::from_le_bytes(read(packed).try_into().unwrap()))
        };
        // SAFETY: records in memory of this test's.
        unsafe {
            buffer(100, 5);
            v.record(100, at(100));
            let copy = |from: u32, to: u32| std::ptr::copy_nonoverlapping(at(from) as *const Words, at(to) as *mut Words, 1);
            copy(100, 5000);
            for n in 1..3 {
                v.entry(5000, at(5000));
                assert_eq!((v.of(5000), v.of(100), v.counts.same.load(Relaxed)), (100, 100, n));
                assert_eq!((words(5000), words(100)), ([100, 100 | 1 << 28], [100, 100 | 1 << 28]));
            }
            assert_eq!(v.counts.buffers.load(Relaxed), 1, "one view for all of them");
            // The original is another view now: the copy goes on showing what it showed, in its own slot, and nobody has to say so.
            buffer(100, 6);
            v.record(100, at(100));
            assert_eq!((v.of(5000), v.va(5000), v.va(100)), (5000, space.va(address + 20), space.va(address + 24)));
            assert_eq!((words(5000), words(100)), ([5000, 5000 | 1 << 28], [100, 100 | 2 << 28]));
            assert_eq!(v.counts.given.load(Relaxed), 1);
            // Copied again, by the device this time, it is the new one: of its own for a while, then the original's.
            device.copied(at(5000), at(100), 1);
            assert_eq!((v.of(5000), v.va(5000)), (5000, space.va(address + 24)));
            (0..200).for_each(|_| v.frame());
            v.entry(5000, at(5000));
            assert_eq!((v.of(5000), words(5000)), (100, [100, 100 | 2 << 28]));
            // A place the engine writes one view after the other into, to copy each away, and tells nobody of.
            for (n, to) in (7..).zip(5010..5014) {
                buffer(101, n);
                copy(101, to);
                v.entry(to, at(to));
            }
            assert_eq!((5010..5014).map(|to| (v.of(to), v.va(to))).collect::<Vec<_>>(), (0..4).map(|n| (5010 + n, space.va(address + 28 + 4 * u64::from(n)))).collect::<Vec<_>>());
            assert_eq!(v.va(101), 0, "it was never spoken of");
            // What the engine makes right in the table.
            device.constants(at(5001), address + 256, 256);
            v.entry(5001, at(5001));
            let short = short_word(space.short(address + 256, 256).expect("a short address"));
            assert_eq!((v.of(5001), v.va(5001), words(5001)), (5001, space.va(address + 256), [short; 2]));
            // A place that held a copy, written as a view of its own.
            buffer(5000, 8);
            v.record(5000, at(5000));
            assert_eq!((v.of(5000), words(5000)), (5000, [5000; 2]));
            // An original that is given back, once no list reads it: it keeps nothing alive, and the copy shows what it did.
            let shape = [3, 0, 0, 0, 64, 0, 64, 1 | 1 << 16, 28, 1, 0, 0, 1, 0];
            let object = 0x7000usize;
            let texture = v.textures.of(object, &shape).expect("a texture");
            let holders = || Arc::strong_count(&texture);
            let before = holders();
            buffer(102, 20);
            v.record(102, at(102));
            copy(102, 5020);
            v.entry(5020, at(5020));
            assert_eq!(v.of(5020), 102);
            v.own(102, object, &shape, None, false);
            assert_eq!(holders(), before + 1);
            v.given_back(102, at(102));
            assert_eq!((v.of(5020), v.va(5020), v.va(102)), (5020, space.va(address + 80), 0));
            (0..FRAMES).for_each(|_| v.frame());
            assert_eq!((holders(), v.counts.ended.load(Relaxed)), (before, 0));
            // (One that shows a buffer is left as it is.)
            v.given_back(100, at(100));
            assert_eq!(v.va(100), space.va(address + 24));
            // One made for a draw, somewhere else, copied into a table: it has no original.
            let mine = [0u64; 4];
            device.constants(mine.as_ptr() as u64, address + 512, 48);
            assert_eq!(Views::constants_at(mine.as_ptr() as u64), Some((address + 512, 48)));
            device.copied(at(5002), mine.as_ptr() as u64, 1);
            assert_eq!((v.of(5002), v.va(5002)), (5002, space.va(address + 512)));
        }
        let c = &v.counts;
        assert_eq!((c.entries.load(Relaxed), c.same.load(Relaxed), c.no_room.load(Relaxed)), (11, 4, 0));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// What a live part's turn does to the samplers needs no moment in which the card stands: lists begun before keep their heap, those begun after have the other.
    #[test]
    fn samplers_turn_while_lists_are_under_way() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space, textures, tables, Files::new(&gpu.device).expect("the books")).expect("views");
        assert!(v.turn_samplers().is_none() && v.samplers_too.get().is_none(), "no part is in place: one heap");
        // (Nobody else holds it yet but the files, weakly: so it is put in from behind.)
        // SAFETY: this thread alone has the views.
        unsafe { (*Arc::as_ptr(&v).cast_mut()).described = Samplers::for_a_turn() };
        let mut described = [0u32; 27];
        (described[1], described[2], described[3]) = (1, 1, 2);
        (described[6], described[7], described[8]) = (3, 3, 3);
        described[10] = 13f32.to_bits();
        let record = v.described.record(&described).expect("room");
        // (It stands there from before the part worked.)
        v.sampler_parts.store(sampler_parts_mask() & !samplers::SEEN, Relaxed);
        // SAFETY: a record of the test's.
        unsafe { v.sampler_record(7, (&raw const record) as u64) };
        let first = v.heaps_now().1;
        assert_eq!(v.turn_samplers(), Some([1, 1]));
        assert_ne!(v.heaps_now().1, first);
        assert_ne!(v.sampler_card(0, 7).ptr, v.sampler_card(1, 7).ptr);
        assert!(v.turn_samplers().is_none(), "once a turn");
        // The next one waits until no list reads the first heap any more.
        v.sampler_parts.store(sampler_parts_mask() & !samplers::SEEN, Relaxed);
        for _ in 0..FRAMES {
            assert!(v.turn_samplers().is_none());
            v.frame();
        }
        assert!(v.turn_samplers().is_some());
        assert_eq!(v.heaps_now().1, first);
        gpu.run(|l| {
            // SAFETY: heaps of ours on a list of ours.
            unsafe { l.SetDescriptorHeaps(&v.heaps()) };
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn unwritten_sampler_slots_clamp_unless_switched_off() {
        for clamp in [true, false] {
            for slot in [0, SAMPLERS - 1, SAMPLERS, SAMPLER_SLOTS - 1] {
                let desc = as_desc::<D3D12_SAMPLER_DESC, 13>(&fallback_sampler_words(slot, clamp));
                let expected = if clamp && slot >= SAMPLERS { D3D12_TEXTURE_ADDRESS_MODE_CLAMP } else { D3D12_TEXTURE_ADDRESS_MODE_WRAP };
                assert_eq!([desc.AddressU, desc.AddressV, desc.AddressW], [expected; 3], "slot {slot} clamp {clamp}");
                assert_eq!((desc.Filter, desc.MaxAnisotropy, desc.MaxLOD), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, f32::MAX));
            }
        }
    }
}

/// `XIAOHU_NATIVE_PC_VIEWS_V2=1` (off by default): per-list 4-way 1-cache-line buffer SRV cache
/// (64 buckets x 4 ways = 4 KiB per recorder) with shift-aware range-length hashing.
pub(super) fn views_v2() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_VIEWS_V2"))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ReadKey {
    address: u64,
    count: u32,
    stride: u32,
    shift: u32,
    format: u32,
}

impl ReadKey {
    #[inline]
    fn of(v: &BufferView) -> Option<Self> {
        if v.unordered || v.address >= super::space::SPAN {
            return None;
        }
        match v.form {
            Form::Raw if v.address & 15 == 0 && v.shift < 16 && v.stride <= u32::from(u16::MAX) => {
                Some(Self { address: v.address, count: v.count, stride: v.stride, shift: v.shift, format: 0 })
            }
            Form::Typed { format, texel } if texel != 12 && format != 0 && format <= u32::from(u16::MAX) => {
                Some(Self { address: v.address, count: v.count, stride: 0, shift: 0, format })
            }
            _ => None,
        }
    }

    #[inline]
    fn index(self) -> usize {
        let start = self.address | u64::from(self.shift);
        let base = (start.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58) as usize;
        base ^ (self.count.wrapping_mul(0x9e37_79b9) >> 26) as usize
    }
}

#[derive(Clone, Copy, Default)]
struct ReadSlot {
    start: u64,
    count: u32,
    slot: u32,
}

impl ReadSlot {
    #[inline]
    fn start(key: ReadKey) -> u64 {
        const TYPED: u64 = super::space::SPAN;
        const _: () = assert!(TYPED == 1 << 47);
        if key.format == 0 {
            key.address | u64::from(key.shift) | u64::from(key.stride) << 48
        } else {
            key.address | TYPED | u64::from(key.format) << 48
        }
    }
}

#[repr(align(64))]
#[derive(Clone, Copy, Default)]
struct FourReads([ReadSlot; 4]);
const _: () = assert!(size_of::<FourReads>() == 64);

/// Per-recorder 4-way cache of read-only buffer SRVs within one list.
pub(super) struct ReadCache {
    valid: u64,
    sets: Box<[FourReads; 64]>,
}

impl ReadCache {
    pub(super) fn new() -> Self {
        Self { valid: 0, sets: Box::new([FourReads::default(); 64]) }
    }

    #[inline]
    pub(super) fn begin(&mut self) {
        self.valid = 0;
    }

    #[inline]
    pub(super) fn find(&self, v: &BufferView) -> Option<u32> {
        let key = ReadKey::of(v)?;
        let index = key.index();
        if self.valid & (1u64 << index) == 0 {
            return None;
        }
        let start = ReadSlot::start(key);
        self.sets[index].0.iter().find(|p| p.start == start && p.count == key.count).map(|p| p.slot)
    }

    #[inline]
    pub(super) fn insert(&mut self, v: &BufferView, slot: u32) {
        let Some(key) = ReadKey::of(v) else { return };
        let index = key.index();
        let bit = 1u64 << index;
        let bucket = &mut self.sets[index].0;
        if self.valid & bit != 0 {
            bucket.copy_within(..3, 1);
        } else {
            bucket[1..].fill(ReadSlot::default());
            self.valid |= bit;
        }
        bucket[0] = ReadSlot { start: ReadSlot::start(key), count: key.count, slot };
    }
}

#[cfg(test)]
mod views_v2_tests {
    use super::*;

    #[test]
    fn views_v2_is_off_by_default_and_packs_four_strides_per_cache_line() {
        if std::env::var_os("XIAOHU_NATIVE_PC_VIEWS_V2").is_none() {
            assert!(!views_v2());
        }
        let mut cache = ReadCache::new();
        let views = [1u32, 4, 16, 65535].map(|stride| BufferView {
            unordered: false,
            form: Form::Raw,
            address: super::super::space::SPAN - 128,
            count: 32,
            shift: 0,
            stride,
        });
        for (i, v) in views.iter().enumerate() {
            cache.insert(v, RING + i as u32);
        }
        for (i, v) in views.iter().enumerate() {
            assert_eq!(cache.find(v), Some(RING + i as u32));
        }
        let uav = BufferView { unordered: true, ..views[0] };
        assert_eq!(cache.find(&uav), None);
        let twelve = BufferView { form: Form::Typed { format: 6, texel: 12 }, shift: 0, stride: 0, ..views[0] };
        assert_eq!(cache.find(&twelve), None);
        cache.begin();
        for v in &views {
            assert_eq!(cache.find(v), None);
        }
    }
}

#[cfg(test)]
mod race_fix_tests {
    use super::Views;

    #[test]
    fn views_race_fix_switch_is_off_by_default() {
        assert!(!Views::race_fix_for(None) && !Views::race_fix_for(Some("0")) && !Views::race_fix_for(Some("")));
        assert!(Views::race_fix_for(Some("1")) && Views::race_fix_for(Some(" 1 ")));
    }
}

#[cfg(test)]
mod ring_seen_only_tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn ring_seen_only_tracks_plain_heap_state_and_backfills_before_copy_run() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
        let v = Views::new(&gpu.device, space.clone(), textures, tables, Files::new(&gpu.device).expect("files")).expect("views");

        // Persistent and system slots (below RING) always report plain ready.
        assert!(v.has_plain(0));
        assert!(v.has_plain(NULL));
        assert!(v.has_plain(ARENA));
        assert!(v.has_plain(SYSTEM));

        let addr = 0x3000_0000u64;
        space.back(addr, 4096).expect("back");
        let data = [0x1122_3344u32, 0x5566_7788u32, 0x99aa_bbccu32, 0xddee_ff00u32];
        // SAFETY: `data` has 16 bytes.
        unsafe { space.write(addr, data.as_ptr().cast(), 16) }.expect("write");

        let mut desc = [0u32; 16];
        // Placed raw buffer SRV of 4 dwords at `addr`.
        desc[0] = 39; // R32_TYPELESS
        desc[1] = decode::BUFFER;
        desc[6] = 4;
        desc[8] = 1; // raw
        desc[10] = addr as u32;
        desc[11] = (addr >> 32) as u32;
        let mut res = [0u32; 14];
        res[0] = D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32;
        let record = records::placed(&v.shapes, false, &res, &desc, records::NOWHERE).expect("record");

        // With RING_SEEN_ONLY ON: ring slot writes only `seen`, leaving `has_plain == false`.
        crate::engine::parts::TEST_RING_SEEN_ONLY.set(Some(true));
        let slot_on = RING + 10;
        // SAFETY: live local record words.
        assert!(unsafe { v.transient(slot_on, (&raw const record) as u64) });
        assert!(!v.has_plain(slot_on), "ring slot must skip plain heap when RING_SEEN_ONLY is on");
        assert_eq!(v.va(slot_on), space.va(addr));

        // Lazy backfill populates plain heap so copy_run succeeds cleanly with zero D3D12 debug complaints.
        // SAFETY: live local record words.
        unsafe { v.ensure_plain(slot_on, (&raw const record) as u64, false) };
        assert!(v.has_plain(slot_on), "ensure_plain must mark ring slot plain-ready");

        // Compare with RING_SEEN_ONLY OFF: both heaps written immediately.
        crate::engine::parts::TEST_RING_SEEN_ONLY.set(Some(false));
        let slot_off = RING + 11;
        // SAFETY: live local record words.
        assert!(unsafe { v.transient(slot_off, (&raw const record) as u64) });
        assert!(v.has_plain(slot_off));
        assert_eq!(v.va(slot_on), v.va(slot_off));
        assert_eq!(v.word(slot_on, true) & (0xf << 28), v.word(slot_off, true) & (0xf << 28));

        // Copy both into a contiguous destination run (exercises plain->seen CopyDescriptors).
        v.copy_run(RING + 20, &[slot_on, NULL, slot_off]);
        crate::engine::parts::TEST_RING_SEEN_ONLY.set(None);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }
}

#[cfg(test)]
mod lists_once_tests {
    use super::*;
    use crate::engine::parts::TEST_LISTS_ONCE;
    use crate::render::testgpu::Gpu;

    #[test]
    fn a_slots_shift_and_stride_are_written_where_they_are_others() {
        // Nothing is known of the slot: both.
        assert_eq!(listing(UNLISTED, 0, 0, true), (true, true, 0));
        assert_eq!(listing(UNLISTED, 0, u32::MAX, true), (true, true, u64::from(u32::MAX) << 32));
        let had = listing(UNLISTED, 4, 12, true).2;
        assert_eq!(had, 4 | 12 << 32);
        // The same again: neither. Another of one: that one.
        assert_eq!(listing(had, 4, 12, true), (false, false, had));
        assert_eq!(listing(had, 8, 12, true), (true, false, 8 | 12 << 32));
        assert_eq!(listing(had, 4, 16, true), (false, true, 4 | 16 << 32));
        assert_eq!(listing(had, 0, 0, true), (true, true, 0));
        // Held off: both, whatever is there, and it is known for the next turn.
        assert_eq!(listing(had, 4, 12, false), (true, true, had));
        assert_eq!(listing(UNLISTED, 4, 12, false), (true, true, had));
    }

    #[test]
    fn the_lists_have_what_they_had_without_it() {
        let Some(gpu) = Gpu::get() else { return };
        let made = |on: bool| {
            TEST_LISTS_ONCE.set(Some(on));
            let space = Arc::new(Space::new(&gpu.device).expect("space"));
            let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
            let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
            let v = Views::new(&gpu.device, space.clone(), textures, tables, Files::new(&gpu.device).expect("the books")).expect("views");
            (v, space)
        };
        let lists = |v: &Views, slot: u32| (v.shifts.word(slot), v.strides.word(slot));
        // Without it nothing is kept of them.
        let (v, _) = made(false);
        assert!(v.listed.is_empty());
        v.says(RING + 3, 0, 0, 8, 24);
        assert_eq!(lists(&v, RING + 3), (8, 24));
        drop(v);

        let (v, space) = made(true);
        assert_eq!(v.listed.len(), SLOTS as usize);
        let base = (160u64 << 30) + 0x55_0000;
        space.hold(base, 4096).expect("held");
        let raw = |shift: u32, stride: u32| BufferView { unordered: false, form: Form::Raw, address: base, count: 64, shift, stride };
        // Every slot was given nothing when the views were made, and the lists say so.
        for slot in [0, 77, NULL, RING, RING + 3, SLOTS - 1] {
            assert_eq!(lists(&v, slot), (0, 0), "slot {slot}");
        }
        for slot in [77, RING + 3] {
            assert!(v.buffer(slot, &raw(4, 12)));
            assert_eq!((lists(&v, slot), v.shift(slot)), ((4, 12), 1), "slot {slot}");
            // What stands there is not written again: words put behind its back stay.
            v.shifts.put(slot, 0x55);
            v.strides.put(slot, 0x66);
            assert!(v.buffer(slot, &raw(4, 12)));
            assert_eq!(lists(&v, slot), (0x55, 0x66), "slot {slot}");
            // Another stride goes there, alone; then another shift.
            assert!(v.buffer(slot, &raw(4, 16)));
            assert_eq!(lists(&v, slot), (0x55, 16), "slot {slot}");
            assert!(v.buffer(slot, &raw(8, 16)));
            assert_eq!((lists(&v, slot), v.shift(slot)), ((8, 16), 2), "slot {slot}");
            // Held off, both are written whatever stands there, and it is known when that is over.
            TEST_LISTS_ONCE.set(Some(false));
            v.shifts.put(slot, 0x55);
            v.strides.put(slot, 0x66);
            assert!(v.buffer(slot, &raw(8, 16)));
            assert_eq!(lists(&v, slot), (8, 16), "slot {slot}");
            assert!(v.buffer(slot, &raw(12, 20)));
            TEST_LISTS_ONCE.set(Some(true));
            v.strides.put(slot, 0x66);
            assert!(v.buffer(slot, &raw(12, 20)));
            assert_eq!(lists(&v, slot), (12, 0x66), "slot {slot}");
            v.null(slot, 4);
            assert_eq!(lists(&v, slot), (0, 0), "slot {slot}");
        }
        // The mark of a structure for rays goes with the next view, though that has the shift the slot had before the mark.
        v.null(77, 4);
        v.list_mark(77, STRUCTURE_MARK);
        assert_eq!(lists(&v, 77), (STRUCTURE_MARK, 0));
        v.null(77, 4);
        assert_eq!(lists(&v, 77), (0, 0));
        // And so does what is left where a mark was taken away.
        v.list_mark(77, 0);
        v.strides.put(77, 0x66);
        v.null(77, 4);
        assert_eq!(lists(&v, 77), (0, 0));
        TEST_LISTS_ONCE.set(None);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }
}

#[cfg(test)]
mod kept_views_tests {
    use super::*;
    use crate::engine::parts::TEST_KEPT_VIEWS;
    use crate::render::testgpu::Gpu;

    #[test]
    fn a_draws_view_of_a_buffer_keeps_its_slot() {
        let Some(gpu) = Gpu::get() else { return };
        let made = |on: bool| {
            TEST_KEPT_VIEWS.set(Some(on));
            let space = Arc::new(Space::new(&gpu.device).expect("space"));
            let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
            let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
            let v = Views::new(&gpu.device, space.clone(), textures, tables, Files::new(&gpu.device).expect("the books")).expect("views");
            (v, space)
        };
        let all = u64::from((SLOTS - 1 - RING) / BLOCK);
        let places = u64::from(kept_views::PLACES.div_ceil(BLOCK));
        // Without it every block is the ring's, and no view has a place.
        let (v, space) = made(false);
        let base = (160u64 << 30) + 0x55_0000;
        space.hold(base, 8192).expect("held");
        let raw = |at: u64, count: u32, shift: u32, stride: u32| BufferView { unordered: false, form: Form::Raw, address: base + at, count, shift, stride };
        let one = raw(0, 64, 4, 12);
        assert!(v.kept.is_none());
        assert_eq!((v.blocks.waste, v.kept_view(&one)), ((all - WASTE, WASTE), None));
        drop((v, space));

        // With it the last blocks are the places', behind those nobody reads.
        let (v, space) = made(true);
        space.hold(base, 8192).expect("held");
        assert_eq!(v.blocks.waste, (all - places - WASTE, WASTE));
        let first = Views::ring_slot(all - places, 0);
        let slot = v.kept_view(&one).expect("a place");
        assert!((first..first + kept_views::PLACES).contains(&slot) && first + kept_views::PLACES <= SLOTS, "slot {slot}");
        // It is written as a slot of the ring is, into both heaps.
        assert!(v.has_plain(slot) && v.same_buffer(slot, &one));
        assert_eq!((v.va(slot), v.shift(slot), v.is_short(slot)), (space.va(base) + 4, 1, false));
        assert_eq!((v.shifts.word(slot), v.strides.word(slot)), (4, 12));
        // The same view again has the same slot, and nothing is written: a word put behind its back stays.
        let written = v.counts.buffers.load(Relaxed);
        v.strides.put(slot, 0x66);
        assert_eq!(v.kept_view(&one), Some(slot));
        assert_eq!((v.strides.word(slot), v.counts.buffers.load(Relaxed)), (0x66, written));
        v.strides.put(slot, 12);
        // Whatever differs makes another view, in another slot, and that one is found again as well.
        let others = [
            raw(0, 64, 4, 16),
            raw(0, 64, 8, 12),
            raw(0, 32, 4, 12),
            raw(256, 64, 4, 12),
            BufferView { unordered: true, ..one },
            BufferView { form: Form::Typed { format: 42, texel: 4 }, shift: 0, ..one },
        ];
        let mut slots = vec![slot];
        for other in &others {
            let its = v.kept_view(other).expect("a place");
            assert!(!slots.contains(&its) && v.same_buffer(its, other), "{other:?}");
            assert_eq!(v.kept_view(other), Some(its), "{other:?}");
            assert_eq!((v.shifts.word(its), v.strides.word(its)), (other.shift, other.stride), "{other:?}");
            slots.push(its);
        }
        // No place for texels of twelve bytes, nor for memory nobody has told the space of: those go the ring's way.
        assert_eq!(v.kept_view(&BufferView { form: Form::Typed { format: 6, texel: 12 }, count: 2, shift: 0, ..one }), None);
        assert_eq!(v.kept_view(&BufferView { address: (170u64 << 30) + 0x10_0000, ..one }), None);
        // Held off there is none; let go again, the view is where it was. And it stays there over the frames in which it is asked for.
        TEST_KEPT_VIEWS.set(Some(false));
        assert_eq!(v.kept_view(&one), None);
        TEST_KEPT_VIEWS.set(Some(true));
        for _ in 0..3 * FRAMES {
            assert_eq!(v.kept_view(&one), Some(slot));
            v.frame();
        }
        assert_eq!(v.counts.buffers.load(Relaxed), written + others.len() as u64);
        let line = v.line();
        assert!(line.contains("views of draws kept from frame to frame:") && line.contains("7 made, 0 without a place, 0 that could not be shown"), "{line}");
        TEST_KEPT_VIEWS.set(None);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }
}

#[cfg(test)]
mod kept_runs_tests {
    use super::*;
    use crate::engine::parts::{TEST_KEPT_RUNS, TEST_KEPT_VIEWS};
    use crate::render::testgpu::Gpu;

    #[test]
    fn persistent_multi_view_runs_stay_cached_across_frames_and_invalidate_on_write() {
        let Some(gpu) = Gpu::get() else { return };
        TEST_KEPT_VIEWS.set(Some(false));
        let made = |on: bool| {
            TEST_KEPT_RUNS.set(Some(on));
            let space = Arc::new(Space::new(&gpu.device).expect("space"));
            let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
            let tables = Arc::new(Mapped::new(&gpu.device, WORDS + 65536).expect("tables"));
            let v = Views::new(&gpu.device, space.clone(), textures, tables, Files::new(&gpu.device).expect("the books")).expect("views");
            (v, space)
        };
        let all = u64::from((SLOTS - 1 - RING) / BLOCK);
        let run_blocks = u64::from(kept_runs::SLOTS.div_ceil(BLOCK));

        // Off: no kept_runs region, no rev array, always returns None.
        let (v, _space) = made(false);
        assert!(v.kept_runs.is_none() && v.rev.is_empty());
        assert_eq!(v.blocks.waste, (all - WASTE, WASTE));
        assert_eq!(v.kept_run(&[10, 25, NULL]), None);
        drop(v);

        // On: reserves 256 blocks at the top of the ring and caches persistent runs across frames.
        let (v, space) = made(true);
        assert_eq!(v.blocks.waste, (all - run_blocks - WASTE, WASTE));
        let first_kept = Views::ring_slot(all - run_blocks, 0);
        let base = (160u64 << 30) + 0x77_0000;
        space.hold(base, 8192).expect("held");
        let buf = |off| BufferView { unordered: false, form: Form::Raw, address: base + off, count: 16, shift: 0, stride: 4 };
        assert!(v.buffer(10, &buf(0)));
        assert!(v.buffer(25, &buf(256)));
        let run = [10u32, 25, NULL];

        let (slot, hit) = v.kept_run(&run).expect("first copy");
        assert!(!hit && (first_kept..first_kept + kept_runs::SLOTS).contains(&slot));
        // Repeated across frames: hits the same slot without re-copying.
        for _ in 0..3 * FRAMES {
            assert_eq!(v.kept_run(&run), Some((slot, true)));
            v.frame();
        }
        // Rewriting a persistent slot bumps its revision and forces a fresh copy.
        let rev_before = v.rev[10].load(Relaxed);
        assert!(v.buffer(10, &buf(512)));
        assert_eq!(v.rev[10].load(Relaxed), rev_before + 2);
        let (slot2, hit2) = v.kept_run(&run).expect("re-copied after write");
        assert!(!hit2 && slot2 != slot && (first_kept..first_kept + kept_runs::SLOTS).contains(&slot2));
        assert_eq!(v.kept_run(&run), Some((slot2, true)));

        // Runs containing a ring slot bypass the cache.
        assert_eq!(v.kept_run(&[10, RING]), None);

        // Live toggle off returns None; toggling back on finds the cached run intact.
        TEST_KEPT_RUNS.set(Some(false));
        assert_eq!(v.kept_run(&run), None);
        TEST_KEPT_RUNS.set(Some(true));
        assert_eq!(v.kept_run(&run), Some((slot2, true)));

        let line = v.line();
        assert!(line.contains("runs of views kept from frame to frame:") && line.contains("2 made, 0 without a place"), "{line}");
        TEST_KEPT_RUNS.set(None);
        TEST_KEPT_VIEWS.set(None);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }
}

#[cfg(test)]
mod lazy_copies_tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn lazy_copies_is_off_by_default_and_defers_allocation_until_needed() {
        if std::env::var_os("XIAOHU_NATIVE_LAZY_COPIES").is_none() {
            assert!(!lazy_copies());
        }
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new(&gpu.device).expect("space"));
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(Mapped::new(&gpu.device, WORDS).expect("tables"));
        let files = Files::new(&gpu.device).expect("files");
        let before = space.bytes_on_card();

        let prev = super::tests::LAZY_COPIES_ON.replace(true);
        let views = Views::new(&gpu.device, space.clone(), textures, tables, files).expect("views");
        let after = space.bytes_on_card();
        let line = views.line();
        super::tests::LAZY_COPIES_ON.set(prev);

        assert_eq!(after, before, "lazy copies must not allocate Space::near upfront");
        assert_eq!(views.copies_at.1.load(Acquire), 0);
        assert!(line.contains("lazy constant copies:") && line.contains("MiB saved (unallocated"), "{line}");
    }
}

/// Slots of `short_of` scanned per frame when `XIAOHU_NATIVE_VIEWS_NAMED_PORTIONS=1` (128 KiB/frame; `TITLE` finishes in 19 frames < `SOON = 32`).
const NAMED_PORTION: usize = 32_768;

/// `XIAOHU_NATIVE_VIEWS_NAMED_PORTIONS=1` (off by default): scans `short_of` in portions of [`NAMED_PORTION`]
/// slots per frame during [`Views::seconds_go`] instead of walking all 606,782 slots (2.43 MiB) in one frame.
fn named_portions() -> bool {
    #[cfg(test)]
    if let Some(on) = named_portions_tests::OVERRIDE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_VIEWS_NAMED_PORTIONS");
        if on {
            tracing::info!("PC renderer: view short-address scan runs in portions of {NAMED_PORTION} slots a frame (XIAOHU_NATIVE_VIEWS_NAMED_PORTIONS=1)");
        }
        on
    })
}

/// Whole-table scan of `short_of`, counting short-addressed slots and marking their second-address granules.
fn named_in(short_of: &[AtomicU32], second_at: impl Fn(u64) -> Option<usize>) -> (usize, Vec<bool>) {
    let (mut slots, mut granules) = (0, vec![false; 1 << 15]);
    for word in short_of {
        let word = word.load(Relaxed);
        if word & BYTES != 0 {
            slots += 1;
            if let Some(there) = second_at(u64::from(word & !BYTES) * 16).and_then(|n| granules.get_mut(n)) {
                *there = true;
            }
        }
    }
    (slots, granules)
}

/// Incremental portioned scanner over `short_of` for [`Views::seconds_go`].
struct NamedSweep {
    cursor: usize,
    slots: usize,
    granules: Vec<bool>,
    /// Last completed `(frame, slots, active_granules)` for [`Views::line`].
    last: Option<(u64, usize, usize)>,
}

impl NamedSweep {
    fn new() -> Self {
        Self { cursor: usize::MAX, slots: 0, granules: Vec::new(), last: None }
    }

    fn active(&self, len: usize) -> bool {
        self.cursor < len
    }

    fn begin(&mut self) {
        self.cursor = 0;
        self.slots = 0;
        if self.granules.len() == 1 << 15 {
            self.granules.fill(false);
        } else {
            self.granules = vec![false; 1 << 15];
        }
    }

    fn reset(&mut self) {
        self.cursor = usize::MAX;
        self.slots = 0;
    }

    fn recent(&self, now: u64) -> Option<(usize, usize)> {
        self.last.filter(|&(frame, ..)| now.saturating_sub(frame) <= 300).map(|(_, slots, active)| (slots, active))
    }

    fn step(&mut self, short_of: &[AtomicU32], portion: usize, now: u64, second_at: impl Fn(u64) -> Option<usize>) -> Option<(usize, Vec<bool>)> {
        let portion = portion.max(1);
        let end = self.cursor.saturating_add(portion).min(short_of.len());
        for word in &short_of[self.cursor..end] {
            let word = word.load(Relaxed);
            if word & BYTES != 0 {
                self.slots += 1;
                if let Some(there) = second_at(u64::from(word & !BYTES) * 16).and_then(|n| self.granules.get_mut(n)) {
                    *there = true;
                }
            }
        }
        self.cursor = end;
        if end >= short_of.len() {
            let slots = self.slots;
            let active = self.granules.iter().filter(|&&there| there).count();
            self.last = Some((now, slots, active));
            self.cursor = usize::MAX;
            let done = std::mem::replace(&mut self.granules, vec![false; 1 << 15]);
            return Some((slots, done));
        }
        None
    }
}

#[cfg(test)]
mod named_portions_tests {
    use super::*;

    thread_local! {
        pub(super) static OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn named_sweep_in_portions_matches_whole_scan_on_thousands_of_slots() {
        if std::env::var_os("XIAOHU_NATIVE_VIEWS_NAMED_PORTIONS").is_none() {
            assert!(!named_portions());
        }
        const SECOND_FROM: u64 = 0x4000_0000;
        const SHORT_END: u64 = 0x7fff_0000;
        let second_at = |addr: u64| (SECOND_FROM..SHORT_END).contains(&addr).then(|| ((addr - SECOND_FROM) / 65536) as usize);

        let mut seed: u64 = 0x71e5_0001_9876_5432;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut short_of: Vec<AtomicU32> = (0..4_500usize)
            .map(|i| {
                let r = next();
                let word = match i % 5 {
                    0 => 0,
                    1 => (r as u32) & !BYTES, // non-short slot
                    2 => short_word(0x1000_0000 + ((r >> 8) % 0x1000) * 16), // below second_from
                    3 => short_word(SECOND_FROM + ((r >> 8) % 16_000) * 65536 + ((r >> 24) % 4096) * 16),
                    _ => short_word(SECOND_FROM + ((r >> 8) % 512) * 65536), // duplicates
                };
                AtomicU32::new(word)
            })
            .collect();
        // Boundary granules: first, last valid, and out-of-range.
        short_of.push(AtomicU32::new(short_word(SECOND_FROM)));
        short_of.push(AtomicU32::new(short_word(SHORT_END - 16)));
        short_of.push(AtomicU32::new(short_word(SHORT_END)));

        let (old_slots, old_granules) = named_in(&short_of, second_at);
        assert!(old_slots > 1_000 && old_granules.contains(&true) && old_granules.contains(&false));

        let mut sweep = NamedSweep::new();
        for portion in [1, 137, 512, NAMED_PORTION] {
            sweep.begin();
            let mut steps = 0usize;
            let result = loop {
                assert!(sweep.active(short_of.len()));
                steps += 1;
                if let Some(done) = sweep.step(&short_of, portion, 100, second_at) {
                    break done;
                }
            };
            assert!(!sweep.active(short_of.len()));
            assert_eq!(steps, short_of.len().div_ceil(portion));
            assert_eq!(result.0, old_slots);
            assert_eq!(result.1, old_granules);
            assert_eq!(sweep.recent(100), Some((old_slots, old_granules.iter().filter(|&&b| b).count())));
        }

        // Mid-sweep reset and a second pass after mutating slots clears stale bits cleanly.
        sweep.begin();
        assert!(sweep.step(&short_of, 137, 200, second_at).is_none());
        sweep.reset();
        assert!(!sweep.active(short_of.len()));
        for slot in short_of.iter().take(1_000) {
            slot.store(0, Relaxed);
        }
        short_of[0].store(short_word(SECOND_FROM + 12_345 * 65536), Relaxed);
        let (old_slots2, old_granules2) = named_in(&short_of, second_at);
        sweep.begin();
        let res2 = loop {
            if let Some(done) = sweep.step(&short_of, 250, 250, second_at) {
                break done;
            }
        };
        assert_eq!((res2.0, res2.1), (old_slots2, old_granules2));
        assert_eq!(sweep.recent(600), None, "stale cache expires after 300 frames");
    }
}
