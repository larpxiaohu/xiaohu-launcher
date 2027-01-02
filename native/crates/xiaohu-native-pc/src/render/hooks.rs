//! The engine's graphics functions, replaced (`docs/PC_RENDER.md`, "The engine's functions").
//!
//! Every function of the engine's that records a command is here, in one of three ways:
//!
//! * **Ours** ([`ours`]): draws, dispatches, copies, clears, queries, barriers. The engine's code for them does not run any more.
//! * **Passed on** ([`PASSED`]): its waits for other queues, its writes behind the work, the ends of its segments. They go into the
//!   engine's own list, which has nothing else in it. Our list ends before them, so everything stays in the engine's order.
//! * **Listened to** ([`listened`]): what becomes of its lists, buffers, views, the arena and the frame.
//!
//! Nothing here may unwind into the engine: a panic is counted and the call returns.
use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::buffers::Buffers;
use super::clock;
use super::device::Device;
use super::engine::{self, COMPUTE_BLOCK, GRAPHICS_BLOCK, at, block, rva};
use super::given_back::GivenBack;
use super::room_left::{self, Limit};
use super::labels;
use super::objects;
use super::on256;
use super::pool::{Pool, more};
use super::present::FrameEnd;
use super::screen::Screen;
use super::recorder::{Inbox, Recorder, Renderer, Said, Work, waiting};
use super::sheet::Sheets;
use super::stock::Stock;
use super::submit::Submission;
use super::through;
use super::tokens::{Kept, Left};
use super::turns::{Card, Turns};
use super::views::TITLE;
use super::written;
use crate::engine::gap::{self, At};
use crate::title::get;

/// What we keep for a context of the engine's, for good.
struct Context {
    ctx: usize,
    inbox: Arc<Inbox>,
    recorder: UnsafeCell<Option<Recorder>>,
    /// A command of this context is being recorded.
    busy: Cell<bool>,
    object: Kept,
}

// SAFETY: one thread at a time records into a context of the engine's, and only that one touches what is in the cells; the engine hands
// contexts from thread to thread with its own locks.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

/// Places in the image beside [`rva`].
mod place {
    /// The variable with the first persistent view's record; the engine's record of the heap samplers are made in.
    pub(super) const VIEWS: usize = 0xA94_3AA8;
    pub(super) const SAMPLERS: usize = 0x75E_7408;
    /// Go through the queries that are open in a context.
    pub(super) const OPEN_QUERIES_END: usize = 0x5_71B0;
    pub(super) const OPEN_QUERIES_BEGIN: usize = 0x5_7250;
    /// Has the frame heaps begin anew; its two calls, the first of which comes with every frame.
    pub(super) const HEAPS_TURN: usize = 0x267_84B0;
    pub(super) const HEAPS_TURN_CALLS: [(usize, [u8; 5]); 2] = [(0x267_86C4, [0xE8, 0xE7, 0xFD, 0xFF, 0xFF]), (0x267_8484, [0xE8, 0x27, 0, 0, 0])];
    /// Describes a draw for the card (transforms, commands, bounds, a record of 92 bytes that names them); its only call.
    pub(super) const DESCRIBE_DRAW: usize = 0x35A_3B80;
    pub(super) const DESCRIBE_DRAW_CALLED: usize = 0x1_3A73;
    pub(super) const DESCRIBE_DRAW_CALL: [u8; 5] = [0xE8, 0x08, 0x01, 0x59, 0x03];
}

struct State {
    base: usize,
    r: Arc<Renderer>,
    lists: Arc<Submission>,
    screen: Arc<Screen>,
    device: &'static Device,
    buffers: Buffers,
    pool: Pool,
    left: Left,
    given_back: GivenBack,
    stock: Stock,
    turns: Turns,
    contexts: RwLock<HashMap<usize, &'static Context>>,
    frame_end: FrameEnd,
    /// What the last turn of the frame heaps found that the engine had not said ([`Stock::unsaid`]).
    unsaid: Mutex<String>,
    sheets: Mutex<Sheets>,
    panics: AtomicU64,
}

static STATE: OnceLock<State> = OnceLock::new();
/// Epoch and timestamp (microseconds since `HANG_EPOCH` + 1) of the most recent `frame_ends` entry, for >100 ms hang stage breakdown.
static HANG_EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_FRAME_END_US: AtomicU64 = AtomicU64::new(0);

/// When `frame_ends` last ran, for >100 ms hang stage breakdown.
pub(super) fn last_frame_end() -> Option<Instant> {
    let us = LAST_FRAME_END_US.load(Acquire);
    (us != 0).then(|| *HANG_EPOCH.get_or_init(Instant::now) + Duration::from_micros(us - 1))
}

/// Non-blocking snapshot of GPU queues, in-flight lists, and pipeline compile queues, called only on frames over 100 ms.
pub(super) fn hang_snapshot() -> Option<String> {
    let s = STATE.get()?;
    let queues = s.lists.hang_snapshot();
    match s.r.programs.pipelines.hang_snapshot() {
        Some(pipes) => Some(format!("{queues}; {pipes}")),
        None => Some(queues),
    }
}

/// Where the engine's program is mapped, once its functions are ours.
pub(super) fn base() -> Option<usize> {
    STATE.get().map(|s| s.base)
}

pub(super) fn space() -> Option<&'static super::space::Space> {
    STATE.get().map(|s| s.r.space.as_ref())
}

/// How many bytes remain from `address` to the end of the title's buffer containing it, if one is known; no more than `enough` is asked for.
pub(super) fn buffer_room(address: u64, enough: u64) -> Option<u64> {
    STATE.get().and_then(|s| s.buffers.room_at(address, enough))
}

pub(super) fn pipelines_waiting() -> u64 {
    STATE.get().map_or(0, |s| s.r.programs.waiting())
}

pub(super) fn note_drawn_lately() {
    if let Some(s) = STATE.get() {
        s.r.programs.note_lately_now();
    }
}

pub(super) fn flush_broken() {
    if let Some(broken) = STATE.get().and_then(|s| s.r.programs.pipelines.broken()) {
        broken.flush();
    }
}

pub(super) fn pictures_given_up() -> u64 {
    STATE.get().map_or(0, |s| s.r.textures.given_up())
}

/// See [`Submission::how_far`].
pub(super) fn how_far() -> Option<String> {
    STATE.get().map(|s| s.lists.how_far())
}

/// Draws, those left out until their pipeline is there, and pipelines made ([`super::figures`]).
pub(super) fn drawn() -> Option<[u64; 3]> {
    STATE.get().map(|s| s.r.drawn())
}

/// Bytes of the engine's own textures, title buffers on card, ray structures, and views/uploads.
pub(super) fn kept() -> Option<[u64; 4]> {
    STATE.get().map(|s| s.r.bytes_kept())
}

/// Rays are traced through structures of ours.
pub(super) fn rays() -> bool {
    STATE.get().is_some_and(|s| s.r.rays.on())
}

pub(super) fn draws(object: usize) -> bool {
    STATE.get().is_some_and(|s| s.r.draws(object))
}

impl State {
    fn context(&self, ctx: usize) -> Option<&'static Context> {
        thread_local!(static LAST: Cell<Option<&'static Context>> = const { Cell::new(None) });
        if let Some(c) = LAST.get()
            && c.ctx == ctx
        {
            return Some(c);
        }
        if ctx == 0 {
            return None;
        }
        let known = self.contexts.read().unwrap_or_else(|e| e.into_inner()).get(&ctx).copied();
        let c = known.unwrap_or_else(|| {
            let mut all = self.contexts.write().unwrap_or_else(|e| e.into_inner());
            all.entry(ctx).or_insert_with(|| {
                Box::leak(Box::new(Context { ctx, inbox: Arc::default(), recorder: UnsafeCell::new(None), busy: Cell::new(false), object: Kept::default() }))
            })
        });
        LAST.set(Some(c));
        Some(c)
    }

    fn panicked(&self, what: &str) {
        self.panics.fetch_add(1, Relaxed);
        self.r.why(&format!("a panic in {what}"));
    }
}

/// Runs `f` with the recorder of a context, on the thread that has it. `compute`: a compute queue's.
fn with(ctx: usize, compute: bool, what: &'static str, f: impl FnOnce(&mut Recorder)) {
    let Some(s) = STATE.get() else { return };
    let Some(c) = s.context(ctx) else { return };
    if c.busy.replace(true) {
        s.r.why(&format!("{what} inside another command of its context"));
        return;
    }
    let came = crate::engine::light_parts::comes();
    let done = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: this thread has the context, and nothing else has the cell as long as it is marked busy.
        let cell = unsafe { &mut *c.recorder.get() };
        if cell.is_none() {
            match Recorder::new(s.r.clone(), ctx, compute, c.inbox.clone()) {
                Ok(r) => *cell = Some(r),
                Err(why) => return s.r.why(&why),
            }
        }
        if let Some(r) = cell {
            f(r);
            if crate::engine::light_parts::by_driver() {
                r.written();
            }
        }
    }));
    c.busy.set(false);
    crate::engine::light_parts::leaves(came);
    if done.is_err() {
        s.panicked(what);
    }
}

/// The card's work on a buffer that the engine's processor reads later is recorded, all of it ([`super::rings`]).
pub(super) fn ring_written(ctx: usize, object: usize) {
    let Some(s) = STATE.get() else { return };
    let Some((address, len)) = s.buffers.on_card(object) else { return };
    // Whoever recorded that work has a recorder for this context by now, of the right kind. (The engine calls this for contexts of its compute queues too, and
    // which kind one is only its own commands say: none is made here.)
    // SAFETY: this thread has the context; nobody is in the cell while it is not marked busy.
    let known = s.context(ctx).is_some_and(|c| !c.busy.get() && unsafe { (*c.recorder.get()).is_some() });
    if !known {
        return s.r.why("a buffer that comes back, of a context nothing was recorded in");
    }
    // SAFETY: a call of the engine's: its context, which this thread has.
    with(ctx, false, "a buffer that comes back", |r| unsafe { r.bytes_back(object, address, len) });
    // The buffer may have gone meanwhile, before there was anything to take back ([`super::rings::gone`]). If it goes from here on, that finds the copy: its
    // list has not even ended yet.
    if s.buffers.on_card(object) != Some((address, len)) {
        super::rings::gone(object);
    }
}

/// Runs `f` with the recorder whose context has the engine's list `token` open, on the thread that records it.
pub(super) fn recording(token: usize, f: impl FnOnce(&mut Recorder)) {
    let Some(s) = STATE.get() else { return };
    if token == 0 {
        return;
    }
    let blocks = [(super::engine::GRAPHICS_BLOCK, false), (super::engine::COMPUTE_BLOCK, true)];
    let found = {
        let all = s.contexts.read().unwrap_or_else(|e| e.into_inner());
        // SAFETY: contexts of the engine's stay for good; a list is in one of them at most, and it is this thread's.
        all.values().find_map(|c| blocks.into_iter().find(|&(block, _)| unsafe { get::<usize>(c.ctx + block + super::engine::block::LIST) } == token).map(|(_, compute)| (c.ctx, compute)))
    };
    if let Some((ctx, compute)) = found {
        with(ctx, compute, "the upscaler", f);
    }
}

/// Runs `f` for a hook that is not about a context.
fn listening(what: &str, f: impl FnOnce(&State)) {
    if let Some(s) = STATE.get()
        && catch_unwind(AssertUnwindSafe(|| f(s))).is_err()
    {
        s.panicked(what);
    }
}

// ---------------------------------------------------------------------------
// Ours.
// ---------------------------------------------------------------------------

/// An argument that says yes or no: a byte. What its caller left in the register above it belongs to nobody.
pub(super) fn yes(argument: u64) -> bool {
    argument & 0xff != 0
}

/// Functions in place of the engine's: `name(arguments) of context, whether a compute queue's, what to do with its recorder`.
macro_rules! own {
    ($($name:ident($($arg:ident: $t:ty),*) of $ctx:expr, $compute:literal, |$r:ident| $body:expr;)*) => {$(
        #[allow(unused_unsafe, reason = "one of them is safe")]
        extern "system" fn $name($($arg: $t),*) {
            // SAFETY: a call of the engine's: its context, which this thread has, and objects of its that are alive.
            with($ctx, $compute, stringify!($name), |$r| unsafe { $body });
        }
    )*};
}

own! {
    draw(ctx: usize, count: u32, instances: u32, first: u32) of ctx, false, |r| r.draw(Work::Vertices { count, instances, first });
    draw_one(ctx: usize, count: u32, first: u32, base: i32) of ctx, false, |r| r.draw(Work::Indices { count, instances: 1, first, base });
    draw_indexed(ctx: usize, count: u32, instances: u32, first: u32, base: i32) of ctx, false, |r| r.draw(Work::Indices { count, instances, first, base });
    draw_mesh(ctx: usize, count: u32) of ctx, false, |r| r.draw(Work::Groups { count });
    draw_from(ctx: usize, buffer: usize, offset: u32) of ctx, false, |r| r.draw(Work::Indirect { kind: 0, address: r.arguments_in(buffer, offset) });
    draw_indexed_from(ctx: usize, buffer: usize, offset: u32) of ctx, false, |r| r.draw(Work::Indirect { kind: 1, address: r.arguments_in(buffer, offset) });
    draw_mesh_from(ctx: usize, buffer: usize, offset: u32) of ctx, false, |r| r.draw(Work::Indirect { kind: 3, address: r.arguments_in(buffer, offset) });
    draw_at(ctx: usize, address: u64) of ctx, false, |r| r.draw(Work::Indirect { kind: 0, address });
    draw_indexed_at(ctx: usize, address: u64) of ctx, false, |r| r.draw(Work::Indirect { kind: 1, address });
    draw_mesh_at(ctx: usize, address: u64) of ctx, false, |r| r.draw(Work::Indirect { kind: 3, address });
    dispatch(ctx: usize, x: u32, y: u32, z: u32) of ctx, false, |r| r.dispatch([x, y, z], None);
    dispatch_from(ctx: usize, buffer: usize, offset: u32) of ctx, false, |r| r.dispatch([0; 3], Some(r.arguments_in(buffer, offset)));
    dispatch_at(ctx: usize, base: u64, offset: u32) of ctx, false, |r| r.dispatch([0; 3], Some(base + u64::from(offset)));
    async_dispatch(ctx: usize, x: u32, y: u32, z: u32) of ctx, true, |r| r.dispatch([x, y, z], None);
    async_dispatch_from(ctx: usize, buffer: usize, offset: u32) of ctx, true, |r| r.dispatch([0; 3], Some(r.arguments_in(buffer, offset)));
    async_dispatch_at(ctx: usize, address: u64) of ctx, true, |r| r.dispatch([0; 3], Some(address));
    copy(b: usize, to: usize, from: usize) of b.wrapping_sub(GRAPHICS_BLOCK), false, |r| r.copy(to, from);
    copy_item(ctx: usize, item: usize) of ctx, false, |r| r.copy_item(item);
    clear(ctx: usize, targets: u32, depth: u64, stencil: u64) of ctx, false, |r| r.clear(targets, yes(depth), yes(stencil));
    query_begins(ctx: usize, q: usize, i: u32) of ctx, false, |r| r.begin_query(q, i);
    queries_resolved(ctx: usize, q: usize) of ctx, false, |r| r.resolve_queries(q);
    caches_flushed(ctx: usize) of ctx, false, |r| r.tracker.memory();
    segment_queries_end(ctx: usize) of ctx, false, |r| through_queries(place::OPEN_QUERIES_END, query_ends_at, r, ctx);
    segment_queries_begin(ctx: usize) of ctx, false, |r| through_queries(place::OPEN_QUERIES_BEGIN, query_begins_at, r, ctx);
}

/// What the engine's walk through a context's open queries calls for each: what we gave it, the query object, its place.
type ForQuery = extern "system" fn(*mut Recorder, usize, u32);

extern "system" fn query_ends_at(r: *mut Recorder, q: usize, n: u32) {
    // SAFETY: the recorder [`through_queries`] has in hand, a query object of the engine's.
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe { (*r).query_ends_at(q, n) }));
}

extern "system" fn query_begins_at(r: *mut Recorder, q: usize, n: u32) {
    // SAFETY: as above.
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe { (*r).query_begins_at(q, n) }));
}

/// The engine's walk `walk` through the queries that are open, with `each` in place of what it records. (The one that begins them gives each a
/// new place first.)
///
/// # Safety
/// `ctx` is the recorder's context, on its thread.
unsafe fn through_queries(walk: usize, each: ForQuery, r: &mut Recorder, ctx: usize) {
    let Some(s) = STATE.get() else { return };
    // SAFETY: the engine's function: the context's lists of queries, and what to call (a value, the function with that value first).
    unsafe {
        let walk = std::mem::transmute::<usize, extern "system" fn(usize, *const [usize; 4])>(s.base + walk);
        walk(ctx + at::QUERIES, &[&raw mut *r as usize, each as *const () as usize, 0, 0]);
    }
}

/// What the PC does not have: the shading rate, which the game sets for the console's tiles, and the unpacking of a target before it is read.
/// And the barriers between one segment's last use of a texture and the next one's first, which the engine puts into the main context as it
/// publishes: every texture is at home at both ends of every list of ours.
extern "system" fn nothing() {}

/// The barriers that wait go to the recorder, whatever it is doing.
fn barriers(b: usize, back: usize) {
    // SAFETY: a call of the engine's with a block of a context this thread has.
    if unsafe { get::<u32>(b + block::GROUP_COUNT) } == 0 {
        return;
    }
    if super::layouts::barriers_in_place() {
        thread_local! {
            static SAID: RefCell<Vec<Said>> = const { RefCell::new(Vec::new()) };
        }
        SAID.with_borrow_mut(|said| {
            said.clear();
            // SAFETY: as above.
            unsafe { waiting(b, said) };
            if let Some(c) = STATE.get().and_then(|s| s.context(b - back)) {
                c.inbox.put(said.drain(..));
            }
            said.clear();
        });
        return;
    }
    let mut said = Vec::new();
    // SAFETY: as above.
    unsafe { waiting(b, &mut said) };
    if let Some(c) = STATE.get().and_then(|s| s.context(b - back)) {
        c.inbox.put(said);
    }
}

extern "system" fn flush(b: usize) {
    barriers(b, GRAPHICS_BLOCK);
}
extern "system" fn async_flush(b: usize) {
    barriers(b, COMPUTE_BLOCK);
}

// ---------------------------------------------------------------------------
// Passed on.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Goes {
    /// It is in the engine's list from here on, or the engine goes on with another: what is drawn later is in the next of ours.
    Behind,
    /// The segment ends.
    Ends,
}

struct Passed {
    name: &'static str,
    /// What the function's first argument is behind the context.
    back: usize,
    compute: bool,
    goes: Goes,
}

/// By the number its thunk has.
static PASSED: [Passed; 11] = {
    const fn p(name: &'static str, back: usize, compute: bool, goes: Goes) -> Passed {
        Passed { name, back, compute, goes }
    }
    use Goes::*;
    const G: usize = GRAPHICS_BLOCK;
    const C: usize = COMPUTE_BLOCK;
    [
        p("a segment's end", G, false, Ends),
        p("a frame's last segment's end", 0, false, Ends),
        p("a list's split", 0, false, Behind),
        p("a write behind the work", G, false, Behind),
        p("a word's write behind the work", G, false, Behind),
        p("a wait", G, false, Behind),
        p("an async segment's end", C, true, Ends),
        p("an async context's end", C, true, Ends),
        p("an async write behind the work", C, true, Behind),
        p("an async word's write behind the work", C, true, Behind),
        p("an async wait", C, true, Behind),
    ]
};

/// Our list ends in front of what the engine puts into its own. (`second` and `third`: what the engine's function gets besides, if it does.)
extern "system" fn before(first: usize, which: u32, second: usize, third: u64) {
    let p = &PASSED[which as usize];
    if labels::on() {
        noted(p, first, second, third);
    }
    with(first.wrapping_sub(p.back), p.compute, p.name, |r| {
        // (2 and 4: the engine's list is closed for another one in the same segment, to sort its work by what it is for, or gets a word written that says
        // how far the card came. Nobody waits for either, and an end of ours costs a barrier for everything, twice. With the title's compute on queues of its
        // own somebody does wait for the first: [`change_of_kind`].)
        // (With those queues the word may be what one of them goes on with: our work has to stand in front of it. By the engine's own code neither is so:
        // [`lists_go_on`].)
        // (Where something stood between all the same, ours ends at that change of kind.)
        let change = if which == 2 { change_of_kind(first, second as u32) } else { None };
        let goes_on = if change.is_some_and(ends_at) { 0 } else { lists_go_on() };
        let beside = crate::engine::threads_async::kept();
        let over_notes = which == 4 && crate::engine::parts::LISTS_OVER_NOTES.on();
        let waited_for = ends_there_with(which, beside, goes_on, change.is_some(), over_notes);
        if matches!(which, 2 | 4) && !waited_for {
            if which == 4 && beside && goes_on == 3 && over_notes {
                NOTES_KEPT.fetch_add(1, Relaxed);
            }
            // SAFETY: a call of the engine's with a context this thread has.
            unsafe { r.goes_on(which == 2, change) };
        } else {
            r.end();
        }
        // SAFETY: a call of the engine's with a context this thread has.
        unsafe { r.barriers() };
        if p.goes == Goes::Ends {
            // SAFETY: as above, in front of the engine's own list still.
            unsafe { r.skin_is_over() };
            r.segment();
        }
    });
    if p.goes == Goes::Ends {
        let ctx = first.wrapping_sub(p.back);
        listening("a segment's end", |s| {
            if let Some(c) = s.context(ctx) {
                // SAFETY: as above.
                unsafe { c.object.ends(ctx + if p.compute { COMPUTE_BLOCK } else { GRAPHICS_BLOCK }) };
            }
        });
    }
}

/// The engine's list of context `ctx` is closed here for one of another kind (`kind`), and the title's compute has queues of its own. What the queues wait for of
/// each other is put between lists by their kind, long after they are recorded. A list of ours that went on over that place would run whole behind it, with
/// what was drawn in front of it: whoever waits for that has a texture nobody has drawn into yet.
///
/// From which kind to which that is; nothing where the kind stays, or where that compute has no queues of its own.
pub(super) fn change_of_kind(ctx: usize, kind: u32) -> Option<Kinds> {
    /// In a context: the kind of its list (none: it has not been said).
    const KIND: usize = 8;
    if !crate::engine::threads_async::kept() {
        return None;
    }
    // SAFETY: a context of the engine's, which this thread has: +0x50403a0 compares the same.
    let now = unsafe { get(ctx + KIND) };
    is_another(now, kind).then_some([now, kind])
}

/// The kinds of two lists of the engine's, one closed for the other.
pub(crate) type Kinds = [u32; 2];

/// As the engine has it: a list whose kind nobody has said yet goes on as one of the first that is said.
pub(super) fn is_another(now: u32, kind: u32) -> bool {
    now != u32::MAX && now != kind
}

/// Whether our list ends where the engine closes its own for one of another kind (`which` 2; `parts`: whether that is one, [`change_of_kind`]), or has a word written for the processor
/// (4) with queues of the card's `beside` the draws. `goes_on`: [`lists_go_on`]. `over_notes`: [`crate::engine::parts::LISTS_OVER_NOTES`] lets `goes_on == 3` (which holds
/// signals and batch ends until our list has run) also stay open across `which == 4` (`Order::Note`, CPU-only 32-bit progress notes written in `Submission::land()`).
pub(super) fn ends_there_with(which: u32, beside: bool, goes_on: u8, parts: bool, over_notes: bool) -> bool {
    match which {
        2 => parts && goes_on == 0,
        4 => beside && goes_on != 2 && !(over_notes && goes_on == 3),
        _ => false,
    }
}

#[cfg(test)]
pub(super) fn ends_there(which: u32, beside: bool, goes_on: u8, parts: bool) -> bool {
    ends_there_with(which, beside, goes_on, parts, false)
}

/// How many mid-segment graphics list ends at `which == 4` (`Order::Note`) were spared by [`crate::engine::parts::LISTS_OVER_NOTES`] since the last log line.
static NOTES_KEPT: AtomicU64 = AtomicU64::new(0);

fn notes_kept_line() -> Option<String> {
    let n = NOTES_KEPT.swap(0, Relaxed);
    (n > 0).then(|| format!("lists over processor notes: {n} mid-segment ends spared (XIAOHU_NATIVE_PC_LISTS_OVER_NOTES=0: end)"))
}

/// `XIAOHU_NATIVE_SECOND_QUEUE_LISTS_GO_ON=1` (`3` by itself, `0`: not): with the title's compute on queues of its own, too, our lists go on where the
/// engine closes its own only to sort its work; `2`: also over a word for the processor; `3`: as `1`, and [`super::submit`] holds back any word written for another queue or
/// end of a batch until the list that went on has been given to its queue, so not even the first frame signals early. Every end there is a wait for everything and a way home
/// and back for each texture in use: 69 lists and 2,100 changes of layout a frame more than without those queues, 0.5 to 0.8 ms on an RTX 4070 (30 Dec 2026), also in frames
/// in which nothing goes to them.
///
/// Nobody waits there. The title has one function with which the graphics queue waits for another (`+0x4E39E60`) and one that writes a word behind its work that
/// another queue waits for (`+0x5378BF0`). Both put it into the open list of the context they are given, and there ours ends in front of it ([`PASSED`], 3 and 5). The 17
/// and 18 places that ask for them give the context of the thread they run on, as it records; the one table of methods that names them (`+0x61ED4F8`) gives the one
/// its object holds. What a list is for is compared (`+0x50403A0`) and noted (`+0x369A50`), but not handed on by what closes it (`+0x7270`).
///
/// That is not all of it: on 30 Dec 2026 something stood there twice, in the first frames of the world. It may well be the end of a batch, which only the
/// processor goes by: without that compute the engine hands over six a frame, however many lists. So [`super::submit`] looks as the lists go out, and ours ends
/// from then on at the change of kind where a word or such an end stood, and there alone ([`lists_part_again`]); with `=3` it also holds that signal back until the list has run.
fn asked_go_on() -> u8 {
    static ASKED: OnceLock<u8> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let asked = goes_on_as(std::env::var("XIAOHU_NATIVE_SECOND_QUEUE_LISTS_GO_ON").ok().as_deref());
        if crate::engine::threads_async::kept() {
            let what = match asked {
                0 => "end where the engine sorts its own",
                3 => "go on where the engine only sorts its own, holding signals until a list that went on has run",
                _ => "go on where the engine only sorts its own",
            };
            tracing::info!("PC renderer: beside the title's compute our lists {what} (XIAOHU_NATIVE_SECOND_QUEUE_LISTS_GO_ON={asked})");
        }
        asked
    })
}

fn lists_go_on() -> u8 {
    if PART_AGAIN.load(Relaxed) { 0 } else { asked_go_on() }
}

/// Whether [`super::submit`] holds back a write behind the work or the end of a batch until a list that went on over an earlier place has run (`=3`).
pub(super) fn holds_signals() -> bool {
    asked_go_on() == 3
}

/// What the switch says ([`lists_go_on`]): `3` without a word, off as every switch with `0`, `off`, `false`, `no` or nothing behind the sign.
pub(super) fn goes_on_as(said: Option<&str>) -> u8 {
    match said.map(|text| text.trim().to_ascii_lowercase()).as_deref() {
        Some("" | "0" | "off" | "false" | "no") => 0,
        Some("2") => 2,
        None | Some("3") => 3,
        _ => 1,
    }
}

/// Something stood between a place a list of ours had gone on over and the one where it ran, and nobody knows what is special there.
static PART_AGAIN: AtomicBool = AtomicBool::new(false);

/// Changes of kind at which something stood between, as many as there is room for.
pub(super) struct Changes([AtomicU64; 8]);

/// Changes of kind where the end of a batch is known to stand in this build (`s1-rays`, `o2-rays`, `v1-rlive`: every run meets both on the first
/// world frame). Ending there from the start avoids holding a first-frame batch signal across target/DLSS creation.
const KNOWN_CHANGES: [Kinds; 2] = [[0x58, 0x62], [0x31, 0x32]];

static CHANGES: Changes = Changes::with_known(KNOWN_CHANGES);

impl Changes {
    pub(super) const fn new() -> Changes {
        Changes([const { AtomicU64::new(0) }; 8])
    }

    pub(super) const fn with_known<const N: usize>(known: [Kinds; N]) -> Changes {
        assert!(N <= 8);
        let mut raw = [0u64; 8];
        let mut i = 0;
        while i < N {
            raw[i] = Self::code(known[i]);
            i += 1;
        }
        Changes([
            AtomicU64::new(raw[0]),
            AtomicU64::new(raw[1]),
            AtomicU64::new(raw[2]),
            AtomicU64::new(raw[3]),
            AtomicU64::new(raw[4]),
            AtomicU64::new(raw[5]),
            AtomicU64::new(raw[6]),
            AtomicU64::new(raw[7]),
        ])
    }

    /// (Nought is a free place. No change comes from a kind nobody has said, which is all ones.)
    const fn code([from, to]: Kinds) -> u64 {
        ((from as u64) << 32 | to as u64).wrapping_add(1)
    }

    pub(super) fn has(&self, change: Kinds) -> bool {
        self.0.iter().any(|place| place.load(Relaxed) == Self::code(change))
    }

    /// Whether it is new; nothing: there is no room for one more.
    pub(super) fn learn(&self, change: Kinds) -> Option<bool> {
        let code = Self::code(change);
        self.0.iter().find_map(|place| match place.compare_exchange(0, code, Relaxed, Relaxed) {
            Ok(_) => Some(true),
            Err(there) => (there == code).then_some(false),
        })
    }
}

/// Whether a list of ours ends at this change of kind, for something stood there.
pub(super) fn ends_at(change: Kinds) -> bool {
    CHANGES.has(change)
}

/// `what` stood where a list of ours had gone on, as the engine closed its own for one of another kind (`change`): from here on ours ends there. Where nobody knows the
/// kinds, or that has been so at too many of them, it ends again everywhere, for the rest of the run. (Lists on their way by then may meet the same once more.)
pub(super) fn lists_part_again(what: &str, change: Option<Kinds>) {
    match change.and_then(|change| Some((change, CHANGES.learn(change)?))) {
        Some(([from, to], true)) => tracing::warn!(
            "PC renderer: {what} stood where a list of ours went on, as the engine's went from kind {from:#x} to {to:#x}: ours ends there from here on, and goes on elsewhere"
        ),
        Some((_, false)) => {}
        None => {
            if !PART_AGAIN.swap(true, Relaxed) {
                tracing::warn!("PC renderer: {what} stood where a list of ours went on: from here on they end wherever the engine closes its own for another kind");
            }
        }
    }
}

/// For [`labels`]: a wait, or a write behind the work.
fn noted(p: &'static Passed, first: usize, second: usize, third: u64) {
    /// Where the object of such a write has the address.
    const ADDRESS: usize = 0x50;
    listening("a label", |s| {
        let ctx = first.wrapping_sub(p.back);
        // SAFETY: the arguments of the engine's own call.
        unsafe {
            if p.name.ends_with("wait") {
                labels::note(s.base, p.name, ctx, second as u64, Some(third));
            } else if p.name.ends_with("a write behind the work") || p.name.ends_with("async write behind the work") {
                labels::note(s.base, p.name, ctx, get(second + ADDRESS), None);
            }
        }
    });
}

/// A function in front of one of the engine's that then runs as its caller called it: every register a callee may change is kept (rax, rcx,
/// rdx, r8 to r11, the flags, ymm0 to ymm15 whole), so nothing has to be known of its arguments. (Eight pushes and 552 bytes behind the
/// return address: the stack is on 16 bytes for the call.)
macro_rules! thunks {
    ($($name:ident, $original:ident, $which:literal;)*) => {$(
        static $original: AtomicUsize = AtomicUsize::new(0);
        #[unsafe(naked)]
        unsafe extern "system" fn $name() {
            core::arch::naked_asm!(
                "push rax",
                "push rcx",
                "push rdx",
                "push r8",
                "push r9",
                "push r10",
                "push r11",
                "pushfq",
                "sub rsp, 552",
                "vmovups [rsp + 32], ymm0",
                "vmovups [rsp + 64], ymm1",
                "vmovups [rsp + 96], ymm2",
                "vmovups [rsp + 128], ymm3",
                "vmovups [rsp + 160], ymm4",
                "vmovups [rsp + 192], ymm5",
                "vmovups [rsp + 224], ymm6",
                "vmovups [rsp + 256], ymm7",
                "vmovups [rsp + 288], ymm8",
                "vmovups [rsp + 320], ymm9",
                "vmovups [rsp + 352], ymm10",
                "vmovups [rsp + 384], ymm11",
                "vmovups [rsp + 416], ymm12",
                "vmovups [rsp + 448], ymm13",
                "vmovups [rsp + 480], ymm14",
                "vmovups [rsp + 512], ymm15",
                "mov r9, r8",
                "mov r8, rdx",
                "mov edx, {which}",
                "call {before}",
                "vmovups ymm0, [rsp + 32]",
                "vmovups ymm1, [rsp + 64]",
                "vmovups ymm2, [rsp + 96]",
                "vmovups ymm3, [rsp + 128]",
                "vmovups ymm4, [rsp + 160]",
                "vmovups ymm5, [rsp + 192]",
                "vmovups ymm6, [rsp + 224]",
                "vmovups ymm7, [rsp + 256]",
                "vmovups ymm8, [rsp + 288]",
                "vmovups ymm9, [rsp + 320]",
                "vmovups ymm10, [rsp + 352]",
                "vmovups ymm11, [rsp + 384]",
                "vmovups ymm12, [rsp + 416]",
                "vmovups ymm13, [rsp + 448]",
                "vmovups ymm14, [rsp + 480]",
                "vmovups ymm15, [rsp + 512]",
                "add rsp, 552",
                "popfq",
                "pop r11",
                "pop r10",
                "pop r9",
                "pop r8",
                "pop rdx",
                "pop rcx",
                "pop rax",
                "jmp qword ptr [rip + {original}]",
                which = const $which,
                before = sym before,
                original = sym $original,
            )
        }
    )*};
}

thunks! {
    segment_ends, O_SEGMENT, 0;
    frame_segment_ends, O_FRAME_SEGMENT, 1;
    list_splits, O_SPLIT, 2;
    label, O_LABEL, 3;
    label_word, O_LABEL_WORD, 4;
    wait, O_WAIT, 5;
    async_segment_ends, O_ASYNC_SEGMENT, 6;
    async_ends, O_ASYNC_ENDS, 7;
    async_label, O_ASYNC_LABEL, 8;
    async_label_word, O_ASYNC_LABEL_WORD, 9;
    async_wait, O_ASYNC_WAIT, 10;
}

// ---------------------------------------------------------------------------
// Listened to.
// ---------------------------------------------------------------------------

/// Calls a function as it was.
macro_rules! original {
    ($slot:ident, fn($($t:ty),*) -> $r:ty, $($arg:expr),*) => {{
        // SAFETY: what the detour left there: the engine's function, with this signature.
        let original = unsafe { std::mem::transmute::<usize, extern "system" fn($($t),*) -> $r>($slot.load(Acquire)) };
        original($($arg),*)
    }};
}

macro_rules! slots {
    ($($slot:ident)*) => { $(static $slot: AtomicUsize = AtomicUsize::new(0);)* };
}
slots! { O_TAKE O_ASYNC_TAKE O_FIRST_USE O_VIEW O_ARENA O_MATERIAL O_CREATE O_UNLOCK O_RELEASE O_FRAME_END }
slots! { O_TABLE_VIEW O_TABLE_UNORDERED O_TABLE_CONSTANTS O_TABLE_BYTES O_FRAMES_LAID_OUT O_FRAMES_SHARED_OUT O_PAGE O_HEAP_ROOM }
slots! { O_VERTICES_DENTED O_VERTICES_EDITED O_VERTICES_MIXED }

/// The engine is about to take a list from its pool.
fn takes(b: usize, back: usize) {
    listening("a list to come", |s| {
        if let Some(c) = s.context(b - back) {
            // SAFETY: a block of a context of the engine's, which this thread has; the engine's image, which has its allocators by now.
            unsafe {
                c.object.takes(b);
                s.left.takes(b, back == COMPUTE_BLOCK);
            }
        }
    });
}
extern "system" fn take(b: usize) -> u64 {
    takes(b, GRAPHICS_BLOCK);
    original!(O_TAKE, fn(usize) -> u64, b)
}
extern "system" fn async_take(b: usize) -> u64 {
    takes(b, COMPUTE_BLOCK);
    original!(O_ASYNC_TAKE, fn(usize) -> u64, b)
}

impl Card for State {
    fn copy(&self, at: usize, bytes: usize) {
        // SAFETY: memory of the engine's that it is done with, but for what it goes on changing in its lasting data.
        unsafe { self.r.space.written_back_whole(at, bytes) };
    }

    fn copy_lasting(&self, at: usize, bytes: usize) {
        // SAFETY: as above; persistent lasting-data pool may shadow-diff unchanged 64-byte lines.
        unsafe { self.r.space.written_back_lasting(at, bytes) };
    }

    /// The engine's processor is through with what the graphics queue waits for at the beginning of a frame: its count goes into a word.
    fn told(&self, count: u64) {
        // SAFETY: the engine's own variable: where the word is (0: nowhere yet).
        unsafe {
            let word = get::<usize>(self.base + rva::COUNTED);
            if word != 0 {
                AtomicU64::from_ptr(word as *mut u64).store(count, Release);
                self.lists.told(word as u64, count);
            }
        }
    }
}

/// The engine counts a frame whose data its processor is through with, just before it starts the job that has the card see it.
extern "system" fn counts() {
    // SAFETY: the engine's image.
    listening("the count of a frame", |s| unsafe { s.turns.counts() });
}

/// That job. (It says that it is done.)
extern "system" fn frame_done() -> u64 {
    listening("the data of a frame", |s| {
        // SAFETY: the engine's image.
        unsafe { s.turns.job(s) };
    });
    1
}

/// A thread of the engine's wants a queue to be as far as `word` says: a count of 56 bits, the queue's number above it. On the console it
/// watched the memory; here it sleeps.
extern "system" fn queue_awaited(fence: usize, word: u64, _how: u64) {
    listening("a wait for a queue", |s| {
        // SAFETY: the queue's fence, which the engine has from its device.
        if !unsafe { objects::wait(fence, word & (1 << 56) - 1) } {
            s.r.why("a wait for a queue whose fence is none of ours");
        }
    });
}

/// A texture is wanted in a state for the first time in a segment: the context, what kind of use, the texture, the part, the state.
extern "system" fn first_use(ctx: usize, kind: u64, object: usize, range: *const [u16; 3], state: u64) -> u64 {
    listening("a texture's first use", |s| {
        if let Some(c) = s.context(ctx) {
            // SAFETY: a texture object and a part of it, alive for the call.
            let (object, range) = unsafe { (get::<usize>(object + 0x20), get::<[u16; 3]>(range as usize)) };
            c.inbox.put([Said::First { object, range, written: state & 0x3f == 5 }]);
        }
    });
    original!(O_FIRST_USE, fn(usize, u64, usize, *const [u16; 3], u64) -> u64, ctx, kind, object, range, state)
}

/// A view's record is written (`kind` 0), or a sampler's.
extern "system" fn view(record: usize, kind: u32) -> u64 {
    let result = original!(O_VIEW, fn(usize, u32) -> u64, record, kind);
    listening("a view's record", |s| s.view(record, kind));
    result
}

/// The engine's ready tables (what the passes of a frame share: camera, light, the scene's textures) are filled once a frame with copies of
/// records, which no [`view`] follows. One entry is written: the table, what its layout says of the entry, what is shown.
extern "system" fn table_view(table: usize, entry: usize, object: usize) -> u64 {
    let result = original!(O_TABLE_VIEW, fn(usize, usize, usize) -> u64, table, entry, object);
    table_entry(table, entry);
    result
}
extern "system" fn table_unordered(table: usize, entry: usize, object: usize) -> u64 {
    let result = original!(O_TABLE_UNORDERED, fn(usize, usize, usize) -> u64, table, entry, object);
    table_entry(table, entry);
    result
}
/// The same with plain bytes to be shown.
extern "system" fn table_bytes(table: usize, entry: usize, bytes: usize) -> u64 {
    let result = original!(O_TABLE_BYTES, fn(usize, usize, usize) -> u64, table, entry, bytes);
    table_entry(table, entry);
    result
}
fn table_entry(table: usize, entry: usize) {
    // SAFETY: a table of the engine's and an entry of its layout, as its own function has just read them.
    listening("a ready table's entry", |s| unsafe { s.entry(get::<usize>(table + 0x10), get::<u32>(entry)) });
}
/// The same for constants: the table's records, what the layout says of the entry, the buffer.
extern "system" fn table_constants(records: usize, entry: u32, object: usize) -> u64 {
    let result = original!(O_TABLE_CONSTANTS, fn(usize, u32, usize) -> u64, records, entry, object);
    listening("a ready table's constants", |s| s.entry(records, entry));
    result
}

impl State {
    /// Bits 16 to 25 of what a layout says of an entry are its place among the table's records.
    fn entry(&self, records: usize, entry: u32) {
        self.r.ready_written.fetch_add(1, Relaxed);
        let record = records + 32 * (entry as usize >> 16 & 0x3ff);
        if let Some(slot) = self.place(record) {
            // SAFETY: a record of the engine's persistent heap it has just written.
            unsafe { self.r.views.entry(slot, record as u64) };
        }
    }

    /// The number of a persistent record.
    fn place(&self, record: usize) -> Option<u32> {
        // SAFETY: a variable of the engine's, set before it writes a record.
        let slot = record.wrapping_sub(unsafe { get::<usize>(self.base + place::VIEWS) }) / 32;
        if slot >= TITLE as usize {
            self.r.why("a view's record outside the engine's heap");
            return None;
        }
        Some(slot as u32)
    }

    fn view(&self, record: usize, kind: u32) {
        // SAFETY: variables of the engine's, set before it writes a record; a record it has just written.
        unsafe {
            if kind == 0 {
                if let Some(slot) = self.place(record) {
                    self.r.views.record(slot, record as u64);
                }
            } else {
                let heap = self.base + place::SAMPLERS;
                let (start, step) = (get::<usize>(heap + 0x20), get::<u32>(heap + 0x30).max(16) as usize);
                self.r.views.sampler_record((record.wrapping_sub(start) / step) as u32, record as u64);
            }
        }
    }
}

/// The engine is about to lay the frames' own data out, by the sizes in its settings: larger, for the materials' constants ([`Pool`]).
extern "system" fn frames_laid_out() -> u64 {
    listening("the size of the frames' data", |s| {
        // SAFETY: the engine reads its settings in the function this stands before.
        match unsafe { engine::more_frames(s.base, more()) } {
            Ok(()) => s.pool.larger.store(true, Relaxed),
            Err(why) => s.r.why(&why),
        }
        // (And how many pages it has, where more were asked for: `XIAOHU_NATIVE_PC_RECORDING_BLOCKS`.)
        // SAFETY: as above: the settings have said their number, and the function this stands before reads it.
        unsafe { crate::engine::recording_blocks::laid_out(s.base) };
    });
    original!(O_FRAMES_LAID_OUT, fn() -> u64,)
}
/// And to share it out: how much of it each of its uses gets, in KiB. The eighth number is the materials' constants.
extern "system" fn frames_shared_out(sizes: *mut [u32; 8], a: u64, b: i32) -> u64 {
    listening("the shares of the frames' data", |s| {
        if s.pool.larger.load(Relaxed) {
            // SAFETY: the numbers of the caller's, which it has made for this call.
            unsafe { (*sizes)[7] += (more() >> 10) as u32 };
        }
    });
    let answer = original!(O_FRAMES_SHARED_OUT, fn(*mut [u32; 8], u64, i32) -> u64, sizes, a, b);
    HEAPS_LAID.store(true, Release);
    answer
}

/// The frame heaps have their sizes and their memory ([`frames_shared_out`]).
static HEAPS_LAID: AtomicBool = AtomicBool::new(false);
/// The engine gives them that within three seconds of its start. (Its first thread does, and does not wait for the one that draws.)
const LAID_WITHIN: Duration = Duration::from_secs(15);

/// Whether that came true within `most`, and how long it took.
pub(super) fn comes_true(what: &AtomicBool, most: Duration) -> (bool, Duration) {
    let from = Instant::now();
    loop {
        let (is, gone) = (what.load(Acquire), from.elapsed());
        if is || gone >= most {
            return (is, gone);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Room in a frame heap is asked for. At the start the thread that draws may do so for the loading screen before the first thread has given the
/// heaps their sizes: nothing keeps it from that. A heap without a size has no room, and one that runs over stops the game (`int3` at `+0x31F50`).
/// So it waits here, where nothing else is left to it.
extern "system" fn heap_room(bytes: u64, align: u64, heap: u64) -> u64 {
    if !HEAPS_LAID.load(Acquire)
        && let Some(s) = STATE.get()
    {
        let word = s.base + rva::FRAME_HEAPS + 8 * (heap as u32 as usize).min(5);
        // SAFETY: a variable of the engine's that its threads change. (Who lays them out may ask for room himself, once the sizes are there.)
        if unsafe { AtomicU64::from_ptr(word as *mut u64) }.load(Acquire) >> 32 == 0 {
            match comes_true(&HEAPS_LAID, LAID_WITHIN) {
                (true, time) => tracing::info!("PC renderer: the game drew before its frame heaps were laid out, and waited {time:?} for them"),
                (false, time) => tracing::error!("PC renderer: the game draws, and its frame heaps are not laid out after {time:?}: it stops"),
            }
        }
    }
    original!(O_HEAP_ROOM, fn(u64, u64, u64) -> u64, bytes, align, heap)
}

/// A context takes a page of the frames' memory, and waits for it if the card still reads from the oldest one.
extern "system" fn page(ctx: usize, pointer: usize, bytes: usize) -> u64 {
    let from = Instant::now();
    let result = original!(O_PAGE, fn(usize, usize, usize) -> u64, ctx, pointer, bytes);
    listening("a page", |s| s.stock.page(from.elapsed()));
    result
}

/// In place of the engine's call that has the frame heaps begin anew.
extern "system" fn heaps_turn() {
    let Some(s) = STATE.get() else { return };
    gap::pass(At::Turns);
    super::reflex::frame_built();
    listening("the frame heaps' turn", |s| {
        // SAFETY: the engine's image.
        let all = s.r.space.cached().map_or(Vec::new(), |c| unsafe { s.stock.unsaid(c) });
        if !all.is_empty() {
            let bytes: usize = all.iter().map(|(_, (.., n))| n).sum();
            let some: Vec<_> = all.iter().take(24).map(|(heap, (at, len, n))| format!("{heap}:{at:#x}+{len:#x} ({n})")).collect();
            let text = format!("{bytes} bytes in {} stretches: {}", all.len(), some.join(" "));
            s.r.why_of("bytes of a frame heap that the engine did not say it is done with", || text.clone());
            *s.unsaid.lock().unwrap_or_else(|e| e.into_inner()) = text;
        }
    });
    // SAFETY: the engine's image, and the function that was called here.
    unsafe {
        s.stock.heaps();
        s.turns.turning();
        // (Before it, too: mark a turn in progress and drain in-flight bumps so no thread takes from the previous frame while a heap turns.)
        crate::engine::frame_heap::turning();
        std::mem::transmute::<usize, extern "system" fn()>(s.base + place::HEAPS_TURN)();
        crate::engine::frame_heap::turned();
    }
    // SAFETY: as above.
    listening("the data of a frame", |s| unsafe { s.turns.turned(s) });
    gap::pass(At::Turned);
}

/// The memory of the frames' own data is set up: the processor writes right into the card's.
extern "system" fn arena(base: usize, pages: u32, bytes: u32) -> u64 {
    let mut to = base;
    listening("the arena", |s| {
        // SAFETY: the engine calls this as the last step of setting the block up.
        match unsafe { engine::move_frames(s.base, base, |address, len, named, read| s.r.space.arena(address, len, named, read)) } {
            Ok((new, len)) => {
                tracing::info!("PC renderer: the frames' data ({pages} pages of {bytes} bytes at {base:#x}, {} MiB with the heaps behind) lies in memory of ours", len >> 20);
                crate::system::memory::frames_old_block(base, len as usize);
                to = new;
            }
            Err(why) => {
                tracing::error!(why, "PC renderer: the frames' data stays in the title's memory, and the card does not see it");
                s.r.why("no arena in the card's memory");
            }
        }
    });
    original!(O_ARENA, fn(usize, u32, u32) -> u64, to, pages, bytes)
}

/// The engine has the processor's caches written back over a stretch of memory, so that the card sees what is there. On a PC the card sees
/// everything but what lies in memory with a copy on the card ([`super::cached`]), so that is all there is to do.
extern "system" fn written_back(at: usize, bytes: usize) {
    listening("memory written back", |s| {
        // SAFETY: memory of the engine's that it says it is done with.
        if unsafe { s.r.space.written_back(at, bytes) }
            && let Some(c) = s.r.space.cached()
        {
            c.said_by(|| engine::called_from(s.base), bytes);
        }
    });
}

/// In place of the engine's call that describes a draw: the block with its record, 92 bytes, is said to be done before the record is written.
/// The function that puts the draw into a batch completes the record and says so again; a draw that goes into none has a record the card
/// never gets ([`super::cached`]). So we say it, once the record is there.
extern "system" fn draw_described(draw: usize, of: usize, more: u64, pass: u64, last: u64) {
    /// Where a draw has the address of its record, and the bytes of one.
    const RECORD: usize = 0x60;
    const BYTES: usize = 0x5c;
    let Some(s) = STATE.get() else { return };
    // SAFETY: the engine's image, the function that was called here with its arguments, and the draw it filled.
    unsafe {
        std::mem::transmute::<usize, extern "system" fn(usize, usize, u64, u64, u64)>(s.base + place::DESCRIBE_DRAW)(draw, of, more, pass, last);
        written_back(get::<usize>(draw + RECORD), BYTES);
    }
}

/// Room in the frames' memory, as passes ask for it through the engine's interface. Mostly for constants, on the 16 bytes that were enough for
/// the console: a card of a PC takes constants from multiples of 256 only. (Where the engine asks without the interface, the app has changed
/// the number in its code: `constant_uploads`.)
extern "system" fn room(api: usize, bytes: u32, align: u32) -> usize {
    room_of(rva::ROOM, api, bytes, align)
}
extern "system" fn async_room(api: usize, bytes: u32, align: u32) -> usize {
    room_of(rva::ROOM_ASYNC, api, bytes, align)
}
fn room_of(place: usize, api: usize, bytes: u32, align: u32) -> usize {
    let Some(s) = STATE.get() else { return 0 };
    // SAFETY: the engine's own function, called as its interface does, whose second field is the context.
    unsafe {
        let take: extern "system" fn(usize, u32, u32) -> usize = std::mem::transmute(s.base + place);
        take(get::<usize>(api + 8), bytes, align.max(256))
    }
}

/// Room for constants of a material's, for as long as they do not change ([`Pool`]).
extern "system" fn material_room(to: *mut [u64; 2], bytes: u64) -> u64 {
    let Some(s) = STATE.get() else { return 0 };
    let mut next = s.pool.one_at_a_time();
    // SAFETY: the engine's image, and its place for the address and the frame of the last draw with it.
    unsafe {
        if let Some(room) = s.pool.take(s.base, bytes, &mut next) {
            to.write([room.address, 0]);
            if room.shared {
                s.r.why("the materials' constants are full: some lie on top of each other");
            }
            return room.address;
        }
    }
    original!(O_MATERIAL, fn(*mut [u64; 2], u64) -> u64, to, bytes)
}

/// What a buffer is made with: the bytes to put into it, how many, and memory it has already.
type Init = [u64; 3];

/// Memory on 256 bytes for a buffer of constants the engine is about to make, with its bytes in it: where the engine takes any memory for a
/// buffer itself, it asks for 16, and programs could name the constants of such a buffer only in a copy, which goes stale as soon as the
/// card writes them. `None`: it is no such buffer, or there is no memory.
///
/// # Safety
/// As the engine's own function: its buffer object, about to be made, and what it is made with.
unsafe fn constants_memory(base: usize, object: usize, init: *const Init) -> Option<u64> {
    // SAFETY: the caller's; the engine's function, by its address.
    unsafe {
        let (count, stride) = (get::<u32>(object + 8), get::<u16>(object + 0xc) & 0xfff);
        let bytes = u32::from(stride).wrapping_mul(count);
        let (bind, kinds) = (get::<u16>(object + 0xe), get::<u8>(object + 0x10));
        let [from, len, memory] = if init.is_null() { [0; 3] } else { init.read() };
        if bind & 4 == 0 || memory != 0 || bytes == 0 {
            return None;
        }
        let take: extern "system" fn(u32, u32, u32, u32) -> u64 = std::mem::transmute(base + rva::MEMORY);
        let at = take(u32::from(kinds >> 3 & 3), u32::from(kinds & 3), bytes, 256);
        if at == 0 {
            return None;
        }
        // (The memory is the buffer's own: it is given back with it, also where making it fails.)
        ((object + 0x10) as *mut u8).write(kinds | 4);
        if from != 0 {
            std::ptr::copy_nonoverlapping(from as *const u8, at as *mut u8, len as usize);
        }
        Some(at)
    }
}

extern "system" fn created(object: usize, init: *const Init) -> u64 {
    // SAFETY: the engine's own call.
    let ours = STATE.get().and_then(|s| unsafe { constants_memory(s.base, object, init) }).map(|at| [0, 0, at]);
    let init = ours.as_ref().map_or(init, std::ptr::from_ref);
    let result = original!(O_CREATE, fn(usize, *const Init) -> u64, object, init);
    if result & 0xff != 0 {
        // SAFETY: the buffer the engine has just made.
        listening("a buffer's creation", |s| unsafe { s.buffers.created(object) });
    }
    result
}

/// The engine's unlock takes the lock alone. Ours is told as well where it was called from, and what its caller has in rbx (`written.rs`).
#[unsafe(naked)]
extern "system" fn unlocked(lock: usize) -> u64 {
    core::arch::naked_asm!("mov rdx, [rsp]", "mov r8, rbx", "jmp {to}", to = sym unlocked_from)
}

extern "system" fn unlocked_from(lock: usize, back: usize, rbx: usize) -> u64 {
    // SAFETY: the engine's lock, still open; the title lies where it is.
    listening("an unlock", |s| unsafe { s.buffers.unlocked(lock, written::bytes(s.base, back, rbx, through::asks_how_many(get(lock)))) });
    original!(O_UNLOCK, fn(usize) -> u64, lock)
}

/// In place of the engine's `memcpy` where all it does is fill a locked buffer (`through.rs`).
extern "system" fn fills(to: usize, from: usize, bytes: usize) -> usize {
    let mut done = false;
    // SAFETY: a call of the engine's: bytes of its own, and a buffer that it has locked.
    listening("a buffer that is filled", |s| done = unsafe { s.buffers.fills(to, from, bytes as u64) });
    if !done && bytes != 0 {
        // SAFETY: what the engine asked for.
        unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, bytes) };
    }
    to
}

/// In place of the engine's call that locks the current buffer of a ring, where what it writes then is known (`through.rs`).
extern "system" fn locks(ring: usize, lock: usize) -> u64 {
    let Some(base) = base() else { return 0 };
    // SAFETY: the engine's function, called as it was here.
    let locked = unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize) -> u64>(base + through::LOCKS) }(ring, lock);
    if yes(locked) {
        // SAFETY: the engine's lock, just made.
        listening("a buffer that is locked", |s| unsafe { s.buffers.hands_out(lock) });
    }
    locked
}

extern "system" fn released(object: usize) -> u64 {
    listening("a buffer's end", |s| s.buffers.released(object));
    original!(O_RELEASE, fn(usize) -> u64, object)
}

/// The engine gives a single view's place back to its pool: later ([`super::given_back`]).
extern "system" fn view_given_back(record: u64) -> u64 {
    // SAFETY: a call of the engine's, which is done with the place.
    listening("a view's place that is given back", |s| unsafe { s.given_back.give(s.r.views.now(), record) });
    0
}

/// Streamed memory goes back to the pager.
pub(super) fn streamed_out(address: usize, bytes: usize) {
    listening("streamed memory's end", |s| s.buffers.streamed_out(address as u64, bytes as u64));
}

/// The engine fills the vertices of a mesh it changes (a car's dents, say) in three functions, and without a lock. The mesh keeps its copy of now at
/// +32, and that its vertex buffer at +32.
fn vertices(as_it_was: &AtomicUsize, mesh: usize, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: what the detour left there: the engine's function, which takes no more than these.
    let original = unsafe { std::mem::transmute::<usize, extern "system" fn(usize, u64, u64, u64) -> u64>(as_it_was.load(Acquire)) };
    let result = original(mesh, b, c, d);
    listening("a mesh's vertices", |s| {
        // SAFETY: the engine's mesh, with a copy and a buffer or without, which lives through its call.
        unsafe {
            let copy = get::<usize>(mesh + 32);
            let buffer = if copy == 0 { 0 } else { get::<usize>(copy + 32) };
            if buffer != 0 {
                s.buffers.filled(buffer);
            }
        }
    });
    result
}
extern "system" fn vertices_dented(mesh: usize, b: u64, c: u64, d: u64) -> u64 {
    vertices(&O_VERTICES_DENTED, mesh, b, c, d)
}
extern "system" fn vertices_edited(mesh: usize, b: u64, c: u64, d: u64) -> u64 {
    vertices(&O_VERTICES_EDITED, mesh, b, c, d)
}
extern "system" fn vertices_mixed(mesh: usize, b: u64, c: u64, d: u64) -> u64 {
    vertices(&O_VERTICES_MIXED, mesh, b, c, d)
}

/// The video player has a new picture: its planes lie at the addresses of their textures, in one of three sets. (All the engine does here is to
/// write the processor's cache back.)
extern "system" fn video_decoded(player: usize) {
    /// In the player: whether it does without textures, what it is doing, which set it has filled, and the sets: five planes each, an address
    /// and whether there is one.
    const NO_TEXTURES: usize = 408;
    const STATE: usize = 452;
    const PLAYS: u8 = 9;
    const SET: usize = 108;
    const SETS: usize = 112;
    listening("a video's picture", |s| {
        // SAFETY: the engine's player, which lives through its call.
        unsafe {
            let set = get::<u32>(player + SET) as usize;
            if get::<u8>(player + NO_TEXTURES) != 0 || get::<u8>(player + STATE) != PLAYS || set >= 3 {
                return;
            }
            for plane in 0..5 {
                let at = player + SETS + 80 * set + 16 * plane;
                let (address, there) = (get::<u64>(at), get::<u32>(at + 8));
                if there != 0 && address != 0 {
                    s.device.files().memory_written(address);
                }
            }
        }
    });
}

/// Query `i` of `q` ends.
extern "system" fn query_ends(ctx: usize, q: usize, i: u32) {
    // SAFETY: a query object of the engine's.
    let time = unsafe { get::<u8>(q + 0x3a) } == 2;
    // SAFETY: a call of the engine's: its context, which this thread has.
    with(ctx, false, "a query's end", |r| unsafe {
        if time {
            r.end_time(q, i);
        } else {
            r.end_query(q, i);
        }
    });
}

/// The frame is over: the engine has it shown.
extern "system" fn frame_ends() -> u64 {
    let epoch = HANG_EPOCH.get_or_init(Instant::now);
    LAST_FRAME_END_US.store(epoch.elapsed().as_micros() as u64 + 1, Release);
    gap::pass(At::Books);
    listening("the frame's end", |s| {
        let ctx = s.frame_end.context();
        // SAFETY: the engine's thread at the end of its frame, with the context it goes on to use itself.
        with(ctx, false, "the frame's end", |r| unsafe {
            r.rows_in_place();
            r.move_pictures(super::stale::full());
            if super::listing::on() {
                super::listing::lay("-buffers.txt".into(), s.buffers.all().into_bytes());
                if labels::on() {
                    super::listing::lay("-labels.txt".into(), labels::text(s.base).into_bytes());
                }
            }
            s.sheets.lock().unwrap_or_else(|e| e.into_inner()).frame(r);
        });
        gap::booked("what the card wrote for the processor");
        // (Where that waits for room, the wait counts as this thread's for who says when a tick begins, below: a frame that is built meanwhile lies there until
        // this thread has it, and its tick could have begun later by as much. Told before it, the wait would be part of a tick's way, and ticks came sooner.)
        s.r.frame();
        s.buffers.frame();
        super::frames::ends(s.r.counts.draws.load(Relaxed));
        super::many::OURS.frame(s.r.counts.dispatches.load(Relaxed));
        crate::engine::body_detail::frame(s.r.counts.dispatches.load(Relaxed));
        crate::engine::refl_rays::sync();
        super::record::frame();
        super::lead::ended();
        gap::booked("the frame's numbers");
        s.r.views.settle();
        // SAFETY: the engine's image, with its pool, and records it gave back.
        unsafe {
            s.given_back.frame(s.r.views.now(), |record| {
                if let Some(place) = s.place(record as usize) {
                    s.r.views.given_back(place, record);
                }
            });
        }
        gap::booked("views given back");
        // SAFETY: the engine's image, which is past the end of a frame.
        unsafe { s.left.look() };
        clock::frame().into_iter().flatten().for_each(|line| tracing::info!("PC renderer: {line}"));
        super::work::frame();
        super::alike::frame(&s.r.space);
        s.forgotten();
        if room_left::due(std::time::Instant::now()) {
            if crate::engine::parts::report_apart_on() {
                report_say(REPORT_LIMITS);
            } else {
                s.limits();
            }
        }
        if s.frame_end.says() {
            if crate::engine::parts::report_apart_on() {
                report_say(REPORT_FULL | REPORT_OTHERS);
            } else {
                let began = std::time::Instant::now();
                s.say();
                super::slow::spent(super::slow::On::Report, began.elapsed());
            }
        }
        gap::booked("the card's clock and the log");
    });
    gap::pass(At::BooksDone);
    let answer = original!(O_FRAME_END, fn() -> u64,);
    gap::pass(At::Ended);
    answer
}

impl State {
    /// How full everything is of which there is only so much, once a minute ([`room_left`]).
    fn limits(&self) {
        let (mut all, mut counts) = self.r.limits();
        // SAFETY: the engine's image, which is past the end of a frame.
        all.extend(unsafe { self.left.limits() }.into_iter().flatten());
        all.push(self.given_back.limit());
        counts.push(("single_views_early", self.given_back.early()));
        counts.extend(self.left.counts());
        if let Some([full, named]) = crate::engine::object_room::full() {
            let limit = |name, (now, most, of): (u32, u32, u32)| Limit::new(name, now.into(), most.into(), of.into());
            all.extend([limit("world_objects", full), limit("named_things", named)]);
        }
        if let Some([used, room]) = super::card::memory_used() {
            // (Textures that only stay for later fill it, and go when it is wanted.)
            all.push(Limit::new("card_mib", used >> 20, 0, room >> 20).may_be_full());
        }
        room_left::of_windows(&mut all, &mut counts);
        let (line, near) = room_left::lines(&all, &counts);
        tracing::info!("PC renderer: {line}");
        if let Some(near) = near {
            tracing::warn!("PC renderer: {near}");
        }
    }

    /// For the check of [`super::cached`]: now and then, what lay in the memory for frames and the engine did not say it is done with.
    fn forgotten(&self) {
        const OFTEN: u64 = 300;
        const LATER: u64 = 12;
        let Some(c) = self.r.space.cached().filter(|c| c.watched()) else { return };
        match self.r.ends.all() % OFTEN {
            0 => c.look(),
            LATER => {
                let mut all = c.forgotten();
                let bytes: usize = all.iter().map(|(_, len)| len).sum();
                all.sort_by_key(|(_, len)| std::cmp::Reverse(*len));
                // SAFETY: the engine's image.
                let most: Vec<_> = all.iter().take(24).map(|(at, len)| unsafe { format!("{} +{len:#x}", self.stock.name(*at)) }).collect();
                tracing::info!("PC renderer: pages of the frames' data that nobody touched for {LATER} frames and the engine did not say it is done with: {} KiB in {} stretches: {}", bytes >> 10, all.len(), most.join("; "));
            }
            _ => {}
        }
    }

    fn say(&self) {
        self.say_own();
        others_say();
    }

    fn say_own(&self) {
        let mut at = Instant::now();
        let mut stood = |of: &str| {
            stood_for(of, at.elapsed());
            at = Instant::now();
        };
        let contexts = self.contexts.read().unwrap_or_else(|e| e.into_inner()).len();
        let r = &self.r;
        // (Those of the screen and of the files' textures ask for locks that are held for long: [`others_lines`].)
        let first: [(&str, &dyn Fn() -> String); 11] = [
            ("the renderer", &|| r.line()),
            ("what is kept of draws", &|| r.kept.line()),
            ("memory", &|| r.space.line()),
            ("textures", &|| r.textures.line() + &super::clear_census::line()),
            ("views", &|| r.views.line()),
            ("pipelines", &|| r.programs.line()),
            ("rays", &|| r.rays.line()),
            ("buffers", &|| self.buffers.line()),
            ("the queues", &|| self.lists.line()),
            ("what was given back", &|| self.given_back.line()),
            ("card memory breakdown", &|| r.memory_breakdown_line()),
        ];
        for (of, line) in first {
            tracing::info!("PC renderer: {}", line());
            stood(of);
        }
        tracing::info!("PC renderer: lists: {}", super::scribe::line());
        if let Some(line) = super::layout_ledger::line(super::frames::so_far()) {
            tracing::info!("PC renderer: {line}");
        }
        tracing::info!("PC renderer: buffers: {}", super::porter::line());
        if let Some(line) = self.buffers.census() {
            tracing::info!("PC renderer: {line}");
        }
        stood("the threads beside the recording");
        // SAFETY: the engine's image.
        unsafe {
            tracing::info!("PC renderer: {}", self.pool.line(self.base));
            tracing::info!("PC renderer: {}", self.device.line());
            tracing::info!("PC renderer: {}", self.left.line());
            tracing::info!("PC renderer: {}", self.stock.line());
            tracing::info!("PC renderer: {}", self.turns.line());
        }
        stood("the engine's pools");
        if let Some(line) = super::nvidia::line() {
            tracing::info!("PC renderer: {line}");
        }
        if let Some(line) = super::nvidia::tests_line() {
            tracing::info!("PC renderer: {line}");
        }
        if let Some(line) = super::nvidia::reads_line() {
            tracing::info!("PC renderer: {line}");
        }
        if let Some(line) = super::renewed::short_leaves_line() {
            tracing::info!("PC renderer: {line}");
        }
        if let Some(line) = super::renewed::leaf_pixels_line() {
            tracing::info!("PC renderer: {line}");
        }
        if let Some(line) = super::renewed::trunk_dry_line() {
            tracing::info!("PC renderer: {line}");
        }
        if let Some(line) = super::renewed::trunk_far_wind_line() {
            tracing::info!("PC renderer: {line}");
        }
        if let Some(line) = super::renewed::leaf_far_wind_line() {
            tracing::info!("PC renderer: {line}");
        }
        stood("the driver");
        if let Some(line) = super::work::line() {
            tracing::info!("PC renderer: {line}");
        }
        if let Some(clock) = clock::running().filter(|_| clock::wanted() > 0) {
            clock.lines().into_iter().for_each(|line| tracing::info!("PC renderer: {line}"));
        }
        stood("the card's clock");
        if let Some(c) = self.r.space.cached().filter(|c| c.watched()) {
            let last = std::mem::take(&mut *self.unsaid.lock().unwrap_or_else(|e| e.into_inner()));
            tracing::info!("PC renderer: when the frame heaps last turned, the engine had not said it is done with {last}");
            let who: Vec<_> = c.who().iter().map(|(by, n, bytes)| format!("+{by:#x} {n}x {} KiB", bytes >> 10)).collect();
            tracing::info!("PC renderer: who said it is done with memory since the last line: {}", who.join(", "));
        }
        super::strangers::watch();
        // (Libraries of drivers and overlays load long after the start.)
        if let Some(who) = xiaohu_native_loader::take_back_the_reports() {
            tracing::info!("crashes were reported to {who}: they are written to crashes.log again");
        }
        stood("libraries of others");
        let panics = self.panics.load(Relaxed);
        tracing::info!("PC renderer: {}; {contexts} contexts, {panics} panics; {}", self.frame_end.line(), r.ends.line());
    }
}

const REPORT_OTHERS: u8 = 1;
const REPORT_LIMITS: u8 = 2;
const REPORT_FULL: u8 = 4;

/// Coalesces pending report bits so repeated requests while `pc-report` is busy never pile up or block `frame_ends`.
struct ReportQueue {
    pending: AtomicU8,
}

impl ReportQueue {
    const fn new() -> ReportQueue {
        ReportQueue { pending: AtomicU8::new(0) }
    }

    /// Adds `bits`; returns `true` when the caller should wake the worker.
    fn push(&self, bits: u8) -> bool {
        bits != 0 && self.pending.fetch_or(bits, AcqRel) == 0
    }

    /// Takes all pending bits, clearing them atomically.
    fn take(&self) -> u8 {
        self.pending.swap(0, AcqRel)
    }
}

fn run_report(bits: u8) {
    if bits & REPORT_LIMITS != 0
        && std::panic::catch_unwind(AssertUnwindSafe(|| {
            if let Some(s) = STATE.get() {
                s.limits();
            }
        }))
        .is_err()
    {
        tracing::warn!("PC renderer: a panic in the limits report; the next one comes as usual");
    }
    if bits & REPORT_FULL != 0
        && std::panic::catch_unwind(AssertUnwindSafe(|| {
            if let Some(s) = STATE.get() {
                s.say_own();
            }
        }))
        .is_err()
    {
        tracing::warn!("PC renderer: a panic in the regular report; the next one comes as usual");
    }
    if bits & REPORT_OTHERS != 0 && std::panic::catch_unwind(AssertUnwindSafe(others_lines)).is_err() {
        tracing::warn!("PC renderer: a panic in the regular report; the next one comes as usual");
    }
}

/// Schedules periodic reporting on the `pc-report` background thread (`REPORT_OTHERS`, `REPORT_LIMITS`, `REPORT_FULL`).
fn report_say(bits: u8) {
    use std::sync::mpsc::{SyncSender, sync_channel};
    static ASKS: OnceLock<Option<SyncSender<()>>> = OnceLock::new();
    static QUEUE: ReportQueue = ReportQueue::new();
    let asks = ASKS.get_or_init(|| {
        let (asks, asked) = sync_channel(1);
        let says = move || {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
            // (It has locks the game's threads want, each for a moment: on a full processor it must not lose its turn with one of them.)
            // SAFETY: a plain call on the thread itself.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            for () in asked {
                loop {
                    let todo = QUEUE.take();
                    if todo == 0 {
                        break;
                    }
                    run_report(todo);
                }
            }
        };
        std::thread::Builder::new().name("pc-report".into()).spawn(says).ok().map(|_| asks)
    });
    match asks {
        Some(asks) => {
            if QUEUE.push(bits) {
                let _ = asks.try_send(());
            }
        }
        None => run_report(bits),
    }
}

/// What everybody else has to say in the regular report, on a thread of its own: some of it asks for locks others hold, and with a busy disk the thread that ends
/// the frames stood 510 ms in the middle of it (28 Dec 2026; for which of them nobody knows, so what takes long is named from now on). Where that thread is not
/// through with the last report yet, this one is left out.
fn others_say() {
    report_say(REPORT_OTHERS);
}

/// Names what the regular report took long for.
fn stood_for(of: &str, took: Duration) {
    const LONG: Duration = Duration::from_millis(20);
    if took >= LONG {
        tracing::info!("the report: it stood {:.0} ms for what there is to say of {of}", took.as_secs_f64() * 1000.0);
    }
}

fn others_lines() {
    let one: &[(&str, fn() -> Option<String>)] = &[
        ("the screen", || STATE.get().map(|s| format!("PC renderer: {}", s.screen.line()))),
        ("the files' textures", || STATE.get().map(|s| format!("PC renderer: {}", s.r.views.files.line()))),
        ("memory and files", crate::system::line),
        ("the waits at the reads", crate::system::waits_at_reads),
        ("sound", crate::system::others),
        ("recording", crate::engine::order::line),
        ("stream yield", crate::engine::order::stream_yield_line),
        ("frame heap", crate::engine::frame_heap::line),
        ("rays ahead", crate::engine::ray_ahead::line),
        ("what rays can hit", crate::engine::ray_gather::line),
        ("the water", crate::engine::water_rest::line),
        ("calm water", crate::engine::water_rest::calm_line),
        ("hidden water", crate::engine::water_hidden::line),
        ("the shallow water", crate::engine::wave_rest::line),
        ("the puddles", crate::engine::puddle_rest::line),
        ("body detail at speed", crate::engine::body_detail::speed_line),
        ("the light caches", crate::engine::probe_rest::line),
        ("the light caches' change checks", super::gi_pace::line),
        ("light cache spread", super::gi_pace::spread_line),
        ("the light of the place", crate::engine::probe_rest::place_line),
        ("the light around", crate::engine::gather_rest::line),
        ("gather_drive", crate::engine::gather_rest::drive_line),
        ("gather_pace", crate::engine::gather_rest::pace_line),
        ("gather_1440_rest", crate::engine::gather_rest::gather_1440_line),
        ("gather_wide_rest", crate::engine::gather_rest::wide_rest_line),
        ("gather_rest_rr", crate::engine::gather_rest::rr_line),
        ("gather_rest_dead", super::gather_rest::dead_line),
        ("gather_quarter", super::gather_quarter::line),
        ("gather_active_fast", super::gather_fast::line),
        ("the reflections", crate::engine::mirror_rest::line),
        ("mirror_drive", crate::engine::mirror_rest::drive_line),
        ("mirror_turn", crate::engine::mirror_rest::turn_line),
        ("mirror_wide", crate::engine::mirror_rest::wide_line),
        ("the reflections' fast resolve", super::mirror_rest::resolve_fast_line),
        ("rested opaque reflection dead chain", super::mirror_rest::dead_line),
        ("dry reflections at speed", crate::engine::mirror_rest::dry_speed_line),
        ("sky with rest", crate::engine::gather_rest::sky_with_rest_line),
        ("reflection rays", crate::engine::refl_rays::line),
        ("reflection depth", super::reflection_depth::line),
        ("the light on glass and smoke", super::smoke_light::line),
        ("the fog", crate::engine::fog_rest::line),
        ("the fog's fast carry", super::fog_rest::carry_fast_line),
        ("fog march at native size", crate::settings::fog_cap::line),
        ("the sky", crate::engine::sky_rest::line),
        ("the weather", crate::engine::weather_told::line),
        ("the lamps' maps", crate::engine::lamp_budget::line),
        ("hidden lamps' maps", crate::engine::lamps_hidden::line),
        ("daytime lamps at speed", crate::engine::lamps_hidden::day_speed_line),
        ("lazy meshlet culling", crate::engine::meshlet_cull_lazy::line),
        ("face and cloth networks", crate::engine::face_reach::line),
        ("faces at speed", crate::engine::face_reach::speed_line),
        ("faces off-screen", crate::engine::face_reach::offscreen_line),
        ("the beats", crate::engine::beats::line),
        ("beats balance", crate::engine::beats::balance_line),
        ("the sun's far maps", crate::engine::cascade_rest::line),
        ("what was hidden", super::history_rest::line),
        ("the far lights' shadows without rays", super::far_lit::line),
        ("the reflections without rays", super::rayless_refl::line),
        ("rested ray hit shading and bins", super::rested_hit_bins::line),
        ("the probes' shine without rays", super::probes_shine::line),
        ("sky shade without rays", super::recorder::estimate::sky_shade_line),
        ("the alpha light volume without rays", super::alpha_gi_rest::line),
        ("the blur behind the radar", super::backdrop::line),
        ("the ground's plants", super::grass_depth::line),
        ("the pieces of effects", crate::engine::empty_effects::line),
        ("the enlarged depth", super::light::line),
        ("the colour tables", super::tables_rest::line),
        ("the exposure and local contrast", super::exposure_rest::line),
        ("the exposure's picture", super::exposure_direct::line),
        ("what is hidden", crate::engine::hidden_wide::line),
        ("the sun's shadows", crate::engine::sun_form::line),
        ("the sun's shadow", crate::engine::sun_every_other::line),
        ("the sun's tiles", super::sun_chequered::line),
        ("the local-exposure brightness grid", super::bilateral_grid::line),
        ("the sun's tiled queue", super::sun_tiled_queue::line),
        ("lists over processor notes", notes_kept_line),
        ("shader bin offsets", super::shader_bins::line),
        ("screen probes spatial filter", super::spatial_filter::line),
        ("screen-space bent cones", super::bent_cones::line),
        ("screen probes eval rays", super::eval_rays::line),
        ("gi barriers", super::gi_barriers::line),
        ("the material masks", super::material_masks::line),
        ("projected decals' classifier", super::proj_decal::line),
        ("empty indirect draws", super::empty_draw::line),
        ("alpha transmission blur", super::alpha_blur::line),
        ("the sun's prop culling", super::sun_prop_cull::line),
        ("the lamps' squares", super::recorder::lamp_squares::line),
        ("tiled lighting without lamps", super::recorder::tiled_nolamp::line),
        ("the lamps' fast squares", super::recorder::lamp_squares::fast_line),
        ("far trees' shadows", super::shadow_rests::line),
        ("the world's objects", crate::engine::object_room::line),
        ("textures at speed", crate::engine::at_speed::line),
        ("anisotropy at speed", super::samplers::speed_line),
        ("anisotropy at speed (free)", super::samplers::speed_free_line),
        ("native samplers", super::samplers::native_line),
        ("mirror decals at speed", super::mirror_decals::line),
        ("post effects at speed", super::post_at_speed::line),
        ("at speed", crate::engine::motion_rest::line),
        ("standing still with rays", crate::engine::motion_rest::still_line),
        ("world things at speed", crate::settings::world_at_speed::line),
        ("models by pixels", crate::engine::models_by_pixels::line),
        ("simpler shadows", crate::engine::shadow_simpler::line),
        ("trees at speed", crate::engine::trees_at_speed::line),
        ("simpler rays", crate::engine::ray_gather::simpler_line),
        ("ray refit cull", || STATE.get().and_then(|s| s.r.rays.cull_line())),
        ("Reflex", super::reflex::line),
        ("Reflex's frames", super::reflex_frames::line),
        ("Anti-Lag 2", super::antilag::line),
        ("the lead", super::lead::line),
        ("the delay", super::delay::line),
        ("the hold", super::hold::line),
        ("the engine's thread", super::tick::line),
        ("Frame Warp", super::warp::line),
        ("Streamline", super::streamline::line),
    ];
    let several: [(&str, fn() -> Vec<String>); 3] = [("the gap", gap::lines), ("jobs", crate::engine::jobs::lines), ("parts", crate::engine::parts::lines)];
    let says = |of: &str, lines: &dyn Fn() -> Vec<String>| {
        let began = std::time::Instant::now();
        let lines = lines();
        let took = began.elapsed();
        lines.iter().for_each(|line| tracing::info!("{line}"));
        stood_for(of, took);
    };
    one.iter().for_each(|(of, line)| says(of, &|| line().into_iter().collect()));
    several.iter().for_each(|(of, lines)| says(of, &|| lines()));
}

/// Functions of the engine's: where, how it begins, what stands in its place, where the way to it as it was is kept.
macro_rules! table {
    ($($rva:literal $entry:ident $by:ident $($original:ident)?;)*) => {
        vec![$(Hook { name: stringify!($by), rva: $rva, entry: $entry, by: $by as *const () as usize, original: table!(@ $($original)?) }),*]
    };
    (@ $original:ident) => { Some(&$original) };
    (@) => { None };
}

#[path = "hooks_rays.rs"]
pub(super) mod rays;

// ---------------------------------------------------------------------------
// The table.
// ---------------------------------------------------------------------------

/// The first whole instructions of the engine's functions: what they save, and the room they make.
mod entry {
    pub(super) const R15_R14_R13: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
    pub(super) const R15_R14_R12: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54];
    pub(super) const R15_R14_RSI: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x56];
    pub(super) const R14_RSI_RDI_RBX: &[u8] = &[0x41, 0x56, 0x56, 0x57, 0x53];
    pub(super) const RBP_R15_R14: &[u8] = &[0x55, 0x41, 0x57, 0x41, 0x56];
    pub(super) const RSI_RDI_RBX_30: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30];
    pub(super) const RSI_RDI_RBX_20: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];
    pub(super) const RSI_RDI_RBP_RBX_28: &[u8] = &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28];
    pub(super) const RSI_RDI_38: &[u8] = &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38];
    pub(super) const RSI_RDI_28: &[u8] = &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28];
    pub(super) const RSI_RBX_28: &[u8] = &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28];
    pub(super) const RSI_20: &[u8] = &[0x56, 0x48, 0x83, 0xEC, 0x20];
    pub(super) const RSI_30: &[u8] = &[0x56, 0x48, 0x83, 0xEC, 0x30];
    pub(super) const RSI_40: &[u8] = &[0x56, 0x48, 0x83, 0xEC, 0x40];
    pub(super) const RSI_50: &[u8] = &[0x56, 0x48, 0x83, 0xEC, 0x50];
    /// The barriers' count is compared with none.
    pub(super) const COUNT: &[u8] = &[0x83, 0xB9, 0xA0, 0xB1, 0x01, 0x00, 0x00];
    pub(super) const VIEW: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0x49, 0x89, 0xC9];
    /// `r8` (what is shown) is compared with nothing; before that, for constants, `rax` is where its record's address stands.
    pub(super) const ENTRY: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0x4D, 0x85, 0xC0];
    pub(super) const ENTRY_CONSTANTS: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0x49, 0x8D, 0x40, 0x38, 0x4D, 0x85, 0xC0];
    /// The context is taken from the interface, and the jump to where the room is taken.
    pub(super) const ROOM: &[u8] = &[0x48, 0x8B, 0x49, 0x08, 0xE9, 0x37, 0xE6, 0x90, 0x02];
    pub(super) const ROOM_ASYNC: &[u8] = &[0x48, 0x8B, 0x49, 0x08, 0xE9, 0xE7, 0x02, 0x9A, 0x02];
    pub(super) const UNLOCK: &[u8] = &[0x49, 0x89, 0xC8, 0x48, 0x8B, 0x49, 0x10];
    /// The last byte's address, and the first one's line.
    pub(super) const COUNTS: &[u8] = &[0x48, 0xFF, 0x05, 0xE9, 0xF1, 0x58, 0x06, 0xC3];
    pub(super) const FRAME_DONE: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0x8B, 0x15, 0xEE, 0x60, 0x13, 0x05];
    pub(super) const WRITE_BACK: &[u8] = &[0x48, 0x8D, 0x44, 0x0A, 0xFF, 0x48, 0x83, 0xE1, 0xC0];
    /// The third argument goes into `r9d`, the place for a comparison into `r8`.
    pub(super) const AWAIT: &[u8] = &[0x48, 0x83, 0xEC, 0x48, 0x45, 0x89, 0xC1, 0x4C, 0x8D, 0x44, 0x24, 0x28];
    /// `rax` is the record's distance from the pool's first.
    pub(super) const GIVE_BACK: &[u8] = &[0x48, 0x89, 0xC8, 0x48, 0x2B, 0x05, 0x5E, 0x6F, 0x63, 0x02];
    /// The second argument goes into `eax`.
    pub(super) const HEAP_ROOM: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0x89, 0xD0];
    /// `dl` is compared with nothing.
    pub(super) const WHICH_HEAP: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0x84, 0xD2];
    /// `eax` is four times the argument.
    pub(super) const FLAGS: &[u8] = &[0x8D, 0x04, 0x8D, 0x00, 0x00, 0x00, 0x00];
}

/// One function of the engine's: where it is, how it begins, what stands in its place, and where to keep the way to it as it was (`None`: it is
/// gone for good).
struct Hook {
    name: &'static str,
    rva: usize,
    entry: &'static [u8],
    by: usize,
    original: Option<&'static AtomicUsize>,
}

fn hooks() -> Vec<Hook> {
    use entry::*;
    let mut all = table! {
        0xB_FA70 R15_R14_R13 draw;
        0x27_4750 R15_R14_R13 draw_one;
        0x248_CE00 R15_R14_R13 draw_indexed;
        0x555_E640 R14_RSI_RDI_RBX draw_mesh;
        0x248_D000 R15_R14_R13 draw_from;
        0x248_D350 R15_R14_R13 draw_indexed_from;
        0x4E3_3E10 R15_R14_R13 draw_mesh_from;
        0x248_D1B0 R15_R14_R12 draw_at;
        0x248_D500 R15_R14_R12 draw_indexed_at;
        0x555_E800 R15_R14_R12 draw_mesh_at;
        0x5_6A20 R15_R14_R13 dispatch;
        0x248_CA90 R15_R14_R13 dispatch_from;
        0x248_CBE0 R15_R14_R13 dispatch_at;
        0x13_E340 R15_R14_R12 async_dispatch;
        0x9_4360 R15_R14_RSI async_dispatch_from;
        0x248_CD20 R14_RSI_RDI_RBX async_dispatch_at;
        0x4F_4210 R15_R14_R13 copy;
        0x97_9650 RSI_RDI_RBX_30 copy_item;
        0x50A_5EB0 R15_R14_R13 clear;
        0x4F5_5040 RSI_RDI_RBX_20 query_begins;
        0x248_4330 R15_R14_R12 queries_resolved;
        0x156_0960 RSI_30 caches_flushed;
        0x5_7130 RSI_50 segment_queries_end;
        0x5_70C0 RSI_50 segment_queries_begin;
        0x248_C140 RSI_20 nothing;
        0x248_C1B0 RSI_RDI_38 nothing;
        0x248_C230 R14_RSI_RDI_RBX nothing;
        0x247_4F80 R14_RSI_RDI_RBX nothing;
        0x4E3_4020 COUNT flush;
        0x3_20E0 RSI_20 flush;
        0x4DA_61A0 COUNT async_flush;
        0x4DA_61B0 RSI_20 async_flush;

        0x5_7300 R15_R14_RSI segment_ends O_SEGMENT;
        0x4DA_9FC0 RSI_RBX_28 frame_segment_ends O_FRAME_SEGMENT;
        0x504_03A0 RSI_RDI_28 list_splits O_SPLIT;
        0x6C_6630 RSI_RDI_28 label O_LABEL;
        0x4ED_4670 RSI_RDI_28 label_word O_LABEL_WORD;
        0x248_4AD0 RSI_RDI_RBX_30 wait O_WAIT;
        0x9_4460 R15_R14_RSI async_segment_ends O_ASYNC_SEGMENT;
        0x4FB_3B70 RSI_30 async_ends O_ASYNC_ENDS;
        0x7D_2150 RSI_RDI_28 async_label O_ASYNC_LABEL;
        0x248_FFD0 RSI_RDI_RBX_30 async_label_word O_ASYNC_LABEL_WORD;
        0x248_FF40 RSI_RDI_RBX_30 async_wait O_ASYNC_WAIT;

        0x4DB_D700 R15_R14_R13 first_use O_FIRST_USE;
        0x4EC_C830 VIEW view O_VIEW;
        0x4FD_2B50 ENTRY table_view O_TABLE_VIEW;
        0x4FD_2C60 ENTRY table_unordered O_TABLE_UNORDERED;
        0x4FD_2BF0 ENTRY_CONSTANTS table_constants O_TABLE_CONSTANTS;
        0x4E3_1BB0 R14_RSI_RDI_RBX table_bytes O_TABLE_BYTES;
        0x5C5_FF00 R15_R14_RSI frames_laid_out O_FRAMES_LAID_OUT;
        0x247_AC20 RSI_RDI_RBX_20 arena O_ARENA;
        0x4E4_B670 WRITE_BACK written_back;
        0xCC_8170 R15_R14_R13 frames_shared_out O_FRAMES_SHARED_OUT;
        0x4E3_19C0 HEAP_ROOM heap_room O_HEAP_ROOM;
        0x49B0 R15_R14_RSI page O_PAGE;
        0x249_0DA0 ROOM room;
        0x249_2130 ROOM_ASYNC async_room;
        0xF_9F00 R15_R14_R12 material_room O_MATERIAL;
        0x6_DC20 R15_R14_RSI created O_CREATE;
        0x4E8_ABE0 UNLOCK unlocked O_UNLOCK;
        0x4FA_FDB0 RSI_40 released O_RELEASE;
        0x9B_1CC0 R15_R14_R13 vertices_dented O_VERTICES_DENTED;
        0xF8_33E0 R15_R14_R13 vertices_edited O_VERTICES_EDITED;
        0x336_1680 R15_R14_R13 vertices_mixed O_VERTICES_MIXED;
        0x532_F140 RSI_RDI_RBX_20 video_decoded;
        0x4FB_0580 GIVE_BACK view_given_back;
        0x248_2AE0 RSI_RDI_RBP_RBX_28 query_ends;
        0x30_2810 COUNTS counts;
        0x267_8250 FRAME_DONE frame_done;
        0x4FB_0A90 AWAIT queue_awaited;
        0x248_46D0 R15_R14_R13 frame_ends O_FRAME_END;
    };
    all.push(Hook { name: "take", rva: rva::TAKE, entry: R14_RSI_RDI_RBX, by: take as *const () as usize, original: Some(&O_TAKE) });
    all.push(Hook { name: "async_take", rva: rva::TAKE_ASYNC, entry: R14_RSI_RDI_RBX, by: async_take as *const () as usize, original: Some(&O_ASYNC_TAKE) });
    all.extend(rays::hooks());
    all
}

/// Where the functions are, how they begin, and whether they still run (behind their hook), from the lowest on.
#[cfg(test)]
pub(super) fn places() -> Vec<(usize, &'static [u8], bool)> {
    let mut all: Vec<_> = hooks().iter().map(|h| (h.rva, h.entry, h.original.is_some())).collect();
    all.sort_unstable();
    all
}

/// Puts everything in place. On an error the engine is not fit to run: it must not be started.
///
/// # Safety
/// The image at `base` is the build the table is for ([`crate::title::BUILD`]), mapped for good, and none of its code runs yet.
pub(super) unsafe fn install(base: usize, r: Arc<Renderer>, lists: Arc<Submission>, screen: Arc<Screen>, device: &'static Device) -> Result<(), String> {
    let table = hooks();
    if let Some(h) = table.iter().find(|h| {
        // SAFETY: mapped code of the image.
        let there = unsafe { std::slice::from_raw_parts((base + h.rva) as *const u8, h.entry.len()) };
        there != h.entry
    }) {
        return Err(format!("the engine's function for {} at {:#x} does not begin as it should (another change of it?)", h.name, h.rva));
    }
    let moved = |address, len| listening("a buffer's views", |s| s.r.views.moved(address, len));
    let buffers = Buffers::new(r.space.clone(), Box::new(|record| listening("constants' record", |s| s.view(record, 0))), Box::new(moved));
    let state = State { base, r, lists, screen, device, buffers, pool: Pool::default(), left: Left::new(base), given_back: GivenBack::new(base + rva::VIEW_POOL), stock: Stock::new(base), turns: Turns::new(base), contexts: RwLock::default(), frame_end: FrameEnd::new(), unsaid: Mutex::default(), sheets: Mutex::default(), panics: AtomicU64::new(0) };
    if STATE.set(state).is_err() {
        return Err("the PC renderer is installed already".into());
    }
    for h in &table {
        // SAFETY: the caller's; the entries were just compared, and are whole instructions without branches or operands relative to them.
        unsafe {
            match h.original {
                Some(o) => xiaohu_native_loader::detour(base + h.rva, h.entry, &[], h.by, o),
                None => xiaohu_native_loader::replace(base + h.rva, h.entry, h.by),
            }
        }
        .map_err(|e| format!("the engine's function for {} at {:#x}: {e}", h.name, h.rva))?;
    }
    // SAFETY: the caller's.
    unsafe {
        for (at, was) in place::HEAPS_TURN_CALLS {
            xiaohu_native_loader::call_site(base + at, &was, heaps_turn as *const () as usize).map_err(|e| format!("the turn of the frame heaps: {e}"))?;
        }
        xiaohu_native_loader::call_site(base + place::DESCRIBE_DRAW_CALLED, &place::DESCRIBE_DRAW_CALL, draw_described as *const () as usize)
            .map_err(|e| format!("the description of a draw: {e}"))?;
        rays::install(base)?;
        super::rings::install(base);
        through::install(base, fills as *const () as usize, locks as *const () as usize);
        super::noted::install(base);
        on256::install(base)?;
        super::asked::install(base);
    }
    tracing::info!("PC renderer: {} functions of the engine's are replaced or watched", table.len());
    Ok(())
}

#[cfg(test)]
mod report_apart_tests {
    use super::*;

    #[test]
    fn report_queue_coalesces_bits_and_wakes_once_per_batch() {
        let q = ReportQueue::new();
        assert!(!q.push(0));
        assert!(q.push(REPORT_LIMITS), "first bit wakes worker");
        assert!(!q.push(REPORT_FULL | REPORT_OTHERS), "subsequent bits coalesce without double wake");
        assert_eq!(q.take(), REPORT_LIMITS | REPORT_FULL | REPORT_OTHERS);
        assert_eq!(q.take(), 0);
        // After draining, a new push wakes again.
        assert!(q.push(REPORT_OTHERS));
        assert_eq!(q.take(), REPORT_OTHERS);
    }
}
