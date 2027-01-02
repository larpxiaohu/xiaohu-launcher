// NEAT by clemthohere - https://github.com/clemthohere/NEAT-Xbox-compatibility-layer
// Copyright (C) 2026 clemthohere. GPL-3.0-or-later, with the attribution term in NOTICE.md (GPLv3 section 7b). Keep this notice.
// (The ring between two threads and who holds it follow its `tape.rs`; changed here.)
//! A second thread makes the driver's calls of a long recording job (`XIAOHU_NATIVE_PC_SCRIBE=1`; off until it is measured).
//!
//! A frame is recorded when its longest job is, the lighting's, and about half of that job's time goes into the calls that fill the driver's list
//! (NOTICE#27 found 6.8 of 12.2 ms). None of the usual ones has an answer. So in a job that is known to be long ([`LONG`]) the recorder gets a stand-in for
//! its list: an object with the API's own table of functions ([`Desk`]), of which those that are called often only write the call down, in a ring. A thread
//! of ours, the scribe, makes the calls on the real list meanwhile, in the same order.
//!
//! Whoever records knows nothing of it: the stand-in is an `ID3D12GraphicsCommandList7` like any other. Every function that is not written down here
//! ([`forward`]) first has all that was written before it done, and then goes to the real list. The recorder does so itself before it ends the list
//! ([`Desk::done`]) and before it hands it to a library of others, so nothing outside a list's recording changes: not its place, not when it is closed.
//!
//! **Nobody waits for a thread that has no processor.** Who holds a desk's pen makes the calls, for a few at a time ([`Desk::some`]): the scribe, or the
//! recorder where it would otherwise stand, at the end of a list or with the ring full. If the scribe never gets to run, the recorder does all of it, as
//! without a scribe, and pays some nanoseconds a call.
//!
//! What a call names (states, buffers, textures) has to stay until the card is through with the list, with a scribe or without one. What the API reads
//! during the call alone is copied into the ring. The descriptors of targets are read during the call too: their maker has the desk done before it writes
//! over one ([`super::targets`]). While the card's time is taken, or the calls are looked at, no list has a scribe.
//!
//! `XIAOHU_NATIVE_PC_SCRIBE_LIGHT=1` (off until it is measured): the lighting's lists always find a scribe, for one of them is kept for that job. Without
//! `XIAOHU_NATIVE_PC_SCRIBE=1` beside it there is that one alone. A scribe is a thread more; where the processor is full already, that is the cheapest form: on a
//! Ryzen 7 5700X with ray tracing the lighting takes 18 ms, and in the lighter half of the city every frame waits for it.
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering::*, fence};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, WaitOnAddress, WakeByAddressSingle};
use windows::core::{BOOL, Interface};

use super::{clock, crash, listing};
use crate::engine::{light_parts, order};
use crate::engine::parts::SCRIBE;

type Api = ID3D12GraphicsCommandList7;
type Table = ID3D12GraphicsCommandList7_Vtbl;
type This = *mut c_void;

/// A job that usually takes so many microseconds gets a scribe.
const LONG: u32 = 2_000;
/// The words of a ring: some two thousand calls. (No more than that: it goes through the cache of the processor.)
const WORDS: usize = 1 << 15;
/// The longest entry; what is longer is not written down.
const LONGEST: usize = WORDS / 8;
/// The scribe hears of what was written after so many words, some thirty calls.
const TELLS: u64 = 192;
/// Who has the pen makes so many calls before somebody else may have it.
const AT_ONCE: usize = 64;
/// A scribe looks so often for more before it goes to sleep: some twenty microseconds.
const LOOKS: u32 = 500;

/// One scribe is kept for the lighting (`XIAOHU_NATIVE_PC_SCRIBE_LIGHT=1`), and whether there are others beside it.
fn keeps_one() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_SCRIBE_LIGHT"))
}
fn others_too() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !keeps_one() || xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_SCRIBE"))
}

/// Something in lines of the processor's cache of its own.
#[repr(align(128))]
struct Alone<T>(T);

/// What only the recorder touches: up to where it has written, up to where it has told, and up to where all was done when it last looked. (Places are
/// counted on and on; in the ring they are what is left over by [`WORDS`].)
struct Front {
    at: u64,
    told: u64,
    done: u64,
}

/// A stand-in for a list, with its ring. It is there for good and serves one list after another.
#[repr(C)]
pub(crate) struct Desk {
    /// What makes it an object of the API's: this stands first.
    table: &'static Table,
    /// The list it stands for.
    list: AtomicPtr<c_void>,
    words: Box<[UnsafeCell<u64>]>,
    front: Alone<UnsafeCell<Front>>,
    told: Alone<AtomicU64>,
    done: Alone<AtomicU64>,
    /// Somebody makes calls.
    pen: Alone<AtomicBool>,
    asleep: Alone<AtomicU32>,
}

// SAFETY: `front` and the words from `told` on are the recorder's, of which there is one at a time (`IDLE`); the words before `told` belong to whoever
// has the pen, until `done` has passed them.
unsafe impl Sync for Desk {}

static DESKS: OnceLock<Vec<&'static Desk>> = OnceLock::new();
static IDLE: Mutex<Vec<&'static Desk>> = Mutex::new(Vec::new());
/// The one the lighting's lists alone get, if there is such a one.
static KEPT: OnceLock<&'static Desk> = OnceLock::new();

/// Since the start: lists with a scribe, long jobs' lists that found no desk, calls by the scribes and by the recorders, functions that were not written
/// down, and microseconds the recorders stood with nothing to do.
struct Counts {
    lists: AtomicU64,
    none: AtomicU64,
    calls: [AtomicU64; 2],
    direct: AtomicU64,
    stood: AtomicU64,
}
static COUNTS: Counts =
    Counts { lists: AtomicU64::new(0), none: AtomicU64::new(0), calls: [const { AtomicU64::new(0) }; 2], direct: AtomicU64::new(0), stood: AtomicU64::new(0) };

fn idle() -> std::sync::MutexGuard<'static, Vec<&'static Desk>> {
    IDLE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many lists can have a scribe at the same time: a frame has three or four long jobs, and with few processors only the longest get one.
fn scribes(processors: usize) -> usize {
    match processors {
        0..=8 => 1,
        9..=12 => 2,
        _ => 4,
    }
}

/// The scribes are there from now on, if they are wanted.
pub(super) fn start() -> std::io::Result<()> {
    if SCRIBE.wanted() || keeps_one() {
        begin(if others_too() { scribes(xiaohu_native_core::processors::usable()) } else { 1 })?;
        if keeps_one()
            && let Some(&first) = DESKS.get().and_then(|desks| desks.first())
        {
            let _ = KEPT.set(first);
        }
        SCRIBE.is_there(match (keeps_one(), others_too()) {
            (true, false) => "a second thread makes the driver's calls of the lighting's recording job",
            (true, true) => "a second thread makes the driver's calls of its long recording jobs, and one is kept for the lighting's",
            _ => "a second thread makes the driver's calls of its long recording jobs",
        });
    }
    Ok(())
}

fn begin(count: usize) -> std::io::Result<()> {
    if DESKS.get().is_some() {
        return Ok(());
    }
    let desks: Vec<&'static Desk> = (0..count).map(|_| &*Box::leak(Box::new(Desk::new()))).collect();
    for (n, &desk) in desks.iter().enumerate() {
        std::thread::Builder::new().name(format!("pc-scribe-{n}")).spawn(move || {
            crate::system::cores::prefer_fast();
            // (A list is done no sooner than its calls are made: a scribe stands where the thread that records a long job does.)
            // SAFETY: this thread's own.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), order::above_the_rest()) };
            loop {
                desk.serves();
            }
        })?;
    }
    idle().extend(&desks);
    let _ = DESKS.set(desks);
    Ok(())
}

pub(super) fn line() -> String {
    let n = |v: &AtomicU64| v.load(Relaxed);
    if DESKS.get().is_none() {
        return "each written by whoever records it".into();
    }
    let c = &COUNTS;
    format!(
        "{} of long jobs with a scribe ({} found none free), {} calls by scribes and {} by who recorded them, {} not written down, {:.1} ms stood",
        n(&c.lists),
        n(&c.none),
        n(&c.calls[0]),
        n(&c.calls[1]),
        n(&c.direct),
        n(&c.stood) as f64 / 1000.0
    )
}

/// A desk for a list that begins, if the job this thread records is a long one and a scribe is free. It is this recorder's until [`Desk::done`].
pub(super) fn take(list: &Api) -> Option<&'static Desk> {
    if light_parts::by_driver() && !(clock::running().is_some() || crash::by_windows() || listing::on()) {
        return timed(list);
    }
    DESKS.get()?;
    let light = keeps_one() && order::lights();
    let asked = light || others_too() && order::takes() >= LONG;
    if !asked || !SCRIBE.works() || clock::running().is_some() || crash::by_windows() || listing::on() {
        return None;
    }
    some(list, light)
}

static TIMED: OnceLock<&'static Desk> = OnceLock::new();
static TIMED_TAKEN: AtomicBool = AtomicBool::new(false);

/// The one without a scribe, for [`light_parts`]: whoever records the lighting makes the driver's calls itself, but all of them in one place ([`Desk::until`]), where
/// they are timed. `None`: a list has it already.
fn timed(list: &Api) -> Option<&'static Desk> {
    let desk = *TIMED.get_or_init(|| &*Box::leak(Box::new(Desk::new())));
    (!TIMED_TAKEN.swap(true, Acquire)).then(|| {
        desk.list.store(list.as_raw(), Release);
        desk
    })
}

/// Which of the desks nobody has goes to a list of the lighting (`light`) or of another job: the one that is `kept` to the lighting alone, and any other to that
/// one too, should it be out.
fn which(idle: &[&'static Desk], kept: Option<&'static Desk>, light: bool) -> Option<usize> {
    let is_kept = |desk: &&'static Desk| kept.is_some_and(|kept| std::ptr::eq(kept, *desk));
    let another = || idle.iter().rposition(|desk| !is_kept(desk));
    if light { idle.iter().position(is_kept).or_else(another) } else { another() }
}

fn some(list: &Api, light: bool) -> Option<&'static Desk> {
    let free = {
        let mut idle = idle();
        which(&idle, KEPT.get().copied(), light).map(|n| idle.swap_remove(n))
    };
    let Some(desk) = free else {
        COUNTS.none.fetch_add(1, Relaxed);
        return None;
    };
    COUNTS.lists.fetch_add(1, Relaxed);
    // (Nothing is in the ring. Who gets a word out of it later has seen the word told, and so this too.)
    desk.list.store(list.as_raw(), Release);
    Some(desk)
}

/// Makes a call that was written down: where its words are, how many things lie behind them, and the list.
type Make = unsafe fn(*const u64, u32, This);

/// The table of the list `list`, which is a real one.
unsafe fn of<'a>(list: This) -> &'a Table {
    // SAFETY: the caller's: an object of the API's begins with where its table is.
    unsafe { &**list.cast::<*const Table>() }
}

/// The functions that were there from the first version on.
macro_rules! first {
    ($table:expr) => {
        $table.base__.base__.base__.base__.base__.base__.base__
    };
}

impl Desk {
    fn new() -> Desk {
        Desk {
            table: table(),
            list: AtomicPtr::new(std::ptr::null_mut()),
            words: (0..WORDS).map(|_| UnsafeCell::new(0)).collect(),
            front: Alone(UnsafeCell::new(Front { at: 0, told: 0, done: 0 })),
            told: Alone(AtomicU64::new(0)),
            done: Alone(AtomicU64::new(0)),
            pen: Alone(AtomicBool::new(false)),
            asleep: Alone(AtomicU32::new(0)),
        }
    }

    /// The stand-in, as the recorder's list.
    pub(crate) fn list(&'static self) -> Api {
        // SAFETY: it begins with a table of an object of this kind; it counts nobody who has it, for it stays for good.
        unsafe { Api::from_raw((&raw const *self).cast_mut().cast()) }
    }

    fn word(&self, at: u64) -> *mut u64 {
        self.words[at as usize % WORDS].get()
    }

    /// Writes a call down: `what`, and `behind` it some things more.
    ///
    /// # Safety
    /// On the thread that records. `make` is for a `T` with things of type `U` behind it.
    #[inline]
    unsafe fn write<T: Copy, U: Copy>(&self, make: Make, what: T, behind: &[U]) {
        const { assert!(align_of::<T>() <= 8 && align_of::<U>() <= 8) };
        let own = size_of::<T>().div_ceil(8);
        let words = 2 + own + size_of_val(behind).div_ceil(8);
        debug_assert!(words <= LONGEST);
        // SAFETY: by contract; the words from `told` on are the recorder's once all of the round before is done.
        unsafe {
            let front = &mut *self.front.0.get();
            // An entry lies in one piece: where the ring ends too soon a nought says that the next one is at its beginning.
            let left = WORDS as u64 - front.at % WORDS as u64;
            let from = if left < words as u64 { front.at + left } else { front.at };
            let end = from + words as u64;
            if end > front.done + WORDS as u64 {
                self.room(front, end - WORDS as u64);
            }
            if from != front.at {
                self.word(front.at).write(0);
            }
            let at = self.word(from);
            at.write(make as usize as u64);
            at.add(1).write(words as u64 | (behind.len() as u64) << 32);
            at.add(2).cast::<T>().write(what);
            std::ptr::copy_nonoverlapping(behind.as_ptr(), at.add(2 + own).cast::<U>(), behind.len());
            front.at = end;
            if end - front.told >= TELLS {
                self.tell(front);
            }
        }
    }

    /// The scribe may have everything that is written.
    fn tell(&self, front: &mut Front) {
        front.told = front.at;
        self.told.0.store(front.at, Release);
        // (Either this sees that he sleeps, or he sees that there is more before he does.)
        fence(SeqCst);
        if self.asleep.0.load(Relaxed) != 0 {
            // SAFETY: only an address.
            unsafe { WakeByAddressSingle(self.told.0.as_ptr().cast()) };
        }
    }

    /// The ring is full: until everything before `until` is done.
    #[cold]
    fn room(&self, front: &mut Front, until: u64) {
        front.done = self.done.0.load(Acquire);
        if front.done < until {
            // (What is not told cannot be done.)
            self.tell(front);
            self.until(until);
            front.done = self.done.0.load(Acquire);
        }
    }

    /// Until everything before `until` is done, which has been told: the recorder makes the calls itself whenever nobody else does.
    fn until(&self, until: u64) {
        let driver = light_parts::driver_begins();
        let (mut turns, mut since) = (0u32, None);
        while self.done.0.load(Acquire) < until {
            if self.some(1) {
                turns = 0;
                continue;
            }
            // Somebody is at it, for a few calls.
            since.get_or_insert_with(Instant::now);
            turns += 1;
            if turns < 1_000 { std::hint::spin_loop() } else { std::thread::yield_now() }
        }
        if let Some(since) = since {
            COUNTS.stood.fetch_add(since.elapsed().as_micros() as u64, Relaxed);
        }
        light_parts::driver_is_over(driver);
    }

    /// Everything that was written is in the list when this is over.
    fn settle(&self) {
        // SAFETY: on the thread that records, as everything that is called through the stand-in and `done`.
        let front = unsafe { &mut *self.front.0.get() };
        if front.done != front.at {
            if front.told != front.at {
                self.tell(front);
            }
            self.until(front.at);
            front.done = front.at;
        }
    }

    /// The recorder goes on with the list itself: all is in it, and the desk is free for another. (Nobody uses the stand-in after this.)
    pub(super) fn done(&'static self) {
        self.settle();
        if TIMED.get().is_some_and(|timed| std::ptr::eq(*timed, self)) {
            TIMED_TAKEN.store(false, Release);
        } else {
            idle().push(self);
        }
    }

    /// For what reads something the recorder is about to change ([`super::targets`]).
    pub(super) fn has_done_all(&self) {
        self.settle();
    }

    /// Takes the pen and makes some of the calls that were told. `false`: somebody else has it. `who`: for the count.
    fn some(&self, who: usize) -> bool {
        if self.pen.0.load(Relaxed) || self.pen.0.swap(true, Acquire) {
            return false;
        }
        let (mut at, told, mut calls) = (self.done.0.load(Relaxed), self.told.0.load(Acquire), 0);
        let list = self.list.load(Acquire);
        while at != told && calls < AT_ONCE {
            // SAFETY: an entry that was told: nobody writes there until it is done. It is one that `write` wrote.
            unsafe {
                let entry = self.word(at);
                match entry.read() {
                    0 => at = (at / WORDS as u64 + 1) * WORDS as u64,
                    make => {
                        let sizes = entry.add(1).read();
                        std::mem::transmute::<usize, Make>(make as usize)(entry.add(2), (sizes >> 32) as u32, list);
                        at += sizes & u64::from(u32::MAX);
                        calls += 1;
                    }
                }
            }
        }
        self.done.0.store(at, Release);
        self.pen.0.store(false, Release);
        COUNTS.calls[who].fetch_add(calls as u64, Relaxed);
        true
    }

    /// The scribe: makes what calls there are, or waits until there are some.
    fn serves(&self) {
        for _ in 0..LOOKS {
            if self.told.0.load(Acquire) != self.done.0.load(Acquire) && self.some(0) {
                return;
            }
            std::hint::spin_loop();
        }
        self.asleep.0.store(1, Relaxed);
        fence(SeqCst);
        let told = self.told.0.load(Acquire);
        // (Or the recorder is at the last of them itself.)
        if told == self.done.0.load(Acquire) || self.pen.0.load(Relaxed) {
            // SAFETY: the word, and what it was, for as long as the call takes. It comes back at once if that is not there any more.
            let _ = unsafe { WaitOnAddress(self.told.0.as_ptr().cast(), (&raw const told).cast(), 8, Some(100)) };
        }
        self.asleep.0.store(0, Relaxed);
    }
}

// ---------------------------------------------------------------------------
// The functions that are written down.
// ---------------------------------------------------------------------------

/// The desk a function of the stand-in was called on.
unsafe fn desk<'a>(this: This) -> &'a Desk {
    // SAFETY: the caller's.
    unsafe { &*this.cast::<Desk>() }
}

/// Functions whose arguments are all there is to them: the one of the stand-in, and the one that makes the call.
macro_rules! plain {
    ($($name:ident $make:ident = $($way:ident).+ ($($arg:ident: $t:ty),*);)*) => {
        $(
            unsafe extern "system" fn $name(this: This, $($arg: $t),*) {
                // SAFETY: the recorder's thread, by its own list.
                unsafe { desk(this).write($make, ($($arg,)*), &[0u8; 0]) }
            }
            unsafe fn $make(at: *const u64, _: u32, list: This) {
                // SAFETY: what the function above wrote; what the API wants is the caller's.
                unsafe {
                    let ($($arg,)*) = at.cast::<($($t,)*)>().read();
                    (of(list).$($way).+)(list, $($arg),*)
                }
            }
        )*
    };
}

plain! {
    set_state make_state = base__.base__.base__.base__.base__.base__.base__.SetPipelineState(state: *mut c_void);
    set_graphics_signature make_graphics_signature = base__.base__.base__.base__.base__.base__.base__.SetGraphicsRootSignature(to: *mut c_void);
    set_compute_signature make_compute_signature = base__.base__.base__.base__.base__.base__.base__.SetComputeRootSignature(to: *mut c_void);
    set_graphics_table make_graphics_table = base__.base__.base__.base__.base__.base__.base__.SetGraphicsRootDescriptorTable(param: u32, to: D3D12_GPU_DESCRIPTOR_HANDLE);
    set_compute_table make_compute_table = base__.base__.base__.base__.base__.base__.base__.SetComputeRootDescriptorTable(param: u32, to: D3D12_GPU_DESCRIPTOR_HANDLE);
    set_graphics_word make_graphics_word = base__.base__.base__.base__.base__.base__.base__.SetGraphicsRoot32BitConstant(param: u32, word: u32, at: u32);
    set_compute_word make_compute_word = base__.base__.base__.base__.base__.base__.base__.SetComputeRoot32BitConstant(param: u32, word: u32, at: u32);
    set_graphics_constants make_graphics_constants = base__.base__.base__.base__.base__.base__.base__.SetGraphicsRootConstantBufferView(param: u32, to: u64);
    set_compute_constants make_compute_constants = base__.base__.base__.base__.base__.base__.base__.SetComputeRootConstantBufferView(param: u32, to: u64);
    set_graphics_read make_graphics_read = base__.base__.base__.base__.base__.base__.base__.SetGraphicsRootShaderResourceView(param: u32, to: u64);
    set_compute_read make_compute_read = base__.base__.base__.base__.base__.base__.base__.SetComputeRootShaderResourceView(param: u32, to: u64);
    set_graphics_written make_graphics_written = base__.base__.base__.base__.base__.base__.base__.SetGraphicsRootUnorderedAccessView(param: u32, to: u64);
    set_compute_written make_compute_written = base__.base__.base__.base__.base__.base__.base__.SetComputeRootUnorderedAccessView(param: u32, to: u64);
    set_topology make_topology = base__.base__.base__.base__.base__.base__.base__.IASetPrimitiveTopology(to: D3D_PRIMITIVE_TOPOLOGY);
    set_stencil make_stencil = base__.base__.base__.base__.base__.base__.base__.OMSetStencilRef(to: u32);
    set_depth_bounds make_depth_bounds = base__.base__.base__.base__.base__.base__.OMSetDepthBounds(from: f32, to: f32);
    draw make_draw = base__.base__.base__.base__.base__.base__.base__.DrawInstanced(count: u32, instances: u32, first: u32, first_instance: u32);
    draw_indexed make_draw_indexed = base__.base__.base__.base__.base__.base__.base__.DrawIndexedInstanced(count: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    draw_mesh make_draw_mesh = base__.DispatchMesh(x: u32, y: u32, z: u32);
    dispatch make_dispatch = base__.base__.base__.base__.base__.base__.base__.Dispatch(x: u32, y: u32, z: u32);
    indirect make_indirect = base__.base__.base__.base__.base__.base__.base__.ExecuteIndirect(what: *mut c_void, most: u32, from: *mut c_void, at: u64, count: *mut c_void, count_at: u64);
    copy_buffer make_copy_buffer = base__.base__.base__.base__.base__.base__.base__.CopyBufferRegion(to: *mut c_void, to_at: u64, from: *mut c_void, from_at: u64, bytes: u64);
    copy_whole make_copy_whole = base__.base__.base__.base__.base__.base__.base__.CopyResource(to: *mut c_void, from: *mut c_void);
    begin_query make_begin_query = base__.base__.base__.base__.base__.base__.base__.BeginQuery(heap: *mut c_void, kind: D3D12_QUERY_TYPE, n: u32);
    end_query make_end_query = base__.base__.base__.base__.base__.base__.base__.EndQuery(heap: *mut c_void, kind: D3D12_QUERY_TYPE, n: u32);
    copy_structure make_copy_structure = base__.base__.base__.CopyRaytracingAccelerationStructure(to: u64, from: u64, how: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE);
}

/// Two numbers of a mark, and how each is written.
type Marks = ([D3D12_WRITEBUFFERIMMEDIATE_PARAMETER; 2], [D3D12_WRITEBUFFERIMMEDIATE_MODE; 2]);

/// Marks for a card that is lost ([`super::crash`]): numbers the card writes when it is so far, two at a time.
unsafe extern "system" fn write_now(this: This, count: u32, what: *const D3D12_WRITEBUFFERIMMEDIATE_PARAMETER, how: *const D3D12_WRITEBUFFERIMMEDIATE_MODE) {
    // SAFETY: the recorder's thread, by its own list; the API's caller has both arrays there, the second one if it wants to.
    unsafe {
        let how = things(how, count);
        for (n, some) in things(what, count).chunks(2).enumerate() {
            let one = |i: usize| (some.get(i).copied().unwrap_or_default(), how.get(2 * n + i).copied().unwrap_or(D3D12_WRITEBUFFERIMMEDIATE_MODE_DEFAULT));
            let (a, b) = (one(0), one(1));
            desk(this).write::<Marks, u32>(make_write_now, ([a.0, b.0], [a.1, b.1]), &[0; 2][..some.len()]);
        }
    }
}
unsafe fn make_write_now(at: *const u64, count: u32, list: This) {
    // SAFETY: what the function above wrote: as many as there are things behind it.
    unsafe {
        let (what, how) = at.cast::<Marks>().read();
        (of(list).base__.base__.base__.base__.base__.WriteBufferImmediate)(list, count, what.as_ptr(), how.as_ptr())
    }
}

/// `count` things at `at`; none where there is nothing.
unsafe fn things<'a, T>(at: *const T, count: u32) -> &'a [T] {
    if at.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the caller's.
    unsafe { std::slice::from_raw_parts(at, count as usize) }
}

/// Where the things behind a `T` lie.
unsafe fn behind<T, U>(at: *const u64) -> *const U {
    // SAFETY: inside the entry.
    unsafe { at.add(size_of::<T>().div_ceil(8)).cast() }
}

/// Functions that read an array of `count` things during the call, and take some numbers before and behind it.
macro_rules! arrays {
    ($($name:ident $make:ident = $way:ident ($($arg:ident: $t:ty),*; $count:ident, $array:ident: $u:ty; $($more:ident: $m:ty),*);)*) => {
        $(
            unsafe extern "system" fn $name(this: This, $($arg: $t,)* $count: u32, $array: *const $u, $($more: $m),*) {
                // SAFETY: the recorder's thread, by its own list; the API's caller has the array there.
                unsafe { desk(this).write($make, ($($arg,)* $($more,)*), things($array, $count)) }
            }
            #[allow(clippy::unused_unit)]
            unsafe fn $make(at: *const u64, $count: u32, list: This) {
                // SAFETY: what the function above wrote.
                unsafe {
                    let ($($arg,)* $($more,)*) = at.cast::<($($t,)* $($m,)*)>().read();
                    (first!(of(list)).$way)(list, $($arg,)* $count, behind::<($($t,)* $($m,)*), $u>(at), $($more),*)
                }
            }
        )*
    };
}

arrays! {
    set_viewports make_viewports = RSSetViewports(; count, all: D3D12_VIEWPORT;);
    set_scissors make_scissors = RSSetScissorRects(; count, all: RECT;);
    set_vertices make_vertices = IASetVertexBuffers(slot: u32; count, all: D3D12_VERTEX_BUFFER_VIEW;);
}

/// Words of a parameter: the API takes them as bytes of any kind.
macro_rules! words {
    ($($name:ident $make:ident = $way:ident;)*) => {
        $(
            unsafe extern "system" fn $name(this: This, param: u32, count: u32, all: *const c_void, at: u32) {
                // SAFETY: as in `arrays`; words of four bytes.
                unsafe { desk(this).write($make, (param, at), things(all.cast::<u32>(), count)) }
            }
            unsafe fn $make(at: *const u64, count: u32, list: This) {
                // SAFETY: what the function above wrote.
                unsafe {
                    let (param, first) = at.cast::<(u32, u32)>().read();
                    (first!(of(list)).$way)(list, param, count, behind::<(u32, u32), c_void>(at), first)
                }
            }
        )*
    };
}

words! {
    set_graphics_words make_graphics_words = SetGraphicsRoot32BitConstants;
    set_compute_words make_compute_words = SetComputeRoot32BitConstants;
}

/// Functions that read one thing during the call, or are given none.
macro_rules! one {
    ($($name:ident $make:ident = $way:ident ($t:ty, $given:ty);)*) => {
        $(
            unsafe extern "system" fn $name(this: This, one: *const $given) {
                // SAFETY: as in `arrays`.
                unsafe { desk(this).write($make, (), things(one.cast::<$t>(), 1)) }
            }
            unsafe fn $make(at: *const u64, count: u32, list: This) {
                // SAFETY: what the function above wrote.
                unsafe { (first!(of(list)).$way)(list, if count == 0 { std::ptr::null() } else { at.cast() }) }
            }
        )*
    };
}

one! {
    set_blend make_blend = OMSetBlendFactor([f32; 4], f32);
    set_index make_index = IASetIndexBuffer(D3D12_INDEX_BUFFER_VIEW, D3D12_INDEX_BUFFER_VIEW);
}

type Slot = D3D12_CPU_DESCRIPTOR_HANDLE;

unsafe extern "system" fn set_targets(this: This, count: u32, colours: *const Slot, one_row: BOOL, depth: *const Slot) {
    // SAFETY: as in `arrays`. (With `one_row` there is one slot, and the others follow it.)
    unsafe {
        let depth = depth.as_ref().copied();
        let there = if one_row.as_bool() { count.min(1) } else { count };
        desk(this).write(make_targets, (count, one_row, depth.is_some(), depth.unwrap_or_default()), things(colours, there));
    }
}

unsafe fn make_targets(at: *const u64, there: u32, list: This) {
    type What = (u32, BOOL, bool, Slot);
    // SAFETY: what the function above wrote.
    unsafe {
        let (count, one_row, has, depth) = at.cast::<What>().read();
        let colours = if there == 0 { std::ptr::null() } else { behind::<What, Slot>(at) };
        (first!(of(list)).OMSetRenderTargets)(list, count, colours, one_row, if has { &depth } else { std::ptr::null() })
    }
}

type Place = D3D12_TEXTURE_COPY_LOCATION;

/// (A place names its texture by address, without counting it.)
unsafe extern "system" fn copy_texture(this: This, to: *const Place, x: u32, y: u32, z: u32, from: *const Place, part: *const D3D12_BOX) {
    // SAFETY: as in `arrays`; both places are read as bytes.
    unsafe {
        let bytes = |at: *const Place| at.cast::<[u64; size_of::<Place>() / 8]>().read_unaligned();
        desk(this).write(make_copy_texture, (bytes(to), bytes(from), [x, y, z]), things(part, 1));
    }
}

unsafe fn make_copy_texture(at: *const u64, count: u32, list: This) {
    type Bytes = [u64; size_of::<Place>() / 8];
    type What = (Bytes, Bytes, [u32; 3]);
    // SAFETY: what the function above wrote.
    unsafe {
        let (to, from, [x, y, z]) = at.cast::<What>().read();
        let part = if count == 0 { std::ptr::null() } else { behind::<What, D3D12_BOX>(at) };
        (first!(of(list)).CopyTextureRegion)(list, (&raw const to).cast(), x, y, z, (&raw const from).cast(), part)
    }
}

/// The most groups of barriers in one call that are written down: one of each kind.
const GROUPS: usize = 3;

/// The size of a barrier of a kind.
fn barrier_bytes(kind: D3D12_BARRIER_TYPE) -> Option<usize> {
    match kind {
        D3D12_BARRIER_TYPE_GLOBAL => Some(size_of::<D3D12_GLOBAL_BARRIER>()),
        D3D12_BARRIER_TYPE_TEXTURE => Some(size_of::<D3D12_TEXTURE_BARRIER>()),
        D3D12_BARRIER_TYPE_BUFFER => Some(size_of::<D3D12_BUFFER_BARRIER>()),
        _ => None,
    }
}

const _: () = assert!(
    size_of::<D3D12_GLOBAL_BARRIER>().is_multiple_of(4) && size_of::<D3D12_TEXTURE_BARRIER>().is_multiple_of(8) && size_of::<D3D12_BUFFER_BARRIER>().is_multiple_of(8)
);

/// The bytes of some of a call's things, which come behind each other in an entry, each beginning at a whole word.
struct Gathered {
    words: [u64; Gathered::MOST],
    used: usize,
}

impl Gathered {
    /// (One barrier of memory and fifteen of textures.)
    const MOST: usize = 128;

    /// `false`: there is no room.
    unsafe fn add(&mut self, at: *const c_void, bytes: usize) -> bool {
        // (A group of none may say nothing of where they are.)
        if bytes == 0 {
            return true;
        }
        let words = bytes.div_ceil(8);
        if self.used + words > Gathered::MOST {
            return false;
        }
        // SAFETY: the caller's; room in the array.
        unsafe { std::ptr::copy_nonoverlapping(at.cast::<u8>(), self.words.as_mut_ptr().add(self.used).cast::<u8>(), bytes) };
        self.used += words;
        true
    }
}

unsafe extern "system" fn barrier(this: This, count: u32, groups: *const D3D12_BARRIER_GROUP) {
    // SAFETY: as in `arrays`; each group has an array of its kind.
    unsafe {
        let given = things(groups, count);
        let mut kinds = [(D3D12_BARRIER_TYPE_GLOBAL, 0u32); GROUPS];
        let mut all = Gathered { words: [0; Gathered::MOST], used: 0 };
        let fits = given.len() <= GROUPS
            && given.iter().zip(&mut kinds).all(|(group, kind)| {
                *kind = (group.Type, group.NumBarriers);
                // (Whatever the kind, it is where the barriers are.)
                barrier_bytes(group.Type).is_some_and(|bytes| all.add(group.Anonymous.pGlobalBarriers.cast(), bytes * group.NumBarriers as usize))
            });
        if fits {
            desk(this).write(make_barrier, (count, kinds), &all.words[..all.used]);
        } else {
            let list = settled(this);
            (of(list).Barrier)(list, count, groups);
        }
    }
}

unsafe fn make_barrier(at: *const u64, _: u32, list: This) {
    type What = (u32, [(D3D12_BARRIER_TYPE, u32); GROUPS]);
    // SAFETY: what the function above wrote; the arrays lie in the entry for the call.
    unsafe {
        let (count, kinds) = at.cast::<What>().read();
        let mut next = behind::<What, u64>(at);
        let groups = kinds.map(|(kind, n)| {
            let at = if n == 0 { std::ptr::null() } else { next.cast() };
            let here = D3D12_BARRIER_GROUP { Type: kind, NumBarriers: n, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: at } };
            next = next.add((barrier_bytes(kind).unwrap_or(0) * n as usize).div_ceil(8));
            here
        });
        (of(list).Barrier)(list, count, groups.as_ptr())
    }
}

type Build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC;
type Geometry = D3D12_RAYTRACING_GEOMETRY_DESC;
type Asks = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC;

/// (One of instances names them by an address of the card's. One of geometries has an array of them, which is copied; an array of pointers to them is not
/// written down.)
unsafe extern "system" fn build(this: This, what: *const Build, asks: u32, asked: *const Asks) {
    // SAFETY: as in `arrays`.
    unsafe {
        let inputs = &(*what).Inputs;
        let (of_geometries, in_a_row) = (inputs.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL, inputs.DescsLayout == D3D12_ELEMENTS_LAYOUT_ARRAY);
        let geometries: &[Geometry] = if of_geometries && in_a_row { things(inputs.Anonymous.pGeometryDescs, inputs.NumDescs) } else { &[] };
        let bytes = size_of_val(geometries);
        if asks != 0 || of_geometries && !in_a_row || bytes / 8 + 32 > LONGEST {
            let list = settled(this);
            return (of(list).base__.base__.base__.BuildRaytracingAccelerationStructure)(list, what, asks, asked);
        }
        let words = std::slice::from_raw_parts(geometries.as_ptr().cast::<u64>(), bytes / 8);
        desk(this).write(make_build, what.cast::<[u64; size_of::<Build>() / 8]>().read_unaligned(), words);
    }
}

const _: () = assert!(size_of::<Build>().is_multiple_of(8) && size_of::<Geometry>().is_multiple_of(8) && align_of::<Geometry>() == 8);

unsafe fn make_build(at: *const u64, words: u32, list: This) {
    type What = [u64; size_of::<Build>() / 8];
    // SAFETY: what the function above wrote; the geometries lie in the entry for the call.
    unsafe {
        let mut bytes = at.cast::<What>().read();
        let what = (&raw mut bytes).cast::<Build>();
        if words != 0 {
            (*what).Inputs.Anonymous.pGeometryDescs = behind::<What, Geometry>(at);
        }
        (of(list).base__.base__.base__.BuildRaytracingAccelerationStructure)(list, what, 0, std::ptr::null())
    }
}

// ---------------------------------------------------------------------------
// The table.
// ---------------------------------------------------------------------------

/// How many functions such an object has.
const FUNCTIONS: usize = size_of::<Table>() / 8;

/// All that was written is done: the real list.
unsafe extern "system" fn settled(this: This) -> This {
    // SAFETY: the caller's.
    let desk = unsafe { desk(this) };
    desk.settle();
    COUNTS.direct.fetch_add(1, Relaxed);
    desk.list.load(Relaxed)
}

/// A function of the table that is not written down, whatever its arguments: with the real list in the place of the stand-in it goes to that one's.
#[unsafe(naked)]
unsafe extern "system" fn forward<const AT: usize>() {
    std::arch::naked_asm!(
        "sub rsp, 0x88",
        "mov [rsp + 0x28], rdx",
        "mov [rsp + 0x30], r8",
        "mov [rsp + 0x38], r9",
        "movups [rsp + 0x40], xmm0",
        "movups [rsp + 0x50], xmm1",
        "movups [rsp + 0x60], xmm2",
        "movups [rsp + 0x70], xmm3",
        "call {settled}",
        "mov rcx, rax",
        "mov rdx, [rsp + 0x28]",
        "mov r8, [rsp + 0x30]",
        "mov r9, [rsp + 0x38]",
        "movups xmm0, [rsp + 0x40]",
        "movups xmm1, [rsp + 0x50]",
        "movups xmm2, [rsp + 0x60]",
        "movups xmm3, [rsp + 0x70]",
        "add rsp, 0x88",
        "mov rax, [rcx]",
        "jmp qword ptr [rax + {at} * 8]",
        settled = sym settled,
        at = const AT,
    )
}

/// It is there for good: nobody has to count who has it.
unsafe extern "system" fn counted(_: This) -> u32 {
    1
}

macro_rules! forwards {
    ($($n:literal)*) => { [$(forward::<$n> as *const () as usize),*] };
}

fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        #[rustfmt::skip]
        let all: [usize; FUNCTIONS] = forwards!(
            0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39
            40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63 64 65 66 67 68 69 70 71 72 73 74 75 76 77 78 79 80
        );
        // SAFETY: a table is nothing but addresses of functions, and each of these takes whatever its place is called with.
        let mut t = unsafe { std::mem::transmute::<[usize; FUNCTIONS], Table>(all) };
        t.Barrier = barrier;
        t.base__.DispatchMesh = draw_mesh;
        t.base__.base__.base__.BuildRaytracingAccelerationStructure = build;
        t.base__.base__.base__.CopyRaytracingAccelerationStructure = copy_structure;
        t.base__.base__.base__.base__.base__.WriteBufferImmediate = write_now;
        t.base__.base__.base__.base__.base__.base__.OMSetDepthBounds = set_depth_bounds;
        let first = &mut first!(t);
        let unknown = &mut first.base__.base__.base__.base__;
        (unknown.AddRef, unknown.Release) = (counted, counted);
        first.SetPipelineState = set_state;
        first.SetGraphicsRootSignature = set_graphics_signature;
        first.SetComputeRootSignature = set_compute_signature;
        first.SetGraphicsRootDescriptorTable = set_graphics_table;
        first.SetComputeRootDescriptorTable = set_compute_table;
        first.SetGraphicsRoot32BitConstant = set_graphics_word;
        first.SetComputeRoot32BitConstant = set_compute_word;
        first.SetGraphicsRoot32BitConstants = set_graphics_words;
        first.SetComputeRoot32BitConstants = set_compute_words;
        first.SetGraphicsRootConstantBufferView = set_graphics_constants;
        first.SetComputeRootConstantBufferView = set_compute_constants;
        first.SetGraphicsRootShaderResourceView = set_graphics_read;
        first.SetComputeRootShaderResourceView = set_compute_read;
        first.SetGraphicsRootUnorderedAccessView = set_graphics_written;
        first.SetComputeRootUnorderedAccessView = set_compute_written;
        first.IASetPrimitiveTopology = set_topology;
        first.IASetIndexBuffer = set_index;
        first.IASetVertexBuffers = set_vertices;
        first.RSSetViewports = set_viewports;
        first.RSSetScissorRects = set_scissors;
        first.OMSetBlendFactor = set_blend;
        first.OMSetStencilRef = set_stencil;
        first.OMSetRenderTargets = set_targets;
        first.DrawInstanced = draw;
        first.DrawIndexedInstanced = draw_indexed;
        first.Dispatch = dispatch;
        first.ExecuteIndirect = indirect;
        first.CopyBufferRegion = copy_buffer;
        first.CopyTextureRegion = copy_texture;
        first.CopyResource = copy_whole;
        first.BeginQuery = begin_query;
        first.EndQuery = end_query;
        t
    })
}

#[cfg(test)]
#[path = "scribe_tests.rs"]
pub(super) mod tests;
