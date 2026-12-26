//! `XIAOHU_FILL_WAITS=1`: independent compute work of one list side by side.
//!
//! The title records its compute work as one line: a pass, a barrier, the next
//! pass. At each barrier the card runs dry, though further down the same list
//! often stands work that has nothing to do with the passes ahead of it. With the
//! switch a run of dispatches and barriers is held back while it is recorded, and
//! goes to the card in another order: a dispatch joins an earlier one it shares
//! nothing with, and the barriers between go along ([`plan`]). The same dispatches
//! run with the same arguments; no result changes.
//!
//! # What may move
//!
//! A dispatch moves only if all it touches is known: its program takes every
//! descriptor from a fixed place of its tables ([`xiaohu_shader::places`]) and each
//! of them is there. The sets are read anew at every recording, so there is no
//! list of moves that could be out of date: whatever is in the way today, stays.
//! Programs that pick views from the heap stay where they are, and nothing passes
//! them.
//!
//! # How a run is held
//!
//! The first word of a host list points at its table of methods. For a run it
//! points at a table of ours ([`Block`]): the calls that set compute state,
//! dispatch or order are noted ([`Held`]), and every other call, whoever makes it,
//! first sends all that is held and then runs as always. So nothing can be
//! recorded past a held run, and a list with none held costs nothing. A dispatch
//! nobody announced ([`announce`]: one of the layer's own passes) ends the run
//! as well.
//!
//! Between two waves of a run with moves stands a full barrier, whatever the
//! title's said there, so a pair that is now apart by another barrier than its own
//! is in order all the same. A run in which nothing moves is recorded call by
//! call as it came.
//!
//! `XIAOHU_FILL_WAITS=check` has every plan proved a second way before it is used
//! ([`plan::wrong`]); one that fails is dropped and said in the log.
//! `fill_waits=1` or `0` in `XIAOHU_AT` turns it on and off while the game runs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock, mpsc};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_GROUP, D3D12_BARRIER_TYPE_BUFFER, D3D12_BARRIER_TYPE_GLOBAL, D3D12_BARRIER_TYPE_TEXTURE,
    D3D12_GPU_DESCRIPTOR_HANDLE, ID3D12CommandList_Vtbl, ID3D12GraphicsCommandList_Vtbl, ID3D12GraphicsCommandList7_Vtbl,
};
use windows::core::Interface;

use crate::barriers::{Buffer, FULL, Global, Texture};
use crate::host::HostList;

mod costs;
pub(crate) mod plan;
pub(crate) use plan::{Place, Touch};

type This = *mut c_void;

// ------------------------------------------------------------- the switch

const OFF: u8 = 0;
const ON: u8 = 1;
const CHECK: u8 = 2;

/// The switch as it was set; `None`: not asked for, and the word of `XIAOHU_AT`
/// does nothing.
fn set() -> Option<u8> {
    static SET: OnceLock<Option<u8>> = OnceLock::new();
    *SET.get_or_init(|| {
        let raw = ["XIAOHU_FILL_WAITS", "VICTORY_FILL_WAITS"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()));
        let mode = asked(raw.as_deref());
        if let Some(mode) = mode {
            tracing::info!(
                check = mode == CHECK,
                "independent compute work of a list side by side (XIAOHU_FILL_WAITS): on"
            );
        }
        mode
    })
}

fn asked(raw: Option<&str>) -> Option<u8> {
    let raw = raw?;
    if raw.trim().eq_ignore_ascii_case("check") {
        return Some(CHECK);
    }
    xiaohu_core::switch::asked_in("XIAOHU_FILL_WAITS", Some(raw.as_ref())).filter(|on| *on).map(|_| ON)
}

/// 0: as set; 1: off; 2: on.
static ASKED: AtomicU8 = AtomicU8::new(0);

/// `fill_waits=1|0` of `XIAOHU_AT`; with the switch alone.
pub(crate) fn ask(value: &str) -> bool {
    let on = match value {
        "1" => 2,
        "0" => 1,
        _ => return false,
    };
    ASKED.store(on, Relaxed);
    set().is_some()
}

#[inline]
fn mode() -> u8 {
    match set() {
        Some(mode) if ASKED.load(Relaxed) != 1 => mode,
        _ => OFF,
    }
}

// ----------------------------------------------- what programs can touch

/// The table places of each program seen ([`xiaohu_shader::places`]); `None`: it
/// may touch more than can be said.
type Places = Option<Arc<[(u8, u32)]>>;
static PLACES: LazyLock<RwLock<HashMap<u64, Places>>> = LazyLock::new(Default::default);

/// The places of `program`, if they have been read; `container` gives its code
/// for a thread behind the game, once. Until then it may touch anything.
pub(crate) fn places(program: u64, container: impl FnOnce() -> Vec<u8>) -> Places {
    thread_local! {
        static KNOWN: RefCell<HashMap<u64, Places>> = RefCell::default();
    }
    if let Some(known) = KNOWN.with_borrow(|k| k.get(&program).cloned()) {
        return known;
    }
    if let Some(found) = PLACES.read().unwrap_or_else(|e| e.into_inner()).get(&program).cloned() {
        KNOWN.with_borrow_mut(|k| k.insert(program, found.clone()));
        return found;
    }
    static SENT: Mutex<Option<std::collections::HashSet<u64>>> = Mutex::new(None);
    if SENT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(program) {
        static WORK: LazyLock<Option<mpsc::Sender<(u64, Vec<u8>)>>> = LazyLock::new(|| {
            let (send, take) = mpsc::channel::<(u64, Vec<u8>)>();
            std::thread::Builder::new()
                .name("compute places".to_owned())
                .spawn(move || {
                    for (program, container) in take {
                        let found = std::panic::catch_unwind(|| read_places(&container)).unwrap_or(None);
                        PLACES.write().unwrap_or_else(|e| e.into_inner()).insert(program, found);
                    }
                })
                .ok()
                .map(|_| send)
        });
        if let Some(work) = &*WORK {
            let _ = work.send((program, container()));
        }
    }
    None
}

fn read_places(container: &[u8]) -> Places {
    let c = xiaohu_shader::Container::parse(container).ok()?;
    let part = c.part(xiaohu_shader::FourCC::DXIL)?;
    let programs = xiaohu_shader::native_programs(part.data).ok()?;
    let [program] = programs.as_slice() else { return None };
    xiaohu_shader::places::table_places(program).map(Into::into)
}

/// Microseconds alone, and of the whole card.
fn cost(program: u64) -> (f32, f32) {
    match costs::COSTS.binary_search_by_key(&program, |c| c.0) {
        Ok(i) => (f32::from(costs::COSTS[i].1) / 10.0, f32::from(costs::COSTS[i].2) / 10.0),
        Err(_) => (0.8, 0.2),
    }
}

// ---------------------------------------------------------- what is held

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Table,
    Constant,
    Cbv,
    Srv,
    Uav,
}

/// One value of a compute root argument.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Cell {
    param: u16,
    /// Of a constant: its dword.
    dword: u16,
    kind: Kind,
    value: u64,
}

/// The compute state of a list as the calls so far set it. An object of 0 is
/// not known.
#[derive(Clone, Default, PartialEq, Debug)]
struct State {
    pso: usize,
    root: usize,
    cells: Vec<Cell>,
}

impl State {
    /// `hint`: where the last one stood; the next is mostly behind it.
    fn put(&mut self, hint: &mut usize, cell: Cell) {
        let same = |c: &Cell| c.param == cell.param && c.dword == cell.dword;
        *hint += 1;
        let at = if self.cells.get(*hint).is_some_and(same) { Some(*hint) } else { self.cells.iter().position(same) };
        match at {
            Some(i) => {
                self.cells[i] = cell;
                *hint = i;
            }
            None => {
                *hint = self.cells.len();
                self.cells.push(cell);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Work {
    Dispatch([u32; 3]),
    Indirect { signature: usize, most: u32, arguments: usize, at: u64, count: usize, count_at: u64 },
}

struct Run {
    state: std::ops::Range<usize>,
    pso: usize,
    root: usize,
    work: Work,
}

/// One `Barrier` call; each texture entry with the name it goes by.
#[derive(Default)]
struct Call {
    globals: Vec<Global>,
    buffers: Vec<Buffer>,
    textures: Vec<(Texture, u32)>,
}

/// What a title call names, until its host call comes.
#[derive(Default)]
struct Names {
    told: bool,
    /// An entry was not understood.
    unread: bool,
    list: Vec<(plan::Name, [usize; 2])>,
}

#[derive(Default)]
struct Held {
    now: State,
    hint: usize,
    cells: Vec<Cell>,
    runs: Vec<Run>,
    jobs: Vec<plan::Job>,
    waits: Vec<plan::Wait>,
    /// The calls of each wait, with the first of its names that is theirs.
    calls: Vec<Vec<Call>>,
    /// No dispatch since the last wait.
    fresh: bool,
    /// What the next dispatch call touches.
    announced: Option<plan::Job>,
    /// A barrier call came since [`before`]: the bind's own.
    bind_barrier: bool,
    names: Names,
    /// What the run began with, for [`WORTH`].
    began: usize,
}

/// Dispatches held at once: more are sent, and a new run begins.
const MOST: usize = 256;

impl Held {
    fn clear(&mut self) {
        self.now = State { cells: std::mem::take(&mut self.now.cells), ..State::default() };
        self.now.cells.clear();
        self.hint = usize::MAX - 1;
        self.cells.clear();
        self.runs.clear();
        self.jobs.clear();
        self.waits.clear();
        self.calls.clear();
        self.fresh = false;
        self.announced = None;
        self.bind_barrier = false;
        self.names = Names::default();
    }

    fn set(&mut self, param: u32, dword: u32, kind: Kind, value: u64) {
        self.now.put(&mut self.hint, Cell { param: param as u16, dword: dword as u16, kind, value });
    }

    fn work(&mut self, mut job: plan::Job, work: Work) {
        job.wave = self.waits.len() as u32;
        self.fresh = false;
        let from = self.cells.len();
        self.cells.extend_from_slice(&self.now.cells);
        self.runs.push(Run { state: from..self.cells.len(), pso: self.now.pso, root: self.now.root, work });
        self.jobs.push(job);
    }

    /// The wait calls go to now.
    fn wait(&mut self) -> usize {
        if !self.fresh || self.waits.is_empty() {
            self.waits.push(plan::Wait::default());
            self.calls.push(Vec::new());
            self.fresh = true;
        }
        self.waits.len() - 1
    }

    fn barrier(&mut self, globals: &[Global], buffers: &[Buffer], textures: &[Texture]) {
        let names = std::mem::take(&mut self.names);
        self.bind_barrier = true;
        let at = self.wait();
        let first = self.waits[at].names.len();
        let mut wall = !names.told || names.unread;
        let mut list = names.list;
        let textures = textures
            .iter()
            .map(|t| {
                let object = t.resource() as usize;
                match list.iter().position(|(_, hosts)| hosts.contains(&object)) {
                    Some(i) => {
                        list[i].0.stays |= t.changes_hands();
                        (*t, (first + i) as u32)
                    }
                    None => {
                        wall = true;
                        (*t, u32::MAX)
                    }
                }
            })
            .collect();
        self.waits[at].wall |= wall;
        self.waits[at].names.extend(list.into_iter().map(|(name, _)| name));
        self.calls[at].push(Call { globals: globals.to_vec(), buffers: buffers.to_vec(), textures });
    }
}

// ------------------------------------------------- the table of methods

const SLOTS: usize = 256;

/// The list's first word points at `table`, one word behind the start.
#[repr(C)]
struct Block {
    held: *mut Held,
    table: [usize; SLOTS],
    theirs: *const usize,
}

const fn slot(offset: usize) -> usize {
    offset / size_of::<usize>()
}
const DISPATCH: usize = slot(offset_of!(ID3D12GraphicsCommandList_Vtbl, Dispatch));
const BARRIER: usize = slot(offset_of!(ID3D12GraphicsCommandList7_Vtbl, Barrier));
const GET_TYPE: usize = slot(offset_of!(ID3D12CommandList_Vtbl, GetType));
const _: () = assert!(DISPATCH == 14 && BARRIER > DISPATCH && BARRIER < SLOTS);

// Every method not noted goes here: `SLOTS` calls of eight bytes each, whose
// return address says which method it was. All arguments a method can have in
// registers are kept over the sending of the run; those on the stack, and the
// caller's return address, are where the method looks for them.
std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".p2align 4",
    ".globl xiaohu_fill_waits_any",
    "xiaohu_fill_waits_any:",
    ".rept 256",
    "call xiaohu_fill_waits_through",
    ".p2align 3",
    ".endr",
    ".globl xiaohu_fill_waits_through",
    ".def xiaohu_fill_waits_through; .scl 2; .type 32; .endef",
    ".seh_proc xiaohu_fill_waits_through",
    "xiaohu_fill_waits_through:",
    "pop r10",
    "sub rsp, 0x88",
    ".seh_stackalloc 0x88",
    ".seh_endprologue",
    "lea r11, [rip + xiaohu_fill_waits_any + 5]",
    "sub r10, r11",
    "mov qword ptr [rsp + 0x20], rcx",
    "mov qword ptr [rsp + 0x28], rdx",
    "mov qword ptr [rsp + 0x30], r8",
    "mov qword ptr [rsp + 0x38], r9",
    "mov qword ptr [rsp + 0x40], r10",
    "movups xmmword ptr [rsp + 0x50], xmm1",
    "movups xmmword ptr [rsp + 0x60], xmm2",
    "movups xmmword ptr [rsp + 0x70], xmm3",
    "call {send}",
    "mov rcx, qword ptr [rsp + 0x20]",
    "mov rdx, qword ptr [rsp + 0x28]",
    "mov r8, qword ptr [rsp + 0x30]",
    "mov r9, qword ptr [rsp + 0x38]",
    "mov r10, qword ptr [rsp + 0x40]",
    "movups xmm1, xmmword ptr [rsp + 0x50]",
    "movups xmm2, xmmword ptr [rsp + 0x60]",
    "movups xmm3, xmmword ptr [rsp + 0x70]",
    "add rsp, 0x88",
    "mov rax, qword ptr [rcx]",
    "jmp qword ptr [rax + r10]",
    ".seh_endproc",
    send = sym send_this,
);
unsafe extern "C" {
    fn xiaohu_fill_waits_any();
}

/// The list's methods as they are now.
unsafe fn methods<'a>(this: This) -> &'a ID3D12GraphicsCommandList7_Vtbl {
    unsafe { &**(this as *const *const ID3D12GraphicsCommandList7_Vtbl) }
}

/// The first interface's of them: its table is the head of the newer ones'.
unsafe fn plain<'a>(this: This) -> &'a ID3D12GraphicsCommandList_Vtbl {
    unsafe { &**(this as *const *const ID3D12GraphicsCommandList_Vtbl) }
}

/// The block of a list that is held; `None` for any other.
unsafe fn block<'a>(this: This) -> Option<&'a mut Block> {
    unsafe {
        let table = *(this as *const *const usize);
        (*table.add(DISPATCH) == dispatch as *const () as usize)
            .then(|| &mut *(table.byte_sub(offset_of!(Block, table)) as *mut Block))
    }
}

unsafe fn held<'a>(this: This) -> &'a mut Held {
    // SAFETY: only our own methods ask, and a list has them only while it is held.
    unsafe { &mut *(*(*(this as *const *const u8)).sub(offset_of!(Block, table)).cast::<Block>()).held }
}

fn table_of_ours() -> [usize; SLOTS] {
    let any = xiaohu_fill_waits_any as *const () as usize;
    let mut t: [usize; SLOTS] = std::array::from_fn(|i| any + 8 * i);
    macro_rules! ours {
        ($($field:ident = $with:expr;)*) => {
            $( t[slot(offset_of!(ID3D12GraphicsCommandList_Vtbl, $field))] = $with as *const () as usize; )*
        };
    }
    ours! {
        Dispatch = dispatch;
        ExecuteIndirect = indirect;
        SetPipelineState = pipeline;
        SetComputeRootSignature = root;
        SetComputeRootDescriptorTable = table;
        SetComputeRoot32BitConstant = constant;
        SetComputeRoot32BitConstants = constants;
        SetComputeRootConstantBufferView = cbv;
        SetComputeRootShaderResourceView = srv;
        SetComputeRootUnorderedAccessView = uav;
    }
    t[BARRIER] = barrier as *const () as usize;
    t
}

unsafe extern "system" fn pipeline(this: This, pso: This) {
    unsafe { held(this) }.now.pso = pso as usize;
}
unsafe extern "system" fn root(this: This, signature: This) {
    let h = unsafe { held(this) };
    // Arguments stay where the same signature is set again.
    if h.now.root != signature as usize {
        h.now.root = signature as usize;
        h.now.cells.clear();
    }
}
unsafe extern "system" fn table(this: This, param: u32, at: D3D12_GPU_DESCRIPTOR_HANDLE) {
    unsafe { held(this) }.set(param, 0, Kind::Table, at.ptr);
}
unsafe extern "system" fn constant(this: This, param: u32, value: u32, at: u32) {
    unsafe { held(this) }.set(param, at, Kind::Constant, value.into());
}
unsafe extern "system" fn constants(this: This, param: u32, count: u32, values: *const c_void, at: u32) {
    let h = unsafe { held(this) };
    for i in 0..count {
        // SAFETY: the caller gives `count` dwords.
        let value = unsafe { values.cast::<u32>().add(i as usize).read_unaligned() };
        h.set(param, at + i, Kind::Constant, value.into());
    }
}
unsafe extern "system" fn cbv(this: This, param: u32, at: u64) {
    unsafe { held(this) }.set(param, 0, Kind::Cbv, at);
}
unsafe extern "system" fn srv(this: This, param: u32, at: u64) {
    unsafe { held(this) }.set(param, 0, Kind::Srv, at);
}
unsafe extern "system" fn uav(this: This, param: u32, at: u64) {
    unsafe { held(this) }.set(param, 0, Kind::Uav, at);
}

unsafe extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
    let h = unsafe { held(this) };
    if let Some(job) = h.announced.take() {
        h.work(job, Work::Dispatch([x, y, z]));
        return;
    }
    send(this);
    unsafe { (plain(this).Dispatch)(this, x, y, z) };
}

unsafe extern "system" fn indirect(
    this: This,
    signature: This,
    most: u32,
    arguments: This,
    at: u64,
    count: This,
    count_at: u64,
) {
    let h = unsafe { held(this) };
    if let Some(job) = h.announced.take() {
        let work = Work::Indirect {
            signature: signature as usize,
            most,
            arguments: arguments as usize,
            at,
            count: count as usize,
            count_at,
        };
        h.work(job, work);
        return;
    }
    send(this);
    unsafe { (plain(this).ExecuteIndirect)(this, signature, most, arguments, at, count, count_at) };
}

unsafe extern "system" fn barrier(this: This, count: u32, groups: *const D3D12_BARRIER_GROUP) {
    let h = unsafe { held(this) };
    h.announced = None;
    // SAFETY: the caller gives `count` groups; our records have the layouts of
    // D3D12's (`crate::barriers` asserts it).
    let groups = unsafe { std::slice::from_raw_parts(groups, count as usize) };
    let one_of_each = groups.len() <= 3
        && groups.iter().enumerate().all(|(i, g)| groups[..i].iter().all(|other| other.Type != g.Type));
    if !one_of_each {
        send(this);
        unsafe { (methods(this).Barrier)(this, count, groups.as_ptr()) };
        return;
    }
    let (mut globals, mut buffers, mut textures): (&[Global], &[Buffer], &[Texture]) = (&[], &[], &[]);
    for g in groups {
        let n = g.NumBarriers as usize;
        unsafe {
            match g.Type {
                D3D12_BARRIER_TYPE_GLOBAL => {
                    globals = std::slice::from_raw_parts(g.Anonymous.pGlobalBarriers.cast(), n);
                }
                D3D12_BARRIER_TYPE_BUFFER => {
                    buffers = std::slice::from_raw_parts(g.Anonymous.pBufferBarriers.cast(), n);
                }
                _ => textures = std::slice::from_raw_parts(g.Anonymous.pTextureBarriers.cast(), n),
            }
        }
    }
    h.barrier(globals, buffers, textures);
}

unsafe extern "system" fn send_this(this: This) {
    send(this);
}

// -------------------------------------------------- the layer's side of it

/// What [`before`] says of a dispatch.
pub(crate) enum Before {
    /// Nothing is held.
    No,
    /// The run goes on.
    Held,
    /// A run may begin: the caller sees to the heaps, asks [`begin`] with this,
    /// and then sends all of its compute state again.
    MayBegin(usize),
}

/// How often runs that began with a program were worth it: 0 or the number of
/// further times it is not tried. By the program and the one before it.
static WORTH: [AtomicU8; 4096] = [const { AtomicU8::new(0) }; 4096];
const REST: u8 = 120;

thread_local! {
    /// The list last asked of with no run held, and the program.
    static LAST: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// A dispatch of the title's, or an indirect one, is about to be bound.
pub(crate) fn before(list: &HostList, program: u64) -> Before {
    if mode() == OFF || list.compute_list || !list.is_title() {
        // (A run held when the word was thrown ends by itself.)
        return Before::No;
    }
    // SAFETY: an open list of the host's.
    if let Some(block) = unsafe { block(list.list.as_raw()) } {
        // SAFETY: the block's own.
        let held = unsafe { &mut *block.held };
        if held.jobs.len() < MOST {
            held.bind_barrier = false;
            return Before::Held;
        }
        send(list.list.as_raw());
    }
    let (on, last) = LAST.replace((list.id(), program));
    let key = place_of(if on == list.id() { last } else { 0 }, program);
    let rest = WORTH[key].load(Relaxed);
    if rest > 0 {
        WORTH[key].store(rest - 1, Relaxed);
        return Before::No;
    }
    if list.list.as_raw() != list.list7.as_raw() {
        return Before::No;
    }
    Before::MayBegin(key)
}

fn place_of(last: u64, program: u64) -> usize {
    ((last.rotate_left(17) ^ program).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52) as usize
}

thread_local! {
    /// Blocks and what they hold, used again.
    #[allow(clippy::vec_box)]
    static SPARE: RefCell<Vec<(Box<Block>, Box<Held>)>> = const { RefCell::new(Vec::new()) };
}

/// Holds `list` from here on. All compute state set so far is forgotten: the
/// caller sets every part of it again before its dispatch.
pub(crate) fn begin(list: &HostList, key: usize) {
    // SAFETY: an open list of the host's, recorded by this thread.
    unsafe { begin_on(list.list.as_raw(), key) };
}

/// # Safety
/// `this` is an open list, recorded by this thread, whose table has at least the
/// methods of `CommandList7`.
unsafe fn begin_on(this: This, key: usize) {
    let (mut block, mut held) = SPARE.with_borrow_mut(Vec::pop).unwrap_or_else(|| {
        let block = Block { held: std::ptr::null_mut(), table: table_of_ours(), theirs: std::ptr::null() };
        (Box::new(block), Box::default())
    });
    held.clear();
    held.began = key;
    // SAFETY: the caller's word; a list's first word is its table of methods.
    unsafe {
        let theirs = *(this as *const *const usize);
        for i in [1, 2, GET_TYPE] {
            block.table[i] = *theirs.add(i);
        }
        block.theirs = theirs;
        block.held = Box::into_raw(held);
        let block = Box::into_raw(block);
        *(this as *mut *const usize) = (&raw const (*block).table).cast();
    }
}

/// The next dispatch call of `list` is the title's, runs `program` and touches
/// `touches`; `open`: maybe more.
pub(crate) fn announce(list: &HostList, program: u64, touches: Vec<Touch>, open: bool) {
    // SAFETY: as in [`before`].
    unsafe { announce_on(list.list.as_raw(), program, touches, open) };
}

/// # Safety
/// `this` is an open list.
unsafe fn announce_on(this: This, program: u64, touches: Vec<Touch>, open: bool) {
    // SAFETY: the caller's word.
    if let Some(block) = unsafe { block(this) } {
        let held = unsafe { &mut *block.held };
        let (alone, work) = cost(program);
        held.announced = Some(plan::Job { wave: 0, touches, open: open || held.bind_barrier, alone, work });
    }
}

/// The title's barrier call `(count, groups)` is about to be recorded.
pub(crate) fn title_barrier(list: &HostList, count: u32, groups: *const u8) {
    // SAFETY: as in [`before`].
    let Some(block) = (unsafe { block(list.list.as_raw()) }) else { return };
    let held = unsafe { &mut *block.held };
    let mut names = Names { told: true, ..Names::default() };
    names.unread = !crate::barriers::named_in(count, groups, |resource, stays| {
        let this = resource as crate::object::This;
        if let Some((base, size)) = crate::resource::buffer_bytes(this) {
            names.list.push((plan::Name { place: Place::range(base as u64, size), stays }, [usize::MAX; 2]));
            return;
        }
        let mut hosts = [usize::MAX; 2];
        if let Some((copy, twin)) = crate::resource::host_side_ref(this) {
            hosts[0] = copy.texture.as_raw() as usize;
            if let Some(twin) = twin {
                hosts[1] = twin.colour.texture.as_raw() as usize;
            }
        }
        names.list.push((plan::Name { place: Place::texture(resource), stays }, hosts));
    });
    held.names = names;
}

/// The title's barrier call has been recorded. What it names holds even where
/// the layer had nothing to say to the host.
pub(crate) fn title_barrier_done(list: &HostList) {
    // SAFETY: as in [`before`].
    let Some(block) = (unsafe { block(list.list.as_raw()) }) else { return };
    let held = unsafe { &mut *block.held };
    if held.names.told && !(held.names.list.is_empty() && !held.names.unread) {
        let names = std::mem::take(&mut held.names);
        let at = held.wait();
        // (A barrier the layer left out: nothing passes the place where it stood.)
        held.waits[at].wall = true;
        held.waits[at].names.extend(names.list.into_iter().map(|(name, _)| name));
    }
    held.names = Names::default();
}

// ------------------------------------------------------------ the sending

static RUNS: AtomicU64 = AtomicU64::new(0);
static JOBS: AtomicU64 = AtomicU64::new(0);
static OPEN: AtomicU64 = AtomicU64::new(0);
static MOVED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Tenths of a microsecond, by the guess.
static SAVED: AtomicU64 = AtomicU64::new(0);
static SPENT_NS: AtomicU64 = AtomicU64::new(0);

/// The line of the last `frames` frames.
pub(crate) fn line(frames: usize) -> Option<String> {
    set()?;
    let per = |n: &AtomicU64| n.swap(0, Relaxed) as f64 / frames.max(1) as f64;
    Some(format!(
        "compute side by side: per frame {:.1} runs of {:.1} dispatches ({:.1} that may touch more than is known), {:.1} \
         moved ahead of a wait, about {:.0} us of the card's time; {:.0} us of the processor's; plans refused {:.2} \
         (XIAOHU_FILL_WAITS)",
        per(&RUNS),
        per(&JOBS),
        per(&OPEN),
        per(&MOVED),
        per(&SAVED) / 10.0,
        per(&SPENT_NS) / 1000.0,
        per(&REFUSED),
    ))
}

/// A gain by the guess under which the title's order is kept, in microseconds.
const LEAST: f32 = 2.0;

/// Sends the run `this` holds: the list has its own methods again, and holds
/// what the calls so far would have recorded.
fn send(this: This) {
    // SAFETY: our own methods and [`before`] alone get here; the
    // block and what it holds were boxed by [`begin`] and are taken back once.
    let (block, mut held) = unsafe {
        let Some(block) = block(this) else { return };
        let block = Box::from_raw(std::ptr::from_mut(block));
        *(this as *mut *const usize) = block.theirs;
        let held = Box::from_raw(block.held);
        (block, held)
    };
    let started = std::time::Instant::now();
    let plan = plan::plan(&held.jobs, &held.waits);
    let mut moves = plan.moved > 0 && plan.saved >= LEAST;
    if moves && mode() == CHECK
        && let Some(why) = plan::wrong(&held.jobs, &held.waits, &plan)
    {
        REFUSED.fetch_add(1, Relaxed);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::error!("compute side by side: a plan did not stand the proof and is not used: {why}");
        }
        moves = false;
    }
    RUNS.fetch_add(1, Relaxed);
    JOBS.fetch_add(held.jobs.len() as u64, Relaxed);
    OPEN.fetch_add(held.jobs.iter().filter(|j| j.open).count() as u64, Relaxed);
    if moves {
        MOVED.fetch_add(plan.moved.into(), Relaxed);
        SAVED.fetch_add((plan.saved * 10.0) as u64, Relaxed);
    } else {
        WORTH[held.began].store(REST, Relaxed);
    }
    // SAFETY: an open list with its own methods; every object the calls name is
    // kept for the list by whoever recorded them.
    unsafe {
        if moves { record_moved(this, &held, &plan) } else { record_as_it_came(this, &held) }
    }
    SPENT_NS.fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    held.clear();
    SPARE.with_borrow_mut(|spare| {
        if spare.len() < 4 {
            spare.push((block, held));
        }
    });
}

unsafe fn call(this: This, globals: &[Global], buffers: &[Buffer], textures: &[Texture]) {
    // SAFETY: the caller's word: an open list.
    unsafe { crate::barriers::record_raw(this, globals, buffers, textures) };
}

/// Sets what `to` has and `have` has not.
unsafe fn change(this: This, have: &mut State, (pso, root, cells): (usize, usize, &[Cell])) {
    // (Read at each call: the runtime may change the table in one.)
    unsafe {
        if root != have.root && root != 0 {
            (plain(this).SetComputeRootSignature)(this, root as This);
            have.root = root;
            have.cells.clear();
        }
        if pso != have.pso && pso != 0 {
            (plain(this).SetPipelineState)(this, pso as This);
            have.pso = pso;
        }
        let mut hint = usize::MAX - 1;
        let mut words: Vec<u32> = Vec::new();
        let mut i = 0;
        while i < cells.len() {
            let c = cells[i];
            let same = |a: &Cell| *a == c;
            if have.cells.get(i).is_some_and(same) || have.cells.iter().any(same) {
                i += 1;
                continue;
            }
            have.put(&mut hint, c);
            let param = u32::from(c.param);
            match c.kind {
                Kind::Table => {
                    let at = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: c.value };
                    (plain(this).SetComputeRootDescriptorTable)(this, param, at);
                }
                Kind::Cbv => (plain(this).SetComputeRootConstantBufferView)(this, param, c.value),
                Kind::Srv => (plain(this).SetComputeRootShaderResourceView)(this, param, c.value),
                Kind::Uav => (plain(this).SetComputeRootUnorderedAccessView)(this, param, c.value),
                Kind::Constant => {
                    words.clear();
                    words.push(c.value as u32);
                    while let Some(next) = cells.get(i + 1).filter(|n| {
                        n.kind == Kind::Constant
                            && n.param == c.param
                            && usize::from(n.dword) == usize::from(c.dword) + words.len()
                    }) {
                        have.put(&mut hint, *next);
                        words.push(next.value as u32);
                        i += 1;
                    }
                    (plain(this).SetComputeRoot32BitConstants)(
                        this,
                        param,
                        words.len() as u32,
                        words.as_ptr().cast(),
                        c.dword.into(),
                    );
                }
            }
            i += 1;
        }
    }
}

unsafe fn run(this: This, have: &mut State, held: &Held, i: usize) {
    let r = &held.runs[i];
    unsafe {
        change(this, have, (r.pso, r.root, &held.cells[r.state.clone()]));
        match r.work {
            Work::Dispatch([x, y, z]) => (plain(this).Dispatch)(this, x, y, z),
            Work::Indirect { signature, most, arguments, at, count, count_at } => (plain(this).ExecuteIndirect)(
                this,
                signature as This,
                most,
                arguments as This,
                at,
                count as This,
                count_at,
            ),
        }
    }
}

unsafe fn record_as_it_came(this: This, held: &Held) {
    let mut have = State::default();
    let mut next = 0;
    let mut textures = Vec::new();
    for wave in 0..=held.waits.len() {
        if let Some(calls) = wave.checked_sub(1).map(|w| &held.calls[w]) {
            for c in calls {
                textures.clear();
                textures.extend(c.textures.iter().map(|t| t.0));
                unsafe { call(this, &c.globals, &c.buffers, &textures) };
            }
        }
        while held.jobs.get(next).is_some_and(|j| j.wave as usize == wave) {
            unsafe { run(this, &mut have, held, next) };
            next += 1;
        }
    }
    unsafe { change(this, &mut have, (held.now.pso, held.now.root, &held.now.cells)) };
}

/// One step of a run in its new order, for [`record_moved`] and the tests.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Step {
    /// A full barrier with these texture entries, `calls[wait][call]`'s `entry`.
    Full,
    Entry { wait: u32, call: u32, entry: u32 },
    Job(u32),
}

fn steps(held: &Held, plan: &plan::Plan) -> Vec<Step> {
    let waves = held.waits.len() + 1;
    let mut jobs: Vec<Vec<u32>> = vec![Vec::new(); waves];
    // What the title has in a wave first, then what came up, both in its order.
    for stays in [true, false] {
        for (i, (job, &to)) in held.jobs.iter().zip(&plan.waves).enumerate() {
            if (job.wave == to) == stays {
                jobs[to as usize].push(i as u32);
            }
        }
    }
    let mut entries: Vec<Vec<Step>> = vec![Vec::new(); waves];
    for (w, calls) in held.calls.iter().enumerate() {
        for (c, one) in calls.iter().enumerate() {
            for (e, &(_, name)) in one.textures.iter().enumerate() {
                let at = plan.names[w].get(name as usize).map_or(w + 1, |&at| at as usize);
                entries[at].push(Step::Entry { wait: w as u32, call: c as u32, entry: e as u32 });
            }
        }
    }
    let mut out = Vec::new();
    // Work the next barrier has to wait for. Ahead of the run may stand anything.
    let mut busy = true;
    for (wave, (jobs, entries)) in jobs.iter().zip(&entries).enumerate() {
        if busy || !entries.is_empty() || wave + 1 == waves {
            out.push(Step::Full);
            busy = false;
        }
        out.extend(entries);
        out.extend(jobs.iter().map(|&j| Step::Job(j)));
        busy |= !jobs.is_empty();
    }
    out
}

unsafe fn record_moved(this: This, held: &Held, plan: &plan::Plan) {
    let mut have = State::default();
    let mut textures: Vec<Texture> = Vec::new();
    let mut full = false;
    let order = |full: &mut bool, textures: &mut Vec<Texture>| {
        if *full || !textures.is_empty() {
            let global = if *full { &[FULL][..] } else { &[] };
            unsafe { call(this, global, &[], textures) };
            *full = false;
            textures.clear();
        }
    };
    for step in steps(held, plan) {
        match step {
            Step::Full => full = true,
            Step::Entry { wait, call, entry } => {
                let t = held.calls[wait as usize][call as usize].textures[entry as usize].0;
                // Two entries of one texture: in two calls, in their order.
                if textures.iter().any(|other| other.resource() == t.resource()) {
                    order(&mut full, &mut textures);
                }
                textures.push(t.between_all());
            }
            Step::Job(i) => {
                order(&mut full, &mut textures);
                unsafe { run(this, &mut have, held, i as usize) };
            }
        }
    }
    order(&mut full, &mut textures);
    unsafe { change(this, &mut have, (held.now.pso, held.now.root, &held.now.cells)) };
}

#[cfg(test)]
mod tests;
