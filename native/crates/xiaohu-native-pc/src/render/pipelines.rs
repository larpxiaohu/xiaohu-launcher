//! The engine's pipelines as pipelines of the card.
//!
//! [`Pipelines::get`] answers at once: what to set for a draw (the plan, the root signature) follows from the programs' binding data and
//! takes microseconds. The driver's own compile takes milliseconds to seconds, so the pipeline state comes later, from a thread of ours;
//! the recorder asks [`Made::state`] and leaves the draw out, or waits, while there is none. What a draw wants is made before what is only
//! made ahead ([`Pipelines::prepare`]), also when it was asked for ahead first.
//!
//! The driver has a third of a megabyte and more for each state, so not all that was ever drawn with can stay: when there are too many
//! ([`KEPT`]), those nobody wanted for longest go ([`Pipelines::turn`]). The [`Made`] stays, and its state is made again when a draw wants it.
//!
//! The same description gives the same [`Made`], and pipelines with equal root signatures or plans share one object of each: a recorder
//! that compares pointers knows what it need not set again.
//!
//! What differs from the engine's description, and why:
//!
//! * A **quad** pipeline draws a part of each four pixels, which the engine says with a sample mask where one sample is a pixel. Here every
//!   sample is a pixel's only one, so the mask is all ones and the pixel program leaves the pixels out itself: the pack's form for that,
//!   or [`QUAD_MASK_SHADER`] where the pipeline has no pixel program.
//! * A **rectangle** list is three corners a rectangle, which D3D12 has no topology for ([`Rectangles`]).
//! * **Joined pairs** of a mesh and a pixel program ([`super::joined`]), and formats the card does not have ([`super::formats`]).
//! * **Blending into whole numbers** ([`blend`]).
//!
//! What the driver's compiler made of a pipeline is kept on disk ([`super::compiled`]) and given back to it the next time.
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use xiaohu_native_core::Awake;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL};
use windows::core::{Interface, PCSTR};
use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;

use super::bindings::Bindings;
use super::broken::Broken;
use super::card::{self, Radeon};
use super::compiled::{self, Compiled, NAMELESS, Name};
use super::desc::{Graphics, Input, Pipeline, Stage, TOPOLOGY_QUADS, TOPOLOGY_RECTANGLES};
use super::finished::Finished;
use super::formats::{Formats, plain};
use super::pack::{Code, Pack, Program};
use super::plan::{Plan, Source};
use super::slow::{self, On};
use super::{joined, meshtrim, nvidia, rectangles, rootsig, sampler_places, values};

#[path = "parked.rs"]
mod parked;

/// shaders/quad_mask.hlsl, as its header says how.
pub const QUAD_MASK_SHADER: &[u8] = include_bytes!("../../shaders/quad_mask.dxil");

/// What [`QUAD_MASK_SHADER`] reads: the mask and a nought.
static QUAD_MASK_BINDINGS: LazyLock<Bindings> = LazyLock::new(|| Bindings {
    stage: Stage::Pixel,
    words: vec![(0, Source::QuadMask), (1, Source::Zero)],
    static_samplers: Vec::new(),
    root_cbvs: Vec::new(),
    root_srvs: Vec::new(),
    root_uavs: Vec::new(),
    system: false,
    heap_views: false,
    cbvs: Vec::new(),
    raw_srvs: Vec::new(),
    structures: Vec::new(),
    srvs: Vec::new(),
    bundle: 0,
    uavs: Vec::new(),
    samplers: Vec::new(),
    halves: Vec::new(),
    slot_entries: Vec::new(),
});

/// How a pipeline draws a list of rectangles (three corners each, the fourth follows from them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rectangles {
    /// It draws none.
    No,
    /// A geometry stage makes two triangles of each: draw the engine's vertices as a triangle list.
    GeometryStage,
    /// The vertex program works out six corners from the vertex number: draw twice the engine's vertices as a triangle list. No program of
    /// the pack does so today: it has the engine's own form of all of them, the five known as written over to expand included.
    Itself,
}

/// A pipeline: what to set for it, and its state as soon as that is made.
pub struct Made {
    /// What to set. Equal ones of one root signature are one object.
    pub plan: Arc<Plan>,
    /// None only where [`Self::failed`] says why. Equal ones are one object. Every one opens both descriptor heaps to the programs, so a
    /// list has to have both set (`SetDescriptorHeaps`) before it sets a signature.
    pub signature: Option<ID3D12RootSignature>,
    pub rectangles: Rectangles,
    /// The state, in a box of its own. Null: there is none (yet, or any more).
    state: AtomicPtr<State>,
    /// Why there is none and never will be.
    failed: OnceLock<String>,
    /// See [`Self::instead`].
    instead: OnceLock<Arc<Made>>,
    /// For [`Self::wait`]: whether there is the one or the other. Whoever takes the state away holds this meanwhile.
    done: Mutex<bool>,
    told: Condvar,
    /// How urgently it was asked for: [`NOT_ASKED`], [`AHEAD`], [`BESIDE`], [`LEFT_OUT`] or [`NOW`]; [`BEGUN`] from the time on that a thread makes it.
    asked: AtomicU8,
    /// What its state is made of. None: there will be none.
    recipe: Option<Recipe>,
    /// By what its description says ([`super::ahead::name_of`]).
    name: Name,
    /// The last turn ([`Pipelines::turn`]) in which a draw wanted it. 0: none did.
    last: AtomicU32,
    /// While no draw wanted it, it goes behind the others of those ([`Pipelines::goes_late`]).
    late: AtomicBool,
    /// Since when a thread makes it, by [`clock`]. 0: none does.
    since: AtomicU64,
    /// Whether it lies on disk ([`Pipelines::is_kept`]): 0 nobody has looked, 1 it does, 2 it does not.
    kept: AtomicU8,
    /// Whether a draw or dispatch using this pipeline can never be deferred ([`super::defer::must_stand`]): compute, no depth test, or UAV-writing.
    must_stand: bool,
    /// Win32 thread ID currently making this pipeline (0 when idle), so a foreground `NOW` request can raise a `BELOW_NORMAL` worker's priority.
    worker: AtomicU32,
    /// Set when a foreground `NOW` request raised this worker's priority to `NORMAL` while it ran an `Ahead` turn.
    boosted: AtomicBool,
}

/// A pipeline state, and whether some list had it set before ([`Made::set`]).
struct State {
    state: ID3D12PipelineState,
    used: OnceLock<()>,
    born: Instant,
    /// Made ahead of time (no draw waited for it when it was compiled).
    ahead: bool,
    /// Made speculatively beside a draw or by place (`BESIDE` urgency, not demanded directly by a draw).
    beside: bool,
    /// How often lists had it set, while somebody wants to know ([`slow::begins`]).
    sets: AtomicU32,
}

const NOT_ASKED: u8 = 0;
const AHEAD: u8 = 1;
const BESIDE: u8 = 2;
/// Draws go without it until it is there ([`super::defer`]).
const LEFT_OUT: u8 = 3;
const NOW: u8 = 4;
const BEGUN: u8 = 5;
/// What the driver is at for longer than this no draw waits for any more: every frame would, for as long as draws wait.
const STUCK: Duration = Duration::from_secs(30);
/// What the driver refuses after more than this is not tried again. (It takes a few seconds at most; one that took minutes took all of the PC's memory.)
const TOO_LONG: Duration = Duration::from_secs(60);

fn too_long() -> Duration {
    #[cfg(test)]
    if tests::AT_ONCE.get() {
        return Duration::ZERO;
    }
    TOO_LONG
}

/// Milliseconds, and never few.
fn clock() -> u64 {
    // (While the PC sleeps nothing gets on, and nothing is stuck for that.)
    static BEGAN: OnceLock<Awake> = OnceLock::new();
    BEGAN.get_or_init(Awake::now).elapsed().as_millis() as u64 + 3_600_000
}

/// So many states stay at the most, but for those wanted lately. (In the game the driver has 0.3 MB for each. A long trip through all of the map's
/// kinds of places draws with some 4,500, one place with 1,500.)
pub(crate) const KEPT: usize = 4096;
/// Live state cap under `pipelines_room` on PCs with `>= 20 GiB` RAM (`>= 10 GiB` free) where NVIDIA's default 512 MiB shader heap (`512..1024`)
/// otherwise clamps residency to [`KEPT`] (`4,096`): `5,632` stays 513 below the 6,145 mark observed on 512 MiB while adding 1,536 live slots.
pub(crate) const KEPT_ROOM: usize = KEPT + KEPT / 4 + KEPT / 8;
/// Extra startup preloads over `KEPT - MIRROR_RESERVE` when `pipelines_room` raises a 512 MiB cap, keeping extra startup under ~1 s while leaving
/// 1,024 free slots below [`KEPT_ROOM`] after mirrors load.
pub(crate) const ROOM_START_EXTRA: usize = 512;
/// Post-miss cooldown during play under `pipelines_room`: background `Ahead`/`Beside` workers pause for this long after any foreground `NOW` miss
/// so clustered misses in a new street never collide with speculative `BESIDE` threads on Windows' `D3DSCache` lock.
const ROOM_COOLDOWN: Duration = Duration::from_millis(1500);
/// Whether `pipelines_room` (`XIAOHU_NATIVE_PC_PIPELINES_ROOM=1`, off by default) is active right now.
#[inline]
pub(super) fn pipelines_room() -> bool {
    crate::engine::parts::PIPELINES_ROOM.on()
}
/// No state is taken away, however many there are ([`all_stay`]).
static ALL_STAY: AtomicBool = AtomicBool::new(false);

/// Whether states nobody wants any more stay. Counts at once; one that went is made again when it is wanted.
pub(crate) fn all_stay(on: bool) {
    ALL_STAY.store(on, Ordering::Relaxed);
}

/// Whoever waits for a pipeline this long sees it.
const LONG: Duration = Duration::from_millis(20);
/// How many of those are told of.
const TOLD: u64 = 64;

/// How many states stay on a PC with so many bytes of memory, of which so many were free as the game started. What is there already nobody waits for: made during play one takes 2 ms, but now and then
/// 90, when Windows is putting its file of them in order ([`super::finished`]).
///
/// (A PC with 16 GB, 12 of them free, at the same time into the game: 5,088 made and 19.3 s waited for them with [`KEPT`], 6,252 and 1.6 s with twice as
/// many, of which the start makes three quarters. 361 long frames became 121. This program took about 2 GB more.)
///
/// `room`: the MiB NVIDIA's driver has for this program's programs, if it said so. With its usual 512 it has been seen to end games that have many; one run
/// got through with 6,145. So there no more stay than on a PC with little memory, which is still what a long trip draws with.
pub(crate) fn kept_with(memory: u64, free: u64, room: Option<u32>) -> usize {
    match memory >> 30 {
        _ if room.is_some_and(|mib| mib < 1024) => KEPT,
        14..20 if free >> 30 >= 10 => 2 * KEPT,
        0..20 => KEPT,
        20..44 => 2 * KEPT,
        _ => 4 * KEPT,
    }
}

/// As [`kept_with`], raising NVIDIA's 512 MiB default shader-heap cap from [`KEPT`] to [`KEPT_ROOM`] (`5,632`) when `extra_room` (`pipelines_room`)
/// is on and the PC has `>= 20 GiB` RAM with `>= 10 GiB` free.
pub(crate) fn kept_with_room(memory: u64, free: u64, room: Option<u32>, extra_room: bool) -> usize {
    if extra_room && memory >> 30 >= 20 && free >> 30 >= 10 && room.is_some_and(|mib| (512..1024).contains(&mib)) {
        return KEPT_ROOM;
    }
    kept_with(memory, free, room)
}

/// Remaining post-miss cooldown for background `Ahead`/`Beside` workers when `pipelines_room` is active in play.
fn room_cooldown_left(last_stood_ms: u64, now_ms: u64, cooldown: Duration) -> Option<Duration> {
    if last_stood_ms == 0 {
        return None;
    }
    let elapsed = now_ms.saturating_sub(last_stood_ms);
    let limit = cooldown.as_millis() as u64;
    (elapsed < limit).then(|| Duration::from_millis(limit - elapsed))
}

/// As many as stay on this one.
pub(crate) fn kept_here() -> usize {
    let nvidias = super::figures::card_ids().is_some_and(|(maker, ..)| maker == super::driver_profile::NVIDIA);
    let room = crate::rows::shader_heap();
    // (What Windows can still promise counts as well: a small page file makes less of what is free.)
    // (An NVIDIA driver that did not say what it has: then a PC with 16 GB keeps as few as before, whatever is free.)
    let counts = !nvidias || room.is_some();
    crate::system::ram::now().map_or(KEPT, |ram| kept_with_room(ram.all, if counts { ram.free.min(ram.promise) } else { 0 }, room, pipelines_room()))
}

/// Whether it has 32 GB or more, and 10 of them free now. (One with 16 GB may keep as many as that, but has not the room to make nearly all of them at once.)
pub(crate) fn much_memory() -> bool {
    crate::system::ram::now().is_some_and(|ram| ram.all >> 30 >= 20 && ram.free.min(ram.promise) >> 30 >= 10)
}

/// `XIAOHU_NATIVE_PC_STATES_BY_ROOM=1` (off by default): on a PC with 14 to 20 GB where more than [`KEPT`] states stay, the cap drops to [`KEPT`]
/// while less than 2 GiB of memory are free, and rises back once more than 4 GiB have been free for 60 s.
fn states_by_room() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_STATES_BY_ROOM"))
}

const SHRINK_FREE: u64 = 2 << 30;
const GROW_FREE: u64 = 4 << 30;
const GROW_HOLD: Duration = Duration::from_secs(60);
const ROOM_ASK: Duration = Duration::from_secs(1);

/// Dynamic state cap for `XIAOHU_NATIVE_PC_STATES_BY_ROOM=1` on 14..20 GB PCs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StatesByRoom {
    base: usize,
    shrunk: bool,
    roomy_since: Option<Instant>,
    asked: Option<Instant>,
}

impl StatesByRoom {
    fn new(base: usize) -> Self {
        Self { base, shrunk: false, roomy_since: None, asked: None }
    }

    /// Whether `now` is at least [`ROOM_ASK`] after the last memory query.
    fn may_ask(&self, now: Instant) -> bool {
        self.asked.is_none_or(|last| now.saturating_duration_since(last) >= ROOM_ASK)
    }

    /// Pure step: given total and free PC memory at `now`, returns the active cap and `Some(new_most)` when it changed.
    /// Only PCs in `14..20` GiB with `base > KEPT` change; all others stay at `base`.
    fn step(&mut self, memory: u64, free: u64, now: Instant) -> (usize, Option<usize>) {
        self.asked = Some(now);
        if !(14..20).contains(&(memory >> 30)) || self.base <= KEPT {
            return (self.base, None);
        }
        if !self.shrunk {
            if free < SHRINK_FREE {
                self.shrunk = true;
                self.roomy_since = None;
                return (KEPT, Some(KEPT));
            }
            return (self.base, None);
        }
        if free > GROW_FREE {
            let since = *self.roomy_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= GROW_HOLD {
                self.shrunk = false;
                self.roomy_since = None;
                return (self.base, Some(self.base));
            }
        } else {
            self.roomy_since = None;
        }
        (KEPT, None)
    }
}
/// So many turns a state stays at least after a draw wanted it.
pub(crate) const STAYS: u32 = 60;

/// Whether `calm_pipelines` (`XIAOHU_NATIVE_PC_CALM_PIPELINES=1`, off by default) is active right now.
#[inline]
pub(super) fn calm_pipelines() -> bool {
    crate::engine::parts::CALM_PIPELINES.on()
}

/// So long one made on demand that no draw has wanted yet counts as new: it may have been made because a thing that is about to be drawn came.
const FRESH: Duration = Duration::from_secs(60);
/// With `calm_pipelines`: speculative `BESIDE` prefetches stay fresh only this long before yielding eviction slots back to startup preloads.
const BESIDE_FRESH: Duration = Duration::from_secs(15);

/// Preloaded states (`ahead`) never count as new: they are ranked by their place in the preload list alone.
/// With `calm`, speculative `BESIDE` prefetches only stay fresh for [`BESIDE_FRESH`] (15 s) instead of [`FRESH`] (60 s).
fn is_fresh_for(ahead: bool, beside: bool, age: Duration, calm: bool) -> bool {
    if ahead {
        return false;
    }
    let limit = if calm && beside { BESIDE_FRESH } else { FRESH };
    age < limit
}

#[cfg(test)]
fn is_fresh(ahead: bool, age: Duration) -> bool {
    is_fresh_for(ahead, false, age, false)
}

/// Removes `went` (distinct valid indices) from `items`. When `preserve_order` is true (`calm_pipelines`), compacts in place
/// so preload indices in `there` stay monotonic for [`goes`]; otherwise matches stock `swap_remove` from highest index down.
fn remove_indices<T>(items: &mut Vec<T>, went: &mut [usize], preserve_order: bool) {
    if went.is_empty() {
        return;
    }
    if !preserve_order {
        went.sort_unstable();
        went.iter().rev().for_each(|&i| drop(items.swap_remove(i)));
        return;
    }
    let mut dropped = vec![false; items.len()];
    for &i in went.iter() {
        dropped[i] = true;
    }
    let mut i = 0;
    items.retain(|_| {
        let keep = !dropped[i];
        i += 1;
        keep
    });
}

/// By what the states nobody wants go, the first first: when a draw last wanted it, whether it is new, and its place among all. Those no draw ever wanted go
/// first, and of them the one made last: they were made ahead in the order in which this PC is likely to want them ([`super::ahead`]). New ones go behind
/// the rest of those. (That the likeliest went first before is NOTICE#28's find.)
fn goes((last, fresh, place): (u32, bool, usize)) -> (u32, bool, usize) {
    if last == 0 { (0, fresh, usize::MAX - place) } else { (last, false, place) }
}

/// Eviction rank with optional protection for non-deferrable pipelines (`must_stand`): when protected, every idle deferrable pipeline is evicted before any
/// idle compute, no-depth, or UAV-writing pipeline.
fn goes_with(protect: bool, last: u32, fresh: bool, place: usize) -> (bool, u32, bool, usize) {
    let (last, fresh, place) = goes((last, fresh, place));
    (protect, last, fresh, place)
}

/// Eviction rank for [`Pipelines::turn`]:
/// - With `defer_mode` on, non-deferrable (`must_stand`) pipelines stay ahead of deferrable ones (matching [`goes_with`]).
/// - With `calm` on and `defer_mode` off, never-used (`last == 0`) pipelines always evict before drawn (`last > 0`) pipelines
///   so unused startup `must_stand` preloads never evict recently drawn graphics pipelines; within `last == 0`, `must_stand`
///   stays protected behind unused guesses/graphics.
fn goes_calm(defer_mode: bool, calm: bool, must_stand: bool, last: u32, fresh: bool, place: usize) -> (bool, bool, u32, bool, usize) {
    if defer_mode {
        let (p, l, f, pl) = goes_with(must_stand, last, fresh, place);
        return (p, false, l, f, pl);
    }
    if !calm {
        let (l, f, pl) = goes((last, fresh, place));
        return (false, false, l, f, pl);
    }
    if last == 0 {
        (false, must_stand, 0, fresh, usize::MAX - place)
    } else {
        (true, false, last, must_stand, place)
    }
}

/// Whether a worker thread may pick up a background `Turn::Ahead` pipeline right now.
///
/// With `defer_mode` (`XIAOHU_NATIVE_PC_RENDER_DEFER=1`, or the part `beside_yields` while it is not held off), background `Ahead`/`Beside` work yields completely while any foreground `Now` or `LeftOut`
/// pipeline is queued or in-flight (so it never contends on Windows' `D3DSCache` lock or the driver's PSO mutex), and during active play (`in_play`)
/// at most one background worker runs at a time instead of `threads - 2`.
fn can_take_ahead(defer_mode: bool, in_play: bool, at_now: usize, at_left_out: usize, at_ahead: usize, most_ahead: usize, has_left_out: bool) -> bool {
    if !defer_mode {
        return at_ahead < most_ahead;
    }
    if at_now > 0 || at_left_out > 0 || has_left_out {
        return false;
    }
    let cap = if in_play { most_ahead.min(1) } else { most_ahead };
    at_ahead < cap
}

/// Raises worker thread `tid` to `THREAD_PRIORITY_NORMAL` (and clears any slow-core CPU-set wish under hybrid placement) so a foreground draw waiting on an in-flight
/// `BELOW_NORMAL` background build does not suffer priority or speed inversion. Returns whether Windows accepted the priority change.
fn boost_thread_priority(tid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenThread, SetThreadPriority as WinSetThreadPriority, THREAD_PRIORITY_NORMAL as WIN_NORMAL, THREAD_SET_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
    };
    if tid == 0 {
        return false;
    }
    // SAFETY: opens the worker thread solely to raise its priority (and clear its CPU-set wish), then closes the handle immediately.
    unsafe {
        let handle = OpenThread(THREAD_SET_INFORMATION | THREAD_SET_LIMITED_INFORMATION, 0, tid);
        if handle.is_null() {
            return false;
        }
        let ok = WinSetThreadPriority(handle, WIN_NORMAL) != 0;
        if crate::system::cores::hybrid_on() {
            crate::system::cores::set_thread_preference(handle, &[]);
        }
        CloseHandle(handle);
        ok
    }
}

/// Clears `Made::worker` when `make_one` returns or unwinds.
struct ActiveWorker<'a>(&'a AtomicU32);

impl<'a> ActiveWorker<'a> {
    fn enter(slot: &'a AtomicU32) -> Self {
        // SAFETY: plain query for the calling thread's ID.
        let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        slot.store(tid, Ordering::Release);
        Self(slot)
    }
}

impl Drop for ActiveWorker<'_> {
    fn drop(&mut self) {
        self.0.store(0, Ordering::Release);
    }
}

/// What was made ahead goes a few at a time when there are too many, and what mirrors are drawn with goes behind the rest of what no draw wanted yet
/// (`XIAOHU_NATIVE_PC_RENDER_AHEAD_STAYS=1`; off by itself, but for a start that fills all the room: [`super::programs::complete_at_start`]).
///
/// The first mirror's are made last, so they went first, nearly all at once: on a player's PC 264 had been made for mirrors, 256 went six minutes into the
/// game, and five minutes later the first mirror was in a frame of 166 ms that waited for 30 pipelines.
pub(super) fn ahead_stays() -> bool {
    const NAME: &str = "XIAOHU_NATIVE_PC_RENDER_AHEAD_STAYS";
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = if std::env::var_os(NAME).is_some() { xiaohu_native_core::switch::on(NAME) } else { super::programs::complete_at_start() };
        if on {
            tracing::info!("PC renderer: pipelines made ahead go a few at a time, and those of mirrors last ({NAME}=1)");
        }
        on
    })
}

/// How many states go when there are `count` of them and `most` may stay. `few`: hardly more than need be ([`ahead_stays`]).
fn too_many(count: usize, most: usize, few: bool) -> usize {
    /// So many at a time: this goes on beside the game.
    const AT_A_TIME: usize = 256;
    /// (To look through 4,096 of them once a second is little for a thread nobody waits for.)
    const FEW: usize = 32;
    // (Some more than need be, or every new one would bring the next look at all of them.)
    let more = if few { FEW.min(most / 16) } else { most / 16 };
    (count.saturating_sub(most) + more).min(AT_A_TIME)
}

impl Made {
    /// Pipeline description name (identifies RT formats, depth-stencil, blend, rasterizer, and program hashes).
    pub(super) fn name(&self) -> Name {
        self.name
    }

    /// Snapshots this graphics pipeline's recipe so a background thread can build a pixel-shader stand-in with identical
    /// root signature, first stage, rectangles geometry stage, render targets, and fixed state.
    pub(super) fn pixel_stand_in_order(&self, pixel: &'static [u8], static_samplers: usize) -> Result<PixelStandInOrder, String> {
        let recipe = self.recipe.as_ref().ok_or_else(|| "it has no recipe".to_owned())?;
        let graphics = recipe.graphics.as_ref().ok_or_else(|| "it is not a graphics pipeline".to_owned())?;
        if !matches!(recipe.programs.first.stage, Stage::Vertex | Stage::Mesh) {
            return Err("its first stage is not vertex or mesh".to_owned());
        }
        let Pixel::Of(p) = &recipe.programs.pixel else {
            return Err("it has no pixel program".to_owned());
        };
        if p.stage != Stage::Pixel {
            return Err("its pixel program is a quad form".to_owned());
        }
        if p.bindings.static_samplers.len() != static_samplers {
            return Err(format!("it has {} static samplers, not {static_samplers}", p.bindings.static_samplers.len()));
        }
        if recipe.programs.pair.is_some() {
            return Err("it uses a packed mesh/pixel pair".to_owned());
        }
        let first_code = recipe.programs.first.code.clone();
        let mesh = recipe.programs.first.stage == Stage::Mesh;
        if let Some(why) = values::misfit(&values::handed_on(&first_code)?, &values::taken(pixel)?, mesh) {
            return Err(format!("its vertex/pixel signature does not match: {why}"));
        }
        Ok(PixelStandInOrder {
            signature: recipe.signature.clone(),
            first_stage: recipe.programs.first.stage,
            first_code,
            rectangles: recipe.rectangles,
            graphics: graphics.clone(),
            pixel,
        })
    }
    /// The pipeline state, once it is made. It stays for [`STAYS`] turns after a draw wanted it ([`Pipelines::want`]).
    pub fn state(&self) -> Option<&ID3D12PipelineState> {
        Some(&self.there()?.state)
    }

    fn there(&self) -> Option<&State> {
        // SAFETY: a box of [`Self::finish`]'s, or null. Who takes it away lets nobody have it who may still use it ([`Pipelines::turn`]).
        let now = || unsafe { self.state.load(Ordering::SeqCst).as_ref() };
        // ([`Self::take`] may have it for a moment only, and put it back because a draw wanted it. What finds none then would be left out, or
        // be drawn with the pipeline before. So it looks again when that is over.)
        now().or_else(|| {
            let _whole = lock(&self.done);
            now()
        })
    }

    /// Sets the pipeline state in `list`. False: there is none (yet).
    ///
    /// Lists recorded side by side should set it this way, and begin without one (`Reset` with none): the first of them goes alone. Two
    /// threads that set the same new state at the same moment have brought NVIDIA's driver down; it seems to finish a state when it is
    /// first set, and not to guard that.
    pub fn set(&self, list: &ID3D12GraphicsCommandList) -> bool {
        self.set_first_in(list, || list)
    }

    /// The same for a `list` that only writes its calls down, for somebody who makes them later ([`super::scribe`]): the first time has to be over when it
    /// is said to be, so that one is made in the list `itself` gives.
    pub(super) fn set_first_in<'a>(&self, list: &'a ID3D12GraphicsCommandList, itself: impl FnOnce() -> &'a ID3D12GraphicsCommandList) -> bool {
        let Some(State { state, used, sets, .. }) = self.there() else { return false };
        let began = slow::begins();
        // SAFETY: a live list. (It does not hold on to the state: that stays until the card is through with every list that may have it.)
        let set = |list: &ID3D12GraphicsCommandList| unsafe { list.SetPipelineState(state) };
        let mut first = false;
        used.get_or_init(|| {
            first = true;
            set(itself());
        });
        if !first {
            set(list);
        }
        if began.is_some() {
            slow::is_over(began, || format!("to set {}", self.past()));
            sets.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// The programs, and what became of the state so far.
    pub(super) fn past(&self) -> String {
        let programs = self.recipe.as_ref().map(|r| r.programs.to_string()).unwrap_or_default();
        match self.there() {
            Some(s) => format!("{programs}, made {:.1} s ago and set {} times since", s.born.elapsed().as_secs_f64(), s.sets.load(Ordering::Relaxed)),
            None => format!("{programs}, which is gone"),
        }
    }

    /// What was made in its place, as the driver did not take it in the form for this card: draws go on with that, and with its plan.
    pub(super) fn instead(&self) -> Option<&Arc<Made>> {
        self.instead.get()
    }

    /// Why there is no pipeline state and never will be.
    pub fn failed(&self) -> Option<&str> {
        self.failed.get().map(String::as_str)
    }

    /// [`Self::state`], after waiting for it up to `most`. None when it failed or takes longer.
    pub fn wait(&self, most: Duration) -> Option<&ID3D12PipelineState> {
        let done = lock(&self.done);
        drop(self.told.wait_timeout_while(done, most, |done| !*done));
        self.state()
    }

    /// For whoever began to make it.
    fn finish(&self, result: Result<ID3D12PipelineState, String>, ahead: bool) {
        self.finish_as(result, ahead, false);
    }

    /// As [`Self::finish`], recording whether this state came from a speculative `BESIDE` prefetch.
    fn finish_as(&self, result: Result<ID3D12PipelineState, String>, ahead: bool, beside: bool) {
        let mut done = lock(&self.done);
        self.since.store(0, Ordering::Release);
        match result {
            Ok(state) => {
                let state = State { state, used: OnceLock::new(), born: Instant::now(), ahead, beside, sets: AtomicU32::new(0) };
                self.state.store(Box::into_raw(Box::new(state)), Ordering::SeqCst);
            }
            Err(why) => drop(self.failed.set(why)),
        }
        *done = true;
        self.told.notify_all();
    }

    /// For one thread alone: whether it is to make it now, and at which urgency it was queued. (It stands in two queues when it was asked for ahead of its time first.)
    fn begin_as(&self) -> Option<u8> {
        let was = self.asked.fetch_update(Ordering::AcqRel, Ordering::Acquire, |a| matches!(a, AHEAD | BESIDE | LEFT_OUT | NOW).then_some(BEGUN)).ok()?;
        self.since.store(clock(), Ordering::Release);
        Some(was)
    }

    fn begin(&self) -> bool {
        self.begin_as().is_some()
    }

    /// The driver has been at it for so long that it may never be done with it. Then what it is.
    pub(super) fn stuck(&self) -> Option<String> {
        let since = self.since.load(Ordering::Acquire);
        let stuck = since != 0 && clock().saturating_sub(since) > STUCK.as_millis() as u64;
        stuck.then(|| self.recipe.as_ref().map(|r| r.programs.to_string()).unwrap_or_default())
    }

    /// A draw will use the state, if there is one: from here on it stays for [`STAYS`] turns. (A draw writes here first and looks for the state
    /// then; [`Self::take`] takes the state first and looks here then. So one of them sees the other.)
    fn want(&self, turn: u32) -> bool {
        if self.last.load(Ordering::Relaxed) != turn {
            self.last.swap(turn, Ordering::SeqCst);
        }
        self.there().is_some()
    }

    /// Takes the state away, unless a draw wanted it after turn `until`. It can be asked for again then.
    fn take(&self, until: u32) -> Option<Box<State>> {
        meanwhile(0);
        // (A draw that finds none meanwhile comes to this lock too, in [`Shared::ask`].)
        let mut done = lock(&self.done);
        let state = self.state.swap(std::ptr::null_mut(), Ordering::SeqCst);
        if state.is_null() {
            return None;
        }
        meanwhile(2);
        if self.last.load(Ordering::SeqCst) > until {
            self.state.store(state, Ordering::SeqCst);
            return None;
        }
        meanwhile(1);
        *done = false;
        // (Its first compile is what brought it to the disk.)
        self.kept.store(0, Ordering::Relaxed);
        self.asked.store(NOT_ASKED, Ordering::Release);
        // SAFETY: a box of [`Self::finish`]'s, and nobody else took it.
        Some(unsafe { Box::from_raw(state) })
    }

    /// A pipeline there will be no state of.
    fn refused(why: String, name: Name) -> Self {
        let made = Self::new(Arc::new(Plan { slot_entries: Vec::new(), slot_ranges: Vec::new(), slot_index: Default::default(), system: None, heap_views: None, stages: Vec::new(), dwords: 0 }), None, Rectangles::No, None, name, false);
        made.finish(Err(why), false);
        made
    }

    fn new(plan: Arc<Plan>, signature: Option<ID3D12RootSignature>, rectangles: Rectangles, recipe: Option<Recipe>, name: Name, must_stand: bool) -> Self {
        Self {
            plan,
            signature,
            rectangles,
            state: AtomicPtr::default(),
            failed: OnceLock::new(),
            instead: OnceLock::new(),
            done: Mutex::new(false),
            told: Condvar::new(),
            asked: AtomicU8::new(NOT_ASKED),
            recipe,
            name,
            last: AtomicU32::new(0),
            late: AtomicBool::new(false),
            since: AtomicU64::new(0),
            kept: AtomicU8::new(0),
            must_stand,
            worker: AtomicU32::new(0),
            boosted: AtomicBool::new(false),
        }
    }
}

/// Where a test does what another thread may do just then.
#[inline]
fn meanwhile(_place: usize) {
    #[cfg(test)]
    tests::MEANWHILE.with_borrow_mut(|m| m[_place].take()).into_iter().for_each(|f| f());
}

/// How far the pipelines asked for are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    /// Of those made, the ones the driver had only to be given back, and the time those took.
    pub from_disk: u64,
    pub from_disk_milliseconds: f64,
    pub made: u64,
    pub failed: u64,
    /// Asked for and not made yet.
    pub waiting: u64,
    /// What the threads spent on them, all together and for the slowest one.
    pub milliseconds: f64,
    pub longest_milliseconds: f64,
    /// States taken away again because nobody wanted them for long.
    pub gone: u64,
    pub signatures: usize,
    pub plans: usize,
}

/// The pipelines of one device.
pub struct Pipelines {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    /// So many states stay ([`KEPT`]).
    most: AtomicUsize,
    /// Dynamic cap state for `XIAOHU_NATIVE_PC_STATES_BY_ROOM=1`.
    room: Mutex<StatesByRoom>,
}

struct Shared {
    device: ID3D12Device2,
    pack: Arc<Pack>,
    compiled: Option<Compiled>,
    /// Set where pipelines are only finished for later ([`Pipelines::finishing`]).
    finished: OnceLock<Finished>,
    /// What the driver's compiler crashes on: never given to it ([`Pipelines::without`]).
    broken: OnceLock<Broken>,
    /// The most threads that make things ahead at a time: a draw that waits finds another.
    most_ahead: usize,
    /// The same for what draws are left out for.
    most_left_out: usize,
    /// So many of those are not made yet.
    left_out: AtomicUsize,
    /// Whether nothing is to be made ahead just now ([`Pipelines::resting`]).
    rests: OnceLock<fn() -> bool>,
    /// Extended `DEFER` coordination ([`Pipelines::deferring`]): protects non-deferrable pipelines from eviction, yields `Ahead` to foreground work,
    /// caps `Ahead` workers to 1 during play, and boosts priority of an in-flight `Ahead` worker when a `NOW` draw hits it.
    defer_mode: AtomicBool,
    in_play: OnceLock<fn() -> bool>,
    /// Whether what is made ahead makes way for a draw that stands, as with `defer_mode`, though nothing is ever left out ([`Pipelines::yielding`]). It is
    /// asked each time, for it can be held off. None: it never does.
    yields: OnceLock<fn() -> bool>,
    /// When `Shared` was created, and the last time (ms + 1 since `began`, 0 = never) a draw asked for a `NOW` pipeline that was not ready.
    began: Instant,
    last_stood_ms: AtomicU64,
    /// Background `Ahead`/`Beside` dispatches paused by `pipelines_room`'s post-miss cooldown in play.
    room_pauses: AtomicU64,
    formats: Formats,
    /// By [`key`].
    all: Mutex<HashMap<Vec<u8>, Arc<Made>>>,
    /// By their bytes, with the plans over each.
    signatures: Mutex<HashMap<Vec<u8>, (ID3D12RootSignature, Vec<Arc<Plan>>)>>,
    queues: Mutex<Queues>,
    /// Something is in the queues, or it is over.
    work: Condvar,
    asked: AtomicU64,
    made: AtomicU64,
    failed: AtomicU64,
    micros: AtomicU64,
    longest_micros: AtomicU64,
    from_disk: AtomicU64,
    from_disk_micros: AtomicU64,
    /// The log has the first pipeline that cannot be kept.
    said: AtomicBool,
    /// Those a draw waited [`LONG`] for.
    long: AtomicU64,
    /// Goes up with [`Pipelines::turn`]. Begins with 1.
    turn: AtomicU32,
    /// Those that have a state.
    there: Mutex<Vec<Arc<Made>>>,
    /// States taken away, and when: lists begun before that may still have them.
    going: Mutex<VecDeque<(Instant, Vec<Box<State>>)>>,
    gone: AtomicU64,
}

#[derive(Default)]
struct Queues {
    /// What somebody stands still for.
    now: VecDeque<Arc<Made>>,
    /// What draws are left out for.
    left_out: VecDeque<Arc<Made>>,
    ahead: Background<Arc<Made>>,
    /// Threads that make something of each queue now.
    at_now: usize,
    at_left_out: usize,
    at_ahead: usize,
    /// Since when nothing is made ahead, or since when the last one was all the same.
    rests: Option<Instant>,
    over: bool,
}

/// Which of the queues a pipeline was taken from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    Now,
    LeftOut,
    Ahead,
}

/// What rests lets one through after so long: a PC whose frames are late all the time would else never have what a later draw waits for.
const LONGEST_REST: Duration = Duration::from_secs(5);
/// How often a thread looks whether it is over.
const REST_LOOK: Duration = Duration::from_millis(100);

/// A lock whose holder panicked is as good as before: nothing here is left half changed.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `XIAOHU_NATIVE_BESIDE_FIRST=1` (off by default): place and neighbour prefetches (`BESIDE`) drain in FIFO order
/// ahead of cold startup `AHEAD` work, and `by_place` pauses for 2 s after any foreground pipeline wait and paces
/// its asks to the background workers active in play.
pub(super) fn beside_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_BESIDE_FIRST");
        if on {
            tracing::info!("PC renderer: beside/place pipelines go ahead of startup ahead work and pace to workers in play (XIAOHU_NATIVE_BESIDE_FIRST=1)");
        }
        on
    })
}

fn workers_in_play(yields: bool, most_ahead: usize, threads: usize) -> usize {
    if yields {
        1
    } else {
        most_ahead.min(threads.max(1))
    }
}

/// Background pipeline queues: place/neighbour prefetches (`beside`) and cold startup preload (`ahead`).
/// With `beside_first`, `beside` drains in FIFO order before `ahead`, while each keeps its own order.
struct Background<T> {
    beside: VecDeque<T>,
    ahead: VecDeque<T>,
}

impl<T> Default for Background<T> {
    fn default() -> Self {
        Self { beside: VecDeque::new(), ahead: VecDeque::new() }
    }
}

impl<T> Background<T> {
    fn push(&mut self, item: T, is_beside: bool, beside_first: bool) {
        if beside_first && is_beside {
            self.beside.push_back(item);
        } else {
            self.ahead.push_back(item);
        }
    }

    fn pop(&mut self) -> Option<T> {
        self.beside.pop_front().or_else(|| self.ahead.pop_front())
    }

    fn is_empty(&self) -> bool {
        self.beside.is_empty() && self.ahead.is_empty()
    }

    fn len(&self) -> usize {
        self.beside.len() + self.ahead.len()
    }

    fn drain(&mut self) -> impl Iterator<Item = T> + '_ {
        self.beside.drain(..).chain(self.ahead.drain(..))
    }
}

/// `XIAOHU_NATIVE_ROOTSIG_UNLOCKED=1` (off by default): creates missing root signatures outside `Shared::signatures`
/// so concurrent shader/pipeline lookups do not stall behind `CreateRootSignature`.
fn rootsig_unlocked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_ROOTSIG_UNLOCKED");
        if on {
            tracing::info!("PC renderer: root signatures are created outside the signatures lock (XIAOHU_NATIVE_ROOTSIG_UNLOCKED=1)");
        }
        on
    })
}

fn plan_in<P: PartialEq>(plans: &mut Vec<Arc<P>>, plan: P) -> Arc<P> {
    plans.iter().find(|p| ***p == plan).cloned().unwrap_or_else(|| {
        plans.push(Arc::new(plan));
        plans[plans.len() - 1].clone()
    })
}

/// Looks up `key` under `map`, runs `make` outside `map` on a miss, inserts the canonical entry, and drops any raced duplicate outside `map`.
fn get_or_insert_outside<K, V, P, E>(
    map: &Mutex<HashMap<K, (V, Vec<Arc<P>>)>>,
    key: K,
    plan: P,
    make: impl FnOnce(&K) -> Result<V, E>,
) -> Result<(V, Arc<P>), E>
where
    K: Eq + std::hash::Hash,
    V: Clone,
    P: PartialEq,
{
    {
        let mut all = lock(map);
        if let Some((value, plans)) = all.get_mut(&key) {
            return Ok((value.clone(), plan_in(plans, plan)));
        }
    }
    let mut made = Some(make(&key)?);
    let out = {
        let mut all = lock(map);
        let (value, plans) = all.entry(key).or_insert_with(|| (made.take().expect("made above"), Vec::new()));
        (value.clone(), plan_in(plans, plan))
    };
    drop(made);
    Ok(out)
}

impl Pipelines {
    /// Non-blocking snapshot of in-flight and queued pipeline compiles, for frames over 100 ms.
    pub(crate) fn hang_snapshot(&self) -> Option<String> {
        match self.shared.queues.try_lock() {
            Ok(q) => {
                let busy = q.at_now + q.at_left_out + q.at_ahead;
                let queued = q.now.len() + q.left_out.len() + q.ahead.len();
                (busy > 0 || queued > 0).then(|| {
                    format!(
                        "pipelines making {}/{}/{} (now/left/ahead), queued {}/{}/{}",
                        q.at_now,
                        q.at_left_out,
                        q.at_ahead,
                        q.now.len(),
                        q.left_out.len(),
                        q.ahead.len()
                    )
                })
            }
            Err(_) => Some("pipelines queue lock held".into()),
        }
    }

    /// `threads`: how many pipelines are made at a time. (With none they only wait.)
    pub fn new(device: &ID3D12Device, pack: Arc<Pack>, threads: usize) -> Result<Self, String> {
        Self::with(device, pack, threads, None)
    }

    /// The same, which keeps what the driver makes.
    pub(crate) fn with(device: &ID3D12Device, pack: Arc<Pack>, threads: usize, compiled: Option<Compiled>) -> Result<Self, String> {
        nvidia::look_for(&pack);
        let shared = Arc::new(Shared {
            device: device.cast().map_err(|e| format!("a device without pipeline streams: {e}"))?,
            pack,
            compiled,
            finished: OnceLock::new(),
            broken: OnceLock::new(),
            most_ahead: if threads > 2 { threads - 2 } else { usize::MAX },
            most_left_out: if threads > 1 { threads - 1 } else { usize::MAX },
            left_out: AtomicUsize::new(0),
            rests: OnceLock::new(),
            defer_mode: AtomicBool::new(false),
            in_play: OnceLock::new(),
            yields: OnceLock::new(),
            began: Instant::now(),
            last_stood_ms: AtomicU64::new(0),
            room_pauses: AtomicU64::new(0),
            formats: Formats::of(device),
            all: Mutex::default(),
            signatures: Mutex::default(),
            queues: Mutex::default(),
            work: Condvar::new(),
            asked: AtomicU64::new(0),
            made: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            micros: AtomicU64::new(0),
            longest_micros: AtomicU64::new(0),
            from_disk: AtomicU64::new(0),
            from_disk_micros: AtomicU64::new(0),
            said: AtomicBool::new(false),
            long: AtomicU64::new(0),
            turn: AtomicU32::new(1),
            there: Mutex::default(),
            going: Mutex::default(),
            gone: AtomicU64::new(0),
        });
        let start = |n| {
            let shared = shared.clone();
            std::thread::Builder::new().name(format!("pipelines {n}")).spawn(move || shared.make_all()).map_err(|e| format!("a thread for pipelines: {e}"))
        };
        let threads = (0..threads).map(start).collect::<Result<_, _>>()?;
        if super::sun_chequered::wants_warm() {
            for hash in [super::sun_chequered::PLAIN, super::sun_chequered::TINTED] {
                let of = Pipeline { compute: Some(hash), mesh: None, vertex: None, pixel: None, graphics: None };
                let name = compiled::name(NAMELESS, &key(&of, false));
                if let Ok(made) = shared.describe(&of, false, name) {
                    super::sun_chequered::warm(device, hash, &made);
                }
            }
        }
        Ok(Self { shared, threads, most: AtomicUsize::new(KEPT), room: Mutex::new(StatesByRoom::new(KEPT)) })
    }

    /// From now on what counts as kept ([`Self::keep`]) has its other half with Windows, too; what `finished` does not know is made for that.
    pub(super) fn finishing(self, finished: Option<Finished>) -> Self {
        if let Some(finished) = finished {
            let _ = self.shared.finished.set(finished);
        }
        self
    }

    /// While `rests` says so, nothing is made ahead ([`super::defer::others_rest`]).
    pub(super) fn resting(self, rests: fn() -> bool) -> Self {
        let _ = self.shared.rests.set(rests);
        self
    }

    /// Enables extended `XIAOHU_NATIVE_PC_RENDER_DEFER=1` scheduling and eviction protection: non-deferrable pipelines (`must_stand`) are evicted last,
    /// background `Ahead`/`Beside` workers yield while any `Now` or `LeftOut` work is active and cap to 1 thread once `in_play()` is true, and a `NOW`
    /// request boosts an already-running `BELOW_NORMAL` worker back to `NORMAL`.
    pub(super) fn deferring(self, in_play: fn() -> bool) -> Self {
        let _ = self.shared.in_play.set(in_play);
        self.shared.defer_mode.store(true, Ordering::Release);
        self
    }

    /// The turns of [`Self::deferring`] alone, while `yields` says so (the part `beside_yields`): nothing is left out for it, and what goes when there are
    /// too many is as ever. A draw that stands then has the driver's lock and Windows' file to itself, but for what was begun before it came.
    pub(super) fn yielding(self, yields: fn() -> bool, in_play: fn() -> bool) -> Self {
        let _ = self.shared.in_play.set(in_play);
        let _ = self.shared.yields.set(yields);
        self
    }

    /// Those on this list are not made: they fail, and what draws with them is left out.
    pub(super) fn without(self, broken: Option<Broken>) -> Self {
        if let Some(broken) = broken {
            let _ = self.shared.broken.set(broken);
        }
        self
    }

    /// For play: one the driver is never done with does not take all of the PC's memory ([`super::filling`]), and one AMD's crashes on does not end the
    /// game ([`parked`]). `ends` ends the game; it hears whether
    /// the next start will leave that one out. Behind [`Self::without`].
    pub(super) fn guarded(self, ends: fn(bool)) -> Self {
        super::filling::guard(Arc::downgrade(&self.shared), |shared| shared.broken.get(), ends);
        parked::watch(&self.shared);
        self
    }

    /// The list of [`Self::without`].
    pub(super) fn broken(&self) -> Option<&Broken> {
        self.shared.broken.get()
    }

    /// Keeps so many states instead of [`KEPT`].
    pub(crate) fn at_most(self, most: usize) -> Self {
        self.most.store(most, Ordering::Relaxed);
        lock(&self.room).base = most;
        self
    }

    pub(crate) fn most(&self) -> usize {
        self.most.load(Ordering::Relaxed)
    }

    /// Active state cap for [`Self::turn`], adjusting by free PC memory at most once a second when `XIAOHU_NATIVE_PC_STATES_BY_ROOM=1`.
    fn effective_most(&self) -> usize {
        if !states_by_room() {
            return self.most.load(Ordering::Relaxed);
        }
        let mut room = lock(&self.room);
        let now = Instant::now();
        if !room.may_ask(now) {
            return self.most.load(Ordering::Relaxed);
        }
        let Some(ram) = crate::system::ram::now() else {
            room.asked = Some(now);
            return self.most.load(Ordering::Relaxed);
        };
        // (As [`kept_here`] counts it: what Windows can still promise may be less than what is free.)
        let free = ram.free.min(ram.promise);
        let (most, changed) = room.step(ram.all, free, now);
        if let Some(new_most) = changed {
            self.most.store(new_most, Ordering::Relaxed);
            tracing::info!(
                "PC renderer: {} MiB of memory free: up to {new_most} pipeline states stay (XIAOHU_NATIVE_PC_STATES_BY_ROOM=1)",
                free >> 20
            );
        }
        most
    }

    /// While no draw wanted this one, it goes behind the others of those from now on ([`goes`]), if it was ever asked for. Whether it was.
    pub(super) fn goes_late(&self, of: &Pipeline, quad: bool) -> bool {
        let known = lock(&self.shared.all).get(&key(of, quad && of.compute.is_none())).cloned();
        known.inspect(|made| made.late.store(true, Ordering::Relaxed)).is_some()
    }

    /// The pipeline of description `of`, for a draw or dispatch that wants it now. `quad`: the form that leaves out pixels of each four by
    /// the quad mask (of no account for compute). Keep what it returns: each search writes the whole description down as its key.
    pub fn get(&self, of: &Pipeline, quad: bool) -> Arc<Made> {
        self.shared.ask(of, quad, NOW)
    }

    /// [`Self::get`] for a pipeline whose draws are left out until it is there: made before all that nobody stands still for. (Not on all threads at once: one
    /// is left for whoever does stand still.)
    pub(super) fn get_for_left_out(&self, of: &Pipeline, quad: bool) -> Arc<Made> {
        self.shared.ask(of, quad, LEFT_OUT)
    }

    /// So many that draws were left out for are not made yet.
    pub(super) fn left_out(&self) -> usize {
        self.shared.left_out.load(Ordering::Relaxed)
    }

    /// Whether it lies on disk, so that it takes the driver no compile. (To find that out takes a look at all of its programs: that is done once.)
    pub(super) fn is_kept(&self, made: &Made) -> bool {
        let known = made.kept.load(Ordering::Relaxed);
        if known != 0 {
            return known == 1;
        }
        let s = &*self.shared;
        let kept = match (&made.recipe, &s.compiled) {
            (Some(recipe), Some(compiled)) => {
                recipe.code(&s.pack, s.broken.get()).is_ok_and(|(_, _, name, _)| recipe.missing(name, compiled, s.finished.get(), s.broken.get()) == Missing::Nothing)
            }
            _ => false,
        };
        made.kept.store(if kept { 1 } else { 2 }, Ordering::Relaxed);
        kept
    }

    /// Whether [`Self::is_kept`] said no before.
    pub(super) fn is_known_not_kept(&self, made: &Made) -> bool {
        made.kept.load(Ordering::Relaxed) == 2
    }

    /// [`Self::get`] for a pipeline a later draw may want: made when nothing else is to do.
    pub fn prepare(&self, of: &Pipeline, quad: bool) -> Arc<Made> {
        self.shared.ask(of, quad, AHEAD)
    }

    /// [`Self::prepare`] for one that is kept on disk and that nobody asked for yet. Whether it was one. (What it is made of is put together once for both.)
    pub(super) fn prepare_kept(&self, of: &Pipeline, quad: bool) -> bool {
        self.prepare_kept_as(of, quad, AHEAD)
    }

    /// Whether a draw stood for a missing pipeline within `within`.
    pub(super) fn stood_within(&self, within: Duration) -> bool {
        let last = self.shared.last_stood_ms.load(Ordering::Relaxed);
        if last == 0 {
            return false;
        }
        let now = self.shared.began.elapsed().as_millis() as u64 + 1;
        now.saturating_sub(last) < within.as_millis() as u64
    }

    /// How many background `Ahead`/`Beside` dispatches paused for `pipelines_room`'s post-miss cooldown in play.
    pub(super) fn room_pauses(&self) -> u64 {
        self.shared.room_pauses.load(Ordering::Relaxed)
    }

    /// How many background workers take ahead/beside pipelines during play right now.
    pub(super) fn ahead_workers_in_play(&self) -> usize {
        workers_in_play(self.shared.yields(), self.shared.most_ahead, self.threads.len())
    }

    /// As [`Self::prepare_kept`], for a mid-play neighbour prefetch: stays on the background queue but counts as fresh for [`FRESH`] so eviction does not drop it at once.
    pub(super) fn prepare_beside(&self, of: &Pipeline, quad: bool) -> bool {
        self.prepare_kept_as(of, quad, BESIDE)
    }

    /// Requests a pipeline whose other form is already drawing in its place (`relative()`), without taking `NOW` priority
    /// or foreground wait counters: builds `Made` at most once and queues at the front of the background queue (`q.beside`)
    /// so active on-screen stand-ins (e.g. `StandsIn::Whole` fades) do not stall behind bulk `AHEAD` preloads.
    pub(super) fn prepare_stand_in(&self, of: &Pipeline, quad: bool) -> Arc<Made> {
        let s = &*self.shared;
        let quad = quad && of.compute.is_none();
        let key = key(of, quad);
        let known = lock(&s.all).get(&key).cloned();
        let made = known.unwrap_or_else(|| {
            let name = compiled::name(NAMELESS, &key);
            let fresh = Arc::new(s.describe(of, quad, name).unwrap_or_else(|why| Made::refused(why, name)));
            lock(&s.all).entry(key).or_insert(fresh).clone()
        });
        let kept = matches!(
            (&made.recipe, &s.compiled),
            (Some(recipe), Some(compiled))
                if recipe.code(&s.pack, s.broken.get()).is_ok_and(|(_, _, name, _)| recipe.missing(name, compiled, s.finished.get(), s.broken.get()) == Missing::Nothing)
        );
        let urgency = if kept { BESIDE } else { AHEAD };
        let before = {
            let _whole = lock(&made.done);
            made.asked.fetch_max(urgency, Ordering::AcqRel)
        };
        if before < urgency {
            if before == NOT_ASKED {
                s.asked.fetch_add(1, Ordering::AcqRel);
                if made.failed().is_some() {
                    s.failed.fetch_add(1, Ordering::AcqRel);
                }
            }
            if made.failed().is_none() {
                let mut q = lock(&s.queues);
                q.ahead.push(made.clone(), true, true);
                drop(q);
                s.work.notify_one();
            }
        }
        made
    }

    fn prepare_kept_as(&self, of: &Pipeline, quad: bool, urgency: u8) -> bool {
        let s = &*self.shared;
        let quad = quad && of.compute.is_none();
        let key = key(of, quad);
        let known = lock(&s.all).get(&key).cloned();
        let already = |asked: u8| if beside_first() && urgency == BESIDE { asked >= urgency } else { asked != NOT_ASKED };
        if known.as_ref().is_some_and(|made| already(made.asked.load(Ordering::Acquire))) {
            return false;
        }
        let made = match known {
            Some(made) => made,
            None => match s.describe(of, quad, compiled::name(NAMELESS, &key)) {
                Ok(fresh) => Arc::new(fresh),
                Err(_) => return false,
            },
        };
        let (Some(recipe), Some(compiled)) = (&made.recipe, &s.compiled) else { return false };
        let kept = recipe.code(&s.pack, s.broken.get()).is_ok_and(|(_, _, name, _)| recipe.missing(name, compiled, s.finished.get(), s.broken.get()) == Missing::Nothing);
        if kept {
            lock(&s.all).entry(key).or_insert(made);
            drop(s.ask(of, quad, urgency));
        }
        kept
    }

    pub fn stats(&self) -> Stats {
        let s = &*self.shared;
        let [made, failed, asked, micros, longest] = [&s.made, &s.failed, &s.asked, &s.micros, &s.longest_micros].map(|n| n.load(Ordering::Acquire));
        let signatures = lock(&s.signatures);
        Stats {
            from_disk: s.from_disk.load(Ordering::Acquire),
            from_disk_milliseconds: s.from_disk_micros.load(Ordering::Acquire) as f64 / 1000.0,
            made,
            failed,
            waiting: asked.saturating_sub(made + failed),
            milliseconds: micros as f64 / 1000.0,
            longest_milliseconds: longest as f64 / 1000.0,
            gone: s.gone.load(Ordering::Acquire),
            signatures: signatures.len(),
            plans: signatures.values().map(|s| s.1.len()).sum(),
        }
    }
}

impl Pipelines {
    /// Sees to it that what the driver makes of a pipeline is kept on disk, and holds it nowhere else. `Ok(false)`: it was there.
    pub(crate) fn keep(&self, of: &Pipeline, quad: bool) -> Result<bool, String> {
        self.keep_told(of, quad, &mut |_, _| {})
    }

    /// [`Self::keep`]. `begins` hears the pipeline's name and programs right before the driver gets it, if it does.
    pub(super) fn keep_told(&self, of: &Pipeline, quad: bool, begins: &mut dyn FnMut(Name, &dyn std::fmt::Display)) -> Result<bool, String> {
        let s = &*self.shared;
        let compiled = s.compiled.as_ref().ok_or("there is no place to keep pipelines")?;
        let recipe = s.recipe(of, quad)?.1;
        let why = match recipe.keep(s, compiled, begins) {
            Err(why) if recipe.is_ours() => why,
            done => return done,
        };
        // (If the driver did not take ours, what is asked for now is the usual one. With anything else that was wrong it is ours still; and one that is on
        // the list itself says nothing better than this.)
        let usual = s.recipe(of, quad)?.1;
        if usual.is_ours() || usual.stays_out(&s.pack, s.broken.get()) {
            return Err(why);
        }
        if recipe.is_at_ours(&s.pack, s.broken.get()) {
            nvidia::not_taken(&recipe.programs, "the usual one is made", &why);
        }
        usual.keep(s, compiled, begins)
    }

    /// What [`Self::keep`] has to do for a pipeline, and the name it is kept under.
    pub(super) fn missing(&self, of: &Pipeline, quad: bool) -> Result<(Missing, Name), String> {
        let s = &*self.shared;
        let compiled = s.compiled.as_ref().ok_or("there is no place to keep pipelines")?;
        let recipe = s.recipe(of, quad)?.1;
        let (_, _, name, _) = recipe.code(&s.pack, s.broken.get()).map_err(|why| format!("{}: {why}", recipe.programs))?;
        Ok((recipe.missing(name, compiled, s.finished.get(), s.broken.get()), name))
    }

    /// What the driver has to do for a pipeline whose programs are new to it, in milliseconds of a thread: by how long their code is. (From 1,500 of
    /// the engine's on a Ryzen 7800X3D, 12-23. What counts is how they compare.)
    pub(crate) fn work(&self, of: &Pipeline) -> u32 {
        let each = [(of.compute, Stage::Compute, 15), (of.mesh, Stage::Mesh, 11), (of.vertex, Stage::Vertex, 2), (of.pixel, Stage::Pixel, 8)];
        let long = |hash: Option<u64>, stage| hash.and_then(|h| self.shared.pack.find(h, stage)).map_or(0, |p| p.code.len());
        (each.into_iter().map(|(hash, stage, ms)| long(hash, stage) * ms).sum::<usize>() / 1024) as u32
    }

    /// One pipeline as a run makes it, at once: from what is kept, or from what `from` has of it ([`super::trial`]).
    pub(super) fn trial(&self, of: &Pipeline, quad: bool, from: Option<&HashMap<Name, Vec<u8>>>, library: Option<&ID3D12PipelineLibrary1>) -> Result<Trial, String> {
        let s = &*self.shared;
        let recipe = s.recipe(of, quad)?.1;
        let (first, pixel, name, _) = recipe.code(&s.pack, s.broken.get())?;
        let given = match from {
            Some(from) => from.get(&name).cloned(),
            None => s.compiled.as_ref().and_then(|kept| kept.get(name)),
        };
        let began = Instant::now();
        let state = match library {
            None => recipe.make_of(&s.device, &first, pixel.as_deref(), given.as_deref())?,
            Some(library) => {
                let called = windows::core::HSTRING::from(format!("{name:032x}"));
                // SAFETY: a description that is whole while this is asked.
                recipe.described(&first, pixel.as_deref(), None, |desc| unsafe { library.LoadPipeline(&called, desc) })?
            }
        };
        Ok(Trial { name, programs: recipe.programs.to_string(), took: began.elapsed(), given, state: Some(state) })
    }

    pub(super) fn device(&self) -> &ID3D12Device2 {
        &self.shared.device
    }

    /// Whether the driver made at least one new pipeline to keep, rather than only reading cached ones.
    pub(super) fn has_new(&self) -> bool {
        self.shared.compiled.as_ref().is_some_and(|compiled| compiled.new_ones() > 0)
    }

    /// How much of what was to be kept could not be written.
    pub(crate) fn not_kept(&self) -> u64 {
        self.shared.compiled.as_ref().map_or(0, Compiled::not_written)
    }

    /// The turn that goes on now ([`Self::turn`]).
    pub(super) fn turn_now(&self) -> u32 {
        self.shared.turn.load(Ordering::Relaxed)
    }

    /// A draw is about to use the state of `made`: true if there is one, and then it stays for [`STAYS`] turns. If not, [`Self::get`] asks for it.
    pub(crate) fn want(&self, made: &Made) -> bool {
        made.want(self.shared.turn.load(Ordering::Relaxed))
    }

    /// A turn is over (a second or so). When there are too many states, those nobody wanted for longest are taken away; and those taken away
    /// earlier are given back to the driver as soon as `through` says that the card is through with all lists begun before a time.
    ///
    /// # Safety
    /// Whoever wanted a state ([`Self::want`]) has it in a list, or is through with it, [`STAYS`] turns later.
    pub(crate) unsafe fn turn(&self, through: &dyn Fn(Instant) -> bool) -> u32 {
        let s = &*self.shared;
        let now = s.turn.fetch_add(1, Ordering::SeqCst) + 1;
        let free: Vec<_> = {
            let mut going = lock(&s.going);
            let count = going.iter().take_while(|(when, _)| through(*when)).count();
            going.drain(..count).collect()
        };
        drop(free);
        let most = self.effective_most();
        let count = lock(&s.there).len();
        if count <= most || now <= STAYS || ALL_STAY.load(Ordering::Relaxed) {
            return now;
        }
        let over = too_many(count, most, ahead_stays());
        let until = now - STAYS;
        let mut there = std::mem::take(&mut *lock(&s.there));
        let calm = calm_pipelines();
        let defer_mode = s.defer_mode.load(Ordering::Relaxed);
        let behind = |m: &Made| m.late.load(Ordering::Relaxed) || m.there().is_some_and(|s| is_fresh_for(s.ahead, s.beside, s.born.elapsed(), calm));
        let of = |(i, m): (usize, &Arc<Made>)| (m.must_stand, m.last.load(Ordering::Relaxed), behind(m), i);
        let mut idle: Vec<(bool, u32, bool, usize)> = there.iter().enumerate().map(of).filter(|(_, last, ..)| *last <= until).collect();
        idle.sort_unstable_by_key(|&(must_stand, last, fresh, place)| goes_calm(defer_mode, calm, must_stand, last, fresh, place));
        let (mut went, states): (Vec<usize>, Vec<_>) = idle.iter().take(over).filter_map(|&(.., i)| Some((i, there[i].take(until)?))).unzip();
        if ahead_stays() && !went.is_empty() {
            let late = |i: usize| there[i].late.load(Ordering::Relaxed);
            let [gone, all] = [went.iter().filter(|&&i| late(i)).count(), (0..there.len()).filter(|&i| late(i)).count()];
            tracing::info!("PC renderer: {} pipelines went, {gone} of them of the {all} for mirrors", went.len());
        }
        remove_indices(&mut there, &mut went, calm);
        lock(&s.there).append(&mut there);
        if !states.is_empty() {
            s.gone.fetch_add(states.len() as u64, Ordering::AcqRel);
            lock(&s.going).push_back((Instant::now(), states));
        }
        now
    }

    /// The names of the pipelines draws wanted since a turn, the latest first.
    pub(crate) fn wanted_since(&self, turn: u32) -> Vec<Name> {
        let mut of: Vec<(u32, Name)> = lock(&self.shared.there).iter().map(|m| (m.last.load(Ordering::Relaxed), m.name)).filter(|(last, _)| *last >= turn.max(1)).collect();
        of.sort_by_key(|(last, _)| std::cmp::Reverse(*last));
        of.into_iter().map(|(_, name)| name).collect()
    }

    /// As [`Self::wanted_since`], returning `None` if `there` is currently locked (non-blocking for clean shutdown).
    pub(crate) fn try_wanted_since(&self, turn: u32) -> Option<Vec<Name>> {
        let there = self.shared.there.try_lock().ok()?;
        let mut of: Vec<(u32, Name)> = there.iter().map(|m| (m.last.load(Ordering::Relaxed), m.name)).filter(|(last, _)| *last >= turn.max(1)).collect();
        of.sort_by_key(|(last, _)| std::cmp::Reverse(*last));
        Some(of.into_iter().map(|(_, name)| name).collect())
    }

    /// What is kept on disk, in words.
    pub(crate) fn kept(&self) -> String {
        self.shared.compiled.as_ref().map_or("nothing is kept on disk".into(), Compiled::line)
    }
}

impl Drop for Pipelines {
    /// What is being made is waited for, what is not begun is given up.
    fn drop(&mut self) {
        let left: Vec<Arc<Made>> = {
            let mut q = lock(&self.shared.queues);
            q.over = true;
            let Queues { now, left_out, ahead, .. } = &mut *q;
            now.drain(..).chain(left_out.drain(..)).chain(ahead.drain()).collect()
        };
        self.shared.work.notify_all();
        for t in self.threads.drain(..) {
            // (One that stands in the driver never ends.)
            if !parked::lost_some() {
                let _ = t.join();
            }
        }
        for made in left {
            if made.begin() {
                made.finish(Err("given up: the renderer ends".to_owned()), false);
            }
        }
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        let state = *self.state.get_mut();
        if !state.is_null() {
            // SAFETY: a box of [`Self::finish`]'s that nobody took.
            drop(unsafe { Box::from_raw(state) });
        }
    }
}

impl Shared {
    fn ask(&self, of: &Pipeline, quad: bool, urgency: u8) -> Arc<Made> {
        let quad = quad && of.compute.is_none();
        let key = key(of, quad);
        let known = lock(&self.all).get(&key).cloned();
        let made = known.unwrap_or_else(|| {
            let name = compiled::name(NAMELESS, &key);
            let fresh = Arc::new(self.describe(of, quad, name).unwrap_or_else(|why| Made::refused(why, name)));
            // (Outside the lock, so two threads may have made the same one: the first in stays.)
            lock(&self.all).entry(key).or_insert(fresh).clone()
        });
        let before = {
            // (Its state is being taken away now, perhaps: that is over, or not begun, with this.)
            let _whole = lock(&made.done);
            made.asked.fetch_max(urgency, Ordering::AcqRel)
        };
        if (beside_first() || pipelines_room()) && urgency == NOW && made.failed().is_none() && (before < BEGUN || made.state.load(Ordering::Acquire).is_null()) {
            self.last_stood_ms.store(self.began.elapsed().as_millis() as u64 + 1, Ordering::Relaxed);
        }
        if before == BEGUN && urgency == NOW && self.yields() {
            let tid = made.worker.load(Ordering::Acquire);
            if tid != 0 && boost_thread_priority(tid) {
                made.boosted.store(true, Ordering::Release);
            }
        }
        if before < urgency {
            if before == NOT_ASKED {
                self.asked.fetch_add(1, Ordering::AcqRel);
                if made.failed().is_some() {
                    self.failed.fetch_add(1, Ordering::AcqRel);
                }
            }
            if made.failed().is_none() {
                // One made ahead so far stands in the other queue too: whoever comes to it second finds it begun.
                let mut q = lock(&self.queues);
                match urgency {
                    NOW => q.now.push_back(made.clone()),
                    LEFT_OUT => {
                        self.left_out.fetch_add(1, Ordering::Relaxed);
                        q.left_out.push_back(made.clone());
                    }
                    _ => q.ahead.push(made.clone(), urgency == BESIDE, beside_first()),
                }
                drop(q);
                self.work.notify_one();
            }
        }
        made
    }

    /// Whether what is made ahead makes way for what a draw stands for, just now.
    fn yields(&self) -> bool {
        self.defer_mode.load(Ordering::Acquire) || self.yields.get().is_some_and(|yields| yields())
    }

    /// Everything but the pipeline state.
    fn describe(&self, of: &Pipeline, quad: bool, name: Name) -> Result<Made, String> {
        let (plan, recipe) = self.recipe(of, quad)?;
        let must_stand = super::defer::must_stand(of, &plan);
        Ok(Made::new(plan, Some(recipe.signature.clone()), recipe.rectangles, Some(recipe), name, must_stand))
    }

    /// What a pipeline reads, and what it is made of: in the form for this card, unless the driver was seen not to take that.
    fn recipe(&self, of: &Pipeline, quad: bool) -> Result<(Arc<Plan>, Recipe), String> {
        let (plan, mut recipe) = self.recipe_of(Programs::of(&self.pack, of, quad)?, of, quad)?;
        if recipe.is_ours() {
            if recipe.stays_out(&self.pack, self.broken.get()) {
                return self.recipe_of(Programs::usual(&self.pack, of, quad)?, of, quad);
            }
            let programs = &recipe.programs;
            nvidia::takes(programs.first.own || matches!(&programs.pixel, Pixel::Of(p) if p.own), programs.pair.is_some());
            recipe.of = Some(Box::new((of.clone(), quad)));
        }
        Ok((plan, recipe))
    }

    /// The driver did not take `recipe`, a form for this card: the usual one, made now and found from now on wherever the pipeline is asked for. (Its views
    /// are bound another way, so it is a pipeline of its own, with a plan of its own.) None: that one was refused as well, for it binds the same and was
    /// tried in the place of ours, or there is nothing to try.
    fn usual_for(&self, recipe: &Recipe, why: &str) -> Option<Arc<Made>> {
        let (of, quad) = &**recipe.of.as_ref()?;
        let (pack, broken) = (&*self.pack, self.broken.get());
        let is_at_ours = recipe.is_at_ours(pack, broken);
        if !is_at_ours && !recipe.stays_out(pack, broken) {
            return None;
        }
        // SAFETY: a plain query. (A device that is gone refuses everything, and so may one on a PC without memory.)
        if super::filling::is_short() || unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            return None;
        }
        let key = key(of, *quad);
        let (plan, usual) = Programs::usual(&self.pack, of, *quad).and_then(|programs| self.recipe_of(programs, of, *quad)).ok()?;
        if usual.stays_out(pack, broken) {
            return None;
        }
        let must_stand = super::defer::must_stand(of, &plan);
        let made = Arc::new(Made::new(plan, Some(usual.signature.clone()), usual.rectangles, Some(usual), compiled::name(NAMELESS, &key), must_stand));
        made.asked.store(NOW, Ordering::Release);
        self.asked.fetch_add(1, Ordering::AcqRel);
        // (Of a pack that came to harm the log says so already.)
        if is_at_ours && !recipe.came_to_harm(pack, broken) {
            nvidia::not_taken(&recipe.programs, "the usual one runs", why);
        }
        self.make_one(&made);
        lock(&self.all).insert(key, made.clone());
        Some(made)
    }

    fn recipe_of(&self, programs: Programs, of: &Pipeline, quad: bool) -> Result<(Arc<Plan>, Recipe), String> {
        let inputs = programs.first.stage == Stage::Vertex && of.graphics.as_ref().is_some_and(|g| !g.inputs.is_empty());
        let mut stages = vec![(programs.first.stage, &*programs.first.bindings)];
        match &programs.pixel {
            Pixel::None => {}
            Pixel::Of(p) => stages.push((p.stage, &p.bindings)),
            Pixel::MaskAlone => stages.push((Stage::Quad, &QUAD_MASK_BINDINGS)),
        }
        let rootsig::Signature { bytes, plan } = rootsig::build(&stages, inputs).map_err(|e| self.wrong(&programs, e))?;
        let mut name = compiled::name(compiled::name(NAMELESS, &key(of, quad)), &bytes);
        let mut graphics = of.graphics.as_ref().map(|g| self.state_of(g, quad));
        if let Some(g) = &mut graphics
            && g.rasterizer.ConservativeRaster != D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF
            && not_conservative_with(of.mesh, card::radeon(), crate::panels::on_wine(), crate::system::ram::on("XIAOHU_NATIVE_RADEON_CABLES"), cables_all())
        {
            g.rasterizer.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF;
            // (Another pipeline than the one with it, which may be kept already.)
            name = compiled::name(name, b"not conservative");
        }
        let (signature, plan) = self.signature(bytes, plan)?;
        let rectangles = if of.graphics.as_ref().is_some_and(|g| g.topology == TOPOLOGY_RECTANGLES) { Rectangles::GeometryStage } else { Rectangles::No };
        let lasting = stages.iter().all(|(_, b)| sampler_places::lasting(&b.static_samplers));
        if !lasting && !self.said.swap(true, Ordering::AcqRel) {
            tracing::warn!("PC renderer: {programs}: a sampler that is not in the list; such pipelines are compiled anew in every run");
        }
        Ok((plan, Recipe { signature, programs, rectangles, graphics, name, lasting, whole: AtomicBool::new(false), of: None }))
    }

    fn wrong(&self, programs: &Programs, why: impl std::fmt::Display) -> String {
        programs.look(&self.pack);
        format!("{programs}: {why}")
    }

    /// The one object of a root signature, and of a plan over it.
    fn signature(&self, bytes: Vec<u8>, plan: Plan) -> Result<(ID3D12RootSignature, Arc<Plan>), String> {
        if rootsig_unlocked() {
            return get_or_insert_outside(&self.signatures, bytes, plan, |bytes| {
                // SAFETY: a root signature D3D12 wrote itself.
                unsafe { self.device.CreateRootSignature(0, bytes) }.map_err(|e| format!("the card refuses a root signature: {e}"))
            });
        }
        let mut all = lock(&self.signatures);
        if !all.contains_key(&bytes) {
            // SAFETY: a root signature D3D12 wrote itself.
            let made = unsafe { self.device.CreateRootSignature(0, &bytes) }.map_err(|e| format!("the card refuses a root signature: {e}"))?;
            all.insert(bytes.clone(), (made, Vec::new()));
        }
        let (signature, plans) = all.get_mut(&bytes).expect("put in above");
        let plan = plan_in(plans, plan);
        Ok((signature.clone(), plan))
    }

    /// The engine's state as the card takes it.
    fn state_of(&self, g: &Graphics, quad: bool) -> Graphics {
        let mut targets = g.targets;
        for f in &mut targets.RTFormats {
            *f = self.formats.target(*f);
        }
        Graphics {
            blend: blend(&g.blend, &g.targets),
            sample_mask: if quad { u32::MAX } else { g.sample_mask },
            inputs: g.inputs.iter().map(|i| Input { format: plain(i.format), ..i.clone() }).collect(),
            topology: if matches!(g.topology, TOPOLOGY_RECTANGLES | TOPOLOGY_QUADS) { D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0 } else { g.topology },
            targets,
            depth_format: plain(g.depth_format),
            ..g.clone()
        }
    }

    /// A thread's work, until it is over.
    fn make_all(&self) {
        crate::system::cores::background();
        let mut behind = false;
        let mut on_slow = crate::system::cores::hybrid_on();
        while let Some((made, turn)) = self.next() {
            let ahead = turn == Turn::Ahead;
            if behind != ahead {
                behind = ahead;
                // The game's own threads go before work nobody waits for.
                // SAFETY: this thread's own priority.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), if behind { THREAD_PRIORITY_BELOW_NORMAL } else { THREAD_PRIORITY_NORMAL }) };
            }
            if crate::system::cores::hybrid_on() && on_slow != ahead {
                on_slow = ahead;
                if ahead {
                    crate::system::cores::background();
                } else {
                    // Both `Turn::Now` (stalled draw) and `Turn::LeftOut` (deferred visible draw) may run on any core.
                    crate::system::cores::clear_preference();
                }
            }
            let at_it = parked::AtIt::with(&made, turn);
            self.make_one(&made);
            drop(at_it);
            if made.boosted.swap(false, Ordering::AcqRel) {
                behind = false;
                on_slow = false;
            }
            self.is_through(turn);
            // (Whoever left the next one to others because too many were at it, or paused Ahead for foreground work.)
            // (All of them too where it is only held off: they may have gone to sleep before that.)
            if turn == Turn::Now && (self.defer_mode.load(Ordering::Relaxed) || self.yields.get().is_some()) {
                self.work.notify_all();
            } else if turn != Turn::Now {
                self.work.notify_one();
            }
        }
    }

    /// A thread is done with one it took in this turn.
    fn is_through(&self, turn: Turn) {
        let mut q = lock(&self.queues);
        match turn {
            Turn::Now => q.at_now = q.at_now.saturating_sub(1),
            Turn::LeftOut => {
                q.at_left_out -= 1;
                self.left_out.fetch_sub(1, Ordering::Relaxed);
            }
            Turn::Ahead => q.at_ahead -= 1,
        }
    }

    /// The first of what somebody stands still for, else of what draws are left out for, else of what is made ahead. Waits for one; none when it is over.
    fn next(&self) -> Option<(Arc<Made>, Turn)> {
        let mut q = lock(&self.queues);
        loop {
            if q.over {
                return None;
            }
            if let Some(made) = q.now.pop_front() {
                q.at_now += 1;
                return Some((made, Turn::Now));
            }
            if q.at_left_out < self.most_left_out
                && let Some(made) = q.left_out.pop_front()
            {
                q.at_left_out += 1;
                return Some((made, Turn::LeftOut));
            }
            let defer_mode = self.yields();
            let room_on = pipelines_room();
            let in_play = self.in_play.get().map_or_else(|| room_on && super::frames::world_drawn(), |f| (defer_mode || room_on) && f());
            if !q.ahead.is_empty() && can_take_ahead(defer_mode, in_play, q.at_now, q.at_left_out, q.at_ahead, self.most_ahead, !q.left_out.is_empty()) {
                if in_play && room_on {
                    let now_ms = self.began.elapsed().as_millis() as u64 + 1;
                    if let Some(left) = room_cooldown_left(self.last_stood_ms.load(Ordering::Relaxed), now_ms, ROOM_COOLDOWN) {
                        self.room_pauses.fetch_add(1, Ordering::Relaxed);
                        q = self.work.wait_timeout(q, left).unwrap_or_else(PoisonError::into_inner).0;
                        continue;
                    }
                }
                if !self.rests(&mut q) {
                    q.at_ahead += 1;
                    return q.ahead.pop().map(|made| (made, Turn::Ahead));
                }
                q = self.work.wait_timeout(q, REST_LOOK).unwrap_or_else(PoisonError::into_inner).0;
                continue;
            }
            q = self.work.wait(q).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Whether what is made ahead is to wait now. (One goes through every [`LONGEST_REST`].)
    fn rests(&self, q: &mut Queues) -> bool {
        if !self.rests.get().is_some_and(|rests| rests()) {
            q.rests = None;
            return false;
        }
        let since = *q.rests.get_or_insert_with(|| {
            super::defer::rests();
            Instant::now()
        });
        let over = since.elapsed() >= LONGEST_REST;
        if over {
            q.rests = Some(Instant::now());
        }
        !over
    }

    fn make_one(&self, made: &Arc<Made>) {
        let Some(recipe) = made.recipe.as_ref() else { return };
        let Some(was) = made.begin_as() else { return };
        let _active = ActiveWorker::enter(&made.worker);
        let now = was == NOW;
        let (began, at_work) = (Instant::now(), AtWork::now());
        // (A panic, whatever it were, must not leave a draw waiting for ever.)
        let make = || recipe.make(&self.device, &self.pack, self.compiled.as_ref(), self.broken.get());
        let tried = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)).unwrap_or_else(|_| Err("its making panicked".to_owned()));
        let mut result = tried();
        // (Windows had nothing left to give. What is only kept goes, and it is asked again: one that failed is not asked for any more in this run.)
        for wait in [100, 400, 1500] {
            if !result.as_ref().is_err_and(|why| for_want_of_memory(why)) || !super::filling::is_short() {
                break;
            }
            super::promise::refused();
            std::thread::sleep(Duration::from_millis(wait));
            result = tried();
            if wait == 1500 && result.as_ref().is_err_and(|why| for_want_of_memory(why)) {
                super::promise::in_vain();
            }
        }
        let micros = began.elapsed().as_micros() as u64;
        // (From disk, and the driver at work for long all the same: [`super::finished::loaded`]. Only what a draw waits for.)
        let work = (now && matches!(result, Ok((_, true)))).then(|| began.elapsed().mul_f64((at_work.share() / 100.0).clamp(0.0, 1.0)));
        if now && began.elapsed() >= LONG && self.long.fetch_add(1, Ordering::AcqRel) < TOLD {
            let from = match &result {
                Ok((_, true)) => "from disk",
                Ok(_) => "compiled",
                Err(_) => "refused",
            };
            // (Whether one waited is not known here where the other form may have drawn instead.)
            let did = if super::relative::on() { "a draw wanted it, which took" } else { "a draw waited" };
            tracing::info!("PC renderer: {}: {did} {:.0} ms for it ({from}); its thread was at work for {:.0} % of that", recipe.programs, micros as f64 / 1000.0, at_work.share());
        }
        if was == LEFT_OUT && began.elapsed() >= LONG && self.long.fetch_add(1, Ordering::AcqRel) < TOLD {
            let took = micros as f64 / 1000.0;
            tracing::info!("PC renderer: {}: draws were left out for it, which took {took:.0} ms; its thread was at work for {:.0} % of that", recipe.programs, at_work.share());
        }
        match &result {
            // (What nobody waits for holds no frame up.)
            Ok((_, false)) if now => slow::spent(On::Compiled, began.elapsed()),
            Ok(_) if began.elapsed() >= LONG && at_work.share() < 50.0 => slow::spent(On::Stood, began.elapsed()),
            _ => {}
        }
        let result = result.map(|(state, from_disk)| {
            if from_disk {
                self.from_disk.fetch_add(1, Ordering::AcqRel);
                self.from_disk_micros.fetch_add(micros, Ordering::AcqRel);
            }
            state
        });
        self.micros.fetch_add(micros, Ordering::AcqRel);
        self.longest_micros.fetch_max(micros, Ordering::AcqRel);
        if let Err(why) = &result
            && let Some(usual) = self.usual_for(recipe, why)
        {
            let _ = made.instead.set(usual);
        }
        let there = result.is_ok();
        if there { &self.made } else { &self.failed }.fetch_add(1, Ordering::AcqRel);
        made.finish_as(result, was == AHEAD, was == BESIDE);
        if there {
            lock(&self.there).push(made.clone());
            if was == AHEAD && recipe.programs.first.stage == Stage::Compute {
                super::shader_bins::prewarm(&self.device, recipe.programs.first.hash, made);
            }
        }
        if let Some(work) = work {
            super::finished::loaded(work);
        }
    }
}

/// Whether the driver's word for a pipeline it did not make may mean that it found no memory: that (`E_OUTOFMEMORY`), or its own fault inside.
pub(super) fn for_want_of_memory(why: &str) -> bool {
    why.contains("0x8007000E") || why.contains("0x887A0020")
}

/// How much of a time a thread has been running, by the processor's own count.
pub(super) struct AtWork {
    thread: u64,
    clock: u64,
}

impl AtWork {
    pub(super) fn now() -> AtWork {
        let mut thread = 0;
        // SAFETY: this thread's own count, and a counter every x64 processor has.
        unsafe {
            QueryThreadCycleTime(GetCurrentThread().0, &mut thread);
            AtWork { thread, clock: std::arch::x86_64::_rdtsc() }
        }
    }

    /// Of a hundred.
    pub(super) fn share(&self) -> f64 {
        let now = AtWork::now();
        100.0 * now.thread.wrapping_sub(self.thread) as f64 / now.clock.wrapping_sub(self.clock).max(1) as f64
    }
}

/// What has to be done of a pipeline before a draw can have it in no time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Missing {
    Nothing,
    /// The first half is kept ([`Compiled`]), the other is not there for this program ([`Finished`]).
    Rest,
    Whole,
    /// The driver's compiler crashes on it ([`Broken`]): nobody makes it.
    Never,
}

/// A pipeline made for [`super::trial`]: how long that took, and what the driver was given for it, if anything.
pub(super) struct Trial {
    pub name: Name,
    pub programs: String,
    pub took: Duration,
    pub given: Option<Vec<u8>>,
    pub state: Option<ID3D12PipelineState>,
}

/// Whether `GetCachedBlob` results are checked for null pointer / zero size and missing blobs are counted (`XIAOHU_NATIVE_PIPELINE_BLOB_GUARD=0` reverts).
fn blob_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("XIAOHU_NATIVE_PIPELINE_BLOB_GUARD").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")))
}

/// Copies `len` bytes from `at` when both are non-empty; returns `None` for a null pointer or zero length.
///
/// # Safety
/// When `!at.is_null() && len > 0`, `at` must be valid for reads of `len` bytes.
unsafe fn blob_bytes(at: *const u8, len: usize) -> Option<Vec<u8>> {
    // SAFETY: caller's contract once non-null and non-empty.
    (!at.is_null() && len > 0).then(|| unsafe { std::slice::from_raw_parts(at, len) }.to_vec())
}

/// What the driver has to keep of a pipeline, as it is now. None if it hands out no blob; of one without a place or without a size there are no bytes, and that
/// counts as not kept, as before ([`Compiled::put`]).
pub(super) fn blob(state: &ID3D12PipelineState) -> Option<Vec<u8>> {
    // SAFETY: plain questions; the bytes are copied while the blob lives.
    unsafe {
        let blob = state.GetCachedBlob().ok()?;
        let (at, len) = (blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        if blob_guard() { Some(blob_bytes(at, len).unwrap_or_default()) } else { Some(std::slice::from_raw_parts(at, len).to_vec()) }
    }
}

/// One program of a pipeline.
struct Shader {
    stage: Stage,
    hash: u64,
    code: Code,
    bindings: Arc<Bindings>,
    /// It is one of [`nvidia::program`]'s.
    own: bool,
}

enum Pixel {
    None,
    Of(Shader),
    /// [`QUAD_MASK_SHADER`].
    MaskAlone,
}

struct Programs {
    first: Shader,
    pixel: Pixel,
    /// The two codes that hand less on between them, on a card that is quicker for it ([`nvidia::pair`]). They bind what `first` and `pixel` do.
    pair: Option<[Code; 2]>,
}

/// The pass that notes where breakable glass is see-through, before it is drawn. On AMD's cards it brings the driver down or stops the card for good: seen
/// on RX 6000 and 9000. Our classic engine leaves it out on RX 7000 too. Car windows may look darker without. (From NOTICE#04, GPL-3.0-or-later: VGLALALA.)
/// An RX 9060 XT's driver (32.0.32031.5009) makes all of its pipelines without a complaint now, but nobody has seen it draw one: `XIAOHU_NATIVE_RADEON_GLASS=1`
/// (off by default) draws it on an RX 9000.
const GLASS: u64 = 0xcad3_ecfd_cdcf_2a7d;

fn draws_glass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_RADEON_GLASS"))
}

/// A pixel program drawn when glass breaks. An RTX 50 can stop for good at it (0x887a0006), when a car crashes or a window is shot: another project's
/// finding on two RTX 5080 (`native/NOTICE.md`), not seen by us. In five players' records it comes in the same frame as two more programs for sprites with
/// the same vertex program; those are still drawn, so it is probably a part of the spray that is missing without it.
const BREAKING_GLASS: u64 = 0xaad4_4729_dfb5_ab59;

/// `XIAOHU_NATIVE_RTX50_SKIP_BROKEN_GLASS=0`: an RTX 50 draws it, too.
fn goes_without_breaking_glass() -> bool {
    static IS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS.get_or_init(|| {
        let asked = crate::system::ram::on("XIAOHU_NATIVE_RTX50_SKIP_BROKEN_GLASS");
        let is = leaves_glass_out(super::arch::arch(), crate::panels::on_wine(), asked);
        if is {
            tracing::info!("PC renderer: an RTX 50: one of the programs for breaking glass is left out, for it can stop such a card (XIAOHU_NATIVE_RTX50_SKIP_BROKEN_GLASS=0: not)");
        }
        is
    })
}

fn leaves_glass_out(arch: super::arch::Arch, wine: bool, asked: bool) -> bool {
    asked && !wine && arch == super::arch::Arch::Blackwell
}

/// The same pass for the glass of car lamps. With it the lamps sparkle on Radeons; the glass itself is drawn by other programs and stays. On an RX 9000 that
/// was the compiler, which lost half of the movement of all glass on its way to the upscaler (`emit/bitcode/opt/halves.rs`): without that fault they are
/// still, and with the pass they have their reflections and their frosted plastic.
const LAMP_GLASS: u64 = 0x3f1c_61d9_54b4_6f31;
/// A mesh program over which RX 9000 cards were lost. (These two as in our classic engine.) Why is not known: neither it nor the three pixel programs drawn
/// with it have a computed row (`emit/lower/radeon.rs`, `row_within`), and its own code is the same with the cures. An RX 9060 XT has drawn it in a few runs.
const LOSES_RX_9000: u64 = 0x06a8_af4c_9121_76a2;

/// Whether an RX 9000 goes without `hash`, [`LAMP_GLASS`] or [`LOSES_RX_9000`]. By itself an RX 9060 XT draws the former, the one card on which it has been
/// seen without its fault; the others leave it out as before, and all leave out the latter. `XIAOHU_NATIVE_RADEON_LEAVE_OUT=0` draws both on any RX 9000 (for
/// a test), `1` leaves both out on an RX 9060 XT too. Where the programs are made without the cures (`XIAOHU_NATIVE_RADEON_CURES=0`) both are left out
/// whatever it says.
fn leave_out_more(hash: u64) -> bool {
    static WORDS: std::sync::OnceLock<(Option<bool>, bool)> = std::sync::OnceLock::new();
    let (said, cures) = *WORDS.get_or_init(|| {
        let said = std::env::var_os("XIAOHU_NATIVE_RADEON_LEAVE_OUT").map(|_| xiaohu_native_core::switch::on("XIAOHU_NATIVE_RADEON_LEAVE_OUT"));
        (said, xiaohu_native_core::switch::default_on("XIAOHU_NATIVE_RADEON_CURES"))
    });
    leaves_out_more(hash, said, card::is_rx_9060(), cures)
}

/// One line for the log, on an RX 9000 under Windows: so a tester's log says which of the two it was.
pub(super) fn say_what_an_rx_9000_draws() {
    if card::rx_9000() && !crate::panels::on_wine() {
        let [lamps, mesh] = [LAMP_GLASS, LOSES_RX_9000].map(|hash| if leave_out_more(hash) { "left out" } else { "drawn" });
        tracing::info!("PC renderer: an RX 9000: the glass of lamps (3f1c61d954b46f31) is {lamps}, the mesh program 06a8af4c912176a2 is {mesh} (XIAOHU_NATIVE_RADEON_LEAVE_OUT=0: both drawn, 1: both left out)");
    }
}

fn leaves_out_more(hash: u64, said: Option<bool>, rx_9060: bool, cures: bool) -> bool {
    !cures || said.unwrap_or(!(rx_9060 && hash == LAMP_GLASS))
}

/// The mesh program of cables. The engine asks for conservative rasterization in one of its pipelines, and RX 6000 and RX 7000 cards are lost in its draws.
const CABLES: u64 = 0x38ad_582f_523f_d7cf;
/// The same cables in the shadows of lamps, drawn with conservative rasterization as well.
const CABLES_SHADOW: u64 = 0x32c5_e0e6_2380_b489;
/// The pixel program of stadium seats and small nearby props that can freeze RX 7000 cards in the stadium mission.
const STADIUM_SEATS: u64 = 0xb564_0b10_7548_3a54;

/// `XIAOHU_NATIVE_RADEON_CABLES_ALL=1` (off by default): also strip conservative rasterization from cable lamp shadows and on RX 6000 cards.
fn cables_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_RADEON_CABLES_ALL"))
}

/// `XIAOHU_NATIVE_RADEON_SKIP_SEATS=1` (off by default): leave out the stadium seats pixel program on RX 7000 under Windows.
fn skip_seats() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_RADEON_SKIP_SEATS"))
}

/// Whether the pipelines of mesh program `mesh` are made without the conservative rasterization the engine asks for. Cables far away get a little thinner.
/// (As in our classic engine; AMD's own driver, under Windows. `asked`: `XIAOHU_NATIVE_RADEON_CABLES`, `0`: as the engine asks.)
fn not_conservative(mesh: Option<u64>, card: Option<Radeon>, wine: bool, asked: bool) -> bool {
    not_conservative_with(mesh, card, wine, asked, false)
}

/// As [`not_conservative`], with `all` (`XIAOHU_NATIVE_RADEON_CABLES_ALL`) covering cable lamp shadows and RX 6000 cards as well.
fn not_conservative_with(mesh: Option<u64>, card: Option<Radeon>, wine: bool, asked: bool, all: bool) -> bool {
    if !asked || wine {
        return false;
    }
    if all {
        matches!(card, Some(Radeon::Rdna2 | Radeon::Rdna3)) && matches!(mesh, Some(CABLES | CABLES_SHADOW))
    } else {
        card == Some(Radeon::Rdna3) && mesh == Some(CABLES)
    }
}

/// Whether the renderer's card goes without the program `hash`. `rx_9000`: it is one of those for sure. (Under Windows AMD's own driver has trouble with
/// all three; under Wine there is another, and there the glass alone, which RX 7000 cards draw.)
fn left_out(hash: u64, card: Option<Radeon>, rx_9000: bool, wine: bool) -> bool {
    left_out_with(hash, card, rx_9000, wine, false, false)
}

/// As [`left_out`], with `seats` (`XIAOHU_NATIVE_RADEON_SKIP_SEATS`) leaving out [`STADIUM_SEATS`] on RX 7000 under Windows,
/// and `more` ([`leave_out_more`]) the two programs an RX 9000 can draw since its compiler's faults are cured.
fn left_out_with(hash: u64, card: Option<Radeon>, rx_9000: bool, wine: bool, seats: bool, more: bool) -> bool {
    match hash {
        GLASS => card.is_some() && (!wine || card != Some(Radeon::Rdna3)),
        LAMP_GLASS => card.is_some() && (!rx_9000 || more) && !wine,
        LOSES_RX_9000 => rx_9000 && more && !wine,
        STADIUM_SEATS => seats && card == Some(Radeon::Rdna3) && !wine,
        _ => false,
    }
}

/// By name, for a message.
impl std::fmt::Display for Programs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {:016x}", super::pack::name(self.first.stage), self.first.hash)?;
        match &self.pixel {
            Pixel::None => Ok(()),
            Pixel::Of(p) => write!(f, " with {} {:016x}", super::pack::name(p.stage), p.hash),
            Pixel::MaskAlone => f.write_str(" with the quad mask alone"),
        }
    }
}

impl Programs {
    /// In the form this card runs fastest, if its pack has one.
    fn of(pack: &Pack, p: &Pipeline, quad: bool) -> Result<Self, String> {
        Self::chosen(pack, p, quad, true)
    }

    /// As every card runs them.
    fn usual(pack: &Pack, p: &Pipeline, quad: bool) -> Result<Self, String> {
        Self::chosen(pack, p, quad, false)
    }

    fn chosen(pack: &Pack, p: &Pipeline, quad: bool, ours: bool) -> Result<Self, String> {
        let (stage, hash) = match (p.compute, p.mesh, p.vertex) {
            (Some(h), None, None) if p.pixel.is_none() => (Stage::Compute, h),
            (None, Some(h), None) if p.graphics.is_some() => (Stage::Mesh, h),
            (None, None, Some(h)) if p.graphics.is_some() => (Stage::Vertex, h),
            _ => return Err("a description that is neither a compute program nor one first program with its graphics state".to_owned()),
        };
        // (What a pipeline binds follows from the forms chosen here, so all of the choice is made here.)
        let shader = |stage, hash, own: Option<Program>| {
            let is_own = own.is_some();
            own.map_or_else(|| pack.program(hash, stage), Ok).map(|p| Shader { stage, hash, code: p.code, bindings: p.bindings, own: is_own })
        };
        if let (Some(m), Some(h), false, true) = (p.mesh, p.pixel, quad, ours)
            && let Some(nvidia::Pair { codes, stands: [first, pixel] }) = nvidia::pair(pack, m, h)
        {
            return Ok(Self { first: shader(Stage::Mesh, m, first)?, pixel: Pixel::Of(shader(Stage::Pixel, h, pixel)?), pair: Some(codes) });
        }
        let form = |hash, stage, behind| if ours { nvidia::program(pack, hash, stage, behind) } else { None };
        let first = shader(stage, hash, form(hash, stage, None))?;
        let pixel = match p.pixel {
            Some(h) => {
                let stage = if quad { Stage::Quad } else { Stage::Pixel };
                Pixel::Of(shader(stage, h, form(h, stage, p.mesh))?)
            }
            None if quad => Pixel::MaskAlone,
            None => Pixel::None,
        };
        // Where such a one does not fit the other program, both are the usual ones: those may have joined forms, which bind what they do.
        if let Pixel::Of(of) = &pixel
            && (first.own || of.own)
            && values::misfit(&values::handed_on(&first.code)?, &values::taken(&of.code)?, stage == Stage::Mesh).is_some()
        {
            let pixel = Pixel::Of(shader(of.stage, of.hash, None)?);
            return Ok(Self { first: shader(stage, hash, None)?, pixel, pair: None });
        }
        Ok(Self { first, pixel, pair: None })
    }

    /// Has the pack look whether these are what was written in it, for something is wrong with them.
    fn look(&self, pack: &Pack) {
        pack.look_at(&self.first.code);
        self.pair.iter().flatten().for_each(|code| pack.look_at(code));
        if self.first.stage == Stage::Mesh {
            joined::of(pack, self.first.hash).iter().for_each(|code| pack.look_at(code));
        }
        if let Pixel::Of(p) = &self.pixel {
            pack.look_at(&p.code);
            pack.joined(p.hash, p.stage).iter().for_each(|code| pack.look_at(code));
        }
    }

    /// The code of the first program and of the pixel program, in the forms that fit each other. An error says what does not.
    fn code(&self, pack: &Pack) -> Result<(Code, Option<Taken>), String> {
        match &self.pair {
            Some([first, pixel]) => Ok((first.clone(), Some(Taken::Of(pixel.clone())))),
            None => self.unpaired(pack),
        }
    }

    fn unpaired(&self, pack: &Pack) -> Result<(Code, Option<Taken>), String> {
        let first = &self.first;
        let mesh = first.stage == Stage::Mesh;
        let pixel = match &self.pixel {
            Pixel::None => return Ok((first.code.clone(), None)),
            Pixel::Of(p) => Taken::Of(p.code.clone()),
            Pixel::MaskAlone => Taken::MaskAlone,
        };
        let Some(why) = values::misfit(&values::handed_on(&first.code)?, &values::taken(&pixel)?, mesh) else {
            return Ok((first.code.clone(), Some(pixel)));
        };
        // A mesh program that hands on too much for its usual form: the one joined with this pixel program.
        let forms = if mesh { joined::of(pack, first.hash) } else { Vec::new() };
        if forms.is_empty() {
            return Err(why);
        }
        let Pixel::Of(p) = &self.pixel else { return Err(why) };
        let pixel = pack.joined(p.hash, p.stage).unwrap_or_else(|| p.code.clone());
        let taken = values::taken(&pixel)?;
        // (One joined with another may fit it too, and hands on values nobody takes: its own has the fewest.)
        let mut own: Option<(usize, Code)> = None;
        for code in forms {
            let handed = values::handed_on(&code)?;
            if values::misfit(&handed, &taken, true).is_none() && own.as_ref().is_none_or(|o| handed.len() < o.0) {
                own = Some((handed.len(), code));
            }
        }
        own.map(|(_, code)| (code, Some(Taken::Of(pixel)))).ok_or_else(|| format!("no joined form of the mesh program fits; its usual form: {why}"))
    }
}

/// The pixel program's code.
enum Taken {
    Of(Code),
    MaskAlone,
}

impl std::ops::Deref for Taken {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Of(code) => code,
            Self::MaskAlone => QUAD_MASK_SHADER,
        }
    }
}

/// Snapshot of a graphics pipeline's fixed state and first-stage bytecode for building a pixel-shader stand-in on a background thread.
pub(super) struct PixelStandInOrder {
    signature: ID3D12RootSignature,
    first_stage: Stage,
    first_code: Code,
    rectangles: Rectangles,
    graphics: Graphics,
    pixel: &'static [u8],
}

impl PixelStandInOrder {
    /// Builds the D3D12 graphics pipeline state matching the stock pipeline's root signature, first stage, geometry stage, and fixed state.
    pub(super) fn make(&self, device: &ID3D12Device) -> Result<ID3D12PipelineState, String> {
        let device: ID3D12Device2 = device.cast().map_err(|e| format!("the device is no ID3D12Device2: {e}"))?;
        let mut stream = Stream::default();
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, self.signature.as_raw());
        let first_is = match self.first_stage {
            Stage::Mesh => D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS,
            _ => D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS,
        };
        stream.add(first_is, bytecode(&self.first_code));
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, bytecode(self.pixel));
        if self.rectangles == Rectangles::GeometryStage {
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, bytecode(rectangles::stage(&self.first_code)?));
        }
        let g = &self.graphics;
        let mut inputs = Vec::new();
        if self.first_stage == Stage::Vertex {
            inputs = g.inputs.iter().map(element).collect();
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: inputs.as_ptr(), NumElements: inputs.len() as u32 });
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE, g.strip_cut);
        }
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, g.blend);
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, g.sample_mask);
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.rasterizer);
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, g.depth);
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE(g.topology));
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets);
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format);
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples);
        let desc = D3D12_PIPELINE_STATE_STREAM_DESC { SizeInBytes: size_of_val(&stream.0[..]), pPipelineStateSubobjectStream: stream.0.as_mut_ptr().cast() };
        // SAFETY: all subobjects and bytecode/input descriptors remain live until `CreatePipelineState` returns.
        let made = unsafe { device.CreatePipelineState(&desc) };
        drop(inputs);
        made.map_err(|e| format!("the card refuses it: {e}"))
    }
}
/// What a pipeline state is made of.
struct Recipe {
    signature: ID3D12RootSignature,
    programs: Programs,
    rectangles: Rectangles,
    /// As the card takes it ([`Shared::state_of`]). None for a compute program.
    graphics: Option<Graphics>,
    /// A name for the description and the root signature; with those of the codes it is what the pipeline is kept under.
    name: Name,
    /// What is compiled in one run is of use in the next ([`sampler_places`]).
    lasting: bool,
    /// The driver's compiler crashed on it without what its pixel program does not read: it stays whole ([`meshtrim`]).
    whole: AtomicBool,
    /// Of what it is a form for this card ([`Self::is_ours`]), to make the usual one of should the driver not take it.
    of: Option<Box<(Pipeline, bool)>>,
}

impl Recipe {
    /// Whether something in it is no usual form ([`nvidia`]).
    fn is_ours(&self) -> bool {
        let programs = &self.programs;
        programs.first.own || programs.pair.is_some() || matches!(&programs.pixel, Pixel::Of(p) if p.own)
    }

    /// Whether the driver does not take it, nor what else the pack has with the same bindings.
    fn stays_out(&self, pack: &Pack, broken: Option<&Broken>) -> bool {
        self.lasting && broken.is_some_and(|b| self.code(pack, broken).is_ok_and(|(_, _, name, _)| b.has(name)))
    }

    /// Whether one of these codes is a form for this card. (In the place of one there may be the usual one, in the same pipeline: [`Self::code`].)
    fn holds_ours(&self, first: &[u8], pixel: Option<&[u8]>) -> bool {
        let programs = &self.programs;
        let is = |ours: &Code, code: Option<&[u8]>| code == Some(&**ours);
        programs.pair.as_ref().is_some_and(|[a, b]| is(a, Some(first)) && is(b, pixel))
            || (programs.first.own && is(&programs.first.code, Some(first)))
            || matches!(&programs.pixel, Pixel::Of(p) if p.own && is(&p.code, pixel))
    }

    /// Whether what is made of it now is a form for this card. (Where nothing can be, the usual one is worth a try.)
    fn is_at_ours(&self, pack: &Pack, broken: Option<&Broken>) -> bool {
        self.is_ours() && self.code(pack, broken).map_or(true, |(first, pixel, ..)| self.holds_ours(&first, pixel.as_deref()))
    }

    /// Whether what is made of it now is not what was written in the pack.
    fn came_to_harm(&self, pack: &Pack, broken: Option<&Broken>) -> bool {
        self.code(pack, broken).is_ok_and(|(first, pixel, ..)| pack.came_to_harm(&first) || matches!(&pixel, Some(Taken::Of(code)) if pack.came_to_harm(code)))
    }

    /// The pipeline, and whether the driver had made it before and only had to be given that back.
    fn make(&self, device: &ID3D12Device2, pack: &Pack, compiled: Option<&Compiled>, broken: Option<&Broken>) -> Result<(ID3D12PipelineState, bool), String> {
        let tried = Cell::new(None);
        let make = || {
            if self.is_left_out() {
                return Err("the driver does not come back from it on this card, so it is left out".into());
            }
            let (first, pixel, name, _) = self.code(pack, broken)?;
            tried.set(Some(name));
            if self.lasting && broken.is_some_and(|b| b.has(name)) {
                return Err(format!("this driver's compiler crashes on it, so it is left out ({name:032x})"));
            }
            parked::hands(name);
            let Some(compiled) = compiled.filter(|_| self.lasting) else { return Ok((self.make_of(device, &first, pixel.as_deref(), None)?, false)) };
            if let Some(blob) = compiled.get(name) {
                if let Ok(state) = self.make_of(device, &first, pixel.as_deref(), Some(&blob)) {
                    return Ok((state, true));
                }
                compiled.refused();
            }
            let made = self.compile(device, &first, pixel.as_deref(), compiled, broken, name);
            if let Err(why) = &made {
                self.refused(device, pack, broken, (&first, pixel.as_ref(), name), why);
            }
            made.map(|state| (state, false))
        };
        loop {
            match make() {
                Err(why) if !self.has_another(pack, broken, tried.take()) => return Err(self.wrong(pack, &why)),
                Err(_) => {}
                made => return made,
            }
        }
    }

    /// `tried` did not become anything. If it has just gone on the list there may be another form of the program behind it. (Each time round one more is on
    /// the list, so this ends.)
    fn has_another(&self, pack: &Pack, broken: Option<&Broken>, tried: Option<Name>) -> bool {
        tried.is_some_and(|tried| self.code(pack, broken).is_ok_and(|(_, _, name, is)| is && name != tried && !broken.is_some_and(|b| b.has(name))))
    }

    /// The driver refused pipeline `name`, made of these codes. Where there is something else that binds the same, that is taken from now on: the two
    /// programs as they are without a pair's, the usual one beside ours, or the plain form. With this card, driver and build of Direct3D, for the list is of
    /// those. And a form for this card goes on it in any case: what stands behind that is a pipeline of its own ([`Shared::usual_for`]). A usual one
    /// that has nothing behind it does not: it may have been refused for something that is not there the next time, and every card runs it. (AMD's driver
    /// alone is not asked for such a one again: each start would, and each draw of the game's that wants it.)
    fn refused(&self, device: &ID3D12Device2, pack: &Pack, broken: Option<&Broken>, (first, pixel, name): (&Code, Option<&Taken>, Name), why: &str) {
        let of = &self.programs.first;
        let ours = self.holds_ours(first, pixel.map(|p| &**p));
        let instead = match &self.programs.pair {
            Some([a, b]) => (**a == **first && pixel.is_some_and(|p| **p == **b)).then_some("the form of its programs without a pair's"),
            None if *of.code != **first => None,
            None if pack.usual_instead(of.hash, of.stage, first).is_some() => Some("its usual form"),
            None => (!of.own && pack.plain(of.hash, of.stage).is_some()).then_some("its plain form"),
        };
        let alone = instead.is_none() && !ours;
        if alone && !(super::filling::amds_compiler() && !for_want_of_memory(why)) {
            return;
        }
        // SAFETY: a plain query. (A device that is gone refuses everything.)
        let Some(broken) = broken.filter(|_| !super::filling::is_short() && unsafe { device.GetDeviceRemovedReason() }.is_ok()) else { return };
        // (The next start makes the pack anew, and has the same name for what is whole then.)
        let codes = [Some(first), pixel.and_then(|p| if let Taken::Of(code) = p { Some(code) } else { None })];
        if codes.iter().flatten().any(|code| pack.came_to_harm(code)) {
            return codes.iter().flatten().for_each(|code| pack.look_at(code));
        }
        if alone {
            if !broken.has(name) {
                tracing::warn!("PC renderer: the driver refuses {} ({why}), and is not asked again ({name:032x})", self.programs);
                broken.add_refused(name, &self.programs.to_string(), why);
            }
            return;
        }
        broken.add(name, &format!("{}{}", self.programs, if ours { nvidia::IN_THIS_FORM } else { "" }));
        match instead {
            Some(form) if ours => nvidia::not_taken(&self.programs, &format!("{form} is made ({name:032x})"), why),
            Some(form) => tracing::warn!("PC renderer: the driver refuses {}, so {form} is made ({name:032x})", self.programs),
            // (Whoever makes the usual one says so.)
            None => {}
        }
    }

    /// What it is made of, and the name it is kept under. In the place of one this driver cannot compile it is another form of the program (then
    /// `true`): the same without what [`meshtrim`] does; of one of ours ([`super::renewed`], [`nvidia`]) the pack's own; else the plain one, if the pack
    /// has it.
    fn code(&self, pack: &Pack, broken: Option<&Broken>) -> Result<(Code, Option<Taken>, Name, bool), String> {
        let (first, pixel) = self.programs.code(pack)?;
        let name = self.name_with(&first, pixel.as_deref());
        if self.lasting && broken.is_some_and(|b| b.has(name)) {
            if self.trims(&first, pixel.as_deref()) {
                self.whole.store(true, Ordering::Relaxed);
                let name = self.name_with(&first, pixel.as_deref());
                if !broken.is_some_and(|b| b.has(name)) {
                    return Ok((first, pixel, name, true));
                }
            }
            if self.programs.pair.is_some() {
                let (first, pixel) = self.programs.unpaired(pack)?;
                let name = self.name_with(&first, pixel.as_deref());
                return Ok((first, pixel, name, true));
            }
            let of = &self.programs.first;
            // (The plain form binds what the usual one does. One of ours that binds something else would run it with the wrong views.)
            let plain = || if of.own { None } else { pack.plain(of.hash, of.stage) };
            if let Some(own) = pack.own(of.hash, of.stage, &first).or_else(|| pack.usual_instead(of.hash, of.stage, &first)).or_else(plain) {
                let name = self.name_with(&own, pixel.as_deref());
                return Ok((own, pixel, name, true));
            }
        }
        Ok((first, pixel, name, false))
    }

    /// See [`left_out`].
    fn is_left_out(&self) -> bool {
        let goes_without = |hash| {
            if hash == GLASS && card::rx_9000() && !crate::panels::on_wine() && draws_glass() {
                return false;
            }
            left_out_with(hash, card::radeon(), card::rx_9000(), crate::panels::on_wine(), skip_seats(), leave_out_more(hash)) || hash == BREAKING_GLASS && goes_without_breaking_glass()
        };
        goes_without(self.programs.first.hash) || matches!(&self.programs.pixel, Pixel::Of(p) if goes_without(p.hash))
    }

    /// Whether it would be that other form now.
    #[cfg(test)]
    fn is_own(&self, pack: &Pack, broken: Option<&Broken>) -> bool {
        self.code(pack, broken).is_ok_and(|(.., own)| own)
    }

    /// `finished`: none where nobody knows what Windows has; then what is kept is all there is.
    fn missing(&self, name: Name, compiled: &Compiled, finished: Option<&Finished>, broken: Option<&Broken>) -> Missing {
        match (compiled.has(name), finished.is_none_or(|f| f.has(name))) {
            _ if !self.lasting => Missing::Nothing,
            _ if self.is_left_out() => Missing::Never,
            _ if broken.is_some_and(|b| b.has(name)) => Missing::Never,
            (true, true) => Missing::Nothing,
            (true, false) => Missing::Rest,
            (false, _) => Missing::Whole,
        }
    }

    /// Has the driver do what is missing. `Ok(false)`: nothing was, or it never will be made.
    fn keep(&self, s: &Shared, compiled: &Compiled, begins: &mut dyn FnMut(Name, &dyn std::fmt::Display)) -> Result<bool, String> {
        let (device, finished) = (&s.device, s.finished.get());
        let tried = Cell::new(None);
        let mut keep = || -> Result<bool, String> {
            let (first, pixel, name, _) = self.code(&s.pack, s.broken.get())?;
            tried.set(Some(name));
            let missing = self.missing(name, compiled, finished, s.broken.get());
            if matches!(missing, Missing::Nothing | Missing::Never) {
                return Ok(false);
            }
            begins(name, &self.programs);
            // (One that waits to be written cannot be read yet: it has only just been compiled.)
            let half = if missing == Missing::Rest { compiled.get(name) } else { None };
            if half.is_none_or(|half| self.make_of(device, &first, pixel.as_deref(), Some(&half)).is_err()) {
                let made = self.compile(device, &first, pixel.as_deref(), compiled, s.broken.get(), name);
                if let Err(why) = &made {
                    self.refused(device, &s.pack, s.broken.get(), (&first, pixel.as_ref(), name), why);
                }
                made?;
            }
            finished.inspect(|f| f.add(name));
            Ok(true)
        };
        loop {
            match keep() {
                Err(why) if !self.has_another(&s.pack, s.broken.get(), tried.take()) => return Err(self.wrong(&s.pack, &why)),
                Err(_) => {}
                kept => return kept,
            }
        }
    }

    fn wrong(&self, pack: &Pack, why: &str) -> String {
        self.programs.look(pack);
        super::record::refused(&self.programs, why);
        format!("{}: {why}", self.programs)
    }

    fn compile(&self, device: &ID3D12Device2, first: &[u8], pixel: Option<&[u8]>, compiled: &Compiled, broken: Option<&Broken>, name: Name) -> Result<ID3D12PipelineState, String> {
        let began = Awake::now();
        let _now = broken.map(|broken| broken.compiling(name, &self.programs));
        let state = self.make_of(device, first, pixel, None).inspect_err(|why| {
            // SAFETY: a plain query. (A device that is gone refuses everything.)
            if let Some(broken) = broken.filter(|_| began.elapsed() >= too_long() && !super::filling::is_tight() && unsafe { device.GetDeviceRemovedReason() }.is_ok()) {
                tracing::warn!("PC renderer: the driver gave up on this pipeline after {:.0} s, so it is not tried again: {name:032x} {}: {why}", began.elapsed().as_secs_f64(), self.programs);
                broken.add(name, &self.programs.to_string());
            }
        })?;
        // (Where the driver hands out no blob at all nothing is counted, as before: then its own files are what the preparation is for.)
        if let Some(blob) = blob(&state) {
            compiled.put(name, blob);
        }
        Ok(state)
    }

    fn name_with(&self, first: &[u8], pixel: Option<&[u8]>) -> Name {
        let name = compiled::name(self.name, mark(first));
        let name = pixel.map_or(name, |p| compiled::name(name, mark(p)));
        // (What is left out of the two follows from them, and need not be worked out to know the name.)
        let name = if self.trims(first, pixel) { compiled::name(name, meshtrim::version()) } else { name };
        // (The stage between them is ours, and may change from one version of this program to the next.)
        let between = if self.rectangles == Rectangles::GeometryStage { rectangles::stage(first).ok() } else { None };
        between.map_or(name, |stage| compiled::name(name, mark(stage)))
    }

    /// Whether the mesh program hands on so much that is not read that the card would hold more of its groups without ([`meshtrim`]).
    fn trims(&self, first: &[u8], pixel: Option<&[u8]>) -> bool {
        self.programs.first.stage == Stage::Mesh && nvidia::trims(self.programs.first.hash) && !self.whole.load(Ordering::Relaxed) && pixel.is_some_and(|pixel| meshtrim::may(first, pixel))
    }

    /// The pipeline state with these two codes for the programs, and what the driver made of it before, if that is known.
    fn make_of(&self, device: &ID3D12Device2, first: &[u8], pixel: Option<&[u8]>, before: Option<&[u8]>) -> Result<ID3D12PipelineState, String> {
        #[cfg(test)]
        super::broken::tests::crash_on_purpose(&self.programs);
        if let Some([first, pixel]) = pixel.filter(|_| self.trims(first, pixel)).and_then(|pixel| meshtrim::trim(first, pixel)) {
            // SAFETY: as below.
            match self.described(&first, Some(&pixel), before, |desc| unsafe { device.CreatePipelineState(desc) }) {
                Err(why) if before.is_none() => tracing::warn!("PC renderer: {} stays as it is, for without what nothing reads the driver refuses it: {why}", self.programs),
                // (What is kept under its name may be the whole one, which the driver took in an earlier run.)
                Err(_) => {}
                made => return made,
            }
        }
        // SAFETY: a description that is whole while this is asked.
        self.described(first, pixel, before, |desc| unsafe { device.CreatePipelineState(desc) })
    }

    /// Has `make` make it by its description.
    fn described<F>(&self, first: &[u8], pixel: Option<&[u8]>, before: Option<&[u8]>, make: F) -> Result<ID3D12PipelineState, String>
    where
        F: FnOnce(&D3D12_PIPELINE_STATE_STREAM_DESC) -> windows::core::Result<ID3D12PipelineState>,
    {
        let mut stream = Stream::default();
        stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, self.signature.as_raw());
        if let Some(b) = before {
            let blob = D3D12_CACHED_PIPELINE_STATE { pCachedBlob: b.as_ptr().cast(), CachedBlobSizeInBytes: b.len() };
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO, blob);
        }
        let first_is = match self.programs.first.stage {
            Stage::Compute => D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS,
            Stage::Mesh => D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS,
            _ => D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS,
        };
        stream.add(first_is, bytecode(first));
        // (What the stream points at besides the codes lives until the pipeline is made.)
        let mut inputs = Vec::new();
        if let Some(g) = &self.graphics {
            if let Some(pixel) = pixel {
                stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, bytecode(pixel));
            }
            if self.rectangles == Rectangles::GeometryStage {
                stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, bytecode(rectangles::stage(first)?));
            }
            if self.programs.first.stage == Stage::Vertex {
                inputs = g.inputs.iter().map(element).collect();
                stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: inputs.as_ptr(), NumElements: inputs.len() as u32 });
                stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE, g.strip_cut);
            }
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, g.blend);
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, g.sample_mask);
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.rasterizer);
            // (The newer of the two forms: it alone has the test against depth bounds.)
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, g.depth);
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE(g.topology));
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets);
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format);
            stream.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples);
        }
        let desc = D3D12_PIPELINE_STATE_STREAM_DESC { SizeInBytes: size_of_val(&stream.0[..]), pPipelineStateSubobjectStream: stream.0.as_mut_ptr().cast() };
        // (Whole parts in the layout the call asks for; what they point at, code, names, elements and the root signature, lives on until after it.)
        let made = make(&desc);
        drop(inputs);
        made.map_err(|e| format!("the card refuses it: {e}"))
    }
}

/// What tells one program's code from every other: the sum a container has in it of all the rest. (One without is taken whole.)
fn mark(code: &[u8]) -> &[u8] {
    match code.get(4..20) {
        Some(sum) if sum.iter().any(|&b| b != 0) => sum,
        _ => code,
    }
}

fn bytecode(code: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() }
}

fn element(i: &Input) -> D3D12_INPUT_ELEMENT_DESC {
    D3D12_INPUT_ELEMENT_DESC {
        SemanticName: PCSTR(i.name.as_ptr()),
        SemanticIndex: i.index,
        Format: i.format,
        InputSlot: i.slot,
        AlignedByteOffset: i.offset,
        InputSlotClass: if i.per_instance { D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA } else { D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA },
        InstanceDataStepRate: i.step,
    }
}

/// A pipeline state stream: one part after the other, each its type and then its value, each part at a multiple of eight bytes.
#[derive(Default)]
struct Stream(Vec<u64>);

impl Stream {
    fn add<T: Copy>(&mut self, kind: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, value: T) {
        #[repr(C, align(8))]
        struct Part<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);
        const { assert!(align_of::<Part<T>>() == 8) }
        let at = self.0.len();
        self.0.resize(at + size_of::<Part<T>>() / 8, 0);
        // SAFETY: the room just made, of the part's size (a multiple of its alignment) and aligned as it is. (Each on its own: what lies
        // between the two stays nought.)
        unsafe {
            let part = self.0.as_mut_ptr().add(at).cast::<Part<T>>();
            (&raw mut (*part).0).write(kind);
            (&raw mut (*part).1).write(value);
        }
    }
}

fn whole_numbers(f: DXGI_FORMAT) -> bool {
    matches!(
        f,
        DXGI_FORMAT_R32G32B32A32_UINT
            | DXGI_FORMAT_R32G32B32A32_SINT
            | DXGI_FORMAT_R32G32B32_UINT
            | DXGI_FORMAT_R32G32B32_SINT
            | DXGI_FORMAT_R16G16B16A16_UINT
            | DXGI_FORMAT_R16G16B16A16_SINT
            | DXGI_FORMAT_R32G32_UINT
            | DXGI_FORMAT_R32G32_SINT
            | DXGI_FORMAT_R10G10B10A2_UINT
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SINT
            | DXGI_FORMAT_R16G16_UINT
            | DXGI_FORMAT_R16G16_SINT
            | DXGI_FORMAT_R32_UINT
            | DXGI_FORMAT_R32_SINT
            | DXGI_FORMAT_R8G8_UINT
            | DXGI_FORMAT_R8G8_SINT
            | DXGI_FORMAT_R16_UINT
            | DXGI_FORMAT_R16_SINT
            | DXGI_FORMAT_R8_UINT
            | DXGI_FORMAT_R8_SINT
    )
}

/// The engine's blend state as D3D12 takes it. It refuses two things the console passes over:
///
/// * blending enabled for a target of whole numbers. The console writes such a target as it is; so do we, and the others keep their state;
/// * the pixel program's second output as a blend factor (`SRC1`) while a target behind the only one has blending enabled.
fn blend(engine: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    let mut out = *engine;
    if !out.IndependentBlendEnable.as_bool() {
        out.RenderTarget = [engine.RenderTarget[0]; 8];
    }
    let used = targets.NumRenderTargets.min(8) as usize;
    let whole = |i: &usize| whole_numbers(targets.RTFormats[*i]) && out.RenderTarget[*i].BlendEnable.as_bool();
    let unblended: Vec<usize> = (0..used).filter(whole).collect();
    let first = &out.RenderTarget[0];
    let second_output = |f| matches!(f, D3D12_BLEND_SRC1_COLOR | D3D12_BLEND_INV_SRC1_COLOR | D3D12_BLEND_SRC1_ALPHA | D3D12_BLEND_INV_SRC1_ALPHA);
    let two_outputs = first.BlendEnable.as_bool() && [first.SrcBlend, first.DestBlend, first.SrcBlendAlpha, first.DestBlendAlpha].into_iter().any(second_output);
    if !unblended.is_empty() {
        out.IndependentBlendEnable = true.into();
        for i in unblended {
            out.RenderTarget[i].BlendEnable = false.into();
        }
    } else if !engine.IndependentBlendEnable.as_bool() {
        return *engine;
    } else if used == 1 && two_outputs {
        for t in &mut out.RenderTarget[1..] {
            t.BlendEnable = false.into();
        }
    }
    out
}

/// Everything a pipeline is made of, in bytes: the same bytes are the same pipeline. The structures are taken apart without a rest, so
/// that a field added to one of them is missed here by the compiler and not by the game.
pub(super) fn key(p: &Pipeline, quad: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(1024);
    let Pipeline { compute, mesh, vertex, pixel, graphics } = p;
    out.push(u8::from(quad));
    for program in [compute, mesh, vertex, pixel] {
        out.push(u8::from(program.is_some()));
        out.extend(program.unwrap_or(0).to_le_bytes());
    }
    let Some(g) = graphics else { return out };
    let Graphics { blend, sample_mask, rasterizer, depth, inputs, strip_cut, topology, targets, depth_format, samples } = g;
    let mut w = |words: &[u32]| words.iter().for_each(|w| out.extend(w.to_le_bytes()));

    let D3D12_BLEND_DESC { AlphaToCoverageEnable, IndependentBlendEnable, RenderTarget } = blend;
    w(&[AlphaToCoverageEnable.0 as u32, IndependentBlendEnable.0 as u32]);
    for t in RenderTarget {
        let D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable, LogicOpEnable, SrcBlend, DestBlend, BlendOp, SrcBlendAlpha, DestBlendAlpha, BlendOpAlpha, LogicOp, RenderTargetWriteMask } = *t;
        w(&[BlendEnable.0, LogicOpEnable.0, SrcBlend.0, DestBlend.0, BlendOp.0, SrcBlendAlpha.0, DestBlendAlpha.0, BlendOpAlpha.0, LogicOp.0, i32::from(RenderTargetWriteMask)].map(|v| v as u32));
    }
    // (All ones for a quad pipeline, whatever the engine's says: see the module's notes.)
    w(&[if quad { u32::MAX } else { *sample_mask }]);
    let D3D12_RASTERIZER_DESC {
        FillMode,
        CullMode,
        FrontCounterClockwise,
        DepthBias,
        DepthBiasClamp,
        SlopeScaledDepthBias,
        DepthClipEnable,
        MultisampleEnable,
        AntialiasedLineEnable,
        ForcedSampleCount,
        ConservativeRaster,
    } = *rasterizer;
    w(&[FillMode.0, CullMode.0, FrontCounterClockwise.0, DepthBias, DepthClipEnable.0, MultisampleEnable.0, AntialiasedLineEnable.0, ConservativeRaster.0].map(|v| v as u32));
    w(&[DepthBiasClamp.to_bits(), SlopeScaledDepthBias.to_bits(), ForcedSampleCount]);
    let D3D12_DEPTH_STENCIL_DESC1 { DepthEnable, DepthWriteMask, DepthFunc, StencilEnable, StencilReadMask, StencilWriteMask, FrontFace, BackFace, DepthBoundsTestEnable } = *depth;
    w(&[DepthEnable.0, DepthWriteMask.0, DepthFunc.0, StencilEnable.0, i32::from(StencilReadMask), i32::from(StencilWriteMask), DepthBoundsTestEnable.0].map(|v| v as u32));
    for face in [FrontFace, BackFace] {
        let D3D12_DEPTH_STENCILOP_DESC { StencilFailOp, StencilDepthFailOp, StencilPassOp, StencilFunc } = face;
        w(&[StencilFailOp.0, StencilDepthFailOp.0, StencilPassOp.0, StencilFunc.0].map(|v| v as u32));
    }
    let D3D12_RT_FORMAT_ARRAY { RTFormats, NumRenderTargets } = *targets;
    w(&RTFormats.map(|f| f.0 as u32));
    let DXGI_SAMPLE_DESC { Count, Quality } = *samples;
    w(&[NumRenderTargets, depth_format.0 as u32, strip_cut.0 as u32, *topology as u32, Count, Quality]);
    for i in inputs {
        let Input { name, index, format, slot, offset, per_instance, step } = i;
        w(&[name.len() as u32, *index, format.0 as u32, *slot, *offset, u32::from(*per_instance), *step]);
        name.chunks(4).for_each(|c| w(&[c.iter().fold(0, |n, &b| n << 8 | u32::from(b))]));
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use super::super::bindings::tests::{Data, MESH, PIXEL, VERTEX};
    use super::super::created::{self, plain as state};
    use super::super::pack::tests::{pack, real};
    use super::super::pack::{OWN, PACKED, PLAIN, USUAL};
    use super::super::plan::WordsAt;
    use super::*;
    use crate::d3d::tests::{complaints, device};
    use crate::d3d::tests::{buffer, mapped, transition};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};

    // -------------------------------------------------------------------
    // Without a card.
    // -------------------------------------------------------------------

    fn described(vertex: u64, pixel: Option<u64>, graphics: Graphics) -> Pipeline {
        Pipeline { compute: None, mesh: None, vertex: Some(vertex), pixel, graphics: Some(graphics) }
    }

    fn drawing_to(formats: &[DXGI_FORMAT]) -> D3D12_RT_FORMAT_ARRAY {
        let mut a = D3D12_RT_FORMAT_ARRAY { NumRenderTargets: formats.len() as u32, ..Default::default() };
        a.RTFormats[..formats.len()].copy_from_slice(formats);
        a
    }

    #[test]
    fn of_those_nobody_wanted_the_likeliest_go_last() {
        let mut idle = [(0, false, 0), (3, false, 1), (0, true, 2), (0, false, 3), (2, true, 4), (0, false, 5), (0, true, 6), (2, false, 7)];
        idle.sort_unstable_by_key(|&one| goes(one));
        // Made ahead: from the end of the list to its beginning. Then the new ones, then those a draw wanted, the longest ago first.
        assert_eq!(idle.map(|(.., place)| place), [5, 3, 0, 6, 2, 4, 7, 1]);
        // Preloaded states never count as fresh, so late preload waves go before earlier, likelier ones even within FRESH.
        assert!(!is_fresh(true, Duration::ZERO));
        assert!(is_fresh(false, Duration::ZERO) && !is_fresh(false, FRESH));
    }

    #[test]
    fn defer_mode_evicts_deferrable_pipelines_before_standing_ones() {
        // (must_stand, last_turn, fresh, place): compute/no-depth pipelines stay even if used longer ago than deferrable graphics pipelines.
        let mut idle = [
            (true, 0u32, false, 0usize),
            (false, 50, false, 1),
            (true, 10, false, 2),
            (false, 0, false, 3),
            (false, 20, false, 4),
            (true, 40, false, 5),
        ];
        idle.sort_unstable_by_key(|&(must_stand, last, fresh, place)| goes_with(must_stand, last, fresh, place));
        // All deferrable pipelines (places 3, 4, 1) go before any non-deferrable pipeline (places 0, 2, 5).
        assert_eq!(idle.map(|(.., place)| place), [3, 4, 1, 0, 2, 5]);
        // Without protection (protect=false for all), order matches stock goes().
        let mut stock = idle;
        stock.sort_unstable_by_key(|&(_, last, fresh, place)| goes_with(false, last, fresh, place));
        assert_eq!(stock.map(|(.., place)| place), [3, 0, 2, 4, 5, 1]);
    }

    #[test]
    fn defer_mode_pauses_ahead_while_foreground_work_runs_and_caps_in_play() {
        // Stock (defer_mode=false) ignores foreground state and in_play.
        assert!(can_take_ahead(false, true, 1, 2, 5, 6, true));
        assert!(!can_take_ahead(false, false, 0, 0, 6, 6, false));
        // With defer_mode=true during startup (in_play=false): full parallelism when no foreground work runs.
        assert!(can_take_ahead(true, false, 0, 0, 5, 6, false));
        assert!(!can_take_ahead(true, false, 0, 0, 6, 6, false));
        // Any foreground Now or LeftOut queued or in-flight pauses Ahead completely.
        assert!(!can_take_ahead(true, false, 1, 0, 0, 6, false));
        assert!(!can_take_ahead(true, false, 0, 1, 0, 6, false));
        assert!(!can_take_ahead(true, false, 0, 0, 0, 6, true));
        // During play (in_play=true): at most 1 background Ahead worker at a time.
        assert!(can_take_ahead(true, true, 0, 0, 0, 6, false));
        assert!(!can_take_ahead(true, true, 0, 0, 1, 6, false));
        assert!(!can_take_ahead(true, true, 1, 0, 0, 6, false));
    }

    #[test]
    fn boost_thread_priority_raises_a_below_normal_worker_to_normal() {
        use std::sync::mpsc::channel;
        use windows_sys::Win32::System::Threading::{GetCurrentThread as WinGetCurrentThread, GetCurrentThreadId, GetThreadPriority};
        let (tx_tid, rx_tid) = channel();
        let (tx_go, rx_go) = channel();
        let handle = std::thread::spawn(move || {
            // SAFETY: queries and sets this test thread's own priority.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                assert_eq!(GetThreadPriority(WinGetCurrentThread()), THREAD_PRIORITY_BELOW_NORMAL.0);
                tx_tid.send(GetCurrentThreadId()).unwrap();
                rx_go.recv().unwrap();
                GetThreadPriority(WinGetCurrentThread())
            }
        });
        let tid = rx_tid.recv().unwrap();
        assert!(!boost_thread_priority(0));
        assert!(boost_thread_priority(tid));
        tx_go.send(()).unwrap();
        assert_eq!(handle.join().unwrap(), THREAD_PRIORITY_NORMAL.0);
    }

    #[test]
    fn hardly_more_go_than_need_be_where_that_is_asked_for() {
        // As it is: with one too many 256 go. (Of a few that may stay, as in tests, only what is too many.)
        assert_eq!([(4097, 4096), (4500, 4096), (6, 3)].map(|(count, most)| too_many(count, most, false)), [256, 256, 3]);
        assert_eq!([(4097, 4096), (4160, 4096), (4500, 4096), (6, 3)].map(|(count, most)| too_many(count, most, true)), [33, 96, 256, 3]);
        if std::env::var_os("XIAOHU_NATIVE_PC_RENDER_AHEAD_STAYS").is_none() {
            assert_eq!(ahead_stays(), super::super::programs::complete_at_start(), "off by itself, but where a start fills all the room");
        }
    }

    #[test]
    fn states_by_room_shrinks_under_pressure_without_oscillating() {
        const GIB: u64 = 1 << 30;
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        if std::env::var_os("XIAOHU_NATIVE_PC_STATES_BY_ROOM").is_none() {
            assert!(!states_by_room());
        }
        // Outside 14..20 GB or already at KEPT: never changes.
        for (gb, base) in [(12, 2 * KEPT), (32, 2 * KEPT), (64, 4 * KEPT), (16, KEPT)] {
            let mut r = StatesByRoom::new(base);
            assert_eq!(r.step((gb << 30) - (900 << 20), 0, at(0)), (base, None));
        }
        // 16 GB PC (Windows reports ~15.1 GiB) with 8,192 cap.
        let ram16 = (16 << 30) - (900 << 20);
        let mut r = StatesByRoom::new(2 * KEPT);
        assert!(r.may_ask(t0));
        assert_eq!(r.step(ram16, 3 * GIB, t0), (2 * KEPT, None));
        assert!(!r.may_ask(t0 + Duration::from_millis(500)) && r.may_ask(at(1)));
        assert_eq!(r.step(ram16, 2 * GIB, at(1)), (2 * KEPT, None));
        // Drops below 2 GiB free -> shrinks to KEPT.
        assert_eq!(r.step(ram16, 2 * GIB - 1, at(2)), (KEPT, Some(KEPT)));
        // Stays shrunk in the 2..=4 GiB deadband.
        for (sec, free) in [(3, 2 * GIB), (4, 3 * GIB), (5, 4 * GIB)] {
            assert_eq!(r.step(ram16, free, at(sec)), (KEPT, None));
        }
        // Above 4 GiB must hold continuously for 60 s; any dip resets the timer.
        assert_eq!(r.step(ram16, 4 * GIB + 1, at(10)), (KEPT, None));
        assert_eq!(r.step(ram16, 5 * GIB, at(69)), (KEPT, None));
        assert_eq!(r.step(ram16, 4 * GIB, at(70)), (KEPT, None));
        assert_eq!(r.step(ram16, 5 * GIB, at(71)), (KEPT, None));
        assert_eq!(r.step(ram16, 5 * GIB, at(130)), (KEPT, None));
        assert_eq!(r.step(ram16, 5 * GIB, at(131)), (2 * KEPT, Some(2 * KEPT)));
        // Eviction remains bounded to no more per turn than today.
        assert_eq!(too_many(8192, KEPT, false), 256);
    }

    /// Those of mirrors are made last. When there are too many they stay all the same, and the others go from the end of the list.
    #[test]
    fn what_goes_late_stays_while_others_nobody_wanted_go() {
        let (Some(device), Some(pack)) = (device(), small_pack("late")) else { return };
        // (One thread makes them in their order.)
        let pipelines = Pipelines::new(&device, pack, 1).unwrap().at_most(3);
        let with_mask = |sample_mask| described(V_TRIANGLE, None, Graphics { sample_mask, ..depth_alone() });
        let long = Duration::from_secs(20);
        let all: Vec<_> = (0..6).map(|n| pipelines.prepare(&with_mask(n), false)).collect();
        assert!(all.iter().all(|m| m.wait(long).is_some()));
        let began = Instant::now();
        while lock(&pipelines.shared.there).len() < all.len() && began.elapsed() < long {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(pipelines.goes_late(&with_mask(5), false));
        assert!(!pipelines.goes_late(&with_mask(7), false), "nobody asked for that one");
        // SAFETY: nothing here has a state in a list.
        (0..STAYS).for_each(|_| _ = unsafe { pipelines.turn(&|_| true) });
        assert_eq!(all.iter().map(|m| u32::from(m.state().is_some())).collect::<Vec<_>>(), [1, 1, 0, 0, 0, 1]);
    }

    #[test]
    fn neighbour_prefetches_stay_fresh_and_upgrade_to_now() {
        let made = Made::refused("test".into(), 0);
        made.asked.store(BESIDE, Ordering::Release);
        assert_eq!(made.begin_as(), Some(BESIDE));
        assert_eq!(made.begin_as(), None);
        // A draw arriving before a worker begins upgrades BESIDE to NOW.
        made.asked.store(BESIDE, Ordering::Release);
        made.asked.fetch_max(NOW, Ordering::AcqRel);
        assert_eq!(made.begin_as(), Some(NOW));
        let startup = |u: u8| u == AHEAD;
        assert!(!is_fresh(startup(AHEAD), Duration::ZERO));
        assert!(is_fresh(startup(BESIDE), Duration::ZERO) && !is_fresh(startup(BESIDE), FRESH));
        assert!(is_fresh(startup(NOW), Duration::ZERO));
    }

    #[test]
    fn beside_first_drains_beside_fifo_before_ahead_fifo_and_preserves_order_when_off() {
        let mut q = Background::default();
        q.push(1, false, true);
        q.push(2, false, true);
        q.push(10, true, true);
        q.push(11, true, true);
        q.push(3, false, true);
        q.push(12, true, true);
        assert_eq!(q.len(), 6);
        let got: Vec<u32> = std::iter::from_fn(|| q.pop()).collect();
        assert_eq!(got, [10, 11, 12, 1, 2, 3]);
        assert!(q.is_empty());
        // With BESIDE_FIRST off, all background items keep one arrival-order FIFO.
        let mut off = Background::default();
        for (v, is_beside) in [(1, false), (10, true), (2, false), (11, true)] {
            off.push(v, is_beside, false);
        }
        let got_off: Vec<u32> = off.drain().collect();
        assert_eq!(got_off, [1, 10, 2, 11]);
    }

    #[test]
    fn beside_first_switch_defaults_off_and_workers_in_play_tracks_yields() {
        if std::env::var_os("XIAOHU_NATIVE_BESIDE_FIRST").is_none() {
            assert!(!beside_first());
        }
        assert_eq!(workers_in_play(true, 6, 8), 1);
        assert_eq!(workers_in_play(false, 2, 4), 2);
        assert_eq!(workers_in_play(false, 6, 8), 6);
    }

    #[test]
    fn an_rtx_50_alone_goes_without_the_program_for_breaking_glass() {
        use crate::render::arch::Arch;
        assert_eq!([Arch::Blackwell, Arch::Ada, Arch::AmpereTuring, Arch::Other].map(|arch| leaves_glass_out(arch, false, true)), [true, false, false, false]);
        assert!(!leaves_glass_out(Arch::Blackwell, true, true) && !leaves_glass_out(Arch::Blackwell, false, false));
    }

    #[test]
    fn some_of_amds_cards_go_without_the_pass_for_glass() {
        let of = |hash| [Some(Radeon::Rdna2), Some(Radeon::Later), Some(Radeon::Rdna3), None].map(|card| left_out(hash, card, false, false));
        assert_eq!((of(GLASS), of(LAMP_GLASS), of(GLASS + 1)), ([true, true, true, false], [true, true, true, false], [false; 4]));
        let rx_9000 = |hash, more| left_out_with(hash, Some(Radeon::Later), true, false, false, more);
        assert_eq!([GLASS, LAMP_GLASS, LOSES_RX_9000].map(|hash| [false, true].map(|more| rx_9000(hash, more))), [[true, true], [false, true], [false, true]]);
        assert!(!left_out_with(LOSES_RX_9000, Some(Radeon::Later), false, false, false, true));
        // By itself the lamps' glass alone, on the card it was seen on alone; with a word both on any; without the cures none.
        let words = [None, Some(false), Some(true)];
        let on = |rx_9060, cures| [LAMP_GLASS, LOSES_RX_9000].map(|hash| words.map(|said| leaves_out_more(hash, said, rx_9060, cures)));
        assert_eq!(on(true, true), [[false, false, true], [true, false, true]], "an RX 9060 XT");
        assert_eq!(on(false, true), [[true, false, true]; 2], "an RX 9070 XT");
        assert_eq!([on(false, false), on(true, false)], [[[true; 3]; 2]; 2], "without the cures");
        assert_eq!([GLASS, LAMP_GLASS, LOSES_RX_9000].map(|hash| left_out(hash, Some(Radeon::Later), true, true)), [true, false, false]);
        assert_eq!([Some(Radeon::Rdna2), Some(Radeon::Rdna3), None].map(|card| left_out(GLASS, card, false, true)), [true, false, false]);
    }

    #[test]
    fn cables_are_not_conservative_on_an_rx_7000() {
        let cards = [Some(Radeon::Rdna2), Some(Radeon::Rdna3), Some(Radeon::Later), None];
        assert_eq!(cards.map(|card| not_conservative(Some(CABLES), card, false, true)), [false, true, false, false]);
        let rx_7000 = |mesh, wine, asked| not_conservative(mesh, Some(Radeon::Rdna3), wine, asked);
        assert!(!rx_7000(Some(CABLES + 1), false, true) && !rx_7000(None, false, true) && !rx_7000(Some(CABLES), true, true) && !rx_7000(Some(CABLES), false, false));
    }

    #[test]
    fn cables_all_and_stadium_seats_switches_are_scoped_to_their_cards() {
        let cards = [Some(Radeon::Rdna2), Some(Radeon::Rdna3), Some(Radeon::Later), None];
        assert_eq!(cards.map(|c| not_conservative_with(Some(CABLES), c, false, true, true)), [true, true, false, false]);
        assert_eq!(cards.map(|c| not_conservative_with(Some(CABLES_SHADOW), c, false, true, true)), [true, true, false, false]);
        assert_eq!(cards.map(|c| not_conservative_with(Some(CABLES_SHADOW), c, false, true, false)), [false; 4]);
        assert!(!not_conservative_with(Some(CABLES_SHADOW), Some(Radeon::Rdna2), true, true, true));
        assert!(!not_conservative_with(Some(CABLES_SHADOW), Some(Radeon::Rdna3), false, false, true));
        assert_eq!(cards.map(|c| left_out_with(STADIUM_SEATS, c, false, false, true, false)), [false, true, false, false]);
        assert!(!left_out_with(STADIUM_SEATS, Some(Radeon::Rdna3), false, false, false, false));
        assert!(!left_out_with(STADIUM_SEATS, Some(Radeon::Rdna3), false, true, true, false));
    }

    #[test]
    fn the_engines_blending_becomes_what_the_card_takes() {
        const COLOUR: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
        let enabled = |b: &D3D12_BLEND_DESC| b.RenderTarget.map(|t| t.BlendEnable.as_bool());
        let mut b = state().blend;
        // Nothing to change: left as it is, to the last field.
        assert_eq!(blend(&b, &drawing_to(&[COLOUR, DXGI_FORMAT_R8_UINT])), b);
        b.RenderTarget[0].BlendEnable = true.into();
        b.RenderTarget[0].DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
        assert_eq!(blend(&b, &drawing_to(&[COLOUR, COLOUR])), b);
        // One state for all targets, of which the second has whole numbers: each gets its own, blended as before but for that one.
        let out = blend(&b, &drawing_to(&[COLOUR, DXGI_FORMAT_R8_UINT, COLOUR]));
        assert!(out.IndependentBlendEnable.as_bool());
        assert_eq!(enabled(&out)[..3], [true, false, true]);
        assert_eq!(out.RenderTarget[2], b.RenderTarget[0]);
        // Only the targets there are count.
        assert_eq!(blend(&b, &D3D12_RT_FORMAT_ARRAY { NumRenderTargets: 1, ..drawing_to(&[COLOUR, DXGI_FORMAT_R8_UINT]) }), b);
        // A state each: only the one blended into whole numbers changes.
        let mut each = D3D12_BLEND_DESC { IndependentBlendEnable: true.into(), RenderTarget: [b.RenderTarget[0]; 8], ..b };
        assert_eq!(enabled(&blend(&each, &drawing_to(&[DXGI_FORMAT_R32_UINT, COLOUR])))[..3], [false, true, true]);
        // A second output of the pixel program: nothing behind the only target may blend.
        assert_eq!(blend(&each, &drawing_to(&[COLOUR])), each);
        each.RenderTarget[0].DestBlendAlpha = D3D12_BLEND_INV_SRC1_ALPHA;
        assert_eq!(enabled(&blend(&each, &drawing_to(&[COLOUR]))), [true, false, false, false, false, false, false, false]);
        assert_eq!(blend(&each, &drawing_to(&[COLOUR, COLOUR])), each);
    }

    /// Whatever is changed in a description, another pipeline comes of it.
    #[test]
    fn every_part_of_a_description_counts() {
        type Change = fn(&mut Pipeline);
        fn g(p: &mut Pipeline) -> &mut Graphics {
            p.graphics.as_mut().unwrap()
        }
        let changes: &[Change] = &[
            |_| {},
            |p| p.vertex = Some(2),
            |p| (p.mesh, p.vertex) = (p.vertex, None),
            |p| (p.compute, p.vertex) = (p.vertex, None),
            |p| p.pixel = Some(3),
            |p| p.pixel = None,
            |p| p.graphics = None,
            |p| g(p).blend.AlphaToCoverageEnable = true.into(),
            |p| g(p).blend.IndependentBlendEnable = true.into(),
            |p| g(p).blend.RenderTarget[0].BlendEnable = true.into(),
            |p| g(p).blend.RenderTarget[1].BlendEnable = true.into(),
            |p| g(p).blend.RenderTarget[0].LogicOpEnable = true.into(),
            |p| g(p).blend.RenderTarget[0].SrcBlend = D3D12_BLEND_ZERO,
            |p| g(p).blend.RenderTarget[0].DestBlend = D3D12_BLEND_ONE,
            |p| g(p).blend.RenderTarget[0].BlendOp = D3D12_BLEND_OP_MAX,
            |p| g(p).blend.RenderTarget[0].SrcBlendAlpha = D3D12_BLEND_ZERO,
            |p| g(p).blend.RenderTarget[0].DestBlendAlpha = D3D12_BLEND_ONE,
            |p| g(p).blend.RenderTarget[0].BlendOpAlpha = D3D12_BLEND_OP_MAX,
            |p| g(p).blend.RenderTarget[0].LogicOp = D3D12_LOGIC_OP_AND,
            |p| g(p).blend.RenderTarget[0].RenderTargetWriteMask = 7,
            |p| g(p).blend.RenderTarget[7].RenderTargetWriteMask = 7,
            |p| g(p).sample_mask = 1,
            |p| g(p).rasterizer.FillMode = D3D12_FILL_MODE_WIREFRAME,
            |p| g(p).rasterizer.CullMode = D3D12_CULL_MODE_FRONT,
            |p| g(p).rasterizer.FrontCounterClockwise = true.into(),
            |p| g(p).rasterizer.DepthBias = 1,
            |p| g(p).rasterizer.DepthBiasClamp = 1.0,
            |p| g(p).rasterizer.SlopeScaledDepthBias = 1.0,
            |p| g(p).rasterizer.DepthClipEnable = false.into(),
            |p| g(p).rasterizer.MultisampleEnable = true.into(),
            |p| g(p).rasterizer.AntialiasedLineEnable = true.into(),
            |p| g(p).rasterizer.ForcedSampleCount = 1,
            |p| g(p).rasterizer.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON,
            |p| g(p).depth.DepthEnable = false.into(),
            |p| g(p).depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO,
            |p| g(p).depth.DepthFunc = D3D12_COMPARISON_FUNC_GREATER,
            |p| g(p).depth.StencilEnable = true.into(),
            |p| g(p).depth.StencilReadMask = 1,
            |p| g(p).depth.StencilWriteMask = 1,
            |p| g(p).depth.FrontFace.StencilFailOp = D3D12_STENCIL_OP_ZERO,
            |p| g(p).depth.FrontFace.StencilDepthFailOp = D3D12_STENCIL_OP_ZERO,
            |p| g(p).depth.FrontFace.StencilPassOp = D3D12_STENCIL_OP_ZERO,
            |p| g(p).depth.FrontFace.StencilFunc = D3D12_COMPARISON_FUNC_LESS,
            |p| g(p).depth.BackFace.StencilFailOp = D3D12_STENCIL_OP_ZERO,
            |p| g(p).depth.DepthBoundsTestEnable = true.into(),
            |p| g(p).inputs.clear(),
            |p| g(p).inputs[0].name = b"COLOR\0".to_vec(),
            |p| g(p).inputs[0].index = 1,
            |p| g(p).inputs[0].format = DXGI_FORMAT_R32_FLOAT,
            |p| g(p).inputs[0].slot = 1,
            |p| g(p).inputs[0].offset = 4,
            |p| g(p).inputs[0].per_instance = true,
            |p| g(p).inputs[0].step = 1,
            |p| g(p).strip_cut = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_0xFFFF,
            |p| g(p).topology = TOPOLOGY_RECTANGLES,
            |p| g(p).targets.NumRenderTargets = 1,
            |p| g(p).targets.RTFormats[0] = DXGI_FORMAT_R8_UNORM,
            |p| g(p).depth_format = DXGI_FORMAT_D32_FLOAT,
            |p| g(p).samples.Count = 4,
            |p| g(p).samples.Quality = 1,
        ];
        let base = || {
            let input = Input { name: b"POSITION\0".to_vec(), index: 0, format: DXGI_FORMAT_R32G32_FLOAT, slot: 0, offset: 0, per_instance: false, step: 0 };
            described(1, Some(1), Graphics { inputs: vec![input], ..state() })
        };
        let mut keys: Vec<Vec<u8>> = changes.iter().map(|change| { let mut p = base(); change(&mut p); key(&p, false) }).collect();
        keys.push(key(&base(), true));
        let all = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), all);
        assert_eq!(key(&base(), false), key(&base(), false));
        // With the quad mask the sample mask is not the engine's any more.
        let mut other = base();
        g(&mut other).sample_mask = 0b0110;
        assert_eq!(key(&other, true), key(&base(), true));
    }

    #[test]
    fn a_stream_is_laid_out_as_d3d12_reads_it() {
        let mut s = Stream::default();
        s.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, 0xabcd_u32);
        s.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, D3D12_SHADER_BYTECODE { pShaderBytecode: 0x1234 as *const _, BytecodeLength: 5 });
        s.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, drawing_to(&[DXGI_FORMAT_R8_UINT]));
        // A word right behind the type; a pointer at the next multiple of eight; nine words and the type are 40 bytes.
        assert_eq!(s.0[..4], [9 | 0xabcd << 32, 1, 0x1234, 5]);
        assert_eq!((s.0[4], s.0[8] >> 32, s.0.len()), (15 | 62 << 32, 1, 9));
    }

    // -------------------------------------------------------------------
    // On this machine's card (skipped where there is none, or no compiler for the small programs).
    // -------------------------------------------------------------------

    /// A program of the finished programs' registers, compiled here.
    pub(crate) fn compiled(profile: &str, source: &str) -> Option<Vec<u8>> {
        const DXC: &str = r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\dxc.exe";
        if !Path::new(DXC).exists() {
            eprintln!("skipped: no dxc at {DXC}");
            return None;
        }
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join("xiaohu_native_pc_render_test");
        std::fs::create_dir_all(&dir).unwrap();
        let name = format!("{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let (hlsl, dxil) = (dir.join(format!("{name}.hlsl")), dir.join(format!("{name}.dxil")));
        std::fs::write(&hlsl, source).unwrap();
        let run = std::process::Command::new(DXC).args(["-T", profile, "-E", "main", "-Fo"]).arg(&dxil).arg(&hlsl).output().unwrap();
        assert!(run.status.success(), "dxc: {}", String::from_utf8_lossy(&run.stderr));
        let code = std::fs::read(&dxil).unwrap();
        let _ = (std::fs::remove_file(hlsl), std::fs::remove_file(dxil));
        Some(code)
    }

    /// Three corners of the whole picture (as a triangle: half of it), or one triangle over all of it, at a depth from word 1.
    const CORNERS: &str = "cbuffer W : register(b0) { uint4 w[1]; };
        float4 main(uint n : SV_VertexID) : SV_Position { return float4(n == 2 ? 1 : -1, n == 1 ? -1 : 1, asfloat(w[0].y), 1); }";
    const TRIANGLE: &str = "cbuffer W : register(b0) { uint4 w[1]; };
        float4 main(uint n : SV_VertexID) : SV_Position { return float4(n == 2 ? 3 : -1, n == 1 ? -3 : 1, asfloat(w[0].y), 1); }";
    const MESH_TRIANGLE: &str = "cbuffer W : register(b0) { uint4 w[1]; }; struct V { float4 at : SV_Position; };
        [outputtopology(\"triangle\")] [numthreads(1, 1, 1)] void main(out vertices V v[3], out indices uint3 t[1]) {
            SetMeshOutputCounts(3, 1); t[0] = uint3(0, 1, 2);
            for (uint n = 0; n < 3; ++n) v[n].at = float4(n == 2 ? 3 : -1, n == 1 ? -3 : 1, asfloat(w[0].y), 1); }";
    const TAKES_A_VALUE: &str = "float4 main(float4 at : SV_Position, float2 uv : TEXCOORD0) : SV_Target { return uv.xyxy; }";

    /// Hashes in [`small_pack`].
    const V_CORNERS: u64 = 1;
    const V_TRIANGLE: u64 = 2;
    const M_TRIANGLE: u64 = 3;
    const P_TAKING: u64 = 4;
    /// [`V_TRIANGLE`] with binding data that does not name the words it reads.
    const V_FORGOTTEN: u64 = 5;

    fn small_pack(name: &str) -> Option<Arc<Pack>> {
        // Word 1 from the fourth of the engine's constants at its root parameter 1.
        let depth_word = |stage| Data { words: vec![[1, 1, 0, 3]], ..Data::of(stage) }.written();
        Some(Arc::new(pack(
            name,
            &[
                (V_CORNERS, 1, 0, depth_word(VERTEX), compiled("vs_6_0", CORNERS)?),
                (V_TRIANGLE, 1, 0, depth_word(VERTEX), compiled("vs_6_0", TRIANGLE)?),
                (V_FORGOTTEN, 1, 0, Data::of(VERTEX).written(), compiled("vs_6_0", TRIANGLE)?),
                (M_TRIANGLE, 4, 0, depth_word(MESH), compiled("ms_6_5", MESH_TRIANGLE)?),
                (P_TAKING, 2, 0, Data::of(PIXEL).written(), compiled("ps_6_0", TAKES_A_VALUE)?),
            ],
        )))
    }

    /// Writes depth, whatever is there, with no pixel program and no target.
    fn depth_alone() -> Graphics {
        let mut g = state();
        g.depth.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        g.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0;
        g.depth_format = DXGI_FORMAT_D32_FLOAT;
        g
    }

    #[test]
    fn equal_descriptions_are_one_pipeline() {
        let (Some(device), Some(pack)) = (device(), small_pack("equal")) else { return };
        let pipelines = Pipelines::new(&device, pack, 0).unwrap();
        let mut g = depth_alone();
        let a = pipelines.get(&described(V_TRIANGLE, None, g.clone()), false);
        assert!(Arc::ptr_eq(&a, &pipelines.get(&described(V_TRIANGLE, None, g.clone()), false)));
        // Another state is another pipeline over the same signature and plan; the quad mask adds words of its own.
        g.depth.DepthFunc = D3D12_COMPARISON_FUNC_LESS;
        let b = pipelines.prepare(&described(V_TRIANGLE, None, g.clone()), false);
        assert!(!Arc::ptr_eq(&a, &b) && Arc::ptr_eq(&a.plan, &b.plan) && a.signature == b.signature);
        let quad = pipelines.get(&described(V_TRIANGLE, None, g.clone()), true);
        assert!(quad.signature != a.signature);
        assert_eq!(quad.plan.stages[1].words.as_ref().unwrap().from, [(0, Source::QuadMask), (1, Source::Zero)]);
        // The corners are read alike: the same signature, and the same plan.
        let c = pipelines.get(&described(V_CORNERS, None, Graphics { topology: TOPOLOGY_RECTANGLES, ..g }), false);
        assert!(Arc::ptr_eq(&a.plan, &c.plan) && !Arc::ptr_eq(&a, &c));
        assert_eq!((a.rectangles, c.rectangles), (Rectangles::No, Rectangles::GeometryStage));
        assert_eq!(pipelines.stats(), Stats { waiting: 4, signatures: 2, plans: 2, ..Stats::default() });
    }

    #[test]
    fn what_a_draw_wants_is_made_first() {
        let (Some(device), Some(pack)) = (device(), small_pack("order")) else { return };
        let pipelines = Pipelines::new(&device, pack, 0).unwrap();
        let with_mask = |sample_mask| described(V_TRIANGLE, None, Graphics { sample_mask, ..depth_alone() });
        let ahead = [1, 2, 3].map(|n| pipelines.prepare(&with_mask(n), false));
        let wanted = pipelines.get(&with_mask(9), false);
        // One of those asked for ahead is wanted now: it goes behind the other, before the rest, and stands in one queue more.
        assert!(Arc::ptr_eq(&pipelines.get(&with_mask(3), false), &ahead[2]));
        pipelines.get(&with_mask(3), false);
        pipelines.prepare(&with_mask(9), false);
        let order: Vec<(Arc<Made>, bool)> = (0..5).map(|_| pipelines.shared.next().unwrap()).map(|(made, turn)| (made, turn == Turn::Ahead)).collect();
        for ((made, was_ahead), (want, ahead_too)) in order.iter().zip([(&wanted, false), (&ahead[2], false), (&ahead[0], true), (&ahead[1], true), (&ahead[2], true)]) {
            assert!(Arc::ptr_eq(made, want) && *was_ahead == ahead_too);
            pipelines.shared.make_one(made);
        }
        // Made once though it came twice.
        let stats = pipelines.stats();
        assert_eq!((stats.made, stats.failed, stats.waiting), (4, 0, 0));
        assert!(ahead.iter().all(|m| m.state().is_some()) && lock(&pipelines.shared.queues).now.is_empty());
    }

    /// What somebody stands still for goes first, then what draws are left out for, which leaves a thread for the first, then the rest.
    #[test]
    fn what_draws_are_left_out_for_is_made_before_what_is_made_ahead() {
        let (Some(device), Some(pack)) = (device(), small_pack("left-out")) else { return };
        let mut pipelines = Pipelines::new(&device, pack, 0).unwrap();
        // (As with three threads, and none of them there.)
        Arc::get_mut(&mut pipelines.shared).expect("no thread has it").most_left_out = 2;
        let with_mask = |sample_mask| described(V_TRIANGLE, None, Graphics { sample_mask, ..depth_alone() });
        pipelines.prepare(&with_mask(1), false);
        (2..=4).for_each(|n| drop(pipelines.get_for_left_out(&with_mask(n), false)));
        pipelines.get_for_left_out(&with_mask(2), false);
        let stands = pipelines.get(&with_mask(5), false);
        assert_eq!(pipelines.left_out(), 3, "each once");
        let next = || pipelines.shared.next().unwrap();
        let first = next();
        assert!(Arc::ptr_eq(&first.0, &stands) && first.1 == Turn::Now);
        assert_eq!([next().1, next().1], [Turn::LeftOut; 2]);
        // One thread is left for whoever stands still: it goes on with the rest meanwhile.
        assert_eq!(next().1, Turn::Ahead);
        pipelines.shared.is_through(Turn::LeftOut);
        assert_eq!((next().1, pipelines.left_out()), (Turn::LeftOut, 2));
        [Turn::LeftOut, Turn::LeftOut, Turn::Ahead].into_iter().for_each(|turn| pipelines.shared.is_through(turn));
        // A draw that stands for one that others were left out for has it made as soon as any.
        let both = pipelines.get_for_left_out(&with_mask(6), false);
        pipelines.get(&with_mask(6), false);
        let first = next();
        assert!(Arc::ptr_eq(&first.0, &both) && first.1 == Turn::Now);
    }

    #[test]
    fn what_is_made_ahead_rests_and_nothing_else_does() {
        static LATE: AtomicBool = AtomicBool::new(true);
        let (Some(device), Some(pack)) = (device(), small_pack("rests")) else { return };
        let pipelines = Pipelines::new(&device, pack, 2).unwrap().resting(|| LATE.load(Ordering::Relaxed));
        let with_mask = |sample_mask| described(V_TRIANGLE, None, Graphics { sample_mask, ..depth_alone() });
        let long = Duration::from_secs(20);
        let ahead = pipelines.prepare(&with_mask(1), false);
        assert!(pipelines.get(&with_mask(2), false).wait(long).is_some());
        assert!(pipelines.get_for_left_out(&with_mask(3), false).wait(long).is_some());
        assert!(ahead.wait(3 * REST_LOOK).is_none(), "it was made while frames are late");
        LATE.store(false, Ordering::Relaxed);
        assert!(ahead.wait(LONGEST_REST / 2).is_some(), "it goes on when they are late no more");
        // Where they are always late, one goes through now and then.
        LATE.store(true, Ordering::Relaxed);
        let ahead = pipelines.prepare(&with_mask(4), false);
        assert!(ahead.wait(LONGEST_REST / 2).is_none() && ahead.wait(long).is_some());
    }

    #[test]
    fn it_is_known_what_lies_on_disk() {
        let (Some(device), Some(pack)) = (device(), small_pack("is-kept")) else { return };
        let at = super::super::compiled::tests::folder("is-kept");
        let compiled = Compiled::open(&at, super::super::compiled::card(&device).unwrap()).unwrap();
        let pipelines = Pipelines::with(&device, pack, 0, Some(compiled)).unwrap();
        let with_mask = |sample_mask| described(V_TRIANGLE, None, Graphics { sample_mask, ..depth_alone() });
        assert_eq!(pipelines.keep(&with_mask(1), false), Ok(true));
        let began = Instant::now();
        while pipelines.shared.compiled.as_ref().map_or(0, Compiled::to_come) > 0 && began.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let [there, not] = [1, 2].map(|n| pipelines.get(&with_mask(n), false));
        assert!(!pipelines.is_known_not_kept(&not), "nobody has looked");
        assert_eq!([&there, &not].map(|made| pipelines.is_kept(made)), [true, false]);
        assert_eq!([&there, &not].map(|made| pipelines.is_known_not_kept(made)), [false, true]);
        drop(pipelines);
        let _ = std::fs::remove_dir_all(&at);
    }

    /// With `XIAOHU_NATIVE_PC_RENDER_DEFER=1`: a draw that may be missing goes without, and everything else stands as ever.
    #[test]
    fn a_draw_goes_without_what_is_not_there_only_where_it_may() {
        use super::super::defer::{Defer, Draw};
        use super::super::programs::Programs;
        const STANDS: Duration = Duration::from_millis(60);
        let Some(device) = device() else { return };
        let programs = |defer: Option<Defer>| {
            let all: Vec<Arc<[u8]>> = (1..=8).map(triangle).collect();
            let describe = Box::new(move |object: usize| Some(all[object - 1].clone()));
            // (No thread makes anything: what stands does so for as long as it may.)
            Some(Programs::new(Pipelines::new(&device, small_pack("defer")?, 0).unwrap(), describe, STANDS).deferring(defer))
        };
        let in_phase = |phase| move |_: &Plan| Some(Draw { phase: Some(phase), may_fill_the_screen: false, depth: true, is_counted: false, writes_by_place: false });
        // Whether it stood. (Nothing is there, so nothing is drawn.)
        let stood = |programs: &Programs, object: usize, draw: Option<u32>| {
            let (program, began) = (programs.of(object).expect("described"), Instant::now());
            let made = match draw {
                Some(phase) => programs.ready_for(&program, false, in_phase(phase)),
                None => programs.ready(&program, false),
            };
            assert!(made.is_none());
            began.elapsed() >= STANDS
        };
        let Some(without) = programs(None) else { return };
        assert!(stood(&without, 1, Some(67)), "nothing is new without the switch");
        let loads = programs(Some(Defer::with(|| false, || 1))).unwrap();
        assert!(stood(&loads, 1, Some(67)), "the world loads");
        let with = programs(Some(Defer::with(|| true, || 1))).unwrap();
        assert!(!stood(&with, 1, Some(67)));
        assert!(!stood(&with, 1, Some(67)));
        // (Asked for by the first of them, before all that is made ahead.)
        assert_eq!((with.pipelines.left_out(), lock(&with.pipelines.shared.queues).left_out.len()), (1, 1));
        assert!(stood(&with, 2, Some(21)), "a lamp's shadow is kept");
        // (And goes before the other: somebody stands for it.)
        assert_eq!(lock(&with.pipelines.shared.queues).now.len(), 1);
        assert!(stood(&with, 3, None), "a dispatch");
        assert!(!stood(&with, 4, Some(25)));
        // As soon as it is there it draws.
        let (made, turn) = std::iter::from_fn(|| with.pipelines.shared.next()).find(|(_, turn)| *turn == Turn::LeftOut).unwrap();
        with.pipelines.shared.make_one(&made);
        with.pipelines.shared.is_through(turn);
        let program = with.of(1).unwrap();
        assert!(Arc::ptr_eq(with.ready_for(&program, false, in_phase(67)).expect("it is there"), &made));
        // (The two that somebody stood for are in both queues until a thread comes to them.)
        assert_eq!(with.pipelines.left_out(), 3);
    }

    #[test]
    fn a_pc_with_more_memory_keeps_more_of_them() {
        // Windows says a little less than there is.
        let with = |free: u64, room| [8, 16, 32, 64].map(|gb: u64| kept_with((gb << 30) - (900 << 20), free << 30, room));
        assert_eq!([with(4, None), with(4, Some(1024)), with(4, Some(2048))], [[KEPT, KEPT, 2 * KEPT, 4 * KEPT]; 3]);
        // NVIDIA's driver as it is without the launcher's tool.
        assert_eq!([with(4, Some(512)), with(14, Some(512))], [[KEPT; 4]; 2]);
        // 16 GB with most of it free have room for twice as many, 12 GB never.
        let kept = |gb: u64, free: u64| kept_with((gb << 30) - (900 << 20), free << 30, None);
        assert_eq!([(16, 9), (16, 10), (12, 11), (32, 24)].map(|(gb, free)| kept(gb, free)), [KEPT, 2 * KEPT, KEPT, 2 * KEPT]);
        assert!(kept_here() >= KEPT);
        // A thread that sleeps is not at work.
        let at_work = AtWork::now();
        std::thread::sleep(Duration::from_millis(30));
        assert!(at_work.share() < 20.0, "{}", at_work.share());
        let at_work = AtWork::now();
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(30) {
            std::hint::spin_loop();
        }
        assert!((20.0..120.0).contains(&at_work.share()), "{}", at_work.share());
    }

    /// A draw stands: nothing more is taken up ahead until its pipeline is there, and then it goes on. Held off, all is as without.
    #[test]
    fn what_is_made_ahead_makes_way_for_a_draw_that_stands_only_while_it_is_to() {
        static YIELDS: AtomicBool = AtomicBool::new(true);
        let (Some(device), Some(pack)) = (device(), small_pack("yields")) else { return };
        // (No threads: the test takes them out itself.)
        let pipelines = Pipelines::new(&device, pack, 0).unwrap().yielding(|| YIELDS.load(Ordering::Relaxed), || true);
        let s = &pipelines.shared;
        assert!(s.yields() && !s.defer_mode.load(Ordering::Relaxed), "what goes when there are too many is as ever");
        let with_mask = |sample_mask| described(V_TRIANGLE, None, Graphics { sample_mask, ..depth_alone() });
        let _ahead = [1, 2, 3].map(|n| pipelines.prepare(&with_mask(n), false));
        let _stands = pipelines.get(&with_mask(9), false);
        let may = || {
            let q = lock(&s.queues);
            can_take_ahead(s.yields(), true, q.at_now, q.at_left_out, q.at_ahead, 4, !q.left_out.is_empty())
        };
        assert!(s.next().unwrap().1 == Turn::Now && !may());
        YIELDS.store(false, Ordering::Relaxed);
        assert!(may(), "held off");
        YIELDS.store(true, Ordering::Relaxed);
        s.is_through(Turn::Now);
        assert!(may() && s.next().unwrap().1 == Turn::Ahead && !may(), "one at a time while somebody plays");
        s.is_through(Turn::Ahead);
        assert!(may());
    }

    /// Somebody who draws finds a thread, however much is made ahead.
    #[test]
    fn not_all_threads_make_things_ahead() {
        let (Some(device), Some(pack)) = (device(), small_pack("ahead")) else { return };
        let pipelines = Pipelines::new(&device, pack, 3).unwrap();
        let with_mask = |sample_mask| described(V_TRIANGLE, None, Graphics { sample_mask, ..depth_alone() });
        assert_eq!(pipelines.shared.most_ahead, 1);
        let all: Vec<_> = (0..200).map(|n| pipelines.prepare(&with_mask(n), false)).collect();
        assert!(pipelines.get(&with_mask(1000), false).wait(Duration::from_secs(20)).is_some());
        assert!(all.iter().all(|m| m.wait(Duration::from_secs(20)).is_some()));
        assert_eq!(pipelines.stats().made, 201);
    }

    #[test]
    fn what_nobody_wanted_for_long_goes_and_comes_again() {
        let (Some(device), Some(pack)) = (device(), small_pack("idle")) else { return };
        // (One thread makes them in their order. Of those wanted at the same time the first made goes first.)
        let pipelines = Pipelines::new(&device, pack, 1).unwrap().at_most(3);
        let with_mask = |sample_mask| described(V_TRIANGLE, None, Graphics { sample_mask, ..depth_alone() });
        let long = Duration::from_secs(20);
        let all: Vec<_> = (0..6).map(|n| pipelines.prepare(&with_mask(n), false)).collect();
        assert!(all.iter().all(|m| m.wait(long).is_some()));
        // (The last is done a moment before it is among those that are there.)
        let began = Instant::now();
        while lock(&pipelines.shared.there).len() < all.len() && began.elapsed() < long {
            std::thread::sleep(Duration::from_millis(1));
        }
        let there = || all.iter().map(|m| u32::from(m.state().is_some())).collect::<Vec<_>>();
        let going = || lock(&pipelines.shared.going).iter().map(|g| g.1.len()).sum::<usize>();
        // SAFETY: nothing here has a state in a list.
        let turns = |n: u32, through: bool| (0..n).for_each(|_| _ = unsafe { pipelines.turn(&|_| through) });
        // All but the last were drawn with, some again later. There are too many, but nobody's time is over yet.
        assert!(all[..5].iter().all(|m| pipelines.want(m)));
        turns(STAYS - 2, true);
        assert!(pipelines.want(&all[1]) && pipelines.want(&all[4]));
        turns(1, true);
        assert_eq!(there(), [1; 6]);
        // Now it is: the one nobody ever drew with goes first, then the others in turn, until there are no more than may stay.
        turns(1, false);
        assert_eq!((there(), going()), (vec![0, 1, 0, 1, 1, 0], 3));
        turns(5, false);
        assert_eq!((there(), going(), pipelines.stats().gone), (vec![0, 1, 0, 1, 1, 0], 3, 3));
        let (mut lately, mut want) = (pipelines.wanted_since(2), [all[1].name, all[4].name]);
        lately.sort_unstable();
        want.sort_unstable();
        assert_eq!(lately, want);
        assert_eq!((pipelines.wanted_since(1).len(), pipelines.wanted_since(1).last()), (3, Some(&all[3].name)));
        assert_eq!(pipelines.try_wanted_since(2).as_deref().map(<[_]>::len), Some(2));
        {
            let _held = lock(&pipelines.shared.there);
            assert_eq!(pipelines.try_wanted_since(1), None);
        }
        // They are the driver's again as soon as the card is through with the lists of that time.
        turns(1, true);
        assert_eq!(going(), 0);
        // A draw wants one of them: it is the same pipeline, made again.
        assert!(!pipelines.want(&all[2]) && all[2].failed().is_none());
        assert!(all[2].wait(Duration::from_millis(5)).is_none());
        assert!(Arc::ptr_eq(&pipelines.get(&with_mask(2), false), &all[2]));
        assert!(all[2].wait(long).is_some() && pipelines.want(&all[2]));
        let s = pipelines.stats();
        assert_eq!((s.made, s.waiting, s.gone, there()), (7, 0, 3, vec![0, 1, 1, 1, 1, 0]));
        // (It too is done a moment before it is among those that are there.)
        let began = Instant::now();
        while lock(&pipelines.shared.there).len() < 4 && began.elapsed() < long {
            std::thread::sleep(Duration::from_millis(1));
        }
        // Four are too many, and three of them nobody's any more. The new one stays.
        turns(STAYS - 1, true);
        assert_eq!(there(), [0, 1, 1, 0, 1, 0]);
    }

    thread_local! {
        /// For this thread no time is short enough for the driver to give up ([`TOO_LONG`]).
        pub(super) static AT_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// What this thread does once at each place of [`meanwhile`].
        pub(super) static MEANWHILE: std::cell::RefCell<[Option<Box<dyn FnOnce()>>; 3]> = const { std::cell::RefCell::new([None, None, None]) };
    }

    #[test]
    fn a_draw_that_comes_while_a_state_goes_has_one() {
        let (Some(device), Some(pack)) = (device(), small_pack("meanwhile")) else { return };
        let pipelines = Arc::new(Pipelines::new(&device, pack, 2).unwrap().at_most(0));
        let of = described(V_TRIANGLE, None, depth_alone());
        let made = pipelines.get(&of, false);
        let long = Duration::from_secs(5);
        assert!(made.wait(long).is_some() && pipelines.want(&made));
        // SAFETY: nothing here has a state in a list.
        let turns = |n: u32| (0..n).for_each(|_| _ = unsafe { pipelines.turn(&|_| false) });
        let going = || lock(&pipelines.shared.going).iter().map(|g| g.1.len()).sum::<usize>();
        turns(STAYS - 1);
        // It was found idle, and a draw takes it before it is taken away: it stays, for as long as after any draw.
        let had = Arc::new(Mutex::new(0));
        let draw = {
            let (pipelines, made, had) = (pipelines.clone(), made.clone(), had.clone());
            move || {
                assert!(pipelines.want(&made));
                *lock(&had) = made.state().unwrap().as_raw() as usize;
            }
        };
        MEANWHILE.set([Some(Box::new(draw)), None, None]);
        turns(1);
        assert!(MEANWHILE.with_borrow(|m| m[0].is_none()), "nobody looked for idle ones");
        assert_eq!((made.state().map_or(0, |s| s.as_raw() as usize), going(), pipelines.stats().gone), (*lock(&had), 0, 0));
        turns(STAYS - 1);
        assert!(made.state().is_some() && going() == 0);
        // A draw comes while it is out only to see whether it can go: it has it all the same, whether it asks or only looks.
        let (drew, how) = std::sync::mpsc::channel();
        let draw = {
            let (pipelines, made) = (pipelines.clone(), made.clone());
            move || {
                std::thread::spawn(move || drew.send((pipelines.want(&made), made.state().is_some())).unwrap());
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        MEANWHILE.set([None, None, Some(Box::new(draw))]);
        turns(1);
        assert_eq!((how.recv().unwrap(), going(), pipelines.stats().gone), ((true, true), 0, 0));
        turns(STAYS - 1);
        assert!(made.state().is_some() && going() == 0);
        // A draw comes when nobody can keep it any more: it asks for it, and does not miss that it has to be made again.
        let (drew, how) = std::sync::mpsc::channel();
        let draw = {
            let (pipelines, made) = (pipelines.clone(), made.clone());
            move || {
                std::thread::spawn(move || {
                    let there = pipelines.want(&made);
                    pipelines.get(&of, false);
                    drew.send((there, made.wait(long).is_some())).unwrap();
                });
                // (Until it stands at the lock, or has gone past where that should be.)
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        MEANWHILE.set([None, Some(Box::new(draw)), None]);
        turns(1);
        assert_eq!(how.recv().unwrap(), (false, true));
        let s = pipelines.stats();
        assert_eq!((s.made, s.gone, s.waiting, going()), (2, 1, 0, 1));
    }

    /// What was first drawn with together in an earlier run is wanted together again: a draw that waits for one has the others made too.
    #[test]
    fn a_draw_that_waits_brings_what_was_met_beside_it() {
        use super::super::ahead::{Drawn, tests::of};
        use super::super::programs::Programs;
        let (Some(device), Some(pack)) = (device(), small_pack("beside")) else { return };
        let at = super::super::compiled::tests::folder("beside");
        let compiled = Compiled::open(&at, super::super::compiled::card(&device).unwrap()).unwrap();
        let pipelines = Pipelines::with(&device, pack, 3, Some(compiled)).unwrap();
        let all: Vec<Arc<[u8]>> = (1..=300).map(triangle).collect();
        let (drawn, _) = Drawn::open(&at).unwrap();
        for (n, words) in all.iter().enumerate() {
            drawn.note(&of(words), false, words);
            // (The last hundred would have to be compiled.)
            assert!(n >= 200 || pipelines.keep(&of(words), false) == Ok(true));
        }
        drop(drawn);
        // (A thread writes them: until it has, one is not from disk.)
        let began = Instant::now();
        while pipelines.shared.compiled.as_ref().map_or(0, Compiled::to_come) > 0 && began.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let words = all.clone();
        let programs = Programs::new(pipelines, Box::new(move |object| Some(words[object - 1].clone())), Duration::from_secs(20)).noted_in(Some(Drawn::open(&at).unwrap().0));
        let draw = |object: usize| assert!(programs.ready(&programs.of(object).unwrap(), false).is_some());
        let made = || {
            let began = Instant::now();
            while programs.waiting() > 0 && began.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let s = programs.pipelines.stats();
            (s.made, s.from_disk)
        };
        draw(70);
        // (The thread that draws made its own and no other.)
        assert_eq!(made(), (1, 1));
        programs.bring_neighbours();
        let (first, from_disk) = made();
        assert!((60..=130).contains(&first) && from_disk == first, "{first} made, {from_disk} of them from disk");
        // Its neighbours are there: they wait for nothing, and bring nothing.
        (65..128).for_each(draw);
        programs.bring_neighbours();
        assert_eq!(made(), (first, first));
        // What is not kept on disk is only made when it is drawn with, and brings no others.
        draw(290);
        programs.bring_neighbours();
        assert_eq!(made(), (first + 1, first));
        drop(programs);
        let _ = std::fs::remove_dir_all(&at);
    }

    /// With `XIAOHU_NATIVE_PC_RENDER_RELATIVES=1`: what fades is drawn whole, but only where the world has its colours; the other way round everywhere.
    #[test]
    fn a_draw_takes_the_other_form_while_its_own_is_not_there() {
        use super::super::{programs::Programs, relative::tests::ON};
        const COLOURS: u64 = 6;
        let three = "struct T { float4 a : SV_Target0; float4 b : SV_Target1; float2 c : SV_Target2; }; T main() { return (T)1; }";
        let (Some(device), Some(corners), Some(colours)) = (device(), compiled("vs_6_0", TRIANGLE), compiled("ps_6_0", three)) else { return };
        let (depth_word, pixel) = (Data { words: vec![[1, 1, 0, 3]], ..Data::of(VERTEX) }.written(), Data::of(PIXEL).written());
        let pack = pack("relatives", &[(V_TRIANGLE, 1, 0, depth_word, corners), (COLOURS, 2, 0, pixel.clone(), colours.clone()), (COLOURS, 0, 0, pixel, colours)]);
        // The world's colours, its depth alone, and another depth.
        let part = |kind: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, words: &[u32]| {
            [&[kind.0 as u32, 4 * words.len() as u32][..], words].concat().into_iter().flat_map(u32::to_le_bytes).collect::<Vec<u8>>()
        };
        let words = |pixel: bool, depth: u32| -> Arc<[u8]> {
            let mut d = vec![1 + u8::from(pixel), 0];
            d.extend(V_TRIANGLE.to_le_bytes());
            if pixel {
                d.push(1);
                d.extend(COLOURS.to_le_bytes());
            }
            d.push(1);
            d.extend(part(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, &[u32::MAX]));
            d.extend(part(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, &[depth]));
            d.extend(part(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, &[D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0 as u32]));
            if pixel {
                d.extend(part(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, &[29, 28, 34, 0, 0, 0, 0, 0, 3]));
            }
            d.into()
        };
        let all = [words(true, 20), words(false, 20), words(false, 40)];
        let of = all.each_ref().map(|w| created::pipeline(w).expect("a description"));
        // (No thread makes anything, and no draw waits: what is not there is left out.)
        let describe = Box::new(move |object: usize| Some(all[object - 1].clone()));
        let programs = Programs::new(Pipelines::new(&device, Arc::new(pack), 0).unwrap(), describe, Duration::ZERO);
        let [world, depth, other] = [1, 2, 3].map(|object| programs.of(object).expect("described"));
        let make = |n: usize, quad| {
            let made = programs.pipelines.get(&of[n], quad);
            programs.pipelines.shared.make_one(&made);
            assert!(made.state().is_some(), "{:?}", made.failed());
        };
        let is = |drawn: Option<&Arc<Made>>, n: usize, quad| drawn.is_some_and(|made| Arc::ptr_eq(made, &programs.pipelines.get(&of[n], quad)));
        make(0, false);
        make(1, false);
        assert!([&world, &depth, &other].iter().all(|p| programs.ready(p, true).is_none()), "nobody draws with another form without the switch");
        make(2, true);
        assert!(programs.ready(&other, false).is_none());
        ON.set(true);
        assert!(is(programs.ready(&world, true), 0, false), "it is drawn whole");
        assert!(programs.ready(&depth, true).is_none(), "the depth alone is not");
        assert!(is(programs.ready(&other, false), 2, true), "the form that can leave pixels out leaves none out");
        let line = programs.line();
        assert!(line.ends_with("for 2 that were not there yet the other form drew: 1 draws of what should fade, whole, and 1 that look the same"), "{line}");
        // As soon as their own are there, those draw.
        make(0, true);
        make(2, false);
        assert!(is(programs.ready(&world, true), 0, true) && is(programs.ready(&other, false), 2, false));
        ON.set(false);
    }

    /// The engine's words for a pipeline that draws the triangle, one for each `mask`.
    fn triangle(mask: u32) -> Arc<[u8]> {
        let part = |kind: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, value: u32| [kind.0 as u32, 4, value].map(u32::to_le_bytes).concat();
        let of = [
            part(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, mask),
            part(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, DXGI_FORMAT_D32_FLOAT.0 as u32),
            part(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0 as u32),
        ];
        [&[1, 0][..], &V_TRIANGLE.to_le_bytes(), &[1], &of.concat()].concat().into()
    }

    /// Draws on several threads want pipelines while others go: none is left out, and none has a state that is gone.
    #[test]
    fn a_state_somebody_draws_with_does_not_go() {
        use std::collections::HashSet;
        use std::sync::atomic::Ordering::{Relaxed, SeqCst};

        use super::super::programs::Programs;
        /// So many pipelines, and threads that draw with eight of them for a while and then with others.
        const OF: usize = 64;
        const THREADS: usize = 4;
        let (Some(device), Some(pack)) = (device(), small_pack("race")) else { return };
        let all: Vec<Arc<[u8]>> = (1..=OF as u32).map(triangle).collect();
        let describe = Box::new(move |object: usize| Some(all[object - 1].clone()));
        let programs = Programs::new(Pipelines::new(&device, pack, 3).unwrap().at_most(8), describe, Duration::from_secs(20));
        /// How often a thread came round, and the state it draws with now.
        #[derive(Default)]
        struct At(AtomicU64, AtomicPtr<std::ffi::c_void>);
        let (at, over): ([At; THREADS], _) = (Default::default(), AtomicBool::new(false));
        let mut caught = 0;
        std::thread::scope(|s| {
            for (t, me) in at.iter().enumerate() {
                let (programs, over) = (&programs, &over);
                s.spawn(move || {
                    let mut n = t as u64;
                    for round in 0.. {
                        me.0.store(round, SeqCst);
                        if over.load(Relaxed) {
                            return me.0.store(u64::MAX, SeqCst);
                        }
                        n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                        let which = (t * 16 + round as usize / 2000 * 8 + (n >> 33) as usize % 8) % OF;
                        let program = programs.of(which + 1).expect("described");
                        let made = programs.ready(&program, false).expect("nothing is left out");
                        let state = made.state().expect("a state").clone();
                        me.1.store(state.as_raw(), SeqCst);
                        (0..50).for_each(|_| std::hint::spin_loop());
                        me.1.store(std::ptr::null_mut(), SeqCst);
                    }
                });
            }
            let began = Instant::now();
            while began.elapsed() < Duration::from_secs(3) {
                // (A turn is long: every thread came round meanwhile. So sixty of them are longer than anybody needs a state.)
                let before: Vec<u64> = at.iter().map(|a| a.0.load(SeqCst)).collect();
                while at.iter().zip(&before).any(|(a, b)| a.0.load(SeqCst) <= *b) && began.elapsed() < Duration::from_secs(30) {
                    std::hint::spin_loop();
                }
                // SAFETY: as above.
                unsafe { programs.turn(&|_| false) };
                let mut going = lock(&programs.pipelines.shared.going);
                let gone: HashSet<usize> = going.iter().flat_map(|g| &g.1).map(|s| s.state.as_raw() as usize).collect();
                caught += at.iter().filter(|a| gone.contains(&(a.1.load(SeqCst) as usize))).count();
                going.clear();
            }
            over.store(true, SeqCst);
        });
        let s = programs.pipelines.stats();
        println!("{s:?}");
        assert_eq!((caught, programs.counts.late.load(Relaxed), s.failed, s.waiting), (0, 0, 0, 0));
        assert!(s.gone > 200, "too few went for this to say anything");
    }

    #[test]
    fn what_the_driver_made_once_it_is_given_back() {
        use super::super::compiled::{Compiled, card, tests::folder};
        let (Some(device), Some(pack)) = (device(), small_pack("kept")) else { return };
        let at = folder("kept");
        let open = || Compiled::open(&at, card(&device).expect("the card")).expect("the files");
        let with_mask = |sample_mask| described(V_TRIANGLE, None, Graphics { sample_mask, ..depth_alone() });
        let run = |masks: &[u32]| {
            let pipelines = Pipelines::with(&device, pack.clone(), 2, Some(open())).unwrap();
            for &m in masks {
                assert!(pipelines.get(&with_mask(m), false).wait(Duration::from_secs(20)).is_some(), "with mask {m}");
            }
            println!("{:?}; {}", pipelines.stats(), pipelines.kept());
            (pipelines.stats().made, pipelines.stats().from_disk)
        };
        assert_eq!(run(&[1, 2, 3]), (3, 0));
        assert_eq!(run(&[1, 2, 3, 4]), (4, 3));
        // Compiled without being drawn with, and only once.
        let pipelines = Pipelines::with(&device, pack.clone(), 1, Some(open())).unwrap();
        assert_eq!([5, 5, 4].map(|m| pipelines.keep(&with_mask(m), false).expect("kept")), [true, false, false]);
        assert!(pipelines.keep(&described(77, None, depth_alone()), false).unwrap_err().contains("no finished vertex program"));
        assert_eq!((pipelines.stats().made, lock(&pipelines.shared.all).len()), (0, 0));
        drop(pipelines);
        // Under a name stands what belongs to another: the driver, or the API in front of it, refuses it, and it is made anew.
        let files = open();
        let names: Vec<Name> = [1, 2].map(|m| {
            let idle = Pipelines::new(&device, pack.clone(), 0).unwrap();
            let recipe = idle.shared.recipe(&with_mask(m), false).unwrap().1;
            recipe.name_with(&pack.find(V_TRIANGLE, Stage::Vertex).unwrap().code, None)
        }).to_vec();
        let (first, second) = (files.get(names[0]).expect("the first"), files.get(names[1]).expect("the second"));
        files.put(names[0], second);
        files.put(names[1], vec![1; 100]);
        drop(files);
        let (made, from_disk) = run(&[1, 2, 5]);
        assert!(made == 3 && from_disk <= 2, "{from_disk} of {made} from what was not theirs");
        assert_eq!(run(&[2]), (1, 1));
        println!("{} bytes a pipeline", first.len());
        let _ = std::fs::remove_dir_all(&at);
    }

    /// D3D12's own checks work on the software device as on the card: what the runs over the game's pipelines there are worth.
    #[test]
    fn the_software_device_refuses_what_is_wrong_too() {
        let (Some(card), Some(pack)) = (device(), small_pack("software")) else { return };
        for device in [card, software_device()] {
            let pipelines = Pipelines::new(&device, pack.clone(), 1).unwrap();
            let long = Duration::from_secs(20);
            assert!(pipelines.get(&described(V_TRIANGLE, None, depth_alone()), false).wait(long).is_some());
            // A program that reads what its binding data does not name.
            let forgotten = pipelines.get(&described(V_FORGOTTEN, None, depth_alone()), false);
            assert!(forgotten.wait(long).is_none() && forgotten.failed().unwrap().contains("refuses it"));
            // A state that cannot be: a sample of none.
            let no_sample = pipelines.get(&described(V_TRIANGLE, None, Graphics { samples: DXGI_SAMPLE_DESC { Count: 0, Quality: 0 }, ..depth_alone() }), false);
            assert!(no_sample.wait(long).is_none() && no_sample.failed().unwrap().contains("refuses it"));
            // Two programs that do not fit, past our own look at them.
            let idle = Pipelines::new(&device, pack.clone(), 0).unwrap();
            let target = Graphics { targets: drawing_to(&[DXGI_FORMAT_R8G8B8A8_UNORM]), ..depth_alone() };
            let made = idle.get(&described(V_TRIANGLE, Some(P_TAKING), target), false);
            let recipe = made.recipe.as_ref().unwrap();
            let [first, pixel] = [(V_TRIANGLE, Stage::Vertex), (P_TAKING, Stage::Pixel)].map(|(h, stage)| pack.find(h, stage).unwrap().code);
            assert!(recipe.make_of(&idle.shared.device, &first, Some(&pixel), None).unwrap_err().contains("refuses it"));
        }
    }

    #[test]
    fn what_cannot_be_made_says_why() {
        let (Some(device), Some(pack)) = (device(), small_pack("why")) else { return };
        let pipelines = Pipelines::new(&device, pack.clone(), 2).unwrap();
        let why = |p: &Pipeline, quad| {
            let made = pipelines.get(p, quad);
            assert!(made.wait(Duration::from_secs(20)).is_none());
            made.failed().expect("a reason").to_owned()
        };
        let target = Graphics { targets: drawing_to(&[DXGI_FORMAT_R8G8B8A8_UNORM]), ..depth_alone() };
        assert_eq!(why(&described(77, None, depth_alone()), false), "no finished vertex program 000000000000004d in the pack");
        assert_eq!(why(&described(V_TRIANGLE, Some(P_TAKING), target.clone()), true), "no finished quad mask pixel program 0000000000000004 in the pack");
        assert_eq!(
            why(&described(V_TRIANGLE, Some(P_TAKING), target.clone()), false),
            "vertex 0000000000000002 with pixel 0000000000000004: the pixel program takes texcoord0 (row 1, xy), which nobody hands on"
        );
        assert!(why(&described(V_FORGOTTEN, None, depth_alone()), false).starts_with("vertex 0000000000000005: the card refuses it: "));
        let two_firsts = Pipeline { mesh: Some(M_TRIANGLE), ..described(V_TRIANGLE, None, depth_alone()) };
        assert!(why(&two_firsts, false).contains("neither a compute program nor"));
        assert!(why(&Pipeline { graphics: None, ..described(V_TRIANGLE, None, target) }, false).contains("neither a compute program nor"));
        let stats = pipelines.stats();
        assert_eq!((stats.made, stats.failed, stats.waiting), (0, 6, 0));
        // A refusal is an answer like any other: asked for again it is the same.
        assert_eq!(why(&two_firsts, false), why(&two_firsts, false));
        assert_eq!(pipelines.stats().failed, 6);

        // Nobody makes these: a wait ends by itself, and with the renderer.
        let idle = Pipelines::new(&device, pack, 0).unwrap();
        let never = idle.get(&described(V_TRIANGLE, None, depth_alone()), false);
        assert!(never.wait(Duration::from_millis(5)).is_none() && never.failed().is_none());
        assert!(!never.set(&Card::new(device).list));
        drop(idle);
        assert_eq!(never.failed(), Some("given up: the renderer ends"));
        assert!(never.wait(Duration::from_secs(20)).is_none());
    }

    #[test]
    fn what_the_driver_gave_up_on_after_long_is_not_tried_again() {
        use super::super::compiled::{Compiled, card};
        let (Some(device), Some(pack)) = (device(), small_pack("long")) else { return };
        let at = std::env::temp_dir().join(format!("xiaohu_native_pc_gave_up_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(&at).unwrap();
        let head = card(&device).expect("the card");
        let open = || {
            let kept = Compiled::open(&at, card(&device).expect("the card")).expect("the files");
            Pipelines::with(&device, pack.clone(), 0, Some(kept)).unwrap().without(Some(Broken::open(&at, &head)))
        };
        let refused = described(V_FORGOTTEN, None, depth_alone());
        let pipelines = open();
        // Refused at once it is asked for again: that may have been anything.
        assert!(pipelines.keep(&refused, false).unwrap_err().contains("refuses it"));
        let (what, name) = pipelines.missing(&refused, false).unwrap();
        assert!(what == Missing::Whole && !pipelines.broken().unwrap().has(name));
        AT_ONCE.set(true);
        assert!(pipelines.keep(&refused, false).unwrap_err().contains("refuses it"));
        AT_ONCE.set(false);
        assert!(pipelines.missing(&refused, false).unwrap().0 == Missing::Never && !pipelines.keep(&refused, false).unwrap());
        drop(pipelines);
        assert!(open().missing(&refused, false).unwrap().0 == Missing::Never, "nor by the next start");
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn where_the_driver_cannot_compile_one_of_ours_the_packs_own_runs() {
        use super::super::compiled::{Compiled, card};
        use super::super::bindings::tests::COMPUTE;
        const RENEWED: u64 = 0x0e90_505e_ff27_4aa4;
        let Some(device) = device() else { return };
        let ours = include_bytes!("../../shaders/programs/0e90505eff274aa4.dxil");
        // (The same in all but its mark: it declares the same.)
        let mut own = ours.to_vec();
        own[4] ^= 1;
        let pack = Arc::new(pack("own", &[(RENEWED, 3, 0, Data::of(COMPUTE).written(), own.clone())]));
        let at = std::env::temp_dir().join(format!("xiaohu_native_pc_own_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(&at).unwrap();
        let head = card(&device).expect("the card");
        let kept = Compiled::open(&at, card(&device).expect("the card")).expect("the files");
        let pipelines = Pipelines::with(&device, pack.clone(), 0, Some(kept)).unwrap().without(Some(Broken::open(&at, &head)));
        let of = Pipeline { compute: Some(RENEWED), mesh: None, vertex: None, pixel: None, graphics: None };
        let recipe = pipelines.shared.recipe(&of, false).unwrap().1;
        let broken = pipelines.broken().unwrap();
        let (code, _, name, is) = recipe.code(&pack, Some(broken)).unwrap();
        assert!(*code == *ours && !is);
        broken.add(name, "compute 0e90505eff274aa4");
        let (code, _, other, is) = recipe.code(&pack, Some(broken)).unwrap();
        assert!(*code == *own && other != name && is && recipe.is_own(&pack, Some(broken)));
        assert_eq!(pipelines.missing(&of, false).unwrap(), (Missing::Whole, other), "it is one to be made");
        // That one on the list, too: there is nothing behind it.
        broken.add(other, "compute 0e90505eff274aa4");
        assert!(pipelines.missing(&of, false).unwrap().0 == Missing::Never);
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn where_the_driver_refuses_a_program_its_plain_form_runs() {
        use super::super::compiled::{Compiled, card};
        const NO_CONSTANTS: &str = "float4 main(uint i : SV_VertexID) : SV_Position { return float4(i & 1, i >> 1, 0.5, 1); }";
        let (Some(device), Some(usual), Some(plain)) = (device(), compiled("vs_6_0", TRIANGLE), compiled("vs_6_0", NO_CONSTANTS)) else { return };
        // (The usual form reads constants its bindings say nothing of.)
        let form = |form, bindings, code: &[u8]| (V_FORGOTTEN, 1, form, bindings, code.to_vec());
        let pack = Arc::new(pack("plain", &[form(0, Data::of(VERTEX).written(), &usual), form(3, Vec::new(), &plain)]));
        let at = std::env::temp_dir().join(format!("xiaohu_native_pc_plain_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(&at).unwrap();
        let head = card(&device).expect("the card");
        let open = |threads| {
            let kept = Compiled::open(&at, card(&device).expect("the card")).expect("the files");
            Pipelines::with(&device, pack.clone(), threads, Some(kept)).unwrap().without(Some(Broken::open(&at, &head)))
        };
        let of = described(V_FORGOTTEN, None, depth_alone());
        // In play: the draw gets its pipeline at the first try.
        let pipelines = open(1);
        let made = pipelines.get(&of, false);
        assert!(made.wait(Duration::from_secs(20)).is_some(), "{:?}", made.failed());
        let recipe = pipelines.shared.recipe(&of, false).unwrap().1;
        let (code, .., is) = recipe.code(&pack, pipelines.broken()).unwrap();
        assert!(*code == *plain && is && pipelines.stats().failed == 0);
        drop((made, pipelines));
        // Before play, and from the next start on: the usual one is not asked for again.
        for list in [true, false] {
            if !list {
                let _ = std::fs::remove_dir_all(&at);
                std::fs::create_dir_all(&at).unwrap();
            }
            let pipelines = open(0);
            assert_eq!(recipe.code(&pack, pipelines.broken()).unwrap().3, list);
            pipelines.keep(&of, false).unwrap();
            assert!(recipe.is_own(&pack, pipelines.broken()) && pipelines.missing(&of, false).unwrap().0 != Missing::Never);
        }
        let _ = std::fs::remove_dir_all(&at);
    }

    /// Pipelines nobody makes by himself, which keep what is made and what is refused in the folder `at`.
    fn keeping(device: &ID3D12Device, pack: &Arc<Pack>, at: &Path) -> Pipelines {
        use super::super::compiled::{Compiled, card};
        let head = card(device).expect("the card");
        let kept = Compiled::open(at, card(device).expect("the card")).expect("the files");
        Pipelines::with(device, pack.clone(), 0, Some(kept)).unwrap().without(Some(Broken::open(at, &head)))
    }

    /// An empty folder for that.
    fn emptied(name: &str) -> PathBuf {
        let at = std::env::temp_dir().join(format!("xiaohu_native_pc_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(&at).unwrap();
        at
    }

    /// What is on the list there, without the names.
    fn listed(at: &Path) -> Vec<String> {
        let text = std::fs::read_to_string(at.join(super::super::broken::FILE)).unwrap_or_default();
        text.lines().skip(1).map(|line| line.split_once(' ').expect("a name").1.to_owned()).collect()
    }

    fn meshed(mesh: u64, pixel: Option<u64>, graphics: Graphics) -> Pipeline {
        Pipeline { compute: None, mesh: Some(mesh), vertex: None, pixel, graphics: Some(graphics) }
    }

    /// [`MESH_TRIANGLE`], and another program that binds the same.
    fn two_meshes() -> Option<[Vec<u8>; 2]> {
        Some([compiled("ms_6_5", MESH_TRIANGLE)?, compiled("ms_6_5", &MESH_TRIANGLE.replace("? 3 :", "? 4 :"))?])
    }

    /// (No program of ours is refused by any driver there is. One whose binding data leaves something out stands for it.)
    #[test]
    fn where_the_driver_does_not_take_a_form_for_this_card_the_usual_one_runs() {
        use super::super::broken::InHand;
        use super::super::nvidia::tests::{GRASS, as_if};
        use super::super::programs::Programs as Drawn;
        const WITHOUT_WORDS: &str = "struct V { float4 at : SV_Position; };
            [outputtopology(\"triangle\")] [numthreads(1, 1, 1)] void main(out vertices V v[3], out indices uint3 t[1]) {
                SetMeshOutputCounts(3, 1); t[0] = uint3(0, 1, 2); for (uint n = 0; n < 3; ++n) v[n].at = float4(n & 1, n >> 1, 0.5, 1); }";
        let (Some(device), Some([title, ours]), Some(plain)) = (device(), two_meshes(), compiled("ms_6_5", WITHOUT_WORDS)) else { return };
        let _nvidia = as_if(&[]);
        let depth_word = Data { words: vec![[1, 1, 0, 3]], ..Data::of(MESH) }.written();
        // (The plain form binds what the usual one does, so it is nothing to run in the place of ours; the driver would take it.)
        let forms = [(GRASS, 4, USUAL, depth_word, title.clone()), (GRASS, 4, OWN, Data::of(MESH).written(), ours.clone()), (GRASS, 4, PLAIN, Vec::new(), plain)];
        let pack = Arc::new(pack("form", &forms));
        let at = emptied("form");
        // In play: what draws goes on with the usual one and its plan, and whoever asks from now on gets that at once.
        let words: Arc<[u8]> = {
            let part = |kind: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, value: u32| [kind.0 as u32, 4, value].map(u32::to_le_bytes).concat();
            let depth = part(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, DXGI_FORMAT_D32_FLOAT.0 as u32);
            let topology = part(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0 as u32);
            [&[1, 7][..], &GRASS.to_le_bytes(), &[1], &depth, &topology].concat().into()
        };
        let of = created::pipeline(&words).expect("a description");
        let drawn = Drawn::new(keeping(&device, &pack, &at), Box::new(move |_| Some(words.clone())), Duration::from_secs(20));
        let program = drawn.of(1).expect("described");
        let shared = &drawn.pipelines.shared;
        let made = drawn.pipelines.get(&of, false);
        let recipe = made.recipe.as_ref().expect("a recipe");
        assert!(recipe.is_ours() && *recipe.programs.first.code == *ours);
        shared.make_one(&made);
        assert!(made.failed().is_some_and(|why| why.contains("refuses it")), "{:?}", made.failed());
        let usual = made.instead().expect("the usual one in its place");
        assert!(usual.state().is_some() && usual.instead().is_none(), "{:?}", usual.failed());
        assert!(*usual.recipe.as_ref().unwrap().programs.first.code == *title && !Arc::ptr_eq(&made.plan, &usual.plan));
        assert!(Arc::ptr_eq(usual, &drawn.pipelines.get(&of, false)) && Arc::ptr_eq(usual, drawn.ready(&program, false).expect("it draws")));
        let on_the_list = format!("for good: mesh {GRASS:016x}, in the form for NVIDIA's cards");
        assert_eq!(listed(&at), [on_the_list.clone()]);
        // The next start knows of it, and does not ask for ours any more. (The one before lets go of the files first, as when the game ends.)
        drop((program, made, drawn));
        let next = keeping(&device, &pack, &at);
        let recipe = next.shared.recipe(&of, false).unwrap().1;
        assert!(!recipe.is_ours() && recipe.of.is_none() && *recipe.programs.first.code == *title);
        assert!(next.missing(&of, false).unwrap().0 != Missing::Never);
        drop(next);
        let _ = std::fs::remove_dir_all(&at);
        // Before play: both names are told, and only one place is taken by the two.
        let at = emptied("form-before");
        let pipelines = keeping(&device, &pack, &at);
        // SAFETY: atomics, for which noughts will do.
        let hand: Box<InHand> = unsafe { Box::new(std::mem::zeroed()) };
        let (mut names, mut place) = (Vec::new(), None);
        let kept = pipelines.keep_told(&of, false, &mut |name, of| {
            names.push(name);
            place = hand.goes_on(place, name, of);
        });
        assert!(kept == Ok(true) && names.len() == 2 && names[0] != names[1], "{kept:?} {names:?}");
        hand.ends(place.expect("a place"));
        assert!(hand.left(&mut |_, _| ()).is_empty(), "nothing is left in hand");
        assert_eq!((listed(&at), pipelines.keep(&of, false)), (vec![on_the_list], Ok(false)));
        drop(pipelines);
        let _ = std::fs::remove_dir_all(&at);
    }

    /// The usual one runs on every card, and may have been refused for something that is not there the next time.
    #[test]
    fn a_usual_program_that_is_refused_behind_ours_does_not_stay_out() {
        use super::super::nvidia::tests::{GRASS, as_if};
        let (Some(device), Some([title, ours])) = (device(), two_meshes()) else { return };
        let pixels = [1, 2].map(|n| compiled("ps_6_0", &format!("float4 main() : SV_Target {{ return {n}; }}")));
        let [Some(pixel), Some(other_pixel)] = pixels else { return };
        // (Both leave out the words their code reads.)
        let without = || Data::of(MESH).written();
        let beside = vec![(GRASS, 4, USUAL, without(), title.clone()), (GRASS, 4, OWN, without(), ours.clone())];
        let pair = vec![
            (1, 4, USUAL, without(), title),
            (1, 4, PACKED, vec![1; 8], ours),
            (2, 2, USUAL, Data::of(PIXEL).written(), pixel),
            (2, 2, PACKED, vec![1; 8], other_pixel),
        ];
        let target = Graphics { targets: drawing_to(&[DXGI_FORMAT_R8G8B8A8_UNORM]), ..depth_alone() };
        let _nvidia = as_if(&[("XIAOHU_NATIVE_PAIR_PACK", "1")]);
        for (name, programs, of) in [("beside", beside, meshed(GRASS, None, depth_alone())), ("pair", pair, meshed(1, Some(2), target))] {
            let pack = Arc::new(pack(name, &programs));
            let at = emptied(name);
            let pipelines = keeping(&device, &pack, &at);
            let recipe = pipelines.shared.recipe(&of, false).unwrap().1;
            let ours = recipe.code(&pack, None).unwrap().2;
            assert!(recipe.is_at_ours(&pack, pipelines.broken()), "{name}");
            // Before play, twice: it is an error each time and not something that is there.
            for _ in 0..2 {
                assert!(pipelines.keep(&of, false).unwrap_err().contains("refuses it"), "{name}");
            }
            let usual = recipe.code(&pack, pipelines.broken()).unwrap().2;
            let broken = pipelines.broken().unwrap();
            assert!(usual != ours && broken.has(ours) && !broken.has(usual) && !recipe.is_at_ours(&pack, Some(broken)), "{name}");
            assert_eq!(listed(&at).len(), 1, "{name}");
            assert!(listed(&at)[0].ends_with(", in the form for NVIDIA's cards"), "{name}");
            drop(pipelines);
            // In play the same, and it is not tried a third time.
            for at in [at.clone(), emptied(&format!("{name}-play"))] {
                let pipelines = keeping(&device, &pack, &at);
                let made = pipelines.get(&of, false);
                pipelines.shared.make_one(&made);
                assert!(made.failed().is_some() && made.instead().is_none() && !pipelines.broken().unwrap().has(usual), "{name}");
                assert_eq!((listed(&at).len(), pipelines.stats().failed), (1, 1), "{name}");
                drop(pipelines);
                let _ = std::fs::remove_dir_all(&at);
            }
        }
    }

    /// The name of a pipeline is that of the whole program still, and the next start makes the pack anew.
    #[test]
    fn a_program_that_came_to_harm_on_the_disk_does_not_go_on_the_list() {
        use super::super::nvidia::tests::{GRASS, as_if};
        let (Some(device), Some([title, ours])) = (device(), two_meshes()) else { return };
        let _nvidia = as_if(&[]);
        let depth_word = || Data { words: vec![[1, 1, 0, 3]], ..Data::of(MESH) }.written();
        let whole = super::super::pack::tests::written(&[(GRASS, 4, USUAL, depth_word(), title.clone()), (GRASS, 4, OWN, depth_word(), ours.clone())]);
        let at = emptied("harm");
        let opened = |name: &str, change: &dyn Fn(&mut Vec<u8>)| {
            let (file, mut bytes) = (at.join(name), whole.clone());
            change(&mut bytes);
            std::fs::write(&file, bytes).unwrap();
            Arc::new(Pack::open(&file).unwrap())
        };
        // (The first letter of the container's tag. The sum behind it, which the name is made of, is as it was.)
        let first = whole.len() - ours.len();
        let [harmed, good] = [opened("harmed.pack", &|bytes| bytes[first] ^= 1), opened("good.pack", &|_| {})];
        let of = meshed(GRASS, None, depth_alone());
        // Before play, and in play, where the usual one runs until then.
        let pipelines = keeping(&device, &harmed, &at);
        assert!(pipelines.keep(&of, false).unwrap_err().contains("refuses it"));
        assert!(at.join("harmed.pack.damaged").exists() && listed(&at).is_empty());
        let made = pipelines.get(&of, false);
        pipelines.shared.make_one(&made);
        let usual = made.instead().expect("the usual one in its place");
        assert!(usual.state().is_some() && *usual.recipe.as_ref().unwrap().programs.first.code == *title);
        assert!(listed(&at).is_empty());
        let name = made.recipe.as_ref().unwrap().code(&harmed, None).unwrap().2;
        drop((made, pipelines));
        // Made anew it has the same name, and runs.
        let pipelines = keeping(&device, &good, &at);
        assert_eq!(pipelines.missing(&of, false).unwrap(), (Missing::Whole, name));
        assert!(pipelines.shared.recipe(&of, false).unwrap().1.is_ours() && pipelines.keep(&of, false) == Ok(true));
        drop((pipelines, good, harmed));
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn no_draw_waits_for_what_the_driver_is_never_done_with() {
        let (Some(device), Some(pack)) = (device(), small_pack("stuck")) else { return };
        let pipelines = Pipelines::new(&device, pack, 0).unwrap();
        let made = pipelines.get(&described(V_TRIANGLE, None, depth_alone()), false);
        assert!(made.stuck().is_none(), "nobody is at it");
        assert!(made.begin() && made.stuck().is_none(), "it has only just begun");
        let long = STUCK.as_millis() as u64 + 1000;
        made.since.store(clock() - long, Ordering::Release);
        assert_eq!(made.stuck().as_deref(), Some("vertex 0000000000000002"));
        made.finish(Err("at last".into()), false);
        assert!(made.stuck().is_none() && made.failed().is_some());
    }

    const SIZE: u32 = 4;

    /// A depth target of four by four pixels and a queue to draw to it.
    struct Card {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList6,
        fence: ID3D12Fence,
        depth: ID3D12Resource,
        view: ID3D12DescriptorHeap,
        /// Those the programs see: empty, but every root signature of ours wants them set.
        heaps: [Option<ID3D12DescriptorHeap>; 2],
        back: ID3D12Resource,
        place: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    }

    impl Card {
        fn new(device: ID3D12Device) -> Self {
            // SAFETY: plain creations on a live device; the descriptions live through their calls.
            unsafe {
                let queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList6 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                list.Close().unwrap();
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(SIZE),
                    Height: SIZE,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_D32_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                    ..Default::default()
                };
                let clear = D3D12_CLEAR_VALUE { Format: desc.Format, Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 1.0, Stencil: 0 } } };
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let mut depth: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_DEPTH_WRITE, Some(&clear), &mut depth).unwrap();
                let depth = depth.unwrap();
                let heap = |kind, flags| device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: 1, Flags: flags, NodeMask: 0 }).unwrap();
                let view = heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV, D3D12_DESCRIPTOR_HEAP_FLAG_NONE);
                let heaps = [D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER].map(|kind| Some(heap(kind, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE)));
                device.CreateDepthStencilView(&depth, None, view.GetCPUDescriptorHandleForHeapStart());
                let (mut place, mut total) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0);
                device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut place), None, None, Some(&mut total));
                let back = buffer(&device, D3D12_HEAP_TYPE_READBACK, total, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST).unwrap();
                let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                Self { device, queue, allocator, list, fence, depth, view, heaps, back, place }
            }
        }

        /// The depths of the picture after a clear to 1 and one draw of three vertices (or one mesh), with the words set by the plan.
        fn draw(&self, made: &Made, mesh: bool, word: impl Fn(Source) -> u32) -> [[f32; SIZE as usize]; SIZE as usize] {
            assert!(made.wait(Duration::from_secs(20)).is_some(), "{:?}", made.failed());
            // SAFETY: a list of ours, run and waited for before anything it uses goes.
            unsafe {
                self.allocator.Reset().unwrap();
                self.list.Reset(&self.allocator, None).unwrap();
                assert!(made.set(&self.list));
                self.list.SetDescriptorHeaps(&self.heaps);
                self.list.SetGraphicsRootSignature(made.signature.as_ref());
                for stage in &made.plan.stages {
                    let Some(words) = &stage.words else { continue };
                    let WordsAt::Constants { param } = words.at else { panic!("no room for a few words?") };
                    // (What no program asks for is nonsense, so that one that reads it is seen.)
                    let mut values = vec![0xdead_beef_u32; words.count as usize];
                    words.from.iter().for_each(|&(at, from)| values[at as usize] = word(from));
                    self.list.SetGraphicsRoot32BitConstants(param, words.count, values.as_ptr().cast(), 0);
                }
                let view = self.view.GetCPUDescriptorHandleForHeapStart();
                self.list.ClearDepthStencilView(view, D3D12_CLEAR_FLAG_DEPTH, 1.0, 0, None);
                self.list.OMSetRenderTargets(0, None, false, Some(&view));
                self.list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: SIZE as f32, Height: SIZE as f32, MinDepth: 0.0, MaxDepth: 1.0 }]);
                self.list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: SIZE as i32, bottom: SIZE as i32 }]);
                if mesh {
                    self.list.DispatchMesh(1, 1, 1);
                } else {
                    self.list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                    self.list.DrawInstanced(3, 1, 0, 0);
                }
                self.list.ResourceBarrier(&[transition(&self.depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.back),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: self.place },
                };
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.depth),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                self.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                self.list.ResourceBarrier(&[transition(&self.depth, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE)]);
                self.list.Close().unwrap();
                self.queue.ExecuteCommandLists(&[Some(self.list.cast().unwrap())]);
                let value = self.fence.GetCompletedValue() + 1;
                self.queue.Signal(&self.fence, value).unwrap();
                // (Without an event the call itself waits.)
                self.fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default()).unwrap();
                self.device.GetDeviceRemovedReason().unwrap();
                let at = mapped(&self.back).unwrap() as *const f32;
                let picture = std::array::from_fn(|y| std::array::from_fn(|x| at.add(y * self.place.Footprint.RowPitch as usize / 4 + x).read()));
                self.back.Unmap(0, None);
                picture
            }
        }
    }

    /// Drawn on the card: the words go where the plan says, a rectangle of three corners is drawn whole, and the quad mask leaves out the
    /// pixels it should, behind each kind of first stage.
    #[test]
    fn rectangles_are_whole_and_the_quad_mask_leaves_pixels_out() {
        let (Some(device), Some(pack)) = (device(), small_pack("drawn")) else { return };
        complaints(&device);
        let pipelines = Pipelines::new(&device, pack, 2).unwrap();
        let card = Card::new(device.clone());
        let word = |mask: u32| move |from| match from {
            Source::Constant { slot: 1, dword: 3 } => 0.25f32.to_bits(),
            Source::QuadMask => mask,
            Source::Zero => 0,
            other => panic!("{other:?}"),
        };
        let rectangle = |vertex| described(vertex, None, Graphics { topology: TOPOLOGY_RECTANGLES, ..depth_alone() });
        let mesh = Pipeline { compute: None, mesh: Some(M_TRIANGLE), vertex: None, pixel: None, graphics: Some(depth_alone()) };
        let kinds = [(described(V_TRIANGLE, None, depth_alone()), false), (rectangle(V_CORNERS), false), (mesh, true)];
        // As a triangle the three corners leave a part of the picture empty: what the geometry stage is for.
        let half = card.draw(&pipelines.get(&described(V_CORNERS, None, depth_alone()), false), false, word(0));
        assert!(half.iter().flatten().filter(|&&d| d == 1.0).count() >= 6, "{half:?}");
        for (p, is_mesh) in &kinds {
            assert_eq!(card.draw(&pipelines.get(p, false), *is_mesh, word(0)), [[0.25; 4]; 4]);
            for mask in 0..16u32 {
                let want: [[f32; 4]; 4] = std::array::from_fn(|y| std::array::from_fn(|x| if mask >> (x & 1 | (y & 1) << 1) & 1 != 0 { 0.25 } else { 1.0 }));
                assert_eq!(card.draw(&pipelines.get(p, true), *is_mesh, word(mask)), want, "mask {mask:04b}");
            }
        }
        assert_eq!(complaints(&device), Vec::<String>::new());
    }

    /// Whichever three of a rectangle's corners the engine gives, and in whatever order: all of it is drawn, with the right values at every pixel, and
    /// it faces as the three do. Three that are no such corners, or lie at different distances, stay the triangle they are.
    #[test]
    fn a_rectangles_fourth_corner_follows_from_any_three() {
        // The word: which corner each vertex is, two bits a vertex; 256: the third lies further in; 512: it lies further away.
        const BOTH: &str = "cbuffer W : register(b0) { uint4 w[1]; };
            struct V { float4 at : SV_Position;
            #ifdef COLOUR
                COLOUR colour : COLOR0;
            #endif
            #ifdef FIRST
                FIRST first : TEXCOORD0;
            #endif
            #ifdef SECOND
                SECOND second : TEXCOORD1;
            #endif
            };
            void spread(float2 c, out float2 v) { v = c; }
            void spread(float2 c, out float4 v) { v = float4(c, 1 - c); }
            float2 back(float2 v) { return v; }
            float2 back(float4 v) { return (v.xy + 1 - v.zw) / 2; }
            float depth(float2 c) { return 0.1 + 0.5 * c.x + 0.25 * c.y; }
            V corner(uint n : SV_VertexID) {
                const uint which = w[0].y >> 2 * n & 3;
                float2 c = float2(which & 1, which >> 1);
                if (n == 2 && (w[0].y & 256) != 0) c = c / 2 + 0.25;
                const float far = n == 2 && (w[0].y & 512) != 0 ? 2 : 1;
                V v;
                v.at = far * float4(2 * c.x - 1, 1 - 2 * c.y, depth(c), 1);
            #ifdef COLOUR
                spread(c, v.colour);
            #endif
            #ifdef FIRST
                spread(c, v.first);
            #endif
            #ifdef SECOND
                spread(c, v.second);
            #endif
                return v;
            }
            float pixel(V v) : SV_Depth {
                float2 c = 0; float n = 0;
            #ifdef COLOUR
                c += back(v.colour); ++n;
            #endif
            #ifdef FIRST
                c += back(v.first); ++n;
            #endif
            #ifdef SECOND
                c += back(v.second); ++n;
            #endif
                return depth(c / n);
            }";
        // What the vertex programs of the game's hand on. (The first of them nothing but the place, so the depth is that one's.)
        const KINDS: [&str; 5] = [
            "",
            "#define FIRST float2",
            "#define FIRST float4",
            "#define FIRST float4\n#define SECOND float4",
            "#define COLOUR float4\n#define FIRST float2",
        ];
        let Some(device) = device() else { return };
        let mut programs = Vec::new();
        for (values, hash) in KINDS.iter().zip((10..).step_by(2)) {
            // (One of the two is the program, by its name.)
            let source = |entry: &str| format!("{values}\n{}", BOTH.replace(entry, "main("));
            let Some(vertex) = compiled("vs_6_0", &source("corner(")) else { return };
            programs.push((hash, 1, 0, Data { words: vec![[1, 1, 0, 3]], ..Data::of(VERTEX) }.written(), vertex));
            if !values.is_empty() {
                programs.push((hash + 1, 2, 0, Data::of(PIXEL).written(), compiled("ps_6_0", &source("pixel(")).unwrap()));
            }
        }
        complaints(&device);
        let pipelines = Pipelines::new(&device, Arc::new(pack("corners", &programs)), 2).unwrap();
        let card = Card::new(device.clone());
        let near = |a: [[f32; 4]; 4], b: [[f32; 4]; 4]| a.iter().flatten().zip(b.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-5);
        let orders: Vec<[u32; 3]> = (0..64).map(|n| [n & 3, n >> 2 & 3, n >> 4]).filter(|[a, b, c]| a != b && b != c && a != c).collect();
        assert_eq!(orders.len(), 24);
        for (values, hash) in KINDS.iter().zip((10..).step_by(2)) {
            let of = |topology| {
                let mut g = Graphics { topology, ..depth_alone() };
                g.rasterizer.CullMode = D3D12_CULL_MODE_BACK;
                pipelines.get(&described(hash, (!values.is_empty()).then_some(hash + 1), g), false)
            };
            let (rectangles, triangles) = (of(TOPOLOGY_RECTANGLES), of(D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0));
            for order in &orders {
                let draw = |with: &Arc<Made>, more: u32| {
                    let word = order[0] | order[1] << 2 | order[2] << 4 | more;
                    card.draw(with, false, |from| match from {
                        Source::Constant { slot: 1, dword: 3 } => word,
                        Source::QuadMask | Source::Zero => 0,
                        other => panic!("{other:?}"),
                    })
                };
                // (Its rows go down, so it turns to the right if this is more than nothing.)
                let [a, b, c] = order.map(|n| [n & 1, n >> 1].map(|n| n as i32));
                let front = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]) > 0;
                let at = |n: usize| (n as f32 + 0.5) / 4.0;
                let want = std::array::from_fn(|y| std::array::from_fn(|x| if front { 0.1 + 0.5 * at(x) + 0.25 * at(y) } else { 1.0 }));
                let got = draw(&rectangles, 0);
                assert!(near(got, want), "{values:?}, corners {order:?}: {got:?}, not {want:?}");
                for more in [256, 512] {
                    let (got, want) = (draw(&rectangles, more), draw(&triangles, more));
                    assert!(near(got, want), "{values:?}, corners {order:?} and {more}: {got:?}, not {want:?}");
                    assert_eq!(got.iter().flatten().any(|&d| d != 1.0), front, "{values:?}, corners {order:?} and {more}: {got:?}");
                }
            }
        }
        assert_eq!(complaints(&device), Vec::<String>::new());
    }

    /// What [`values::misfit`] says is what D3D12 says, on the card and in software; and what it takes gets the values it asks for, also
    /// where they lie in other places than they are taken from.
    #[test]
    fn values_are_matched_as_d3d12_matches_them() {
        // Handed on: A in row 1, B and C side by side in row 2, a whole number in row 3.
        const CORNER: &str = "struct V { float4 at : SV_Position; float4 a : A; float2 b : B; float2 c : C; nointerpolation uint id : ID; };
            V corner(uint n) { V v; v.at = float4(n == 2 ? 3 : -1, n == 1 ? -3 : 1, 0.5, 1); v.a = float4(0.1, 0.2, 0.3, 0.4); v.b = float2(0.5, 0.55); v.c = float2(0.6, 0.65); v.id = 7; return v; }";
        let vertex = format!("{CORNER} V main(uint n : SV_VertexID) {{ return corner(n); }}");
        let mesh = format!(
            "{CORNER} [outputtopology(\"triangle\")] [numthreads(1, 1, 1)] void main(out vertices V v[3], out indices uint3 t[1]) {{
                SetMeshOutputCounts(3, 1); t[0] = uint3(0, 1, 2); for (uint n = 0; n < 3; ++n) v[n] = corner(n); }}"
        );
        // What a pixel program takes, what it writes as the depth, and that depth behind the vertex and behind the mesh program. None: they
        // do not go together.
        const REFUSED: Option<f32> = None;
        let pixels = [
            ("float4 a : A", "a.y", Some(0.2), Some(0.2)),
            ("float4 a : A, float2 b : B, float2 c : C, nointerpolation uint id : ID", "c.y", Some(0.65), Some(0.65)),
            // Fewer components than are handed on.
            ("float2 a : A", "a.y", Some(0.2), REFUSED),
            ("float c : C", "c", REFUSED, REFUSED),
            // More.
            ("float4 a : A, float4 b : B", "b.y", REFUSED, REFUSED),
            // In another row; in another row and other columns.
            ("float2 b : B", "b.y", REFUSED, Some(0.55)),
            ("float2 c : C", "c.y", REFUSED, Some(0.65)),
            ("nointerpolation uint id : ID, float2 b : B", "id / 16.0 + b.x / 2", REFUSED, Some(0.6875)),
            // Of another kind: signed, or not as exact.
            ("float4 a : A, float2 b : B, float2 c : C, nointerpolation int id : ID", "id / 16.0", REFUSED, REFUSED),
            ("float4 a : A, min16float2 b : B", "b.y", REFUSED, REFUSED),
            // Not handed on, or only behind one of the two.
            ("float d : D", "d", REFUSED, REFUSED),
            ("uint layer : SV_RenderTargetArrayIndex", "layer + 0.5", REFUSED, REFUSED),
            ("uint triangle_ : SV_PrimitiveID", "triangle_ + 0.75", Some(0.75), REFUSED),
            ("bool front : SV_IsFrontFace", "front ? 0.25 : 0.75", Some(0.75), Some(0.75)),
            ("float3 place : SV_Barycentrics", "(place.x + place.y + place.z) / 2", Some(0.5), Some(0.5)),
        ];
        let sources = pixels.map(|(takes, value, ..)| format!("float main(float4 at : SV_Position, {takes}) : SV_Depth {{ return {value}; }}"));
        let (Some(card), Some(vertex), Some(mesh)) = (device(), compiled("vs_6_0", &vertex), compiled("ms_6_5", &mesh)) else { return };
        let mut programs = vec![(1, 1, 0, Data::of(VERTEX).written(), vertex), (2, 4, 0, Data::of(MESH).written(), mesh)];
        programs.extend(sources.iter().zip(10..).map(|(source, hash)| (hash, 2, 0, Data::of(PIXEL).written(), compiled("ps_6_1", source).unwrap())));
        let pack = Arc::new(pack("matched", &programs));
        for device in [card, software_device()] {
            let card = Card::new(device.clone());
            let idle = Pipelines::new(&device, pack.clone(), 0).unwrap();
            for (&(takes, _, behind_vertex, behind_mesh), hash) in pixels.iter().zip(10..) {
                let after = |vertex, mesh| Pipeline { compute: None, mesh, vertex, pixel: Some(hash), graphics: Some(depth_alone()) };
                for (p, want) in [(after(Some(1), None), behind_vertex), (after(None, Some(2)), behind_mesh)] {
                    let is_mesh = p.mesh.is_some();
                    let made = idle.get(&p, false);
                    let recipe = made.recipe.as_ref().unwrap();
                    let (Pixel::Of(pixel), first) = (&recipe.programs.pixel, &recipe.programs.first) else { panic!() };
                    let ours = values::misfit(&values::handed_on(&first.code).unwrap(), &values::taken(&pixel.code).unwrap(), is_mesh);
                    made.finish(recipe.make_of(&idle.shared.device, &first.code, Some(&pixel.code), None), false);
                    let it = format!("{takes}, behind {}: we say {ours:?}, D3D12 {:?}", if is_mesh { "a mesh program" } else { "a vertex program" }, made.failed());
                    assert_eq!((ours.is_none(), made.state().is_some()), (want.is_some(), want.is_some()), "{it}");
                    if let Some(want) = want {
                        let drawn = card.draw(&made, is_mesh, |from| panic!("{from:?}"));
                        assert!(drawn.iter().flatten().all(|d| (d - want).abs() < 1e-4), "{it}: {drawn:?}");
                    }
                }
            }
        }
    }

    /// The program we embed is signed, takes the position alone and at the row the finished programs hand it on.
    #[test]
    fn the_quad_masks_program_is_its_sources_signed_and_takes_the_position_alone() {
        assert!(QUAD_MASK_SHADER.starts_with(b"DXBC") && QUAD_MASK_SHADER[4..20].iter().any(|&b| b != 0), "compiled with dxil.dll beside dxc.exe");
        let taken = values::taken(QUAD_MASK_SHADER).unwrap();
        assert_eq!(taken.iter().map(ToString::to_string).collect::<Vec<_>>(), ["sv_position0 (row 0, xyzw)"]);
        assert_eq!(QUAD_MASK_BINDINGS.word_count(), 4);
        let Some(again) = compiled("ps_6_0", include_str!("../../shaders/quad_mask.hlsl")) else { return };
        assert!(again == QUAD_MASK_SHADER, "shaders/quad_mask.dxil is not this source's compile: make it again as its header says");
    }

    // -------------------------------------------------------------------
    // With the game's files and on the card.
    // -------------------------------------------------------------------

    fn kind(p: &Pipeline, quad: bool) -> String {
        let Some(g) = &p.graphics else { return "compute".to_owned() };
        let first = if p.mesh.is_some() { "mesh" } else { "vertex" };
        let shape = match g.topology {
            TOPOLOGY_RECTANGLES => ", rectangles",
            TOPOLOGY_QUADS => ", quads",
            _ => "",
        };
        format!("{first}{}{shape}{}", if p.pixel.is_some() { " with pixel" } else { " alone" }, if quad { ", quad mask" } else { "" })
    }

    /// Whether the programs fit each other only in joined forms.
    fn joined_only(pack: &Pack, p: &Pipeline) -> bool {
        let (Some(first), Some(pixel)) = (p.mesh.and_then(|h| pack.find(h, Stage::Mesh)), p.pixel.and_then(|h| pack.find(h, Stage::Pixel))) else { return false };
        values::misfit(&values::handed_on(&first.code).unwrap(), &values::taken(&pixel.code).unwrap(), true).is_some()
    }

    /// `why` without what differs from pipeline to pipeline: its hashes.
    fn class(why: &str) -> String {
        why.split(' ').map(|w| if w.trim_end_matches([':', ',']).len() == 16 && w.bytes().take(16).all(|b| b.is_ascii_hexdigit()) { "*" } else { w }).collect::<Vec<_>>().join(" ")
    }

    /// How a run over some of the game's pipelines went.
    #[derive(Default)]
    struct Went {
        /// By kind: made, not made.
        kinds: BTreeMap<String, [usize; 2]>,
        /// By reason: how many, and the first few as they were told.
        failed: BTreeMap<String, (usize, Vec<String>)>,
        /// What the debug layer said of those that were made.
        said: BTreeMap<String, usize>,
        /// Those made, each counted once.
        made: u64,
        milliseconds: f64,
        longest: f64,
    }

    impl Went {
        fn print(&self, began: Instant) {
            let [made, not] = [0, 1].map(|i| self.kinds.values().map(|k| k[i]).sum::<usize>());
            println!("{made} made and {not} not in {:.1?}; the threads were at it for {:.0} ms, {:.1} ms each, the slowest {:.0} ms", began.elapsed(), self.milliseconds, self.milliseconds / self.made.max(1) as f64, self.longest);
            self.kinds.iter().for_each(|(k, [made, not])| println!("  {k}: {made} made, {not} not"));
            for (class, (n, some)) in &self.failed {
                println!("not made, {n}: {class}\n    such as {}", some.join("\n    or      "));
            }
            self.said.iter().for_each(|(what, n)| println!("the debug layer on those made, {n}: {}", what.chars().take(260).collect::<String>()));
        }
    }

    fn watched() -> bool {
        std::env::var_os("XIAOHU_NATIVE_D3D_DEBUG").is_some()
    }

    /// Makes `these` on eight threads and adds how it went.
    fn make(device: &ID3D12Device, pack: &Arc<Pack>, these: &[(&Pipeline, bool)], went: &mut Went) {
        let most = Duration::from_secs(120);
        let pipelines = Pipelines::new(device, pack.clone(), 8).unwrap();
        let made: Vec<Arc<Made>> = these.iter().map(|(p, quad)| pipelines.prepare(p, *quad)).collect();
        for ((p, quad), made) in these.iter().zip(&made) {
            let is_made = made.wait(most).is_some();
            went.kinds.entry(kind(p, *quad)).or_default()[usize::from(!is_made)] += 1;
        }
        let stats = pipelines.stats();
        went.made += stats.made;
        went.milliseconds += stats.milliseconds;
        went.longest = went.longest.max(stats.longest_milliseconds);
        complaints(device).into_iter().for_each(|s| *went.said.entry(s).or_default() += 1);
        // (The debug layer does not say of whom it speaks: what the card refused is made once more, each alone.)
        let again = Pipelines::new(device, pack.clone(), 1).unwrap();
        for ((p, quad), made) in these.iter().zip(&made).filter(|m| m.1.state().is_none()) {
            let mut why = made.failed().unwrap_or("not made in two minutes").to_owned();
            if watched() && why.contains("the card refuses it") {
                again.get(p, *quad).wait(most);
                complaints(device).iter().for_each(|s| why = format!("{why} | {s}"));
            }
            let e = went.failed.entry(class(&why)).or_default();
            e.0 += 1;
            if e.1.len() < 4 {
                e.1.push(why);
            }
        }
    }

    /// The device a run is on: the card, or Windows' own in software (`XIAOHU_NATIVE_WARP`, 1 or 0, against what the run takes by itself).
    ///
    /// What makes a pipeline right or wrong (its root signature, its programs, how they fit, its state) D3D12 checks by itself before the
    /// driver sees it, so the software device tells it as well, in a twentieth of the time. And it leaves nothing on the disk: the driver
    /// keeps every pipeline it makes, some 80 KB each, which for all of the game's are many gigabytes nobody reads again. What it cannot
    /// make are the 1,230 compute programs that want waves of 32: it has waves of 4.
    fn chosen_device(software: bool) -> ID3D12Device {
        // (Also for the software device: it turns the debug layer on where that is asked for.)
        let device = device().expect("a D3D12 device");
        let software = std::env::var("XIAOHU_NATIVE_WARP").map_or(software, |v| v != "0");
        let device = if software { software_device() } else { device };
        // SAFETY: plain questions.
        let on = unsafe { factory().EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()).unwrap().GetDesc1().unwrap() };
        println!("on {}", String::from_utf16_lossy(&on.Description).trim_end_matches('\0'));
        device
    }

    fn factory() -> IDXGIFactory4 {
        // SAFETY: a plain creation.
        unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.unwrap()
    }

    fn software_device() -> ID3D12Device {
        let mut made: Option<ID3D12Device> = None;
        // SAFETY: plain creations.
        unsafe { D3D12CreateDevice(&factory().EnumWarpAdapter::<IDXGIAdapter1>().unwrap(), windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut made) }.unwrap();
        made.unwrap()
    }

    /// The pairs that do not fit as they are, given to D3D12 all the same: it takes none of them. So our own look at the values refuses
    /// nothing that would have worked, and the software device does tell a wrong pipeline from a right one.
    #[test]
    #[ignore = "needs the pack and the list of the game's pipelines"]
    fn what_does_not_fit_d3d12_refuses_too() {
        let device = chosen_device(true);
        let pack = Arc::new(Pack::open(&real()).unwrap());
        let pipelines = Pipelines::new(&device, pack.clone(), 0).unwrap();
        let (mut asked, mut taken) = (std::collections::BTreeSet::new(), Vec::new());
        for p in created::pipelines(&created::real()).unwrap() {
            if asked.contains(&(p.mesh, p.pixel)) || !joined_only(&pack, &p) {
                continue;
            }
            asked.insert((p.mesh, p.pixel));
            for (quad, stage) in [(false, Stage::Pixel), (true, Stage::Quad)] {
                let made = pipelines.get(&p, quad);
                let recipe = made.recipe.as_ref().unwrap();
                let (first, pixel) = (pack.find(p.mesh.unwrap(), Stage::Mesh).unwrap(), pack.find(p.pixel.unwrap(), stage).unwrap());
                if recipe.make_of(&pipelines.shared.device, &first.code, Some(&pixel.code), None).is_ok() {
                    taken.push(recipe.programs.to_string());
                }
            }
        }
        println!("{} pairs, of which D3D12 takes {}: {taken:?}", asked.len(), taken.len());
        assert!(!asked.is_empty() && taken.is_empty());
    }

    /// The raw forms beside a pack bind what the usual ones do, some with the count of the frames beside it, and the card takes them.
    #[test]
    #[ignore = "needs the pack, and render.raw.pack beside it"]
    fn the_card_takes_every_raw_form() {
        use super::super::pack::raw_of;
        let device = chosen_device(false);
        let raw = real().with_file_name("render.raw.pack");
        let forms: Vec<u64> = Pack::open(&raw).unwrap().programs().map(|(hash, _)| hash).collect();
        let pack = Arc::new(Pack::open(&real()).unwrap().with_raw(&raw));
        let pipelines = Pipelines::new(&device, pack.clone(), 2).unwrap();
        for hash in forms {
            let [usual, own] = [hash, raw_of(hash)].map(|h| pack.program(h, Stage::Compute).unwrap());
            assert!(*usual.code != *own.code, "{hash:016x}");
            let mut bound = Bindings::clone(&own.bindings);
            bound.words.retain(|word| word.1 != Source::Frames);
            assert_eq!(bound, *usual.bindings, "{hash:016x} binds something else");
            let own = pipelines.get(&Pipeline { compute: Some(raw_of(hash)), mesh: None, vertex: None, pixel: None, graphics: None }, false);
            assert!(own.wait(Duration::from_secs(60)).is_some(), "{hash:016x}: {:?}", own.failed());
        }
    }

    /// (c) Some of each kind of the game's pipelines, one of each set of targets and blending, and every pair of programs that is joined.
    #[test]
    #[ignore = "needs the pack and the list of the game's pipelines; about a minute of the card"]
    fn a_sample_of_the_games_pipelines_is_made() {
        const OF_EACH_KIND: usize = 24;
        let device = chosen_device(false);
        let pack = Arc::new(Pack::open(&real()).unwrap());
        let all = created::pipelines(&created::real()).unwrap();
        let has = |p: &&Pipeline| Programs::of(&pack, p, false).is_ok();
        let mut kinds: BTreeMap<String, Vec<(&Pipeline, bool)>> = BTreeMap::new();
        let mut sample: Vec<(&Pipeline, bool)> = Vec::new();
        let (mut states, mut pairs) = (std::collections::BTreeSet::new(), std::collections::BTreeSet::new());
        for p in all.iter().filter(has) {
            for quad in [false, true] {
                if !(quad && p.compute.is_some()) {
                    kinds.entry(kind(p, quad)).or_default().push((p, quad));
                }
            }
            let Some(g) = &p.graphics else { continue };
            // (Words of a key: with the programs and what is not looked at here taken out of it.)
            let mut state = state();
            (state.blend, state.targets, state.depth_format, state.depth.DepthBoundsTestEnable) = (g.blend, g.targets, g.depth_format, g.depth.DepthBoundsTestEnable);
            if states.insert(key(&described(0, None, state), false)) {
                sample.push((p, false));
            }
            if !pairs.contains(&(p.mesh, p.pixel)) && joined_only(&pack, p) {
                pairs.insert((p.mesh, p.pixel));
                sample.extend([(p, false), (p, true)]);
            }
        }
        println!("{} sets of targets and blending, {} pairs that do not fit as they are", states.len(), pairs.len());
        for of in kinds.values() {
            sample.extend((0..OF_EACH_KIND.min(of.len())).map(|n| of[n * of.len() / OF_EACH_KIND.min(of.len())]));
        }
        let (began, mut went) = (Instant::now(), Went::default());
        make(&device, &pack, &sample, &mut went);
        went.print(began);
    }

    /// Every program of the pack that traces rays, on the card (the software device traces none).
    #[test]
    #[ignore = "needs a pack with programs that trace rays (`XIAOHU_NATIVE_TEST_PACK`)"]
    fn the_programs_that_trace_rays_are_made() {
        let device = chosen_device(false);
        let pack = Arc::new(Pack::open(&real()).unwrap());
        let of = |hash| Pipeline { compute: Some(hash), mesh: None, vertex: None, pixel: None, graphics: None };
        let all: Vec<Pipeline> = pack.programs().filter(|&(hash, stage)| stage == Stage::Compute && pack.find(hash, stage).is_some_and(|p| !p.bindings.structures.is_empty())).map(|(hash, _)| of(hash)).collect();
        let these: Vec<(&Pipeline, bool)> = all.iter().map(|p| (p, false)).collect();
        println!("{} programs trace rays", these.len());
        let (began, mut went) = (Instant::now(), Went::default());
        make(&device, &pack, &these, &mut went);
        went.print(began);
        assert!(!these.is_empty());
    }

    /// The programs the pack has in a plain form too, in both forms on the card: the second has to fit what the first one binds.
    #[test]
    #[ignore = "needs a pack with plain forms (`XIAOHU_NATIVE_TEST_PACK`)"]
    fn the_plain_forms_are_made() {
        let device = chosen_device(false);
        let pack = Arc::new(Pack::open(&real()).unwrap());
        let pipelines = Pipelines::new(&device, pack.clone(), 0).unwrap();
        let mut wrong = Vec::new();
        let these: Vec<(u64, Stage)> = pack.programs().filter(|&(hash, stage)| pack.plain(hash, stage).is_some()).collect();
        for &(hash, stage) in &these {
            assert!(stage == Stage::Compute);
            let recipe = pipelines.shared.recipe(&Pipeline { compute: Some(hash), mesh: None, vertex: None, pixel: None, graphics: None }, false).unwrap().1;
            let (usual, plain) = (pack.program(hash, stage).unwrap().code, pack.plain(hash, stage).unwrap());
            let took = [&usual, &plain].map(|code| {
                let began = Instant::now();
                let made = recipe.make_of(&pipelines.shared.device, code, None, None);
                wrong.extend(made.err().map(|why| format!("{hash:016x}: {why}")));
                began.elapsed().as_millis()
            });
            println!("{hash:016x}: usual {} bytes, {} ms; plain {} bytes, {} ms", usual.len(), took[0], plain.len(), took[1]);
        }
        assert!(!these.is_empty() && wrong.is_empty(), "{wrong:?}");
    }

    /// (d) All of the game's pipelines, on the software device. `XIAOHU_NATIVE_PART=2/10`: the second tenth; `XIAOHU_NATIVE_QUAD=1`: with the quad
    /// mask; `XIAOHU_NATIVE_KIND=compute`: those of kinds that begin so; `XIAOHU_NATIVE_EACH=programs`: one of each set of programs, `=states`: one of
    /// each graphics state with each set of targets a pixel program writes.
    ///
    /// The software device is not for everything. For some programs it needs half a minute and seven gigabytes, most of those mesh programs, and
    /// it goes on with its work behind the pipelines' making, so that a long run fills the memory: run it in parts. For the mesh programs the
    /// card is the better one (`XIAOHU_NATIVE_WARP=0`), first each set of programs and then each state: what D3D12 looks at is how the programs fit
    /// their signature and each other, the state in itself, and the state against what the pixel program writes. (The driver keeps some
    /// 130 KB on the disk for each new set of programs.)
    #[test]
    #[ignore = "needs the pack and the list of the game's pipelines; minutes of all processors"]
    fn every_pipeline_of_the_game_is_made() {
        // (So many at a time: a state takes memory for as long as it is kept.)
        const AT_A_TIME: usize = 500;
        let asked = |name: &str| std::env::var(name).unwrap_or_default();
        let (quad, wanted, each) = (!asked("XIAOHU_NATIVE_QUAD").is_empty(), asked("XIAOHU_NATIVE_KIND"), asked("XIAOHU_NATIVE_EACH"));
        let (part, of) = asked("XIAOHU_NATIVE_PART").split_once('/').map_or((1, 1), |(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
        let device = chosen_device(true);
        let pack = Arc::new(Pack::open(&real()).unwrap());
        let all = created::pipelines(&created::real()).unwrap();
        let mut alike: BTreeMap<Vec<u8>, Vec<&Pipeline>> = BTreeMap::new();
        for (n, p) in all.iter().enumerate().filter(|(_, p)| !(quad && p.compute.is_some()) && kind(p, quad).starts_with(&wanted)) {
            let by = match &*each {
                "programs" => key(&Pipeline { graphics: None, ..p.clone() }, quad),
                "states" => {
                    let written = p.pixel.and_then(|h| pack.find(h, Stage::Pixel)).map(|p| values::handed_on(&p.code).unwrap());
                    let state = key(&Pipeline { compute: None, mesh: None, vertex: None, pixel: None, graphics: p.graphics.clone() }, quad);
                    [state, format!("{written:?} {}", p.mesh.is_some()).into_bytes()].concat()
                }
                _ => n.to_be_bytes().to_vec(),
            };
            alike.entry(by).or_default().push(p);
        }
        // Of those alike another one each time, so that of the rest (their states, their programs) all kinds get their turn.
        let chosen: Vec<(&Pipeline, bool)> = alike.values().enumerate().map(|(n, of)| (of[n % of.len()], quad)).collect();
        let these: Vec<(&Pipeline, bool)> = chosen.iter().skip(part - 1).step_by(of).copied().collect();
        println!("part {part} of {of}: {} of {} pipelines", these.len(), chosen.len());
        let (began, mut went) = (Instant::now(), Went::default());
        for some in these.chunks(AT_A_TIME) {
            make(&device, &pack, some, &mut went);
        }
        went.print(began);
    }

    #[test]
    fn pipeline_blob_guard_defaults_on_and_rejects_null_or_empty_blobs() {
        const MADE: &[u8] = b"what the driver made of it";
        if std::env::var_os("XIAOHU_NATIVE_PIPELINE_BLOB_GUARD").is_none() {
            assert!(blob_guard());
        }
        // SAFETY: non-null slice is valid; null/zero cases do not dereference.
        unsafe {
            assert_eq!(blob_bytes(MADE.as_ptr(), MADE.len()).as_deref(), Some(MADE));
            assert_eq!(blob_bytes(std::ptr::null(), 0), None);
            assert_eq!(blob_bytes(std::ptr::null(), MADE.len()), None);
            assert_eq!(blob_bytes(MADE.as_ptr(), 0), None);
        }
        let at = compiled::tests::folder("handed-out-guard");
        let kept = Compiled::open(&at, [7; compiled::HEAD]).expect("the files");
        kept.put(1, MADE.to_vec());
        assert_eq!(kept.not_written(), 0);
        kept.put(2, Vec::new());
        assert_eq!((kept.not_written(), kept.has(2)), (1, false));
        drop(kept);
        let kept = Compiled::open(&at, [7; compiled::HEAD]).expect("the files");
        assert_eq!((kept.len(), kept.get(1).as_deref()), (1, Some(MADE)));
    }

    #[test]
    fn rootsig_unlocked_matches_locked_and_creates_outside_lock() {
        if std::env::var_os("XIAOHU_NATIVE_ROOTSIG_UNLOCKED").is_none() {
            assert!(!rootsig_unlocked());
        }
        let locked_map: Mutex<HashMap<Vec<u8>, (u64, Vec<Arc<u32>>)>> = Mutex::new(HashMap::new());
        let unlocked_map: Mutex<HashMap<Vec<u8>, (u64, Vec<Arc<u32>>)>> = Mutex::new(HashMap::new());
        let mut seed: u64 = 0x7007_5160_1234_abcd;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let rows: Vec<(Vec<u8>, u32)> = (0..3_000usize)
            .map(|_| {
                let k = (next() % 400) as u32;
                let p = (next() % 6) as u32;
                (k.to_le_bytes().to_vec(), p)
            })
            .collect();
        let mut old_out = Vec::with_capacity(rows.len());
        let mut new_out = Vec::with_capacity(rows.len());
        for (bytes, plan) in &rows {
            let old = {
                let mut all = lock(&locked_map);
                if !all.contains_key(bytes) {
                    let made = u64::from(u32::from_le_bytes(bytes.as_slice().try_into().unwrap())) * 7 + 1;
                    all.insert(bytes.clone(), (made, Vec::new()));
                }
                let (v, plans) = all.get_mut(bytes).unwrap();
                (*v, *plan_in(plans, *plan))
            };
            let new = get_or_insert_outside(&unlocked_map, bytes.clone(), *plan, |b| -> Result<u64, ()> {
                assert!(unlocked_map.try_lock().is_ok(), "root signature must be created outside lock");
                Ok(u64::from(u32::from_le_bytes(b.as_slice().try_into().unwrap())) * 7 + 1)
            })
            .unwrap();
            old_out.push(old);
            new_out.push((new.0, *new.1));
        }
        assert_eq!(new_out, old_out);
        assert_eq!(lock(&unlocked_map).len(), lock(&locked_map).len());

        // Concurrent miss on the same key: both create outside the lock, both receive the canonical entry, duplicate drops outside lock.
        #[derive(Clone)]
        struct Guarded(Arc<(u64, std::sync::Weak<Mutex<HashMap<Vec<u8>, (Guarded, Vec<Arc<u32>>)>>>)>);
        impl Drop for Guarded {
            fn drop(&mut self) {
                if Arc::strong_count(&self.0) == 1
                    && let Some(m) = self.0.1.upgrade()
                {
                    assert!(m.try_lock().is_ok(), "duplicate must drop outside lock");
                }
            }
        }
        let shared = Arc::new(Mutex::new(HashMap::<Vec<u8>, (Guarded, Vec<Arc<u32>>)>::new()));
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = (0..2u64)
            .map(|id| {
                let shared = shared.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    get_or_insert_outside(&shared, vec![1, 2, 3, 4], 99u32, |_| -> Result<Guarded, ()> {
                        assert!(shared.try_lock().is_ok(), "must not hold lock across creation");
                        barrier.wait();
                        Ok(Guarded(Arc::new((id, Arc::downgrade(&shared)))))
                    })
                    .unwrap()
                })
            })
            .collect();
        let res: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(res[0].0.0.0, res[1].0.0.0, "both threads must get the single canonical signature");
        assert!(Arc::ptr_eq(&res[0].1, &res[1].1), "both threads must share the canonical Plan");
    }

    #[test]
    fn calm_pipelines_shortens_beside_freshness_and_preserves_preload_order() {
        // OFF matches stock 60 s freshness for BESIDE; ON caps BESIDE to 15 s while keeping NOW at 60 s and AHEAD never fresh.
        let mid = Duration::from_secs(20);
        assert!(!is_fresh_for(true, false, Duration::ZERO, true));
        assert!(is_fresh_for(false, true, Duration::from_secs(10), true));
        assert!(!is_fresh_for(false, true, BESIDE_FRESH, true));
        assert!(!is_fresh_for(false, true, mid, true));
        assert!(is_fresh_for(false, true, mid, false));
        assert!(is_fresh_for(false, false, mid, true));
        assert!(!is_fresh_for(false, false, FRESH, true));

        // Preserving order keeps preload indices monotonic so later speculative entries sit at the highest `place` and evict first once stale.
        let mut preserved = vec![10, 20, 30, 40, 50, 60];
        let mut went_a = vec![4, 1];
        remove_indices(&mut preserved, &mut went_a, true);
        assert_eq!(preserved, vec![10, 30, 40, 60]);

        // Stock path matches `swap_remove` from highest index down.
        let mut swapped = vec![10, 20, 30, 40, 50, 60];
        let mut went_b = vec![4, 1];
        remove_indices(&mut swapped, &mut went_b, false);
        assert_eq!(swapped, vec![10, 60, 30, 40]);

        // Without defer_mode, calm_pipelines evicts unused guesses/graphics first, then unused must_stand, and never evicts drawn graphics before unused must_stand.
        let unused_guess = goes_calm(false, true, false, 0, true, 50);
        let unused_must = goes_calm(false, true, true, 0, false, 5);
        let drawn_gfx = goes_calm(false, true, false, 120, false, 10);
        let drawn_must = goes_calm(false, true, true, 120, false, 10);
        assert!(unused_guess < unused_must && unused_must < drawn_gfx && drawn_gfx < drawn_must);
        // With defer_mode on, deferrable drawn graphics still evict before unused must_stand (matching goes_with).
        assert!(goes_calm(true, true, false, 120, false, 10) < goes_calm(true, true, true, 0, false, 5));
        // With calm off and defer_mode off, must_stand has no effect (matching stock).
        assert_eq!(goes_calm(false, false, true, 120, false, 10), goes_calm(false, false, false, 120, false, 10));
    }

    #[test]
    fn pipelines_room_raises_512mib_cap_on_large_ram_and_cools_down_after_miss() {
        // OFF matches stock 4,096 even on 32 GiB RAM with 512 MiB NVIDIA shader heap.
        assert_eq!(kept_with_room(32 << 30, 14 << 30, Some(512), false), KEPT);
        // ON raises 512 MiB cap on >=20 GiB RAM with >=10 GiB free to KEPT_ROOM (5,632), staying safely below 6,145.
        assert_eq!(kept_with_room(32 << 30, 14 << 30, Some(512), true), KEPT_ROOM);
        assert_eq!(KEPT_ROOM, 5_632);
        // Leaves 16 GiB PCs, tight free RAM (<10 GiB), tiny heaps (<512 MiB), and >=1024 MiB heaps untouched.
        assert_eq!(kept_with_room(16 << 30, 12 << 30, Some(512), true), KEPT);
        assert_eq!(kept_with_room(32 << 30, 8 << 30, Some(512), true), KEPT);
        assert_eq!(kept_with_room(32 << 30, 14 << 30, Some(256), true), KEPT);
        assert_eq!(kept_with_room(32 << 30, 14 << 30, Some(2048), true), 2 * KEPT);
        assert_eq!(kept_with_room(64 << 30, 32 << 30, None, true), 4 * KEPT);

        // Post-miss cooldown pauses background workers for ROOM_COOLDOWN (1,500 ms) and clears cleanly once expired.
        assert_eq!(room_cooldown_left(0, 5_000, ROOM_COOLDOWN), None);
        assert_eq!(room_cooldown_left(1_000, 1_000, ROOM_COOLDOWN), Some(Duration::from_millis(1500)));
        assert_eq!(room_cooldown_left(1_000, 2_200, ROOM_COOLDOWN), Some(Duration::from_millis(300)));
        assert_eq!(room_cooldown_left(1_000, 2_500, ROOM_COOLDOWN), None);
    }
}
