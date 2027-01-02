//! The recorder with a context a test makes up: the engine's memory by its offsets, stand-ins for its functions, small programs of the
//! finished programs' kind, and the card to say what came of it.
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use super::super::bindings::tests::{COMPUTE, Data, PIXEL, TABLE, VERTEX};
use super::super::decode::{BufferView, Form};
use super::super::files::Files;
use super::super::pack::tests::pack;
use super::super::pipelines::Pipelines;
use super::super::pipelines::tests::compiled;
use super::super::records::Says;
use super::super::resources::tests as api;
use super::super::testgpu::Gpu;
use super::super::textures::{DEPTH, TARGET, UNORDERED};
use super::*;

const CONTEXT: usize = 0x4_8000;
/// Where the tests' buffers lie in the title's space.
const HIGH: u64 = 0x5_0000_0000;
const RESULTS: u64 = 0x6_0000_0000;
const ARENA: u64 = 0x2ff3_0000;
/// The root parameters of the made-up signatures: two tables, the constants, root views.
const TABLE_A: u8 = 0;
const TABLE_B: u8 = 1;
const CONSTANTS: u8 = 2;
const ROOT_SRV: u8 = 3;
const ROOT_UAV: u8 = 4;
/// Sources of words, as the binding data numbers them.
const FROM_CONSTANTS: u32 = 0;
const MASK: u32 = 6 + 0x109;
const SHIFTS: u32 = 6 + 0x10b;

/// Runs each list as soon as it is sent, and waits for it.
#[derive(Default)]
struct Ran {
    /// The engine's list each ran in front of.
    tokens: Vec<usize>,
    wasted: usize,
}

struct AtOnce {
    gpu: Arc<Gpu>,
    ran: Arc<Mutex<Ran>>,
    open: Mutex<HashMap<usize, (ID3D12CommandAllocator, Instant)>>,
    next: AtomicUsize,
}

impl Lists for AtOnce {
    fn open(&self, compute: bool) -> Result<Open, String> {
        let kind = if compute { D3D12_COMMAND_LIST_TYPE_COMPUTE } else { D3D12_COMMAND_LIST_TYPE_DIRECT };
        // SAFETY: plain creations.
        unsafe {
            let a: ID3D12CommandAllocator = self.gpu.device.CreateCommandAllocator(kind).unwrap();
            let list: ID3D12GraphicsCommandList = self.gpu.device.CreateCommandList(0, kind, &a, None).unwrap();
            let number = self.next.fetch_add(1, Relaxed);
            self.open.lock().unwrap().insert(number, (a, Instant::now()));
            Ok(Open { list: list.cast().unwrap(), number, name: 0, marks: Vec::new(), calls: Vec::new(), crumbs: Vec::new() })
        }
    }
    fn send(&self, open: Open, token: usize) {
        let allocator = self.open.lock().unwrap().remove(&open.number);
        listing::ran(open.name, 0);
        super::super::rays::ran(open.name);
        super::super::handed::over(open.name);
        self.gpu.execute(&open.list);
        drop(allocator);
        self.ran.lock().unwrap().tokens.push(token);
    }
    fn waste(&self, open: Open) {
        super::super::handed::lost(open.name);
        self.open.lock().unwrap().remove(&open.number);
        self.ran.lock().unwrap().wasted += 1;
    }
    fn still(&self, f: &mut dyn FnMut()) -> Result<(), [usize; 2]> {
        let open = self.open.lock().unwrap();
        if open.is_empty() { Ok(f()) } else { Err([open.len(), 0]) }
    }
    fn through(&self, when: Instant) -> bool {
        self.open.lock().unwrap().values().all(|(_, since)| *since > when)
    }
    fn since(&self, open: &Open) -> Instant {
        self.open.lock().unwrap()[&open.number].1
    }
}

// The engine's functions.

static TOKENS: AtomicUsize = AtomicUsize::new(0x1000);

extern "system" fn take(b: usize) {
    // SAFETY: the block of a context of these tests.
    unsafe {
        assert_eq!(get::<usize>(b + block::LIST), 0, "a list is open already");
        ((b + block::LIST) as *mut usize).write(TOKENS.fetch_add(0x10, Relaxed));
        ((b - engine::GRAPHICS_BLOCK + at::PENDING) as *mut u64).write(0xff_ffff_ffff);
    }
}
/// What a slot says of its bytes until the engine has brought them to the card.
const LATE_BYTES: u16 = 48;
extern "system" fn resolve(_: usize, _: usize, object: usize, bytes: usize) -> usize {
    assert_eq!(bytes, LATE_BYTES as usize, "the size the slot had");
    object
}
/// The pipeline's record is what the layout says (its last field here).
extern "system" fn look_up(key: *const u8, now: u8) -> usize {
    assert_eq!(now, 1, "made here, not put on the engine's list");
    // SAFETY: the key begins with the layout, one of these tests'.
    unsafe { get::<usize>(key.cast::<usize>().read() + 0x80) }
}
/// Rows of 256 bytes, the levels 4096 bytes apart.
extern "system" fn location(out: *mut [u64; 6], _: *const [u16; 3], mip: u32, _: u32, _: u32, object: usize) {
    // SAFETY: a texture object of these tests, and room for the answer.
    unsafe {
        let (width, height) = (u32::from(get::<u16>(object + 0x38)) >> mip, u32::from(get::<u16>(object + 0x3a)) >> mip);
        out.write([1, 1, 4096 * u64::from(mip), 28 | u64::from(width) << 32, u64::from(height) | 1 << 32, 256]);
    }
}
extern "system" fn address_of(object: usize) -> u64 {
    // SAFETY: a buffer object of these tests.
    unsafe { get::<u64>(object + 0x38) }
}
/// The three queries of the test lie the other way round.
extern "system" fn query(_: usize, i: u32, _: usize) -> u32 {
    2 - i
}
extern "system" fn query_ended(_: usize, room: usize, i: u32) {
    // SAFETY: the room of the arena segment in a test's context.
    unsafe { ((room) as *mut u32).write(i + 100) };
}

/// Memory of the engine's that a test puts things into, and that lives as long as the test.
struct Memory(Vec<Box<[u64]>>);

impl Memory {
    fn take(&mut self, bytes: usize) -> usize {
        self.0.push(vec![0; bytes.div_ceil(8)].into());
        self.0.last().unwrap().as_ptr() as usize
    }
    fn of<T: Copy>(&mut self, value: T) -> usize {
        let at = self.take(size_of::<T>());
        put(at, value);
        at
    }
}

fn put<T>(at: usize, value: T) {
    // SAFETY: places in memory the tests made for it.
    unsafe { (at as *mut T).write_unaligned(value) }
}

/// Everything a test needs.
struct Desk {
    gpu: Arc<Gpu>,
    r: Arc<Renderer>,
    ran: Arc<Mutex<Ran>>,
    m: Memory,
    ctx: usize,
    /// The arena's memory for the processor.
    arena: usize,
    /// The engine's persistent records.
    records: usize,
    rec: Recorder,
}

/// An API object of the engine's: the programs and the parts of its description.
struct Object {
    programs: Vec<(u8, u64)>,
    parts: Vec<(i32, Vec<u8>)>,
}

fn description(o: &Object) -> Arc<[u8]> {
    let mut d = vec![o.programs.len() as u8];
    for (stage, hash) in &o.programs {
        d.push(*stage);
        d.extend(hash.to_le_bytes());
    }
    d.push(1);
    for (kind, bytes) in &o.parts {
        d.extend(kind.to_le_bytes());
        d.extend((bytes.len() as u32).to_le_bytes());
        d.extend(bytes);
    }
    d.into()
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|w| w.to_le_bytes()).collect()
}

impl Desk {
    fn new(name: &str, programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)], objects: &[Object]) -> Option<Desk> {
        Self::with_gpu(Gpu::get()?, name, programs, objects)
    }

    fn with_gpu(gpu: Gpu, name: &str, programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)], objects: &[Object]) -> Option<Desk> {
        let gpu = Arc::new(gpu);
        let mut m = Memory(Vec::new());
        // (As large as the engine's: what lies in it is told from what is made for a draw by its address.)
        let records = m.take(32 * TITLE as usize);
        let nulls = m.take(8 * 8);
        // (A state with depth bounds is the second of two.)
        let states = [m.take(0x48), m.take(0x48)];
        put(states[1] + 0x44, 1u32);
        let states = m.of(states);
        let engine = Engine {
            take,
            take_async: take,
            resolve: [resolve; 4],
            pipeline: look_up,
            views: m.of(records as u64),
            views_delta: m.of(0x7000_0000_0000u64),
            nulls: [nulls, nulls + 24, nulls + 56],
            depth_states: states,
            quad_indices: m.of(0usize),
            fan_indices: 0,
            trackers: m.of(0usize),
            location,
            address_of,
            query_begins: query,
            query_ends: query,
            query_ended,
            time_ended: query_ended,
        };
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let arena = space.arena(ARENA, (1 << 20) + (64 << 10), 1 << 20, 1 << 20).expect("the arena");
        for address in [HIGH, RESULTS] {
            space.hold(address, 1 << 16).expect("memory");
        }
        let textures = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let tables = Arc::new(space.near(WORDS + 16 * PIECE).expect("the tables' buffer"));
        let files = Files::new(&gpu.device).expect("the books");
        let views = Views::new(&gpu.device, space.clone(), textures.clone(), tables, files).expect("views");
        let descriptions: Vec<Arc<[u8]>> = objects.iter().map(description).collect();
        let programs = Programs::new(
            Pipelines::new(&gpu.device, Arc::new(pack(name, programs)), 2).expect("pipelines"),
            // (The objects are numbers from one.)
            Box::new(move |o| descriptions.get(o.checked_sub(1)?).cloned()),
            Duration::from_secs(20),
        );
        let ran = Arc::new(Mutex::new(Ran::default()));
        let lists = AtOnce { gpu: gpu.clone(), ran: ran.clone(), open: Mutex::default(), next: AtomicUsize::new(0) };
        let r = Arc::new(Renderer::new(&gpu.device, engine, space, textures, views, programs, Arc::new(lists)).expect("the renderer"));
        let ctx = m.take(CONTEXT);
        put(ctx + at::STATUS, m.take(4));
        put(ctx + at::QUAD_MASK, u64::MAX);
        let rec = Recorder::new(r.clone(), ctx, false, Arc::default()).expect("the recorder");
        Some(Desk { gpu, r, ran, m, ctx, arena, records, rec })
    }

    fn set<T>(&self, at: usize, value: T) {
        put(self.ctx + at, value);
    }
    /// The engine's setters say what changed.
    fn raise(&self, bits: u64) {
        // SAFETY: a place in the context.
        put(self.ctx + at::PENDING, unsafe { get::<u64>(self.ctx + at::PENDING) } | bits);
    }

    /// A table's layout: (slot of the context, entry) of shader views, of unordered ones, of constants.
    fn layout(&mut self, size: u16, shader: &[(u32, u32)], unordered: &[(u32, u32)], constants: &[(u32, u32)]) -> usize {
        let l = self.m.take(0x18 + 4 * 32);
        put(l + 8, size);
        put(l + 0xb, shader.len() as u8);
        put(l + 0xd, unordered.len() as u8);
        put(l + 0xf, constants.len() as u8);
        for (i, (slot, entry)) in shader.iter().chain(unordered).chain(constants).enumerate() {
            put(l + 0x18 + 4 * i, slot | entry << 16);
        }
        l
    }

    /// Binds the record of a persistent view, or of constants, to a slot of the context.
    fn bind(&mut self, kind: usize, slot: usize, record: usize) {
        let (place, field) = [(at::SHADER, engine::VIEW_RECORD), (at::UNORDERED, engine::VIEW_RECORD), (at::CONSTANT, engine::CONSTANT_RECORD)][kind];
        let object = self.m.take(0x40);
        put(object + field, record);
        self.set(place + 8 * slot, object);
        // (Every other one is bytes that still have to go to the card.)
        if let Some(sizes) = [Some(at::SHADER_LAZY), None, Some(at::CONSTANT_LAZY)][kind].filter(|_| slot % 2 == 1) {
            self.set(sizes + 2 * slot, LATE_BYTES);
        }
    }

    fn record(&self, slot: u32) -> usize {
        self.records + 32 * slot as usize
    }

    /// Constants of one draw: a record as the device writes it for the engine.
    fn constants(&mut self, slot: usize, address: u64, size: u32) {
        let record = self.m.of(constant_record(address, size));
        // SAFETY: just made.
        assert_eq!(unsafe { Views::constants_at(record as u64) }, Some((address, size)));
        self.bind(2, slot, record);
    }

    fn arena_words(&self, at: usize, w: &[u32]) {
        w.iter().enumerate().for_each(|(i, w)| put(self.arena + at + 4 * i, *w));
    }

    fn write(&self, address: u64, w: &[u32]) {
        // SAFETY: the tests' own words.
        unsafe { self.r.space.write(address, w.as_ptr().cast(), 4 * w.len() as u64) }.expect("written");
    }

    /// Ends the recorder's list (it runs at once) and reads what programs wrote.
    fn results(&mut self, count: usize) -> Vec<u32> {
        self.rec.end();
        let (buffer, at) = self.r.space.place(RESULTS).expect("the results' memory");
        let bytes = self.gpu.read_buffer(buffer, at, 4 * count as u64);
        bytes.chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect()
    }

    /// (What the recorder counted in a list that is still open is not in it before [`Recorder::tell`].)
    fn count(&self, of: impl Fn(&Counts) -> &AtomicU64) -> u64 {
        of(&self.r.counts).load(Relaxed)
    }

    fn quiet(&self) {
        let mut said = self.gpu.complaints();
        // (A remark on speed: the engine says what it clears a texture to when it does.)
        said.retain(|s| !s.contains("did not pass any clear value"));
        assert!(said.is_empty(), "{}", said.join(" | "));
        assert!(self.r.whys.lock().unwrap().is_empty(), "{}", self.r.line());
    }
}

/// As the engine's device writes it ([`super::super::records`]).
fn constant_record(address: u64, size: u32) -> [u32; 8] {
    super::super::records::constants(address, size, super::super::records::NOWHERE)
}

/// How the finished programs find what a word names (`native_compute.hlsli`).
const FINDS: &str = "
    ByteAddressBuffer t_tables : register(t252, space1);
    ByteAddressBuffer t_shifts : register(t253, space1);
    uint table_at(uint word) { return (word >> 5) << 2; }
    uint entry(uint word, uint n) { return t_tables.Load(table_at(word) + 4 * n); }
    uint plain_raw(uint word, uint at) {
        bool arena = int(word) < 0;
        ByteAddressBuffer b = ResourceDescriptorHeap[arena ? 606783 : word];
        return b.Load((arena ? word << 4 : t_shifts.Load(4 * word)) + at);
    }
    uint packed_raw(uint word, uint at) {
        bool arena = int(word) < 0;
        ByteAddressBuffer b = ResourceDescriptorHeap[arena ? 606783 : word & 0xfffffff];
        return b.Load((arena ? word << 4 : (word >> 28) * 4) + at);
    }
    struct Rows { uint4 row[16]; };
";

const READS: &str = "
    cbuffer W : register(b0) { uint4 w[2]; };
    ByteAddressBuffer taken : register(t128, space1);
    cbuffer Taken : register(b128, space1) { uint4 taken_rows[1]; };
    Buffer<float4> alone : register(t0, space2);
    Buffer<float4> first : register(t1, space2);
    Buffer<float4> second : register(t2, space2);
    ByteAddressBuffer raw_alone : register(t3, space2);
    Buffer<float4> third : register(t4, space2);
    ByteAddressBuffer raw_among : register(t5, space2);
    ByteAddressBuffer theirs : register(t3, space1);
    RWByteAddressBuffer o : register(u4, space1);
    [numthreads(1, 1, 1)] void main() {
        o.Store(0, w[0].x);
        o.Store(4, raw(entry(w[0].y, 0), 4));
        o.Store(8, raw(entry(w[0].y, 1), 8));
        ConstantBuffer<Rows> c = ResourceDescriptorHeap[entry(w[0].y, 5)];
        o.Store(12, c.row[1].y);
        o.Store(16, raw(entry(w[0].z, 0), 0));
        o.Store(20, raw(entry(w[0].z, 1), 4));
        ConstantBuffer<Rows> d = ResourceDescriptorHeap[entry(w[0].z, 2)];
        o.Store(24, d.row[0].z);
        o.Store(28, taken.Load((w[1].x & 3) * 4));
        o.Store(32, taken_rows[0].w);
        o.Store(36, asuint(alone[1].x));
        o.Store(40, asuint(first[0].y));
        o.Store(44, asuint(second[0].z));
        o.Store(48, theirs.Load(4));
        o.Store(52, raw(entry(w[0].y, 6), 0));
        o.Store(56, w[1].y);
        // (Views in tables have their shifts from the top of the word down.)
        o.Store(60, raw_alone.Load((w[1].x >> 2 * (15 - 3) & 3) * 4 + 4));
        o.Store(64, raw_among.Load((w[1].x >> 2 * (15 - 5) & 3) * 4 + 4));
        o.Store(68, asuint(third[1].x));
#ifdef OWN_VIEW
        o.Store(72, raw(entry(w[0].y, 8), 0));
#endif
    }";

/// Persistent views of the tests: bytes with their shift, numbers, constants.
fn persistent(d: &Desk) {
    let bytes = |address, shift| BufferView { unordered: false, form: Form::Raw, address, count: 64, shift, stride: 1 };
    let numbers = |address| BufferView { unordered: false, form: Form::Typed { format: 2, texel: 16 }, address, count: 8, shift: 0, stride: 0 };
    assert!(d.r.views.buffer(7, &bytes(HIGH + 0x100, 4)));
    assert!(d.r.views.buffer(8, &bytes(HIGH + 0x200, 8)));
    assert!(d.r.views.buffer(9, &numbers(HIGH + 0x300)));
    assert!(d.r.views.buffer(10, &numbers(HIGH + 0x400)));
    for (slot, at) in [(20, 0x1000), (22, 0x1100)] {
        d.r.views.describe(slot, &Says::Constant { address: HIGH + at, size: 256 });
        assert!(d.r.views.is_short(slot), "constants of the card's memory have a short address");
    }
    assert!(d.r.views.buffer(21, &bytes(HIGH + 0x500, 12)));
}

/// Every way a program gets at something, in a dispatch between draws; then what a change costs. Both kinds of programs: those that find
/// a raw view's shift in a list, and those that find it in the table's word.
/// Its arguments and what its shaders read come from a dispatch without a barrier of the engine's between them.
#[test]
fn a_draw_waits_for_another_threads_pipeline_but_not_for_long() {
    use std::time::Duration;
    let asked = std::cell::Cell::new(0);
    let third = || {
        asked.set(asked.get() + 1);
        asked.get() == 3
    };
    assert!(soon(Duration::from_secs(5), third) && asked.get() == 3);
    assert!(!soon(Duration::from_millis(1), || false));
}

/// With `WRITTEN_NAMED` a view of memory without an object is asked what it is of and what it is for; all else is as without it.
#[test]
fn a_view_of_a_buffer_or_for_reading_alone_writes_no_texture() {
    let placed = |unordered: bool, dimension: i32| {
        let mut resource = [0u32; 14];
        resource[0] = dimension as u32;
        Says::Placed { unordered, resource, desc: [0; 16] }
    };
    let (buffer, texture) = (D3D12_RESOURCE_DIMENSION_BUFFER.0, D3D12_RESOURCE_DIMENSION_TEXTURE2D.0);
    let resource = Name { object: 0x1230, turn: 1 };
    for (by_word, named) in [(false, false), (false, true), (true, false), (true, true)] {
        let may = |says: &Says| may_write(Some(says), by_word, named);
        // An object of the engine's is that one, whatever the view is for.
        assert_eq!(may(&Says::Unordered { resource, desc: None }), MayWrite::Of(0x1230));
        assert_eq!(may(&Says::Shader { resource, desc: None }), MayWrite::Of(0x1230));
        assert_eq!(may(&Says::Constant { address: 0x100, size: 256 }), MayWrite::Nothing);
        // What cannot be read, and a texture without an object that is there to be written, may be any.
        assert_eq!(may_write(None, by_word, named), MayWrite::Any);
        assert_eq!(may(&placed(true, texture)), MayWrite::Any);
        let of_a_buffer = if named { MayWrite::Nothing } else { MayWrite::Any };
        assert_eq!([may(&placed(true, buffer)), may(&placed(false, buffer))], [of_a_buffer; 2]);
        // (In a register for writing a view for reading is nothing to conclude from.)
        assert_eq!(may(&placed(false, texture)), if named && by_word { MayWrite::Nothing } else { MayWrite::Any });
    }
}

#[test]
fn only_the_far_windows_wait_unasked() {
    let indirect = Work::Indirect { kind: 0, address: HIGH };
    assert!(waits_for_windows(Some(0xa09d_cf11_2c93_45a7), indirect));
    assert!(!waits_for_windows(Some(0xa09d_cf11_2c93_45a7), Work::Vertices { count: 3, instances: 1, first: 0 }));
    assert!(!waits_for_windows(Some(0xa09d_cf11_2c93_45a6), indirect) && !waits_for_windows(None, indirect));
}

#[test]
fn a_dispatch_reads_everything_the_engine_bound() {
    for (flags, raw) in [(0, "plain_raw"), (1, "packed_raw")] {
        let Some(code) = compiled("cs_6_6", &format!("#define raw {raw}\n#define OWN_VIEW\n{FINDS}{READS}")) else { return };
        if !reads(raw, flags, code) {
            return;
        }
    }
}

fn reads(name: &str, flags: u32, code: Vec<u8>) -> bool {
    let data = Data {
        stage: COMPUTE,
        // (Number, title's parameter, source, dword.)
        words: vec![
            [0, u32::from(CONSTANTS), FROM_CONSTANTS, 2],
            [1, u32::from(TABLE_A), TABLE, 0],
            [2, u32::from(TABLE_B), TABLE, 0],
            [4, 0, SHIFTS, 0],
            [5, u32::from(CONSTANTS), FROM_CONSTANTS, 0],
        ],
        roots: [vec![128], vec![ROOT_SRV, 252, 253, 128], vec![ROOT_UAV]],
        slot_views: vec![[u32::from(TABLE_A), 5], [u32::from(TABLE_B), 2]],
        cbvs: vec![[128, u32::from(TABLE_A), 4]],
        raw_srvs: vec![[128, u32::from(TABLE_A), 3, 0]],
        srvs: [(2, 10), (2, 10), (7, 10), (1, 11), (2, 10), (3, 11)].iter().zip(0..).map(|(&(entry, shape), n)| [n, u32::from(TABLE_A), entry, shape]).collect(),
        bundle: 2,
        flags,
        ..Data::default()
    };
    let object = Object { programs: vec![(5, 0xc0de)], parts: vec![] };
    let Some(mut d) = Desk::new(name, &[(0xc0de, 3, 0, data.written(), code)], &[object]) else { return false };
    persistent(&d);
    let floats = |f: [f32; 8]| f.map(f32::to_bits);
    d.write(HIGH + 0x100, &[0, 70, 71, 72, 73]);
    d.write(HIGH + 0x200, &[0, 0, 80, 81, 82]);
    d.write(HIGH + 0x300, &floats([0.0, 0.5, 0.0, 0.0, 9.25, 0.0, 0.0, 0.0]));
    d.write(HIGH + 0x400, &floats([0.0, 0.0, 10.5, 0.0, 0.0, 0.0, 0.0, 0.0]));
    d.write(HIGH + 0x500, &[0, 0, 0, 210, 211]);
    d.write(HIGH + 0x1000, &[200, 201]);
    d.write(HIGH + 0x1100, &[220, 221, 222]);
    // A view of a draw's own buffer, with no short address (its memory is shown in place): its cell decodes it, and the
    // table's word must use that decoding rather than decode the record again.
    crate::system::pieces::open_with(&d.gpu.device).expect("pieces of memory");
    let piece = crate::system::pieces::new(1 << 20, 0).expect("a piece of memory") as u64;
    let transient_at = piece + 0x100;
    // SAFETY: the piece is ours and is large enough.
    unsafe { std::ptr::copy_nonoverlapping([111u32, 222, 333].as_ptr().cast::<u8>(), transient_at as *mut u8, 12) };
    d.r.space.show(transient_at, 12, Wants::Always("a test's own view")).expect("shown");
    assert!(d.r.space.is_shown(transient_at));
    assert!(d.r.space.short(transient_at, 12).is_none(), "the view should need a slot of the ring");
    let own_record = d.m.of(
        super::super::records::of_object(false, Name::of(api::buffer(transient_at, 12)), None, super::super::records::NOWHERE)
            .expect("a record of the view"),
    );
    d.bind(0, 8, own_record);
    // The first table is put together for the draw, the second is a run of persistent records from number 20 on.
    let a = d.layout(9, &[(3, 1), (4, 3), (5, 2), (6, 7), (8, 8)], &[], &[(1, 0), (2, 4), (9, 5), (11, 6)]);
    let b = d.layout(3, &[(3, 0), (3, 1), (3, 2)], &[], &[]);
    let program = d.m.take(0x130);
    [0xffu8, 0xff, TABLE_A, TABLE_B].iter().enumerate().for_each(|(i, s)| put(program + 0x108 + i, *s));
    put(program + 0xe8 + 16, a);
    put(program + 0xe8 + 24, b);
    put(program + 0x10e, [CONSTANTS, 4]);
    put(program + 0x110, [ROOT_SRV, 1]);
    put(program + 0x112, [ROOT_UAV, 1]);
    put(program + 0x120, 1usize);
    d.set(at::PROGRAM, program);
    [(3, 7), (4, 8), (5, 9), (6, 10)].iter().for_each(|&(slot, record)| d.bind(0, slot, d.record(record)));
    d.arena_words(0x40, &[11, 12, 13, 14]);
    d.arena_words(0x100, &[0, 0, 0, 42]);
    d.arena_words(0x200, &[0, 0, 0, 0, 0, 52]);
    d.constants(1, ARENA + 0x40, 16);
    // (The engine's own code names the arena by the processor's address in places.)
    d.constants(2, d.arena as u64 + 0x100, 16);
    d.constants(9, ARENA + 0x200, 64);
    let (ready, constants, shader, unordered) = Pipe::Compute.values();
    d.set(ready + 24, d.record(20) as u64 + 0x7000_0000_0000);
    d.set(constants, [1u32, 2, 1234, 4]);
    d.set(shader, HIGH + 0x204);
    d.set(unordered, RESULTS);

    let transient_before = d.r.views.transient_count();
    // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
    unsafe { d.rec.dispatch([1, 1, 1], None) };
    // (Nothing is bound to the slot of entry 6, and the engine has no null for it here: zero.)
    let mut want = [1234, 12, 72, 52, 200, 211, 222, 80, 42, 9.25f32.to_bits(), 0.5f32.to_bits(), 10.5f32.to_bits(), 80, 0, 1, 71, 81, 9.25f32.to_bits(), 111];
    assert_eq!(d.results(want.len()), want);
    assert_eq!(d.r.views.transient_count(), transient_before, "a cell's decoded view is reused by the table's word");
    assert_eq!((d.ran.lock().unwrap().tokens.len(), d.count(|c| &c.lists), d.count(|c| &c.dispatches)), (1, 1, 1));

    // The same again: nothing is put together anew but what a new list has to have.
    unsafe {
        d.rec.dispatch([1, 1, 1], None);
        d.rec.tell();
        let before = [&d.r.counts.tables, &d.r.counts.table_words, &d.r.counts.runs].map(|c| c.load(Relaxed));
        d.rec.dispatch([1, 1, 1], None);
        d.rec.tell();
        assert_eq!([&d.r.counts.tables, &d.r.counts.table_words, &d.r.counts.runs].map(|c| c.load(Relaxed)), before);
        // Other constants for the next one: the table is another, and only it. (It writes where the others did, in the same list: the engine
        // says so between them, else the card may run them side by side and any of them can be the last to write.)
        d.rec.tracker.memory();
        d.arena_words(0x300, &[0, 99]);
        d.constants(1, ARENA + 0x300, 16);
        d.raise(engine::table_bits(2));
        d.set(constants + 8, 77u32);
        d.rec.dispatch([1, 1, 1], None);
        d.rec.tell();
        assert_eq!(d.count(|c| &c.tables), before[0] + 1);
    }
    (want[0], want[1]) = (77, 99);
    assert_eq!(d.results(want.len()), want);

    // A wait the engine puts into its list ends ours: what comes is another, of the same list of its.
    unsafe {
        d.rec.end();
        d.set(constants + 8, 78u32);
        d.rec.dispatch([1, 1, 1], None);
        want[0] = 78;
        assert_eq!(d.results(want.len()), want);
        let tokens = d.ran.lock().unwrap().tokens.clone();
        assert!(tokens.len() > 2 && tokens.iter().all(|t| *t == tokens[0]), "{tokens:x?}");
    }

    // The number of groups by an address of the card's: none is a dispatch of nothing.
    d.write(HIGH + 0x2000, &[0, 1, 1, 1, 1, 1]);
    let looks = crate::render::sheet::Programs::new(&d.gpu.device).unwrap();
    listing::begin(&d.gpu.device, &looks).unwrap();
    unsafe {
        d.set(constants + 8, 79u32);
        d.rec.dispatch([0; 3], Some(HIGH + 0x2000));
        assert_eq!(d.results(want.len()), want);
        d.rec.dispatch([0; 3], Some(HIGH + 0x200c));
        want[0] = 79;
        assert_eq!(d.results(want.len()), want);
        // What rests is written down as well, though its copy has just ended the list. (30 Dec 2026: a panic, in the one frame a scene asked a sheet of.)
        d.rec.end();
        d.rec.write_down(Pipe::Compute, "LEFT OUT (a test rests)", None, None, None);
    }
    // (And both are in the list of the frame, with the numbers the card used.)
    let list = listing::end().unwrap().text().unwrap();
    assert!(list.contains("LEFT OUT (a test rests)"), "{list}");
    let mut lines: Vec<&str> = list.lines().collect();
    // (First the lists in the order they ran in: each dispatch had one to itself.)
    let ran = lines.remove(0).strip_prefix("RAN ").unwrap();
    // (What tests beside this one did meanwhile is in it as well.)
    lines.retain(|l| l.contains(&format!("dispatch at {:#x}", HIGH + 0x2000)) || l.contains(&format!("dispatch at {:#x}", HIGH + 0x200c)));
    assert_eq!(lines.len(), 2, "{list}");
    let ours: Vec<&str> = lines.iter().map(|l| l.split('.').next().unwrap()).collect();
    assert_eq!(ran.split(' ').filter(|n| ours.contains(n)).collect::<Vec<_>>(), ours);
    let bytes = d.r.bytes_at(HIGH + 0x2000, 24);
    assert!(bytes.starts_with("     0: 00000000 00000001 00000001 00000001 | 0.000000e0 1.4") && bytes.lines().count() == 2, "{bytes}");
    for (line, end) in lines.iter().zip([format!("dispatch at {:#x}", HIGH + 0x2000), format!("dispatch at {:#x}", HIGH + 0x200c)]) {
        assert!(line.contains(" cs=") && line.contains(&end), "{line}");
    }
    assert!(lines[0].ends_with(" ARGS [0, 1, 1]") && lines[1].ends_with(" ARGS [1, 1, 1]"), "{list}");
    println!("{list}");
    // Constants that begin between two multiples of 256, as in the game's files: read by their address, and from one copy both as a root
    // view and through a slot, for as long as nobody writes them.
    let between = HIGH + 0x1250;
    d.write(between, &[600, 601, 602, 603, 604, 605]);
    d.r.views.describe(23, &Says::Constant { address: between, size: 64 });
    put(d.record(23), constant_record(between, 64));
    [1, 2, 9].iter().for_each(|&slot| d.bind(2, slot, d.record(23)));
    d.raise(engine::table_bits(2));
    unsafe { d.rec.dispatch([1, 1, 1], None) };
    (want[1], want[8], want[3]) = (601, 603, 605);
    assert_eq!(d.results(want.len()), want);
    assert_eq!((d.r.kept.numbers(), d.count(|c| &c.beside)), ((1, 0, 0), 0));
    // (`results` ran the list: the next one asks again.)
    for (n, first) in [600u32, 610].into_iter().enumerate() {
        d.write(between, &[first, first + 1, first + 2, first + 3, first + 4, first + 5]);
        d.raise(engine::table_bits(2));
        unsafe { d.rec.dispatch([1, 1, 1], None) };
        (want[1], want[8], want[3]) = (first + 1, first + 3, first + 5);
        assert_eq!(d.results(want.len()), want);
        assert_eq!((d.r.kept.numbers(), d.count(|c| &c.beside)), ((1, n as u64 + 1, 0), 0));
    }
    // Constants in the title's own memory, which has no short address: a draw's own (one copy for the list), and those a record keeps.
    let own = d.m.take(3 << 16).next_multiple_of(1 << 16);
    put(own + 0x50, [700u32, 701, 702, 703, 704, 705]);
    put(own + 0x150, [800u32, 801, 802, 803, 804, 805]);
    [1, 2, 9].iter().for_each(|&slot| d.constants(slot, own as u64 + 0x50, 64));
    d.raise(engine::table_bits(2));
    unsafe { d.rec.dispatch([1, 1, 1], None) };
    (want[1], want[8], want[3]) = (701, 703, 705);
    assert_eq!(d.results(want.len()), want);
    assert_eq!((d.count(|c| &c.beside), d.count(|c| &c.beside_bytes)), (1, 64));
    put(d.record(24), constant_record(own as u64 + 0x150, 64));
    d.r.views.describe(24, &Says::Constant { address: own as u64 + 0x150, size: 64 });
    // (Copied with the record: what the engine does there afterwards belongs to another.)
    put(own + 0x150, [0u32; 6]);
    [1, 2, 9].iter().for_each(|&slot| d.bind(2, slot, d.record(24)));
    d.raise(engine::table_bits(2));
    unsafe { d.rec.dispatch([1, 1, 1], None) };
    (want[1], want[8], want[3]) = (801, 803, 805);
    assert_eq!(d.results(want.len()), want);
    assert_eq!((d.count(|c| &c.beside), d.r.kept.numbers().0), (1, 1));
    // The engine's own record for no constants, copied into a slot: nought, and nothing is said about it.
    let none = [u32::from_le_bytes(*b"vVIE"), 0x17ae, 1, 0, 0, 0, 0, 0];
    let engines = d.m.of(none);
    put(d.r.engine.nulls[2], engines);
    put(d.record(25), none);
    unsafe { d.r.views.record(25, d.record(25) as u64) };
    [1, 2, 9].iter().for_each(|&slot| d.bind(2, slot, d.record(25)));
    d.raise(engine::table_bits(2));
    unsafe { d.rec.dispatch([1, 1, 1], None) };
    (want[1], want[8], want[3]) = (0, 0, 0);
    assert_eq!(d.results(want.len()), want);
    d.rec.segment();
    // What a segment has sent counts as its own until it is over: a later list of it waits for none of that.
    assert_eq!(d.rec.mine(), None);
    // SAFETY: as above.
    assert!(unsafe { d.rec.aside(&[], |_| ()) && d.rec.begin() });
    let first = d.rec.first.expect("one was sent");
    assert!(first <= d.rec.began && d.rec.mine() == Some(first));
    d.rec.segment();
    assert_eq!((d.rec.first, d.rec.mine()), (None, None));
    d.r.frame();
    d.quiet();
    true
}

/// The same program finds its two tables at each other's slots in the same list, though neither table is another one: what was put together
/// for the first call must not answer for the second.
#[test]
fn tables_that_change_places_show_what_they_hold_now() {
    let Some(code) = compiled("cs_6_6", &format!("#define raw plain_raw\n{FINDS}{READS}")) else { return };
    let data = Data {
        stage: COMPUTE,
        words: vec![
            [0, u32::from(CONSTANTS), FROM_CONSTANTS, 2],
            [1, u32::from(TABLE_A), TABLE, 0],
            [2, u32::from(TABLE_B), TABLE, 0],
            [4, 0, SHIFTS, 0],
            [5, u32::from(CONSTANTS), FROM_CONSTANTS, 0],
        ],
        roots: [vec![128], vec![ROOT_SRV, 252, 253, 128], vec![ROOT_UAV]],
        slot_views: vec![[u32::from(TABLE_A), 5], [u32::from(TABLE_B), 2]],
        cbvs: vec![[128, u32::from(TABLE_A), 4]],
        raw_srvs: vec![[128, u32::from(TABLE_A), 3, 0]],
        srvs: [(2, 10), (2, 10), (7, 10), (1, 11), (2, 10), (3, 11)].iter().zip(0..).map(|(&(entry, shape), n)| [n, u32::from(TABLE_A), entry, shape]).collect(),
        bundle: 2,
        ..Data::default()
    };
    let object = Object { programs: vec![(5, 0xc0de)], parts: vec![] };
    let Some(mut d) = Desk::new("tables-change-places", &[(0xc0de, 3, 0, data.written(), code)], &[object]) else { return };
    persistent(&d);
    d.write(HIGH + 0x100, &[0, 70, 71, 72, 73]);
    d.write(HIGH + 0x200, &[0, 0, 80, 81, 82]);
    d.write(HIGH + 0x300, &[0, 0.5f32.to_bits(), 0, 0, 9.25f32.to_bits(), 0, 0, 0]);
    d.write(HIGH + 0x400, &[0, 0, 10.5f32.to_bits(), 0, 0, 0, 0, 0]);
    d.write(HIGH + 0x500, &[0, 0, 0, 210, 211]);
    d.write(HIGH + 0x1000, &[200, 201]);
    d.write(HIGH + 0x1100, &[220, 221, 222]);
    let a = d.layout(8, &[(3, 1), (4, 3), (5, 2), (6, 7)], &[], &[(1, 0), (2, 4), (9, 5), (11, 6)]);
    let b = d.layout(3, &[(3, 0), (3, 1), (3, 2)], &[], &[]);
    let program = d.m.take(0x130);
    [0xffu8, 0xff, TABLE_A, TABLE_B].iter().enumerate().for_each(|(i, s)| put(program + 0x108 + i, *s));
    put(program + 0xe8 + 16, a);
    put(program + 0xe8 + 24, b);
    put(program + 0x10e, [CONSTANTS, 4]);
    put(program + 0x110, [ROOT_SRV, 1]);
    put(program + 0x112, [ROOT_UAV, 1]);
    put(program + 0x120, 1usize);
    d.set(at::PROGRAM, program);
    [(3, 7), (4, 8), (5, 9), (6, 10)].iter().for_each(|&(slot, record)| d.bind(0, slot, d.record(record)));
    d.arena_words(0x40, &[11, 12, 13, 14]);
    d.arena_words(0x100, &[0, 0, 0, 42]);
    d.arena_words(0x200, &[0, 0, 0, 0, 0, 52]);
    d.constants(1, ARENA + 0x40, 16);
    d.constants(2, d.arena as u64 + 0x100, 16);
    d.constants(9, ARENA + 0x200, 64);
    let (ready, constants, shader, unordered) = Pipe::Compute.values();
    d.set(ready + 24, d.record(20) as u64 + 0x7000_0000_0000);
    d.set(constants, [1u32, 2, 1234, 4]);
    d.set(shader, HIGH + 0x204);
    d.set(unordered, RESULTS);
    // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
    unsafe {
        d.rec.dispatch([1, 1, 1], None);
        // Swap which root slot (0/1) names table a and table b. Layouts, ready tables and their stamps stay the same.
        put(program + 0x108 + 2, TABLE_B);
        put(program + 0x108 + 3, TABLE_A);
        d.rec.tracker.memory();
        d.rec.dispatch([1, 1, 1], None);
    }
    let same_list = d.results(18);
    // SAFETY: as above; a fresh list resolves the swapped mapping without any cached run.
    unsafe { d.rec.dispatch([1, 1, 1], None) };
    let fresh_list = d.results(18);
    assert_eq!(same_list, fresh_list, "a list goes on with what a new one would show");
    d.rec.segment();
    d.r.frame();
}

#[test]
fn a_plain_table_word_reuses_the_cell_view_and_rejects_a_stale_one() {
    let Some(code) = compiled("cs_6_6", "RWByteAddressBuffer o : register(u4, space1); [numthreads(1,1,1)] void main() { o.Store(0, 0); }") else { return };
    let data = Data::of(COMPUTE).written();
    let object = Object { programs: vec![(5, 0xc0de)], parts: vec![] };
    let Some(mut d) = Desk::new("words", &[(0xc0de, 3, 0, data, code)], &[object]) else { return };
    crate::system::pieces::open_with(&d.gpu.device).expect("pieces of memory");
    let piece = crate::system::pieces::new(1 << 20, 0).expect("a piece of memory") as u64;
    let shown = |d: &mut Desk, at: u64, bytes: [u32; 3]| {
        // SAFETY: the piece is ours and is large enough.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<u8>(), at as *mut u8, 12) };
        d.r.space.show(at, 12, Wants::Always("a test's own view")).expect("shown");
        assert!(d.r.space.short(at, 12).is_none(), "no short address");
        d.m.of(
            super::super::records::of_object(false, Name::of(api::buffer(at, 12)), None, super::super::records::NOWHERE)
                .expect("a record of the view"),
        )
    };
    let first = shown(&mut d, piece + 0x100, [111, 222, 333]) as u64;
    let second = shown(&mut d, piece + 0x200, [444, 555, 666]) as u64;
    // A table put together for the draw, with no numbered or halved entries: `words` takes its plain loop.
    d.rec.tables[1][0] = Table { run: NONE, cells: vec![Cell { record: first, known: false, ..EMPTY }], stamp: 1, ..Default::default() };
    let plan = Plan { slot_entries: Vec::new(), slot_ranges: Vec::new(), slot_index: Default::default(), system: None, heap_views: None, stages: Vec::new(), dwords: 0 };
    let stage = StagePlan {
        stage: super::super::desc::Stage::Compute,
        words: None,
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_cbvs: Vec::new(),
        cbvs: Vec::new(),
        raw_srvs: Vec::new(),
        structures: Vec::new(),
        pool: None,
        srvs: Vec::new(),
        uavs: Vec::new(),
        samplers: Vec::new(),
        halves: Vec::new(),
        half_ranges: Vec::new(),
        halves_index: Default::default(),
    };
    let before = d.r.views.transient_count();
    // SAFETY: the table and plan are ours, and the recorder records on this thread.
    let _at = unsafe { d.rec.words(1, 0, 0, false, &plan, 0, &stage) };
    assert_ne!(d.rec.tables[1][0].cells[0].slot, NONE);
    assert_eq!(d.r.views.transient_count(), before, "the cell's decoded view is reused by the plain table word");
    // A view decoded for another record must not be taken for this one.
    let v = match unsafe { d.r.views.raw_view(first) } {
        RawView::Buffer(v) => v,
        RawView::None | RawView::Other => panic!("the record is a buffer view"),
    };
    d.rec.last_view = Some((first, v));
    let cell = Cell { record: second, slot: NONE, short: 0, va: 0, known: true };
    // SAFETY: this cell's record is valid and the recorder records on this thread.
    let slot = unsafe { d.rec.slot_of_cell(1, 0, 0, cell) };
    assert_ne!(slot, NONE);
    assert_eq!(d.r.views.transient_count(), before + 1, "a stale view is not reused");
}

const PLACES: &str = "
    cbuffer W : register(b0) { uint4 w[1]; };
    struct I { float2 at : POSITION; float4 colour : COLOR; };
    struct O { float4 at : SV_Position; float4 colour : TEXCOORD0; };
    O main(I i) { O o; o.at = float4(i.at, asfloat(w[0].x), 1); o.colour = i.colour; return o; }";
const COLOURS: &str = "
    cbuffer W : register(b0) { uint4 w[1]; };
    float4 main(float4 at : SV_Position, float4 colour : TEXCOORD0) : SV_Target {
        #ifdef QUAD
        if ((w[0].y >> ((uint(at.x) & 1) | (uint(at.y) & 1) << 1) & 1) == 0) discard;
        #endif
        return colour + float4(asfloat(plain_raw(entry(w[0].x, 0), 0)), 0, 0, 0); }";
/// Shows the depth it is tested against.
const SHOWS_DEPTH: &str = "
    Texture2D<float> depth : register(t0, space2);
    float4 main(float4 at : SV_Position, float4 colour : TEXCOORD0) : SV_Target { return float4(depth[uint2(at.xy)].xxx, 1); }";
const READS_PICTURE: &str = "
    Texture2D<float4> picture : register(t0, space2);
    RWByteAddressBuffer o : register(u4, space1);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) {
        uint4 c = uint4(picture[p] * 255 + 0.5);
        o.Store(4 * (p.y * 8 + p.x), c.x | c.y << 8 | c.z << 16 | c.w << 24); }";
const WRITES_PICTURE: &str = "
    RWTexture2D<unorm float4> picture : register(u0, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) { picture[p] = float4(p.x / 255.0, p.y / 255.0, 0, 1); }";

const RED: u32 = 0xff00_00ff;
const GREEN: u32 = 0xff00_ff00;
const BLUE: u32 = 0xffff_0000;
const MAGENTA: u32 = 0xffff_00ff;

/// A pipeline of the test: the console's topology, the pixel program, whether depth is written (else tested: at least as near as what is
/// there), whether it has bounds.
fn drawing(topology: u32, pixel: u64, writes: bool) -> Object {
    let mut inputs = words(&[2]);
    for (name, rest) in [(&b"POSITION\0"[..], [0, 16, 0, 0, 0, 0]), (b"COLOR\0", [0, 2, 1, 0, 0, 0])] {
        inputs.extend(words(&[name.len() as u32]));
        inputs.extend(name);
        inputs.extend(words(&rest));
    }
    Object {
        programs: vec![(0, 0x51), (1, pixel)],
        parts: vec![
            (10, words(&[3, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0])),
            (12, inputs),
            (14, words(&[topology])),
            (15, words(&[28, 0, 0, 0, 0, 0, 0, 0, 1])),
            (16, words(&[40])),
            (21, words(&[1, u32::from(writes), if writes { 8 } else { 7 }, 0, 0xffff, 1, 1, 1, 8, 1, 1, 1, 8, 1, 0])),
        ],
    }
}

/// Draws of every kind into one picture, read by a dispatch after a barrier of the engine's.
#[test]
fn draws_of_every_kind_make_the_picture_they_should() {
    let _one = crate::render::rr::MEASURES.lock().unwrap_or_else(|e| e.into_inner());
    let quad = format!("#define QUAD\n{FINDS}{COLOURS}");
    let sources = [("vs_6_0", PLACES), ("ps_6_6", &format!("{FINDS}{COLOURS}")), ("ps_6_6", &quad), ("ps_6_0", SHOWS_DEPTH), ("cs_6_0", READS_PICTURE), ("cs_6_0", WRITES_PICTURE)];
    let code: Vec<_> = sources.iter().map_while(|(profile, source)| compiled(profile, source)).collect();
    let Ok([places, colours, masked, shows, picture, writes]) = <[Vec<u8>; 6]>::try_from(code) else { return };
    let table = [0, u32::from(TABLE_A), TABLE, 0];
    let system = [vec![], vec![252, 253], vec![]];
    let a = u32::from(TABLE_A);
    let programs = [
        (0x51, 1, 0, Data { words: vec![[0, u32::from(CONSTANTS), FROM_CONSTANTS, 1]], ..Data::of(VERTEX) }.written(), places),
        (0x52, 2, 0, Data { words: vec![table], roots: system.clone(), ..Data::of(PIXEL) }.written(), colours),
        (0x52, 0, 0, Data { words: vec![table, [1, 0, MASK, 0]], roots: system, ..Data::of(PIXEL) }.written(), masked),
        (0x53, 2, 0, Data { srvs: vec![[0, a, 1, 2]], ..Data::of(PIXEL) }.written(), shows),
        (0x54, 3, 0, Data { srvs: vec![[0, a, 0, 2]], roots: [vec![], vec![], vec![ROOT_UAV]], ..Data::of(COMPUTE) }.written(), picture),
        (0x55, 3, 0, Data { uavs: vec![[0, a, 1, 2]], ..Data::of(COMPUTE) }.written(), writes),
    ];
    let objects = [
        drawing(19, 0x52, true),
        drawing(32, 0x52, true),
        drawing(3, 0x52, true),
        drawing(3, 0x53, false),
        Object { programs: vec![(5, 0x54)], parts: vec![] },
        Object { programs: vec![(5, 0x55)], parts: vec![] },
    ];
    let Some(mut d) = Desk::new("draws", &programs, &objects) else { return };
    // The engine's records of pipelines: made (its sign), and the API's object.
    let pipelines: Vec<usize> = (1..=4usize)
        .map(|object| {
            let p = d.m.take(0x40);
            put(p + 0x1d, 0x80u8);
            put(p + 0x38, object);
            p
        })
        .collect();
    // Both kinds of programs have one table: constants, a texture or two.
    let of_draws = d.layout(2, &[(4, 1)], &[], &[(1, 0)]);
    let of_dispatches = d.layout(2, &[(6, 0)], &[(2, 1)], &[]);
    let layout = d.m.take(0x90);
    put(layout + 0x30, of_draws);
    put(layout + 0x50, [TABLE_A, 0xff, 0xff, 0xff]);
    put(layout + 0x56, [CONSTANTS, 2]);
    // (Looked up, the pipeline is the one for triangles.)
    put(layout + 0x80, pipelines[2]);
    d.set(at::LAYOUT, layout);
    let compute = [5usize, 6].map(|object| {
        let p = d.m.take(0x130);
        put(p + 0xe8, of_dispatches);
        put(p + 0x108, [TABLE_A, 0xff, 0xff, 0xff]);
        put(p + 0x112, [ROOT_UAV, 1]);
        put(p + 0x120, object);
        p
    });
    d.set(Pipe::Compute.values().3, RESULTS);

    // The pictures: what the draws go to, their depth, and one a dispatch writes.
    let shape = |format, flags| [3, 0, 0, 0, 8, 0, 8, 1 | 1 << 16, format, 1, 0, 0, flags, 0u32];
    let [colour, depth, other] = [(28, TARGET), (40, DEPTH), (28, UNORDERED)].map(|(format, flags)| api::plain(shape(format, flags), 0));
    let onto = d.onto(0, colour, false, None);
    let deep = d.onto(0, depth, true, None);
    // Tested only: bit 0 of the third word.
    let tested = d.onto(0, depth, true, Some([40, 3, 1, 0, 0, 0]));
    d.r.views.own(30, colour, &shape(28, TARGET), None, false);
    d.r.views.own(31, depth, &shape(40, DEPTH), Some(&[41, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0]), false);
    d.r.views.own(32, other, &shape(28, UNORDERED), Some(&[28, 4, 0, 0, 0, 0, 0, 0, 0, 0]), true);
    d.r.views.own(33, other, &shape(28, UNORDERED), None, false);
    d.set(at::TARGETS, onto);
    d.set(at::TARGET_COUNT, 1u32);
    d.set(at::DEPTH, deep);
    d.set(at::VIEWPORT, [0f32, 0.0, 8.0, 8.0, 0.0, 1.0]);

    // Vertices: three corners of all of it, four of its left half, a triangle over all of it.
    let places: [[f32; 2]; 10] =
        [[-1.0, 1.0], [-1.0, -1.0], [1.0, 1.0], [-1.0, 1.0], [0.0, 1.0], [0.0, -1.0], [-1.0, -1.0], [-1.0, 1.0], [3.0, 1.0], [-1.0, -3.0]];
    let colours = |n| [f32::from(n < 3), f32::from((3..7).contains(&n)), f32::from(n >= 7), 1.0];
    d.write(HIGH, &places.concat().iter().map(|f| f.to_bits()).collect::<Vec<_>>());
    d.write(HIGH + 0x100, &(0..10).flat_map(colours).map(f32::to_bits).collect::<Vec<_>>());
    d.write(HIGH + 0x400, &[1 << 16, 2, 2 | 3 << 16]);
    d.write(HIGH + 0x500, &[8 << 16 | 7, 9]);
    let buffer = |d: &mut Desk, address: u64, count: u32, stride: u16| {
        let o = d.m.take(0x40);
        put(o + 0x38, address);
        put(o + 8, count);
        // (Some engine buffers have more in the bits above.)
        put(o + 0xc, stride | 0x3000);
        o
    };
    let (of_places, of_colours) = (buffer(&mut d, HIGH, 10, 8), buffer(&mut d, HIGH + 0x80, 288, 1));
    // A place with nothing in it: the engine moves the rest up. The colours begin 128 bytes into their buffer.
    d.set(at::VERTEX, [of_places, 0, of_colours]);
    d.set(at::VERTEX_COUNT, 3u32);
    d.set(at::VERTEX_PLACE, [8u64, 0, 0x80 << 32 | 16]);
    let quads = buffer(&mut d, HIGH + 0x400, 6, 2);
    put(d.r.engine.quad_indices, quads);
    let own = buffer(&mut d, HIGH + 0x500, 3, 2);
    d.set(at::INDEX, own);
    d.arena_words(0x40, &[0f32.to_bits()]);
    d.arena_words(0x80, &[1f32.to_bits()]);
    d.constants(1, ARENA + 0x40, 16);
    d.bind(0, 4, d.record(31));
    let constants = Pipe::Graphics.values().1;
    let rows = |d: &Desk, from: i32, to: i32| d.set(at::SCISSOR, [0, from, 8, to - from]);

    // SAFETY: the context is as the engine leaves it before each draw, and this is its thread.
    unsafe {
        d.set(constants, [0u32, 0.6f32.to_bits()]);
        // All of it red, by three corners; wider than the viewport, as passes leave it that want no scissor.
        d.set(at::SCISSOR, [0i32, 0, 16384, 16384]);
        d.set(at::PIPELINE, pipelines[0]);
        d.set(at::TOPOLOGY, engine::RECTANGLES);
        d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 0 });
        // (Before this one and the next three the light under skin is measured, as if the draws of it had just ended: each begins a list of its own
        // in its midst, and draws the same.)
        let skin = |d: &mut Desk| d.rec.skin_was_drawn();
        skin(&mut d);
        // The left half green, by four.
        d.set(at::PIPELINE, pipelines[1]);
        d.set(at::TOPOLOGY, engine::QUADS);
        d.rec.draw(Work::Vertices { count: 4, instances: 1, first: 3 });
        // Two rows blue, by indices, with the pipeline looked up.
        d.set(at::PIPELINE, 0usize);
        d.set(at::TOPOLOGY, 4u8);
        d.raise(engine::PIPELINE);
        rows(&d, 0, 2);
        skin(&mut d);
        d.rec.draw(Work::Indices { count: 3, instances: 1, first: 0, base: 0 });
        // Two rows with other constants, by arguments of the card's.
        d.write(HIGH + 0x600, &[3, 1, 7, 0]);
        d.constants(1, ARENA + 0x80, 16);
        d.raise(engine::table_bits(0));
        rows(&d, 6, 8);
        skin(&mut d);
        d.rec.draw(Work::Indirect { kind: 0, address: HIGH + 0x600 });
        // In two more only the second pixel of each four.
        d.set(at::QUAD_MASK, 0xffff_0000u64);
        rows(&d, 4, 6);
        skin(&mut d);
        d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 7 });
        // None of them: nothing to draw.
        d.set(at::QUAD_MASK, 0u64);
        d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 7 });
        assert_eq!(d.count(|c| &c.masked), 1);
        d.set(at::QUAD_MASK, u64::MAX);
        // The depth there is out of these bounds: nothing.
        d.set(at::DEPTH_STATE, 1u16);
        d.set(at::DEPTH_BOUNDS, [0.75f32, 1.0]);
        rows(&d, 0, 8);
        d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 7 });
        d.set(at::DEPTH_STATE, 0u16);
        // The depth on the picture where it is tested against: in the two last columns. (This one and the next are written down.)
        let looks = crate::render::sheet::Programs::new(&d.gpu.device).unwrap();
        listing::begin(&d.gpu.device, &looks).unwrap();
        d.set(at::DEPTH, tested);
        d.set(at::PIPELINE, pipelines[3]);
        d.raise(engine::PIPELINE | engine::TARGETS);
        d.set(at::SCISSOR, [6i32, 0, 2, 8]);
        d.set(constants, [0u32, 0.75f32.to_bits()]);
        d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 7 });
        // Farther than what is there: nothing.
        d.set(at::SCISSOR, [0i32, 0, 8, 8]);
        d.set(constants, [0u32, 0.25f32.to_bits()]);
        d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 7 });
    }
    d.rec.tell();
    assert_eq!((d.count(|c| &c.draws), d.count(|c| &c.left_out)), (8, 1), "{}", d.r.line());
    let mut want = [[0u32; 8]; 8];
    for (y, row) in want.iter_mut().enumerate() {
        for (x, p) in row.iter_mut().enumerate() {
            *p = match (x, y) {
                // (0.6 of 255.)
                (6.., _) => 0xff99_9999,
                (_, 0..2) => BLUE,
                (_, 6..) => MAGENTA,
                (_, 4..6) if x & 1 == 1 && y & 1 == 0 => MAGENTA,
                (0..4, _) => GREEN,
                _ => RED,
            };
        }
    }

    // A dispatch reads the picture: the engine says so first, by a record among its barriers.
    let barrier = |d: &mut Desk, object: usize, from: u32, to: u32| {
        let record = d.m.take(64);
        put(record + 0x10, [from, to]);
        put(record + 0x18, object);
        put(record + 0x20, [u32::MAX, 0, 0, 0, 0, 0]);
        let b = engine::GRAPHICS_BLOCK;
        d.set(b + block::GROUPS, [1u32, 1]);
        d.set(b + block::GROUPS + 8, record);
        d.set(b + block::GROUP_COUNT, 1u32);
    };
    let picture = |d: &mut Desk, slot: u32| {
        d.set(at::PROGRAM, compute[0]);
        d.bind(0, 6, d.record(slot));
        d.raise(engine::table_bits(0));
        // SAFETY: as above.
        unsafe { d.rec.dispatch([1, 1, 1], None) };
        let all = d.results(64);
        <[[u32; 8]; 8]>::try_from(all.chunks(8).map(|r| r.try_into().unwrap()).collect::<Vec<_>>()).unwrap()
    };
    barrier(&mut d, colour, 2, 6);
    let got = picture(&mut d, 30);
    assert_eq!(got, want, "{got:08x?}");
    // The list's end is written down too: what became of the draws, and what is in the textures behind them.
    let listing = listing::end().unwrap();
    // SAFETY: as above.
    assert!(unsafe { d.rec.aside(&[], |list| listing.resolve(list, &d.gpu.device)) });
    assert_eq!(d.results(1).len(), 1);
    let line = d.r.textures.of(0xb000, &[2, 0, 0, 0, 64, 0, 1, 1 | 1 << 16, 10, 1, 0, 0, UNORDERED, 0]).expect("a texture of one dimension");
    let views: ID3D12DescriptorHeap = unsafe {
        let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() };
        d.gpu.device.CreateDescriptorHeap(&desc).unwrap()
    };
    let at = unsafe { views.GetCPUDescriptorHandleForHeapStart() };
    assert!(crate::render::sheet::look_at(&d.gpu.device, &line, at).is_none(), "no picture of it");
    let list = listing.text().unwrap();
    println!("{list}");
    let counts: Vec<&str> = list.lines().filter_map(|l| l.split(" COUNTS ").nth(1)).collect();
    assert_eq!(counts, ["vertices 3 groups 0 triangles 1 clipped 1 pixels 16", "vertices 3 groups 0 triangles 1 clipped 1 pixels 0"], "{list}");
    let left = |object: usize| {
        let name = format!(" LEFT tex{}: ", d.r.textures.get(object).unwrap().id);
        list.lines().find_map(|l| l.split(&name).nth(1)).unwrap_or_else(|| panic!("{name}: {list}"))
    };
    assert!(left(colour).starts_with("least [0.0, 0.0, 0.0] greatest [1.0, 1.0, 1.0] mean "), "{list}");
    // First stand the lists in the order they ran in, those of the frame alone: here it is one.
    let ran = list.lines().next().and_then(|l| l.strip_prefix("RAN ")).unwrap();
    assert!(list.lines().skip(1).all(|l| l.starts_with(&format!("{ran}.")) || l.starts_with(&format!("{ran} LEFT "))), "{list}");

    // Another list: the target is one again without a word of the engine's, and what a dispatch wrote is read by the next.
    unsafe {
        d.set(at::DEPTH, deep);
        d.set(at::PIPELINE, pipelines[0]);
        d.set(at::TOPOLOGY, engine::RECTANGLES);
        d.raise(engine::PIPELINE | engine::TARGETS);
        d.set(at::SCISSOR, [0i32, 0, 8, 1]);
        d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 0 });
        want[0] = [RED; 8];
        barrier(&mut d, colour, 2, 6);
        assert_eq!(picture(&mut d, 30), want);

        // Nothing was done with the other one so far: it takes no memory, and its views show nothing. A barrier for programs that read it
        // changes nothing of that; when some are to write it, it is there, and in the views that were written before.
        assert!(d.r.textures.get(other).is_none() && d.r.textures.get(colour).is_some());
        assert_eq!(picture(&mut d, 33), [[0; 8]; 8]);
        d.rec.first_use(other, [0xffff; 3], false);
        assert!(d.r.textures.get(other).is_none());
        println!("{}", d.r.views.line());
        d.rec.first_use(other, [0xffff; 3], true);
        assert!(d.r.textures.get(other).is_some_and(|t| t.bytes >= 4 * 64));
        println!("{}\n{}", d.r.views.line(), d.r.textures.line());
        d.set(at::PROGRAM, compute[1]);
        d.bind(1, 2, d.record(32));
        d.raise(engine::table_bits(0));
        d.rec.dispatch([1, 1, 1], None);
        barrier(&mut d, other, 3, 6);
        let got = picture(&mut d, 33);
        assert_eq!(got, std::array::from_fn(|y| std::array::from_fn(|x| 0xff00_0000 | (y as u32) << 8 | x as u32)));
    }
    d.rec.segment();
    d.r.frame();
    d.quiet();
}

/// The engine's objects of textures and buffers.
impl Desk {
    fn texture(&mut self, format: u8, flags: u32, mips: u8, rows: bool, address: u64) -> (usize, usize, [u32; 14]) {
        let shape = [3, 0, 0, 0, 8, 0, 8, 1 | u32::from(mips) << 16, u32::from(format), 1, 0, 0, flags, 0u32];
        let api = if rows { api::buffer(address, 65536) } else { api::plain(shape, address) };
        let o = self.m.take(0x90);
        put(o + 0xe, if rows { 0x100u16 } else { 0 });
        put(o + 0x10, 0x980 | if rows { 1u16 << 3 } else { 0 });
        put(o + 0x12, 1u16);
        put(o + 0x20, api);
        put(o + 0x38, [8u16, 8, 1]);
        put(o + 0x3e, [1u8, format]);
        put(o + 0x42, mips);
        (o, api, shape)
    }
    /// A view of such an object to draw into it, as the engine's device writes it.
    fn onto(&mut self, texture: usize, object: usize, depth: bool, words: Option<[u32; 6]>) -> usize {
        let (record, v) = (self.m.take(128), self.m.take(0x28));
        // SAFETY: the room there is for one.
        unsafe { super::super::targets::write(record as u64, depth, object, words.as_ref()) };
        put(v + 8, texture);
        put(v + 0x20, record);
        v
    }
    fn bytes_object(&mut self, address: u64, count: u32, stride: u16) -> usize {
        let api = api::buffer(address, 65536);
        let o = self.m.take(0x40);
        // (Its bytes begin 16 behind the resource's.)
        put(o + 0x10, 0x40u16);
        put(o + 0x14, 16u32);
        put(o + 8, count);
        put(o + 0xc, stride);
        put(o + 0x20, api);
        put(o + 0x38, address + 16);
        o
    }
    /// One end of a copy: its object (or bytes of the processor's), the two words behind it, its box and subresource.
    fn end(&mut self, kind: i32, object: usize, words: [u64; 2], area: [u32; 6], part: u32) -> usize {
        let e = self.m.take(0x40);
        put(e, kind);
        put(e + 8, object);
        put(e + 0x10, words);
        put(e + 0x20, area);
        put(e + 0x38, part);
        e
    }
    fn copy(&mut self, to: usize, from: usize) {
        // SAFETY: ends as the engine describes them; the context's thread.
        unsafe { self.rec.copy(to, from) };
    }
    fn memory(&mut self, address: u64, count: usize) -> Vec<u32> {
        self.rec.end();
        let (buffer, at) = self.r.space.place(address).expect("memory");
        self.gpu.read_buffer(buffer, at, 4 * count as u64).chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect()
    }
}

/// Clears, copies of every kind and queries.
#[test]
fn clears_copies_and_queries_do_what_the_engine_asks() {
    let sources = [("vs_6_0", PLACES.to_owned()), ("ps_6_6", format!("{FINDS}{COLOURS}")), ("cs_6_0", READS_PICTURE.to_owned())];
    let code: Vec<_> = sources.iter().map_while(|(profile, source)| compiled(profile, source)).collect();
    let Ok([places, colours, picture]) = <[Vec<u8>; 3]>::try_from(code) else { return };
    let a = u32::from(TABLE_A);
    let programs = [
        (0x51, 1, 0, Data { words: vec![[0, u32::from(CONSTANTS), FROM_CONSTANTS, 1]], ..Data::of(VERTEX) }.written(), places),
        (0x52, 2, 0, Data { words: vec![[0, a, TABLE, 0]], roots: [vec![], vec![252, 253], vec![]], ..Data::of(PIXEL) }.written(), colours),
        (0x54, 3, 0, Data { srvs: vec![[0, a, 0, 2]], roots: [vec![], vec![], vec![ROOT_UAV]], ..Data::of(COMPUTE) }.written(), picture),
    ];
    // (Tested against the depth, which has a stencil here.)
    let mut tested = drawing(19, 0x52, false);
    tested.parts.iter_mut().filter(|p| p.0 == 16).for_each(|p| p.1 = words(&[20]));
    let objects = [tested, Object { programs: vec![(5, 0x54)], parts: vec![] }];
    let Some(mut d) = Desk::new("copies", &programs, &objects) else { return };
    const FAR: u64 = 0x7_0000_0000;
    d.r.space.hold(FAR, 6 << 20).expect("memory");

    let (colour, colour_api, colour_shape) = d.texture(28, TARGET, 1, false, 0);
    let (depth, depth_api, _) = d.texture(20, DEPTH, 1, false, 0);
    let (other, other_api, other_shape) = d.texture(28, 0, 2, false, 0x9_0000_0000);
    let (rows, ..) = d.texture(28, 0, 2, true, FAR + 65536);
    // The values the engine keeps for clears: the third of its tracker.
    let tracker = d.m.take(0x200);
    put(tracker + 0x80, 2u16);
    put(tracker + 0x84 + 0xc0, [0.2f32, 0.4, 0.6, 1.0]);
    let of_depth = d.m.take(0x200);
    put(of_depth + 0x84, 0.5f32);
    put(of_depth + 0x88, 7u8);
    let trackers = d.m.of([tracker, of_depth]);
    put(d.r.engine.trackers, trackers);
    put(depth + 0x12, 2u16);
    let (onto, deep) = (d.onto(colour, colour_api, false, None), d.onto(depth, depth_api, true, None));
    // (A view through which both planes are only tested.)
    let kept = d.onto(depth, depth_api, true, Some([20, 3, 3, 0, 0, 0]));
    d.set(at::TARGETS, [onto, 0]);
    d.set(at::TARGET_COUNT, 2u32);
    d.set(at::DEPTH, deep);
    // SAFETY: the context's thread, as all below.
    unsafe { d.rec.clear(3, true, true) };
    assert_eq!(d.count(|c| &c.clears), 1);
    // Through that one nothing is cleared: neither the depth nor the stencil the draws below are tested against.
    put(of_depth + 0x84, 1f32);
    put(of_depth + 0x88, 1u8);
    d.set(at::DEPTH, kept);
    d.raise(engine::TARGETS);
    // SAFETY: as above.
    unsafe { d.rec.clear(0, true, true) };
    assert_eq!((d.count(|c| &c.clears), d.count(|c| &c.kept)), (2, 1));
    d.set(at::DEPTH, deep);
    d.raise(engine::TARGETS);

    // The answers of the draws in front of and behind that depth, by a query object of the engine's: its answers' buffer, its heap, its
    // count and kind (how many pixels), its places with three of them in use.
    let q = d.m.take(0x70);
    let answers = api::buffer(FAR, 65536);
    let used = d.m.take(0x38);
    put(used + 0x30, 3u32);
    put(q + 8, 16u32);
    put(q + 0x40, used);
    put(q + 0x58, 0x77usize);
    put(q + 0x60, answers);
    let made = d.m.take(0x40);
    put(made + 0x1d, 0x80u8);
    put(made + 0x38, 1usize);
    let of_draws = d.layout(1, &[], &[], &[(1, 0)]);
    let layout = d.m.take(0x90);
    put(layout + 0x30, of_draws);
    put(layout + 0x50, [TABLE_A, 0xff, 0xff, 0xff]);
    put(layout + 0x56, [CONSTANTS, 2]);
    d.set(at::LAYOUT, layout);
    d.set(at::PIPELINE, made);
    d.set(at::TOPOLOGY, engine::RECTANGLES);
    d.set(at::VIEWPORT, [0f32, 0.0, 8.0, 8.0, 0.0, 1.0]);
    d.set(at::TARGET_COUNT, 1u32);
    d.write(HIGH, &[-1f32, 1.0, -1.0, -1.0, 1.0, 1.0].map(f32::to_bits));
    let corners = d.m.take(0x40);
    put(corners + 0x38, HIGH);
    put(corners + 8, 48u32);
    put(corners + 0xc, 1u16);
    d.set(at::VERTEX, [corners, corners]);
    d.set(at::VERTEX_COUNT, 2u32);
    d.set(at::VERTEX_PLACE, [8u64, 0]);
    d.arena_words(0x40, &[0]);
    d.constants(1, ARENA + 0x40, 16);
    // SAFETY: as above.
    unsafe {
        for (i, z, rows) in [(0, 0.6f32, 8), (1, 0.4, 8), (2, 0.7, 3)] {
            d.set(Pipe::Graphics.values().1, [0u32, z.to_bits()]);
            d.set(at::SCISSOR, [0i32, 0, 8, rows]);
            d.rec.begin_query(q, i);
            d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 0 });
            d.rec.end_query(q, i);
            assert_eq!(get::<u32>(d.ctx + at::SEGMENT_ROOM), i + 100);
        }
        d.rec.resolve_queries(q);
    }
    assert_eq!(d.memory(FAR, 6), [24, 0, 0, 0, 64, 0], "{}", d.r.line());

    // Rows of the processor's into the target, all of it and a part.
    let first: Vec<u32> = (0..64).map(|i| 0xff00_0000 | i).collect();
    let from = d.end(1, first.as_ptr() as usize, [0, 32], [0; 6], 0);
    let to = d.end(0, colour, [0; 2], [0, 0, 0, 8, 8, 1], 0);
    d.copy(to, from);
    let patch = [0xff00_0001u32, 0xff00_0002, 0xff00_0003, 0xff00_0004];
    let (to, from) = (d.end(0, colour, [0; 2], [6, 2, 0, 8, 4, 1], 0), d.end(1, patch.as_ptr() as usize, [0, 8], [0; 6], 0));
    d.copy(to, from);
    let mut want = first.clone();
    (want[22], want[23], want[30], want[31]) = (patch[0], patch[1], patch[2], patch[3]);

    // One level of it into a texture of the files' kind (ours from then on), and a part of that beside.
    let (to, from) = (d.end(0, other, [0; 2], [0; 6], 0), d.end(0, colour, [0; 2], [0; 6], 0));
    d.copy(to, from);
    let (to, from) = (d.end(0, other, [0; 2], [1, 5, 0, 0, 0, 0], 0), d.end(0, colour, [0; 2], [4, 1, 0, 8, 3, 1], 0));
    d.copy(to, from);
    let mut there = want.clone();
    (0..2).for_each(|y| (0..4).for_each(|x| there[(5 + y) * 8 + 1 + x] = want[(1 + y) * 8 + 4 + x]));
    // Its second level from rows, then all of its levels into rows.
    let small: Vec<u32> = (0..16).map(|i| 0xff77_0000 | i).collect();
    let (to, from) = (d.end(0, other, [0; 2], [0, 0, 0, 4, 4, 1], 1), d.end(1, small.as_ptr() as usize, [0, 16], [0; 6], 0));
    d.copy(to, from);
    let (to, from) = (d.end(0, rows, [0; 2], [0; 6], u32::MAX), d.end(0, other, [0; 2], [0; 6], u32::MAX));
    d.copy(to, from);
    let said = d.memory(FAR + 65536, 2048);
    let read = |from: usize, side: usize| -> Vec<u32> { (0..side).flat_map(|y| said[from + 64 * y..from + 64 * y + side].to_vec()).collect() };
    assert_eq!(read(0, 8), there);
    assert_eq!(read(1024, 4), small);
    // From rows into the target; a program reads it there and in the other one.
    let (to, from) = (d.end(0, colour, [0; 2], [0; 6], 0), d.end(0, rows, [0; 2], [0; 6], 0));
    d.copy(to, from);
    d.r.views.own(40, colour_api, &colour_shape, None, false);
    d.r.views.own(41, other_api, &other_shape, None, false);
    let of_dispatches = d.layout(1, &[(6, 0)], &[], &[]);
    let p = d.m.take(0x130);
    put(p + 0xe8, of_dispatches);
    put(p + 0x108, [TABLE_A, 0xff, 0xff, 0xff]);
    put(p + 0x112, [ROOT_UAV, 1]);
    put(p + 0x120, 2usize);
    d.set(at::PROGRAM, p);
    d.set(Pipe::Compute.values().3, RESULTS);
    for slot in [40, 41] {
        d.bind(0, 6, d.record(slot));
        d.raise(engine::table_bits(0));
        // SAFETY: as above.
        unsafe { d.rec.dispatch([1, 1, 1], None) };
        assert_eq!(d.results(64), there, "slot {slot}");
    }
    // Between two textures alike, whole.
    let (twin, twin_api, twin_shape) = d.texture(28, TARGET, 1, false, 0);
    let (to, from) = (d.end(0, twin, [0; 2], [0; 6], u32::MAX), d.end(0, colour, [0; 2], [0; 6], u32::MAX));
    d.copy(to, from);
    d.r.views.own(42, twin_api, &twin_shape, None, false);
    d.bind(0, 6, d.record(42));
    d.raise(engine::table_bits(0));
    // SAFETY: as above.
    unsafe { d.rec.dispatch([1, 1, 1], None) };
    assert_eq!(d.results(64), there);

    // Bytes: of the processor's, few and many; between buffers, as many as said and as many as both have; one item of the engine's.
    let many: Vec<u32> = (0..5u32 << 18).map(|i| i.wrapping_mul(0x9e37_79b9)).collect();
    let (one, two) = (d.bytes_object(FAR + (1 << 17), 1 << 20, 4), d.bytes_object(HIGH + 0x1000, 8, 4));
    let (to, from) = (d.end(0, one, [0; 2], [0; 6], 0), d.end(1, many.as_ptr() as usize, [many.len() as u64 * 4, 0], [0; 6], 0));
    d.copy(to, from);
    let (to, from) = (d.end(0, one, [4, 0], [0; 6], 0), d.end(1, patch.as_ptr() as usize, [16, 0], [0; 6], 0));
    d.copy(to, from);
    let mut there = many.clone();
    there[1..5].copy_from_slice(&patch);
    assert!(d.memory(FAR + (1 << 17) + 16, many.len()) == there, "many bytes");
    for (words, bytes, count) in [([8u64, 0u64], [16u64, u64::MAX], 6), ([0, 0], [400, 8], 2)] {
        let (to, from) = (d.end(0, two, words, [0; 6], 0), d.end(0, one, bytes, [0; 6], 0));
        d.copy(to, from);
        let (to, from) = (HIGH + 0x1010 + words[0], (bytes[0] / 4) as usize);
        assert_eq!(d.memory(to, count), there[from..from + count]);
    }
    let item = d.m.take(0x58);
    put(item + 0x24, 12u32);
    put(item + 0x30, one);
    put(item + 0x50, RESULTS + 0x100);
    // SAFETY: as above.
    unsafe { d.rec.copy_item(item) };
    assert_eq!(d.memory(RESULTS + 0x100, 3), there[..3]);
    (0..=8).for_each(|_| d.r.frame());
    assert_eq!(d.count(|c| &c.copies), 13, "{}", d.r.line());
    d.rec.segment();
    d.quiet();
}

/// Frames of a loading screen go by while another thread fills a list: what that may read stays until the card is through with it.
#[test]
fn what_is_given_back_waits_for_lists_that_are_older() {
    let Some(d) = Desk::new("older", &[], &[]) else { return };
    const FAR: u64 = 0x7_0000_0000;
    const BYTES: u64 = 1 << 16;
    let r = &d.r;
    r.space.hold(FAR, BYTES).expect("memory");
    let open = r.lists.open(false).expect("a list");
    r.space.let_go(FAR, BYTES);
    let before = r.ends.all();
    (0..40).for_each(|_| r.frame());
    assert!(r.space.backed(FAR, BYTES), "memory went while there was a list that may read it");
    assert_eq!(r.ends.all(), before + 40);
    r.lists.waste(open);
    (0..8).for_each(|_| r.frame());
    assert!(!r.space.backed(FAR, BYTES), "it never goes");
    d.quiet();
}

/// The engine copies into a texture that came with a file: what it does not copy into stays. One it only copies out of stays the file's.
/// The card is full: a picture nobody wrote for long lies in the PC's own memory from a frame's end on, with what is in it, and every view shows it
/// there. Once it is written again it is back on the card at that frame's end, and stays there for longer.
#[test]
fn a_picture_nobody_writes_lies_beside_a_full_card_until_it_is_written() {
    use super::super::stale::OLD;
    let Some(mut d) = Desk::new("beside", &[], &[]) else { return };
    let (picture, api, shape) = d.texture(28, TARGET | UNORDERED, 1, false, 0x9_0000_0000);
    let (_, depth, deep) = d.texture(20, DEPTH | UNORDERED, 1, false, 0x9_1000_0000);
    let onto = d.onto(picture, api, false, None);
    d.set(at::TARGETS, [onto, 0]);
    d.set(at::TARGET_COUNT, 1u32);
    let tracker = d.m.take(0x200);
    let trackers = d.m.of([tracker]);
    put(d.r.engine.trackers, trackers);
    let clear = |d: &mut Desk, colour: [f32; 4]| {
        put(tracker + 0x84, colour);
        // SAFETY: the context's thread, as below.
        unsafe { d.rec.clear(1, false, false) };
        d.rec.end();
    };
    let ends = |d: &mut Desk, full: Option<u32>| {
        // SAFETY: as above.
        unsafe { d.rec.move_pictures(full) };
        d.rec.end();
        d.r.textures.frame();
        d.r.views.frame();
    };
    // Where it lies, and its texels.
    let looks = |d: &Desk| {
        let t = d.r.textures.get(api).expect("the picture");
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        // SAFETY: a plain question about a live texture.
        unsafe { t.resource.GetHeapProperties(Some(&mut heap), None) }.expect("its heap");
        let to = super::super::testgpu::committed(&d.gpu.device, D3D12_HEAP_TYPE_DEFAULT, 8 * 256, D3D12_RESOURCE_FLAG_NONE);
        d.gpu.copy_rows(&t.resource, &to, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM, [8, 8], 256, false);
        let bytes = d.gpu.read_buffer(&to, 0, 8 * 256);
        let texels: Vec<u32> = (0..64).map(|i| u32::from_le_bytes(bytes[i / 8 * 256 + i % 8 * 4..][..4].try_into().unwrap())).collect();
        assert!(texels.iter().all(|&w| w == texels[0]), "{texels:x?}");
        assert_eq!((t.lies_beside, d.r.views.shown(101), d.r.views.shown(102)), (heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L0, Some(format!("tex{}", t.id)), Some(format!("tex{}", t.id))));
        (t.lies_beside, texels[0])
    };
    clear(&mut d, [0.0, 1.0, 0.0, 1.0]);
    d.r.views.own(101, api, &shape, None, false);
    d.r.views.own(102, api, &shape, None, true);
    d.r.textures.of(depth, &deep).expect("a depth texture");
    let now = 40 * OLD;
    let ago = |d: &Desk, frames: u32| [api, depth].map(|o| d.r.textures.get(o).expect("there").used.was(now - frames));
    // With room on the card nothing goes, and nothing that was written lately.
    ago(&d, OLD);
    ends(&mut d, None);
    assert_eq!(looks(&d), (false, 0xff00_ff00));
    ago(&d, OLD - 1);
    ends(&mut d, Some(now));
    assert_eq!(looks(&d), (false, 0xff00_ff00));
    // Both go, and what they were on the card is gone when the frames are.
    ago(&d, OLD);
    let before = [api, depth].map(|o| Arc::downgrade(&d.r.textures.get(o).expect("there")));
    ends(&mut d, Some(now));
    assert_eq!(looks(&d), (true, 0xff00_ff00), "{}", d.r.textures.line());
    assert!(d.r.textures.get(depth).is_some_and(|t| t.lies_beside));
    assert!(d.r.textures.line().contains("; 2 with ") && d.r.textures.line().contains(" lie beside the card (2 went there, 0 came back"), "{}", d.r.textures.line());
    (0..8).for_each(|_| ends(&mut d, Some(now)));
    // (A recorder keeps the textures of a segment until its next one.)
    d.rec.segment();
    assert!(before.iter().all(|t| t.strong_count() == 0));
    assert!(looks(&d).0, "it stays there");
    // Written again: back at that frame's end, with what was written.
    clear(&mut d, [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(looks(&d), (true, 0xff00_00ff));
    ends(&mut d, None);
    assert_eq!(looks(&d), (false, 0xff00_00ff));
    assert!(d.r.textures.get(depth).is_some_and(|t| t.lies_beside));
    // It stays for twice as long now.
    ago(&d, OLD);
    ends(&mut d, Some(now));
    assert!(!looks(&d).0);
    ago(&d, 2 * OLD);
    ends(&mut d, Some(now));
    assert_eq!(looks(&d), (true, 0xff00_00ff));
    d.quiet();
}

/// Runtime widening under `XIAOHU_NATIVE_PC_NARROW_CASTS=1` copies live texels on the GPU, hands over tracked UAV layout state,
/// and re-binds every persistent descriptor slot pointing at the retired narrowed texture.
#[test]
fn narrow_casts_widen_copies_live_texels_and_rebinds_persistent_slots() {
    let prev = super::super::textures::force_narrow_casts(true);
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            super::super::textures::force_narrow_casts(self.0);
        }
    }
    let _reset = Reset(prev);
    let Some(mut d) = Desk::new("widen", &[], &[]) else { return };
    let (picture, api, shape) = d.texture(28, TARGET | UNORDERED, 1, false, 0x9_2000_0000);
    let onto = d.onto(picture, api, false, None);
    d.set(at::TARGETS, [onto, 0]);
    d.set(at::TARGET_COUNT, 1u32);
    let tracker = d.m.take(0x200);
    let trackers = d.m.of([tracker]);
    put(d.r.engine.trackers, trackers);
    put(tracker + 0x84, [0.0f32, 1.0, 0.0, 1.0]);
    // 1. Birth + clear live green texels into the narrowed R8G8B8A8_UNORM target.
    // SAFETY: test context thread.
    unsafe { d.rec.clear(1, false, false) };
    d.rec.end();
    let old = d.r.textures.get(api).expect("narrowed target");
    assert!(old.narrowed && !old.casts.contains(&30));
    // 2. Bind two persistent descriptor slots (SRV + UAV) to `old`, and mark `old` Written on the tracker.
    d.r.views.own(101, api, &shape, None, false);
    d.r.views.own(102, api, &shape, None, true);
    assert_eq!((d.r.views.shown(101), d.r.views.shown(102)), (Some(format!("tex{}", old.id)), Some(format!("tex{}", old.id))));
    assert!(unsafe { d.rec.begin() });
    d.rec.tracker.state(&old, Range::whole(&old), true, true);
    assert_eq!(d.rec.tracker.layout(&old, 0), Layout::Written);
    // 3. Request an omitted R8G8B8A8_UINT (30) view on persistent slot 103 -> triggers runtime `widen()`.
    let mut ask_uint = old.whole(false);
    ask_uint[0] = 30;
    d.r.views.own(103, api, &shape, Some(&ask_uint), false);
    // 4. Flush widened copies & persistent rebinds on the open list and finish the list.
    let list = d.rec.list();
    assert!(d.rec.flush_widened(&list));
    let new = d.r.textures.get(api).expect("widened target");
    assert!(!new.narrowed && new.id != old.id && new.casts.contains(&30));
    // Layout handed over cleanly to `new`; `old` is back at Home.
    assert_eq!(d.rec.tracker.layout(&old, 0), Layout::Home);
    assert_eq!(d.rec.tracker.layout(&new, 0), Layout::Written);
    d.rec.end();
    // 5. All three persistent slots now point to `new` (no stale descriptors on retired `old`).
    let want = Some(format!("tex{}", new.id));
    assert_eq!((d.r.views.shown(101), d.r.views.shown(102), d.r.views.shown(103)), (want.clone(), want.clone(), want));
    // 6. GPU readback proves live green texels survived widening bit-for-bit.
    let to = super::super::testgpu::committed(&d.gpu.device, D3D12_HEAP_TYPE_DEFAULT, 8 * 256, D3D12_RESOURCE_FLAG_NONE);
    d.gpu.copy_rows(&new.resource, &to, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM, [8, 8], 256, false);
    let bytes = d.gpu.read_buffer(&to, 0, 8 * 256);
    let texels: Vec<u32> = (0..64).map(|i| u32::from_le_bytes(bytes[i / 8 * 256 + i % 8 * 4..][..4].try_into().unwrap())).collect();
    assert!(texels.iter().all(|&w| w == 0xff00_ff00), "{texels:x?}");
    d.quiet();
}

#[test]
fn a_texture_of_the_files_keeps_what_is_not_copied_over() {
    use super::super::handles::Loaded;
    let Some(mut d) = Desk::new("taken", &[], &[]) else { return };
    let files = d.r.views.files.clone();
    let port = files.clone();
    const FAR: u64 = 0x7_0000_0000;
    d.r.space.hold(FAR, 1 << 20).expect("memory");
    // (Row by row, as the title's own memory has it: 64 texels of four bytes and what fills a row of 256.)
    let shape = [3, 0, 0, 0, 8, 0, 8, 1 | 1 << 16, 28, 1, 0, 1, 0, 0u32];
    let texels: Vec<u32> = (0..64 * 8).map(|i| if i % 64 < 8 { 0xff00_0000 | i } else { 0 }).collect();
    let handle = port.hand_out_loaded(&Loaded { desc: shape, memory: texels.as_ptr() as usize, size: 4 * texels.len() as u64, row_prefix_len: 64 });
    files.settle();
    // (The engine's object at that name does not say how it lies in memory.)
    let (object, api, _) = d.texture(28, 0, 1, false, handle);
    let mut desc = [0u32; 16];
    (desc[0], desc[1], desc[2], desc[5], desc[10], desc[11]) = (28, 4, 0x1688, 1, handle as u32, (handle >> 32) as u32);
    d.r.views.describe(60, &Says::Placed { unordered: false, resource: shape, desc });
    let before = d.r.views.shown(60).expect("the file's");

    let (rows, ..) = d.texture(28, 0, 1, true, FAR);
    let into_rows = |d: &mut Desk| {
        let (to, from) = (d.end(0, rows, [0; 2], [0; 6], 0), d.end(0, object, [0; 2], [0; 6], 0));
        d.copy(to, from);
        let said = d.memory(FAR, 512);
        (0..8).flat_map(|y| said[64 * y..64 * y + 8].to_vec()).collect::<Vec<u32>>()
    };
    let mut want: Vec<u32> = (0..8).flat_map(|y| texels[64 * y..64 * y + 8].to_vec()).collect();
    assert_eq!(into_rows(&mut d), want);
    assert!(d.r.textures.get(api).is_none() && d.r.views.shown(60) == Some(before));

    let patch = [1u32, 2, 3, 4];
    let (to, from) = (d.end(0, object, [0; 2], [2, 3, 0, 4, 5, 1], 0), d.end(1, patch.as_ptr() as usize, [0, 8], [0; 6], 0));
    d.copy(to, from);
    (want[26], want[27], want[34], want[35]) = (1, 2, 3, 4);
    assert_eq!(into_rows(&mut d), want);
    // (Views of the handle find it by that from now on.)
    assert_eq!((d.r.textures.get(api).is_some(), d.r.textures.copied_at(handle)), (true, Some(api)));
    d.rec.segment();
    d.quiet();
}

/// What the card writes into a texture that the title lays out in plain rows is in the title's memory when the list has run, where its processor
/// reads it; so is a level of any texture for an item of the engine's.
#[test]
fn the_titles_processor_finds_what_the_card_wrote() {
    use windows::Win32::System::Memory::*;
    let Some(mut d) = Desk::new("in place", &[], &[]) else { return };
    // SAFETY: memory of our own, given back below.
    let own = unsafe { VirtualAlloc(None, 4 << 20, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
    assert_ne!(own, 0);
    // Eight rows of eight texels, so many bytes apart.
    let rows = |at: u64, pitch: u64| -> Vec<u32> {
        // SAFETY: inside that memory.
        (0..64).map(|i| unsafe { ((at + i / 8 * pitch + i % 8 * 4) as *const u32).read_volatile() }).collect()
    };
    let place = own + (1 << 20);
    let (plain, _, mut shape) = d.texture(28, TARGET, 1, false, place);
    shape[11] = 0x100;
    let api = api::plain(shape, place);
    put(plain + 0x20, api);
    let (other, ..) = d.texture(28, TARGET, 2, false, 0x9_0000_0000);
    let copied = |d: &Desk| d.r.textures.counts.rows.load(Relaxed);
    // The frame's end, on the context's thread.
    let frame = |d: &mut Desk| {
        // SAFETY: as above.
        unsafe { d.rec.rows_in_place() };
        d.rec.end();
    };
    // A buffer of the card's lay there and is gone, but its memory is not yet.
    assert_eq!(d.r.space.hold(place, 64), Ok(false), "nothing was shown there before");
    d.r.space.let_go(place, 64);
    // Cleared.
    let tracker = d.m.take(0x200);
    put(tracker + 0x84, [0f32, 1.0, 0.0, 1.0]);
    let trackers = d.m.of([tracker]);
    put(d.r.engine.trackers, trackers);
    let onto = d.onto(plain, api, false, None);
    d.set(at::TARGETS, [onto, 0]);
    d.set(at::TARGET_COUNT, 1u32);
    // SAFETY: the context's thread, as all below.
    unsafe { d.rec.clear(1, false, false) };
    d.rec.end();
    assert_eq!(copied(&d), 0, "it goes there at the frame's end");
    frame(&mut d);
    assert_eq!(copied(&d), 0, "the card has memory of its own there");
    // (Nobody writes the texture again: it goes there as soon as it can.)
    for _ in 0..8 {
        d.r.space.frame();
        frame(&mut d);
    }
    assert_eq!((rows(place, 256), copied(&d)), (vec![0xff00_ff00; 64], 1), "{}", d.r.line());
    // Copied into.
    let first: Vec<u32> = (0..64).map(|i| 0xff00_0000 | i).collect();
    let (to, from) = (d.end(0, plain, [0; 2], [0, 0, 0, 8, 8, 1], 0), d.end(1, first.as_ptr() as usize, [0, 32], [0; 6], 0));
    // (Twice in two lists: once is enough for both.)
    d.copy(to, from);
    d.rec.end();
    d.copy(to, from);
    frame(&mut d);
    assert_eq!((rows(place, 256), copied(&d)), (first.clone(), 2));
    // Only read: nothing is carried.
    let (to, from) = (d.end(0, other, [0; 2], [0; 6], 0), d.end(0, plain, [0; 2], [0; 6], 0));
    d.copy(to, from);
    frame(&mut d);
    assert_eq!(copied(&d), 2);
    // An item over a texture in tiles: its second level, four by four, in rows of 512 bytes. (What it had before stays the title's.)
    let small: Vec<u32> = (0..16).map(|i| 0xff77_0000 | i).collect();
    let (to, from) = (d.end(0, other, [0; 2], [0, 0, 0, 4, 4, 1], 1), d.end(1, small.as_ptr() as usize, [0, 16], [0; 6], 0));
    d.copy(to, from);
    let (item, block) = (d.m.take(0x60), own + (2 << 20) + 16);
    put(item + 0x18, block.next_multiple_of(512));
    put(item + 0x24, 2048u32);
    put(item + 0x30, other);
    put(item + 0x40, [1u32, 0]);
    put(item + 0x50, block);
    put(item + 0x58, 512u32);
    // SAFETY: as above.
    unsafe { d.rec.copy_item(item) };
    d.rec.end();
    let read = rows(block.next_multiple_of(512), 512);
    assert_eq!((0..4).flat_map(|y| read[8 * y..8 * y + 4].to_vec()).collect::<Vec<_>>(), small);
    assert_eq!(copied(&d), 3);
    // One nothing was drawn into so far leaves what is there.
    let (never, ..) = d.texture(28, TARGET, 1, false, 0x9_1000_0000);
    put(item + 0x30, never);
    put(item + 0x40, [0u32, 0]);
    // SAFETY: as above.
    unsafe { d.rec.copy_item(item) };
    d.rec.end();
    assert_eq!((rows(block.next_multiple_of(512), 512), copied(&d)), (read, 3));
    // A buffer of the card's in the same 64 KiB as those rows lies in the title's memory, for as long as the engine has the texture.
    let beside = place + (12 << 10);
    assert_eq!(d.r.space.hold(beside, 64), Ok(false));
    d.r.space.let_go(beside, 64);
    d.r.textures.let_go(api, place);
    assert_eq!(d.r.space.hold(beside, 64), Ok(true));
    d.rec.segment();
    d.quiet();
    drop(d);
    // SAFETY: our own allocation, which nothing uses any more.
    unsafe { VirtualFree(own as *mut _, 0, MEM_RELEASE) }.expect("freed");
}

#[path = "device_tests.rs"]
mod device;

#[path = "hooks_tests.rs"]
mod hooks;

#[path = "sheet_tests.rs"]
mod sheet;

#[path = "structures_tests.rs"]
mod structures;

#[path = "estimate_tests.rs"]
mod estimate;
#[path = "smooth_hook_tests.rs"]
mod smooth;

/// What waits in the engine's block: textures and buffers with their stages and accesses; without records, or of all memory, everything. The block is empty
/// behind it.
#[test]
fn the_engines_barriers_are_read_with_their_stages_and_accesses() {
    use crate::render::recorder::waiting;
    let mut memory = Memory(Vec::new());
    let b = memory.take(block::GROUP_ROOM + 64);
    let textures = memory.take(2 * 64);
    for (i, object) in [0xa000usize, 0xb000].into_iter().enumerate() {
        let record = textures + 64 * i;
        put(record, [[0x80u32, 0x10], [0x10, 0x80]]);
        put(record + 0x10, [3u32, 6]);
        put(record + 0x18, object);
        put(record + 0x20, [u32::MAX, 0, 0, 0, 0, i as u32]);
        put(record + 0x38, i as u32);
    }
    let buffers = memory.take(2 * 40);
    put(buffers, [[0x80u32, 0x800], [0x10, 0x200]]);
    put(buffers + 40, [[0x200u32, 0x1000], [0x400, 0x80]]);
    for (i, (kind, count, records)) in [(1u32, 2u32, textures), (2, 2, buffers), (0, 1, buffers), (2, 1, 0)].into_iter().enumerate() {
        put(b + block::GROUPS + 16 * i, [kind, count]);
        put(b + block::GROUPS + 16 * i + 8, records);
    }
    put(b + block::GROUP_COUNT, 4u32);
    let mut said = Vec::new();
    // SAFETY: a block of this test's, as the engine lays one out.
    unsafe { waiting(b, &mut said) };
    let texture = |object, last| Said::Texture { sync: [0x80, 0x10], access: [0x10, 0x80], layouts: [3, 6], object, sub: [u32::MAX, 0, 0, 0, 0, last], anew: last == 1 };
    assert_eq!(said, [
        texture(0xa000, 0),
        texture(0xb000, 1),
        Said::Memory { sync: [0x80, 0x800], access: [0x10, 0x200] },
        Said::Memory { sync: [0x200, 0x1000], access: [0x400, 0x80] },
        Said::Memory { sync: [0x80, 0x800], access: [0x10, 0x200] },
        Said::Everything,
    ]);
    said.clear();
    // SAFETY: as above.
    unsafe { waiting(b, &mut said) };
    assert!(said.is_empty());
}

/// Which barriers of textures speak of more than a change of layout of ours.
#[test]
fn a_barrier_counts_where_no_layout_of_ours_changes() {
    use crate::render::recorder::at_the_same_place;
    // Written to read, written to written, read to copied into, resolved into, and any access.
    for (layouts, access) in [([3, 6], [0x10, 0x80]), ([3, 3], [0x10, 0x10]), ([6, 8], [0x80, 0x400]), ([1, 1], [0x80, 0x400]), ([6, 10], [0x80, 0x1000]), ([0, 6], [0, 0x80]), ([6, 0], [0x80, 0])] {
        assert!(at_the_same_place(layouts, access), "{layouts:?}");
    }
    // Targets and depth have barriers of ours; what is only read needs none.
    for (layouts, access) in [([2, 6], [0x8, 0x80]), ([4, 5], [0x20, 0x40]), ([6, 2], [0x80, 0x8]), ([6, 3], [0x80, 0x10]), ([6, 7], [0x80, 0x800]), ([6, 6], [0x80, 0x8000_0000])] {
        assert!(!at_the_same_place(layouts, access), "{layouts:?}");
    }
}

#[test]
fn the_plants_of_the_fields_are_drawn_in_turn_on_an_rx_7000() {
    let cards = [Some(Radeon::Rdna2), Some(Radeon::Rdna3), Some(Radeon::Later), None];
    assert_eq!(cards.map(|card| in_turn(Some(FIELD_PLANTS), card, false, true)), [false, true, false, false]);
    let rx_7000 = |mesh, wine, asked| in_turn(mesh, Some(Radeon::Rdna3), wine, asked);
    assert!(!rx_7000(Some(FIELD_PLANTS + 1), false, true) && !rx_7000(None, false, true));
    assert!(!rx_7000(Some(FIELD_PLANTS), true, true) && !rx_7000(Some(FIELD_PLANTS), false, false));
}

/// Only a mesh draw and a dispatch take their groups for their count, each by its own part; a draw of the other two kinds never, and nobody asks for them.
#[test]
fn a_mesh_draw_and_a_dispatch_count_themselves_each_by_its_own_part() {
    let (yes, no) = (|| true, || false);
    assert!(counts_itself(3, yes, no) && !counts_itself(3, no, yes));
    assert!(counts_itself(2, no, yes) && !counts_itself(2, yes, no));
    let never = || -> bool { panic!("nobody asks for these") };
    assert!(!counts_itself(0, never, never) && !counts_itself(1, never, never));
}

#[test]
fn indirect_draws_count_themselves_by_instance_count_offset_four() {
    let (yes, no) = (|| true, || false);
    let (inst, decal, none) = (|| Some(4), || Some(0), || None);
    assert_eq!(indirect_count_offset(0, 64, inst, no, no), Some(68));
    assert_eq!(indirect_count_offset(0, 64, decal, no, no), Some(64));
    assert_eq!(indirect_count_offset(1, 80, inst, no, no), Some(84));
    assert_eq!(indirect_count_offset(0, 64, none, yes, yes), None);
    assert_eq!(indirect_count_offset(1, 80, none, yes, yes), None);
    assert_eq!(indirect_count_offset(0, 66, inst, no, no), None, "unaligned offset stays plain");
    assert_eq!(indirect_count_offset(2, 64, none, no, yes), Some(64));
    assert_eq!(indirect_count_offset(3, 64, none, yes, no), Some(64));
    assert_eq!(indirect_count_offset(4, 64, inst, yes, yes), None);
}

/// Where the converter sends an offset out of all bounds there are noughts too: the card copies them from there.
#[test]
fn nothing_has_noughts_wherever_a_program_looks() {
    let Some(gpu) = Gpu::get() else { return };
    let [as_ever, nothing] = [false, true].map(|without_end| super::nothing(&gpu.device, without_end).expect("a buffer"));
    assert_eq!([as_ever.bytes, nothing.bytes], [NOTHING, 4 << 30]);
    for at in [0, 0x0fff_fffc, 0x7fff_ffc0, 0xffff_fff0] {
        assert!(nothing.va != 0 && gpu.read_buffer(&nothing.resource, at, 16) == [0; 16], "{at:#x}");
    }
    assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
}

#[test]
fn what_shades_hits_waits_by_the_sixteen() {
    assert!(shades_hits("CS_RaytracingResolve") && shades_hits("CS_DummyResolve"));
    assert!(["", "CS_RayMiss", "CS_GenerateShaderBinOffsets"].iter().all(|title| !shades_hits(title)));
    let mut run = 0;
    let mut waits = |shades| {
        let (waits, now) = turn_of_hits(shades, run);
        run = now;
        waits
    };
    assert!(!waits(false), "others go as they went");
    let row: Vec<bool> = (0..40).map(|_| waits(true)).collect();
    assert_eq!((0..40).filter(|&n| row[n]).collect::<Vec<_>>(), [0, 16, 32]);
    assert_eq!([waits(false), waits(false)], [true, false], "what comes behind waits once");
}

#[test]
fn the_gathers_wait_on_amds_driver_alone() {
    assert_eq!(GATHERS.map(|p| [gathers(Some(p), true), gathers(Some(p), false)]), [[true, false]; 2]);
    assert!(!gathers(None, true) && !gathers(Some(GATHERS[0] + 1), true));
}

/// The list is told the same, call by call and number by number, whether the recorder keeps its programs from segment to segment or not, and looks ahead or not
/// ([`book`]).
#[test]
fn the_book_of_programs_changes_no_call() {
    use super::super::scribe::tests::{Witness, alone};

    /// One segment of seven dispatches, of which the witness hears in the place of the driver's list. What it was told, but for the wait at the list's beginning:
    /// which one that is a test beside this one can change, by having a frame written down.
    fn row(d: &mut Desk, programs: &[usize], witness: &'static Witness) -> Vec<String> {
        let list = alone(witness);
        let constants = Pipe::Compute.values().1;
        // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
        unsafe {
            assert!(d.rec.begin());
            d.rec.scribe = Some(list);
            for (n, which) in [0usize, 1, 0, 2, 1, 1, 0].into_iter().enumerate() {
                d.set(at::PROGRAM, programs[which]);
                d.set(constants + 8, n as u32);
                d.rec.dispatch([n as u32 + 1, 1, 1], None);
            }
        }
        list.has_done_all();
        // (Nothing of it is in the real list, which ends as it is.)
        d.rec.scribe = None;
        d.rec.segment();
        let mut told = witness.told();
        let first = told.iter().position(|said| said.starts_with("dispatch ")).expect("a dispatch");
        let begins: Vec<String> = told.drain(..first).filter(|said| !said.starts_with("barriers ")).collect();
        [begins, told].concat()
    }

    let Some(code) = compiled("cs_6_6", &format!("#define raw plain_raw\n{FINDS}{READS}")) else { return };
    let data = Data {
        stage: COMPUTE,
        words: vec![
            [0, u32::from(CONSTANTS), FROM_CONSTANTS, 2],
            [1, u32::from(TABLE_A), TABLE, 0],
            [2, u32::from(TABLE_B), TABLE, 0],
            [4, 0, SHIFTS, 0],
            [5, u32::from(CONSTANTS), FROM_CONSTANTS, 0],
        ],
        roots: [vec![128], vec![ROOT_SRV, 252, 253, 128], vec![ROOT_UAV]],
        slot_views: vec![[u32::from(TABLE_A), 5], [u32::from(TABLE_B), 2]],
        cbvs: vec![[128, u32::from(TABLE_A), 4]],
        raw_srvs: vec![[128, u32::from(TABLE_A), 3, 0]],
        srvs: [(2, 10), (2, 10), (7, 10), (1, 11), (2, 10), (3, 11)].iter().zip(0..).map(|(&(entry, shape), n)| [n, u32::from(TABLE_A), entry, shape]).collect(),
        bundle: 2,
        ..Data::default()
    };
    let hashes = [0xb00cu64, 0xb00d, 0xb00e];
    let programs: Vec<(u64, u8, u8, Vec<u8>, Vec<u8>)> = hashes.iter().map(|&hash| (hash, 3, 0, data.written(), code.clone())).collect();
    let objects: Vec<Object> = hashes.iter().map(|&hash| Object { programs: vec![(5, hash)], parts: vec![] }).collect();
    let Some(mut d) = Desk::new("program-book", &programs, &objects) else { return };
    persistent(&d);
    // Each program with layouts of its own: the tables are put together anew for each.
    let mut programs = Vec::new();
    for object in 1..=hashes.len() {
        let a = d.layout(8, &[(3, 1), (4, 3), (5, 2), (6, 7)], &[], &[(1, 0), (2, 4), (9, 5), (11, 6)]);
        let b = d.layout(3, &[(3, 0), (3, 1), (3, 2)], &[], &[]);
        let program = d.m.take(0x130);
        [0xffu8, 0xff, TABLE_A, TABLE_B].iter().enumerate().for_each(|(i, s)| put(program + 0x108 + i, *s));
        put(program + 0xe8 + 16, a);
        put(program + 0xe8 + 24, b);
        put(program + 0x10e, [CONSTANTS, 4]);
        put(program + 0x110, [ROOT_SRV, 1]);
        put(program + 0x112, [ROOT_UAV, 1]);
        put(program + 0x120, object);
        programs.push(program);
    }
    [(3, 7), (4, 8), (5, 9), (6, 10)].iter().for_each(|&(slot, record)| d.bind(0, slot, d.record(record)));
    d.constants(1, ARENA + 0x40, 16);
    d.constants(2, d.arena as u64 + 0x100, 16);
    d.constants(9, ARENA + 0x200, 64);
    let (ready, constants, shader, unordered) = Pipe::Compute.values();
    d.set(ready + 24, d.record(20) as u64 + 0x7000_0000_0000);
    d.set(constants, [1u32, 2, 1234, 4]);
    d.set(shader, HIGH + 0x204);
    d.set(unordered, RESULTS);

    // (A state is set in the real list the first time, whoever makes the calls: once before any of this counts.)
    let witness = Witness::new();
    d.rec.book = None;
    row(&mut d, &programs, witness);
    // Every row begins with the same piece of the tables' buffer and the same block of the ring, both empty.
    d.rec.room(PIECE, 16);
    d.rec.ring_slots(BLOCK);
    let (piece, block) = (d.rec.piece.0, d.rec.ring.0);
    let again = |d: &mut Desk| {
        (d.rec.piece, d.rec.ring) = ((piece, 0), (block, 0));
        d.rec.copies.clear();
        d.rec.same.clear();
        row(d, &programs, witness)
    };
    d.rec.v2 = false;
    let without = again(&mut d);
    let count = |what: &str| without.iter().filter(|said| said.starts_with(what)).count();
    assert_eq!(count("dispatch "), 7, "{without:?}");
    assert!(count("state ") > 1 && count("computing words ") == 7 && count("table ") > 0, "{without:?}");
    assert_eq!(again(&mut d), without, "a row is told the same twice, or this shows nothing");
    d.rec.v2 = true;
    assert_eq!(again(&mut d), without, "recorder v2 changes no call");
    for ahead in [false, true] {
        d.rec.book = Some(Book::new(ahead));
        assert_eq!(again(&mut d), without, "the book is filled, looking ahead: {ahead}");
        assert_eq!(again(&mut d), without, "the book is used, looking ahead: {ahead}");
        // (How many depends on what tests beside this one describe meanwhile.)
        assert!(d.rec.program.is_none() && d.rec.book.as_ref().is_some_and(|book| book.holds() > 0));
    }
}

#[test]
fn recorder_v2_is_on_by_default_and_checks_table_and_transient_records() {
    use std::ffi::OsStr;
    use xiaohu_native_core::switch::default_on_in;
    if std::env::var_os("XIAOHU_NATIVE_PC_RECORDER_V2").is_none() {
        assert!(recorder_v2());
    }
    assert!(default_on_in("XIAOHU_NATIVE_PC_RECORDER_V2", None));
    assert!(default_on_in("XIAOHU_NATIVE_PC_RECORDER_V2", Some(OsStr::new("1"))));
    assert!(!default_on_in("XIAOHU_NATIVE_PC_RECORDER_V2", Some(OsStr::new("0"))));
    assert!(!default_on_in("XIAOHU_NATIVE_PC_RECORDER_V2", Some(OsStr::new("off"))));
    let base = 0x2_0000_0000u64;
    assert!(!is_non_persistent_view_record(0, base));
    assert!(!is_non_persistent_view_record(base, base));
    assert!(!is_non_persistent_view_record(base + 32 * u64::from(TITLE - 1) + 31, base));
    assert!(is_non_persistent_view_record(base + 32 * u64::from(TITLE), base));
    assert!(is_non_persistent_view_record(base.wrapping_sub(32), base));

    let mut t = Table::default();
    assert!(!t.current(0x100, 0x200));
    (t.layout, t.ready, t.stamp, t.dirty) = (0x100, 0x200, 1, false);
    assert!(t.current(0x100, 0x200));
    assert!(!t.current(0x104, 0x200));
    assert!(!t.current(0x100, 0x204));
    t.dirty = true;
    assert!(!t.current(0x100, 0x200));
}

#[test]
fn recorder_v2_raised_matches_plain_path() {
    let Some(mut d) = Desk::new("raised-v2", &[], &[]) else { return };
    for pipe in [Pipe::Graphics, Pipe::Compute, Pipe::Async] {
        for (pending, draw, disp) in [
            (0u64, 0u64, 0u64),
            (0u64, 0x1011, 0x2022),
            (0x1011 | engine::SHARED, 0x0004, 0x0008),
            (engine::CALL_BACK | 0x1011, 0x0001, 0x0002),
            (0x0001, engine::CALL_BACK | 0x0004, engine::CALL_BACK | 0x0008),
        ] {
            let run = |d: &mut Desk, v2: bool| {
                d.rec.v2 = v2;
                d.set(at::PENDING, pending);
                d.set(at::DRAW_BITS, draw);
                d.set(at::DISPATCH_BITS, disp);
                d.set(at::CALLBACK, 0usize);
                // SAFETY: test context memory owned by `d`.
                let res = unsafe { d.rec.raised(pipe) };
                // SAFETY: same test context memory.
                let after = unsafe {
                    (get::<u64>(d.ctx + at::PENDING), get::<u64>(d.ctx + at::DRAW_BITS), get::<u64>(d.ctx + at::DISPATCH_BITS))
                };
                (res, after)
            };
            assert_eq!(run(&mut d, true), run(&mut d, false), "pipe={pipe:?} pending={pending:#x} draw={draw:#x} disp={disp:#x}");
        }
    }
}

#[test]
fn what_the_engine_said_is_read_once_whether_one_looks_first_or_not() {
    for looks in [false, true] {
        let (inbox, mut said) = (Inbox::default(), Vec::new());
        inbox.take(looks, &mut said);
        assert!(said.is_empty());
        let first = Said::First { object: 7, range: [0; 3], written: true };
        inbox.put([Said::Everything]);
        inbox.put([first]);
        inbox.take(looks, &mut said);
        assert_eq!(said, [Said::Everything, first]);
        inbox.take(looks, &mut said);
        assert_eq!(said.len(), 2);
    }
}

#[test]
fn a_picture_over_the_whole_screen_is_told_from_a_thing() {
    let fills = |work: Work| work.may_fill_the_screen();
    let vertices = |count, instances| Work::Vertices { count, instances, first: 0 };
    let indices = |count, instances| Work::Indices { count, instances, first: 0, base: 0 };
    assert_eq!([vertices(3, 1), vertices(6, 1), indices(6, 1)].map(fills), [true; 3]);
    assert_eq!([vertices(7, 1), vertices(4, 20), indices(36, 1), Work::Groups { count: 1 }].map(fills), [false; 4]);
    // How many corners the card reads nobody knows here; a mesh is a thing.
    assert_eq!([0, 1, 3].map(|kind| fills(Work::Indirect { kind, address: 0 })), [true, true, false]);
}

#[test]
fn layout_book_canonicalizes_equal_layouts_and_separates_different_ones() {
    let mut m = Memory(Vec::new());
    let mut make = |size: u16, shader: &[(u32, u32)], unordered: &[(u32, u32)], constants: &[(u32, u32)]| -> usize {
        let l = m.take(0x18 + 4 * 16);
        put(l + 8, size);
        put(l + 0xb, shader.len() as u8);
        put(l + 0xd, unordered.len() as u8);
        put(l + 0xf, constants.len() as u8);
        for (i, (slot, entry)) in shader.iter().chain(unordered).chain(constants).enumerate() {
            put(l + 0x18 + 4 * i, slot | entry << 16);
        }
        l
    };
    let a1 = make(8, &[(3, 1), (4, 3)], &[(2, 5)], &[(1, 0)]);
    let a2 = make(8, &[(3, 1), (4, 3)], &[(2, 5)], &[(1, 0)]);
    let diff_size = make(9, &[(3, 1), (4, 3)], &[(2, 5)], &[(1, 0)]);
    let diff_counts = make(8, &[(3, 1)], &[(4, 3), (2, 5)], &[(1, 0)]);
    let diff_line = make(8, &[(3, 1), (4, 4)], &[(2, 5)], &[(1, 0)]);
    let mut book = LayoutBook::default();
    // SAFETY: layouts allocated in `m` live for this test.
    unsafe {
        let id1 = book.id_at(a1);
        let id2 = book.id_at(a2);
        assert_ne!(id1, 0);
        assert_eq!(id1, id2, "equal layouts at different addresses share one canonical id");
        assert_ne!(book.id_at(diff_size), id1);
        assert_ne!(book.id_at(diff_counts), id1);
        assert_ne!(book.id_at(diff_line), id1);
        // Simulate a new pipeline description invalidating address reuse.
        super::book::one_more();
        put(a2 + 8, 12u16);
        assert_ne!(book.id_at(a2), id1, "address reuse after description gets a new id");
    }
}

/// Restores a thread-local test switch override when dropped.
struct SwitchGuard(&'static std::thread::LocalKey<std::cell::Cell<Option<bool>>>, Option<bool>);
impl SwitchGuard {
    fn set(key: &'static std::thread::LocalKey<std::cell::Cell<Option<bool>>>, value: bool) -> Self {
        let prev = key.replace(Some(value));
        Self(key, prev)
    }
}
impl Drop for SwitchGuard {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

/// With `XIAOHU_NATIVE_PC_FAST_TABLES=1`, every non-table-offset call recorded on the command list matches the plain path,
/// every table-word slice referenced by `Source::Table` root constants is bit-for-bit identical, `told_word` matches `word(of(..))`,
/// and reusing identical layouts across programs + deduplicating identical word rows writes fewer table words.
#[test]
fn fast_tables_matches_calls_and_table_words() {
    use super::super::scribe::tests::{Witness, alone};
    use crate::engine::parts::TEST_FAST_TABLES;

    let Some(code) = compiled("cs_6_6", &format!("#define raw plain_raw\n{FINDS}{READS}")) else { return };
    let data = Data {
        stage: COMPUTE,
        words: vec![
            [0, u32::from(CONSTANTS), FROM_CONSTANTS, 2],
            [1, u32::from(TABLE_A), TABLE, 0],
            [2, u32::from(TABLE_B), TABLE, 0],
            [4, 0, SHIFTS, 0],
            [5, u32::from(CONSTANTS), FROM_CONSTANTS, 0],
        ],
        roots: [vec![128], vec![ROOT_SRV, 252, 253, 128], vec![ROOT_UAV]],
        slot_views: vec![[u32::from(TABLE_A), 5], [u32::from(TABLE_B), 2]],
        cbvs: vec![[128, u32::from(TABLE_A), 4]],
        raw_srvs: vec![[128, u32::from(TABLE_A), 3, 0]],
        srvs: [(2, 10), (2, 10), (7, 10), (1, 11), (2, 10), (3, 11)].iter().zip(0..).map(|(&(entry, shape), n)| [n, u32::from(TABLE_A), entry, shape]).collect(),
        bundle: 2,
        ..Data::default()
    };
    // Also a plain-table program (no `slot_views`) to cover both branches of `Recorder::words`.
    let plain_data = Data {
        stage: COMPUTE,
        words: vec![
            [0, u32::from(CONSTANTS), FROM_CONSTANTS, 2],
            [1, u32::from(TABLE_A), TABLE, 0],
            [2, u32::from(TABLE_B), TABLE, 0],
            [4, 0, SHIFTS, 0],
            [5, u32::from(CONSTANTS), FROM_CONSTANTS, 0],
        ],
        roots: [vec![128], vec![ROOT_SRV, 252, 253, 128], vec![ROOT_UAV]],
        cbvs: vec![[128, u32::from(TABLE_A), 4]],
        raw_srvs: vec![[128, u32::from(TABLE_A), 3, 0]],
        srvs: [(2, 10), (2, 10), (7, 10), (1, 11), (2, 10), (3, 11)].iter().zip(0..).map(|(&(entry, shape), n)| [n, u32::from(TABLE_A), entry, shape]).collect(),
        bundle: 2,
        ..Data::default()
    };
    let hashes = [0xb10cu64, 0xb10d, 0xb10e, 0xb10f];
    let programs_in: Vec<(u64, u8, u8, Vec<u8>, Vec<u8>)> = hashes
        .iter()
        .enumerate()
        .map(|(i, &hash)| (hash, 3, 0, if i == 3 { plain_data.written() } else { data.written() }, code.clone()))
        .collect();
    let objects: Vec<Object> = hashes.iter().map(|&hash| Object { programs: vec![(5, hash)], parts: vec![] }).collect();
    let Some(mut d) = Desk::new("fast-tables", &programs_in, &objects) else { return };
    persistent(&d);

    // Check `told_word` equivalence against `word(of(..))` for every persistent place set up by `persistent`.
    for place in 0..32u32 {
        for packed in [false, true] {
            assert_eq!(d.r.views.told_word(place, packed), d.r.views.word(d.r.views.of(place), packed), "place={place} packed={packed}");
        }
    }

    // Programs 0, 1, and 3 have distinct `TableLayout` addresses with IDENTICAL contents; program 2 has a different `TABLE_A`.
    let mut programs = Vec::new();
    for (idx, object) in (1..=hashes.len()).enumerate() {
        let a = if idx == 2 {
            d.layout(8, &[(3, 1), (4, 3), (5, 2), (6, 6)], &[], &[(1, 0), (2, 4), (9, 5), (11, 7)])
        } else {
            d.layout(8, &[(3, 1), (4, 3), (5, 2), (6, 7)], &[], &[(1, 0), (2, 4), (9, 5), (11, 6)])
        };
        let b = d.layout(3, &[(3, 0), (3, 1), (3, 2)], &[], &[]);
        let program = d.m.take(0x130);
        [0xffu8, 0xff, TABLE_A, TABLE_B].iter().enumerate().for_each(|(i, s)| put(program + 0x108 + i, *s));
        put(program + 0xe8 + 16, a);
        put(program + 0xe8 + 24, b);
        put(program + 0x10e, [CONSTANTS, 4]);
        put(program + 0x110, [ROOT_SRV, 1]);
        put(program + 0x112, [ROOT_UAV, 1]);
        put(program + 0x120, object);
        programs.push(program);
    }
    [(3, 7), (4, 8), (5, 9), (6, 10)].iter().for_each(|&(slot, record)| d.bind(0, slot, d.record(record)));
    d.constants(1, ARENA + 0x40, 16);
    d.constants(2, d.arena as u64 + 0x100, 16);
    d.constants(9, ARENA + 0x200, 64);
    let (ready, constants, shader, unordered) = Pipe::Compute.values();
    d.set(ready + 24, d.record(20) as u64 + 0x7000_0000_0000);
    d.set(constants, [1u32, 2, 1234, 4]);
    d.set(shader, HIGH + 0x204);
    d.set(unordered, RESULTS);

    // Parses `computing words <param> [w0, w1, w2, ...] <at>` and resolves table words at indices 1 (len 8) and 2 (len 3).
    // Ring slots (`>= SYSTEM + 4` with high bit clear) are resolved to their `(va, shift)` so saving a ring-slot allocation still checks exact view identity.
    let normalize = |d: &Desk, told: Vec<String>| -> Vec<String> {
        let fmt_word = |w: u32| -> String {
            if w < 0x8000_0000 && w >= SYSTEM + 4 {
                format!("ring({:#x},+{})", d.r.views.va(w), d.r.views.shift(w))
            } else {
                w.to_string()
            }
        };
        told.into_iter()
            .map(|line| {
                if let Some(rest) = line.strip_prefix("computing words ")
                    && let Some((head, tail)) = rest.split_once('[')
                    && let Some((nums, end)) = tail.split_once(']')
                {
                    let mut vals: Vec<u32> = nums.split(',').filter_map(|s| s.trim().parse().ok()).collect();
                    if vals.len() >= 3 {
                        let read_table = |encoded: u32, count: usize| -> Vec<String> {
                            let byte_at = usize::try_from(u64::from(encoded) / 8).unwrap();
                            // SAFETY: `tables.cpu` is CPU-mapped for the full tables buffer; `byte_at` is an in-bounds 16-byte-aligned offset written in this run.
                            let raw = unsafe { std::slice::from_raw_parts((d.r.views.tables.cpu + byte_at) as *const u32, count) };
                            raw.iter().map(|&w| fmt_word(w)).collect()
                        };
                        let ta = read_table(vals[1], 8);
                        let tb = read_table(vals[2], 3);
                        vals[1] = 0;
                        vals[2] = 0;
                        return format!("computing words {head}{vals:?}{end} ta={ta:?} tb={tb:?}");
                    }
                }
                line
            })
            .collect()
    };

    let witness = Witness::new();
    let run = |d: &mut Desk, fast: bool| -> (Vec<String>, u64, u32) {
        let _guard = SwitchGuard::set(&TEST_FAST_TABLES, fast);
        let before_words = d.rec.tally.table_words;
        let list = alone(witness);
        // SAFETY: test context memory owned by `d`.
        unsafe {
            assert!(d.rec.begin());
            d.rec.scribe = Some(list);
            for (n, which) in [0usize, 1, 3, 0, 2, 1, 3, 0].into_iter().enumerate() {
                if n == 5 {
                    // Dirty tables with unchanged bindings to exercise `table_words` deduplication.
                    d.rec.tables[1].iter_mut().for_each(|t| t.dirty = true);
                }
                d.set(at::PROGRAM, programs[which]);
                d.set(constants + 8, n as u32);
                d.rec.dispatch([n as u32 + 1, 1, 1], None);
            }
        }
        let written_words = d.rec.tally.table_words - before_words;
        let ring_used = d.rec.ring.1;
        list.has_done_all();
        d.rec.scribe = None;
        d.rec.segment();
        let mut told = witness.told();
        let first = told.iter().position(|said| said.starts_with("dispatch ")).expect("a dispatch");
        let begins: Vec<String> = told.drain(..first).filter(|said| !said.starts_with("barriers ")).collect();
        let all = normalize(d, [begins, told].concat());
        (all, written_words, ring_used)
    };

    // Warm up once so initial PSO/table setup is settled, then compare from identical empty `piece`/`ring`.
    d.rec.book = None;
    let _ = run(&mut d, false);
    d.rec.room(PIECE, 16);
    d.rec.ring_slots(BLOCK);
    let (piece, block) = (d.rec.piece.0, d.rec.ring.0);
    let reset = |d: &mut Desk| {
        (d.rec.piece, d.rec.ring) = ((piece, 0), (block, 0));
        d.rec.copies.clear();
        d.rec.same.clear();
        d.rec.table_words.clear();
    };

    reset(&mut d);
    let (without, without_words, without_ring) = run(&mut d, false);
    reset(&mut d);
    let (with, with_words, with_ring) = run(&mut d, true);
    assert_eq!(with, without, "FAST_TABLES must preserve every call and every resolved table word");
    assert!(with_words < without_words, "FAST_TABLES should write fewer table words ({with_words} vs {without_words})");
    assert!(with_ring < without_ring, "FAST_TABLES should allocate fewer ring slots ({with_ring} vs {without_ring})");
}

/// With `XIAOHU_NATIVE_PC_FAST_STAGE=1`, every command-list call made during repeated graphics draws (vertex/index buffers,
/// depth bounds, transient views) and ray-tracing structure dispatches (cache miss, cache hit, and invalidation) matches the
/// plain path call-for-call.
#[test]
fn fast_stage_changes_no_call() {
    use super::super::rays::Built;
    use super::super::scribe::tests::{Witness, alone};
    use crate::engine::parts::TEST_FAST_STAGE;

    // Part A: graphics draws exercising unchanged vertex/index backing skip, depth-state cache, and transient views.
    let sources = [("vs_6_0", PLACES), ("ps_6_6", &format!("{FINDS}{COLOURS}"))];
    let code: Vec<_> = sources.iter().map_while(|(profile, source)| compiled(profile, source)).collect();
    let Ok([places, colours]) = <[Vec<u8>; 2]>::try_from(code) else { return };
    let table = [0, u32::from(TABLE_A), TABLE, 0];
    let system = [vec![], vec![252, 253], vec![]];
    let g_programs = [
        (0x51, 1, 0, Data { words: vec![[0, u32::from(CONSTANTS), FROM_CONSTANTS, 1]], ..Data::of(VERTEX) }.written(), places),
        (0x52, 2, 0, Data { words: vec![table], roots: system, ..Data::of(PIXEL) }.written(), colours),
    ];
    let g_objects = [drawing(3, 0x52, true)];
    let Some(mut gd) = Desk::new("fast-stage-gfx", &g_programs, &g_objects) else { return };
    let pipeline = gd.m.take(0x40);
    put(pipeline + 0x1d, 0x80u8);
    put(pipeline + 0x38, 1usize);
    let of_draws = gd.layout(2, &[(4, 1)], &[], &[(1, 0)]);
    let layout = gd.m.take(0x90);
    put(layout + 0x30, of_draws);
    put(layout + 0x50, [TABLE_A, 0xff, 0xff, 0xff]);
    put(layout + 0x56, [CONSTANTS, 2]);
    put(layout + 0x80, pipeline);
    gd.set(at::LAYOUT, layout);
    let shape = |format, flags| [3, 0, 0, 0, 8, 0, 8, 1 | 1 << 16, format, 1, 0, 0, flags, 0u32];
    let colour = api::plain(shape(28, TARGET), 0);
    let depth = api::plain(shape(40, DEPTH), 0);
    let onto = gd.onto(0, colour, false, None);
    let deep = gd.onto(0, depth, true, None);
    gd.set(at::TARGETS, onto);
    gd.set(at::TARGET_COUNT, 1u32);
    gd.set(at::DEPTH, deep);
    gd.set(at::PIPELINE, pipeline);
    gd.set(at::TOPOLOGY, 4u8);
    gd.set(at::VIEWPORT, [0f32, 0.0, 8.0, 8.0, 0.0, 1.0]);
    gd.set(at::SCISSOR, [0i32, 0, 8, 8]);
    let buffer = |d: &mut Desk, address: u64, count: u32, stride: u16| {
        let o = d.m.take(0x40);
        put(o + 0x38, address);
        put(o + 8, count);
        put(o + 0xc, stride);
        o
    };
    let vb0 = buffer(&mut gd, HIGH, 10, 8);
    let vb1 = buffer(&mut gd, HIGH + 0x80, 288, 1);
    let ib = buffer(&mut gd, HIGH + 0x500, 3, 2);
    gd.set(at::VERTEX, [vb0, vb1]);
    gd.set(at::VERTEX_COUNT, 2u32);
    gd.set(at::VERTEX_PLACE, [8u64, 0x80 << 32 | 16]);
    gd.set(at::INDEX, ib);
    gd.constants(1, ARENA + 0x40, 16);

    let witness = Witness::new();
    let run_gfx = |d: &mut Desk, fast: bool| -> Vec<String> {
        let _guard = SwitchGuard::set(&TEST_FAST_STAGE, fast);
        let list = alone(witness);
        // SAFETY: test context memory owned by `d`.
        unsafe {
            assert!(d.rec.begin());
            d.rec.scribe = Some(list);
            for n in 0..4u32 {
                // Depth bounds on for draws 0..2, off for draw 2, on again for draw 3 (tests depth_state hit + miss).
                d.set(at::DEPTH_STATE, u16::from(n != 2));
                d.set(at::DEPTH_BOUNDS, [0.1 * n as f32, 1.0]);
                d.rec.draw(Work::Indices { count: 3, instances: 1, first: 0, base: 0 });
            }
        }
        list.has_done_all();
        d.rec.scribe = None;
        d.rec.segment();
        let mut told = witness.told();
        let first = told.iter().position(|said| said.starts_with("draw ")).expect("a draw");
        let begins: Vec<String> = told.drain(..first).filter(|said| !said.starts_with("barriers ")).collect();
        [begins, told].concat()
    };

    let _ = run_gfx(&mut gd, false);
    gd.rec.room(PIECE, 16);
    gd.rec.ring_slots(BLOCK);
    let (g_piece, g_block) = (gd.rec.piece.0, gd.rec.ring.0);
    let reset_g = |d: &mut Desk| {
        (d.rec.piece, d.rec.ring) = ((g_piece, 0), (g_block, 0));
        d.rec.copies.clear();
        d.rec.same.clear();
    };
    reset_g(&mut gd);
    let gfx_without = run_gfx(&mut gd, false);
    reset_g(&mut gd);
    let gfx_with = run_gfx(&mut gd, true);
    assert_eq!(gfx_with, gfx_without, "FAST_STAGE must not change any graphics call");

    // Part B: compute dispatches reading a ray-tracing structure with `places` (tests `structure_with_places` + `ray_cache` invalidation).
    let Some(ray_code) = compiled("cs_6_6", "[numthreads(1,1,1)] void main() {}") else { return };
    let ray_data = Data {
        stage: COMPUTE,
        roots: [vec![], vec![248], vec![ROOT_UAV, 248, 254]],
        raw_srvs: vec![[248, u32::from(TABLE_A), 1, 1]],
        ..Data::default()
    };
    let ray_obj = Object { programs: vec![(5, 0x7ace)], parts: vec![] };
    let Some(mut rd) = Desk::new("fast-stage-rays", &[(0x7ace, 3, 0, ray_data.written(), ray_code)], &[ray_obj]) else { return };
    let ray_table = rd.layout(2, &[(3, 1)], &[], &[]);
    let ray_prog = rd.m.take(0x130);
    put(ray_prog + 0x108, [0xffu8, 0xff, TABLE_A, 0xff]);
    put(ray_prog + 0xe8 + 16, ray_table);
    put(ray_prog + 0x10e, [CONSTANTS, 1]);
    put(ray_prog + 0x112, [ROOT_UAV, 1]);
    put(ray_prog + 0x120, 1usize);
    rd.set(at::PROGRAM, ray_prog);
    rd.set(Pipe::Compute.values().3, RESULTS);

    // Register a built top-level structure in `rd.r.rays` and bind its raw record in slot 3.
    let Some(tlas) = rd.r.rays.take(4096) else { return };
    let mut desc = [0u32; 10];
    (desc[1], desc[4], desc[5]) = (11, tlas as u32, (tlas >> 32) as u32);
    let rec_words = super::super::records::of_object(false, super::super::resources::Name::default(), Some(&desc), super::super::records::NOWHERE).expect("a view of a structure");
    assert_eq!(super::super::records::structure_of(&rec_words), Some(tlas));
    let rec_addr = rd.m.of(rec_words);
    rd.bind(0, 3, rec_addr);

    let witness_r = Witness::new();
    let run_rays = |d: &mut Desk, fast: bool| -> (Vec<String>, u8, bool) {
        let _guard = SwitchGuard::set(&TEST_FAST_STAGE, fast);
        // Built on list 0 (already over) so `resolve` returns `cacheable = true`.
        let built = Built { flags: 0, sum: 1, small: false, update_scratch: 0 };
        d.r.rays.built(tlas, built, 256, None);
        let list = alone(witness_r);
        let mut cached_peak = 0u8;
        let gen_before;
        let gen_after;
        // SAFETY: test context memory owned by `d`.
        unsafe {
            assert!(d.rec.begin());
            d.rec.scribe = Some(list);
            // Miss -> Hit -> Hit.
            for n in 1..=3u32 {
                d.rec.dispatch([n, 1, 1], None);
                cached_peak = cached_peak.max(d.rec.ray_cache.2);
            }
            gen_before = d.rec.ray_cache.0;
            // Invalidate by marking the structure rebuilt (bumps `rays.generation` while keeping the same `beside` pool slot), then dispatch again.
            d.r.rays.built(tlas, built, 256, None);
            d.rec.dispatch([4, 1, 1], None);
            gen_after = d.rec.ray_cache.0;
        }
        list.has_done_all();
        d.rec.scribe = None;
        d.rec.segment();
        let mut told = witness_r.told();
        let first = told.iter().position(|said| said.starts_with("dispatch ")).expect("a dispatch");
        let begins: Vec<String> = told.drain(..first).filter(|said| !said.starts_with("barriers ")).collect();
        ([begins, told].concat(), cached_peak, gen_after > gen_before)
    };

    // Warm up once so the initial PSO bind on the real list has happened before comparing.
    let _ = run_rays(&mut rd, false);
    let (rays_without, _, _) = run_rays(&mut rd, false);
    let (rays_with, cached_peak, gen_bumped) = run_rays(&mut rd, true);
    assert_eq!(rays_with, rays_without, "FAST_STAGE must not change any ray-tracing dispatch call");
    assert!(cached_peak >= 1 && gen_bumped, "FAST_STAGE should populate per-list ray_cache and invalidate on generation bump");
}

#[test]
fn uav_to_read_layout_barriers_cover_their_own_waits() {
    // UAV -> SRV (6) / COPY_SRC (7) / DIRECT_QUEUE_GENERIC_READ (19) / DIRECT_QUEUE_SRV (21) / UNDEFINED are covered by Layout::Written -> Layout::Home.
    for after in [6, 7, 19, 21, u32::MAX] {
        assert!(written_to_home_reads([WRITTEN, after]), "after={after}");
    }
    // UAV -> UAV, UAV -> DEPTH_READ (5), UAV -> COPY_DEST (8), UAV -> RESOLVE_SOURCE (9), UAV -> RESOLVE_DEST (10),
    // and non-UAV sources still need their memory wait.
    for pair in [[WRITTEN, WRITTEN], [WRITTEN, 0], [WRITTEN, 2], [WRITTEN, 4], [WRITTEN, 5], [WRITTEN, 8], [WRITTEN, 9], [WRITTEN, 10], [WRITTEN, 11], [8, 6], [10, 6], [6, WRITTEN]] {
        assert!(!written_to_home_reads(pair), "pair={pair:?}");
    }
}

#[test]
fn exact_rt_barriers_stay_off_when_ray_tracing_is_off() {
    assert!(!wants_exact_rt(false, true, true));
    assert!(!wants_exact_rt(false, true, false));
    assert!(!wants_exact_rt(true, false, true));
    assert!(!wants_exact_rt(true, true, false));
    assert!(wants_exact_rt(true, true, true));
}

#[test]
fn direct_depth_copy_checks_exact_whole_single_plane_match() {
    use super::super::decode::Part as ViewPart;
    use super::super::textures::DEPTH;

    let shape = |w, h, slices, mips, format, samples| Shape { dimension: 3, width: w, height: h, depth: slices, mips, format, samples, flags: DEPTH };
    let whole = |slices| ViewPart { first_mip: 0, mips: 1, first_slice: 0, slices, plane: 0 };

    // Lamp shadow maps seen across 120 frames (1, 3, and 6 slices, 128..2048 px, single-plane D16/D32).
    for (w, h, slices, fmt) in [(256, 256, 3, 53), (256, 256, 6, 53), (512, 512, 1, 39), (2048, 2048, 1, 53)] {
        let s = shape(w, h, slices, 1, fmt, 1);
        let p = whole(slices);
        assert!(can_direct_depth_copy(&s, true, fmt, 1, p, &s, true, fmt, 1, p, [(w / 32) as u32, h / 32, slices]));
    }
    let s = shape(256, 256, 3, 1, 53, 1);
    let p = whole(3);
    // Reject non-depth, 2-plane depth+stencil, format/size/slice/mip/sample/volume mismatches, partial views, and partial groups.
    assert!(!can_direct_depth_copy(&s, false, 53, 1, p, &s, true, 53, 1, p, [8, 8, 3]));
    assert!(!can_direct_depth_copy(&s, true, 53, 2, p, &s, true, 53, 2, p, [8, 8, 3]));
    assert!(!can_direct_depth_copy(&s, true, 53, 1, p, &s, true, 39, 1, p, [8, 8, 3]));
    assert!(!can_direct_depth_copy(&s, true, 53, 1, p, &shape(512, 256, 3, 1, 53, 1), true, 53, 1, p, [16, 8, 3]));
    assert!(!can_direct_depth_copy(&s, true, 53, 1, p, &shape(256, 256, 6, 1, 53, 1), true, 53, 1, whole(6), [8, 8, 6]));
    assert!(!can_direct_depth_copy(&shape(256, 256, 3, 2, 53, 1), true, 53, 1, p, &shape(256, 256, 3, 2, 53, 1), true, 53, 1, p, [8, 8, 3]));
    assert!(!can_direct_depth_copy(&shape(256, 256, 3, 1, 53, 2), true, 53, 1, p, &shape(256, 256, 3, 1, 53, 2), true, 53, 1, p, [8, 8, 3]));
    assert!(!can_direct_depth_copy(&s, true, 53, 1, ViewPart { first_slice: 1, slices: 2, ..p }, &s, true, 53, 1, p, [8, 8, 3]));
    assert!(!can_direct_depth_copy(&s, true, 53, 1, p, &s, true, 53, 1, p, [7, 8, 3]));
    assert!(!can_direct_depth_copy(&s, true, 53, 1, p, &s, true, 53, 1, p, [8, 7, 3]));
    assert!(!can_direct_depth_copy(&s, true, 53, 1, p, &s, true, 53, 1, p, [8, 8, 2]));
    assert!(!can_direct_depth_copy(&s, true, 53, 1, p, &s, true, 53, 1, p, [8, 8, 4]));
}

#[test]
fn keep_table_cells_snapshot_matching_rejects_modified_records_and_moved_memory() {
    let Some(gpu) = Gpu::get() else { return };
    let space = Space::new(&gpu.device).expect("space");
    let addr = HIGH + 0x1000;
    space.hold(addr, 4096).expect("held");
    let va = space.va(addr);
    assert_ne!(va, 0);

    let mut rec_words = constant_record(addr, 64);
    let rec_ptr = std::ptr::from_ref(&rec_words) as u64;
    let cell = Cell { record: rec_ptr, slot: SYSTEM + 10, short: 0, va: va + 4, known: true };
    let snap = CellSnap { words: rec_words, address: addr, shift: 4 };
    let prev_cells = [EMPTY, cell];
    let prev_snaps = [CellSnap::NONE, snap];

    // SAFETY: `rec_ptr` points to live 32-byte `rec_words` on the stack.
    unsafe {
        // Exact match at the same entry and when the layout shifted the entry index.
        assert!(match_kept_cell(cell, snap, rec_ptr, &space));
        assert!(find_kept_cell(&prev_cells, &prev_snaps, 1, rec_ptr, &space).is_some());
        assert!(find_kept_cell(&prev_cells, &prev_snaps, 0, rec_ptr, &space).is_some());

        // Rejects unknown, zero-VA (texture), wrong-VA, or untagged snapshots.
        assert!(!match_kept_cell(Cell { known: false, ..cell }, snap, rec_ptr, &space));
        assert!(!match_kept_cell(Cell { va: 0, ..cell }, snap, rec_ptr, &space));
        assert!(!match_kept_cell(Cell { va: va + 8, ..cell }, snap, rec_ptr, &space));
        assert!(!match_kept_cell(cell, CellSnap::NONE, rec_ptr, &space));

        // Any single-bit change in the 32-byte record invalidates reuse immediately.
        rec_words[4] ^= 1;
        assert!(!match_kept_cell(cell, snap, rec_ptr, &space));
        assert!(find_kept_cell(&prev_cells, &prev_snaps, 1, rec_ptr, &space).is_none());
    }
}

/// With `XIAOHU_NATIVE_PC_KEEP_TABLE_CELLS=1`, dirtying a non-ready table mid-list keeps unchanged transient buffer and
/// constant cells (avoiding duplicate ring-slot and descriptor writes) while still invalidating immediately when a record
/// is overwritten in place, producing identical command-list calls.
#[test]
fn keep_table_cells_changes_no_call_and_saves_transient_views() {
    use super::super::scribe::tests::{Witness, alone};
    use crate::engine::parts::TEST_KEEP_TABLE_CELLS;

    let Some(code) = compiled("cs_6_6", &format!("#define raw plain_raw\n{FINDS}{READS}")) else { return };
    let data = Data {
        stage: COMPUTE,
        words: vec![
            [0, u32::from(CONSTANTS), FROM_CONSTANTS, 2],
            [1, u32::from(TABLE_A), TABLE, 0],
            [2, u32::from(TABLE_B), TABLE, 0],
            [4, 0, SHIFTS, 0],
            [5, u32::from(CONSTANTS), FROM_CONSTANTS, 0],
        ],
        roots: [vec![128], vec![ROOT_SRV, 252, 253, 128], vec![ROOT_UAV]],
        slot_views: vec![[u32::from(TABLE_A), 5], [u32::from(TABLE_B), 2]],
        cbvs: vec![[128, u32::from(TABLE_A), 4]],
        raw_srvs: vec![[128, u32::from(TABLE_A), 3, 0]],
        srvs: [(2, 10), (2, 10), (2, 10), (1, 11), (2, 10), (3, 11)].iter().zip(0..).map(|(&(entry, shape), n)| [n, u32::from(TABLE_A), entry, shape]).collect(),
        bundle: 2,
        ..Data::default()
    };
    let Some(mut d) = Desk::new("keep-table-cells", &[(0xc311, 3, 0, data.written(), code)], &[Object { programs: vec![(5, 0xc311)], parts: vec![] }]) else { return };
    persistent(&d);

    let a = d.layout(8, &[(3, 1), (4, 3), (5, 2), (6, 7)], &[], &[(1, 0), (2, 4), (9, 5), (11, 6)]);
    let b = d.layout(3, &[(3, 0), (3, 1), (3, 2)], &[], &[]);
    let program = d.m.take(0x130);
    [0xffu8, 0xff, TABLE_A, TABLE_B].iter().enumerate().for_each(|(i, s)| put(program + 0x108 + i, *s));
    put(program + 0xe8 + 16, a);
    put(program + 0xe8 + 24, b);
    put(program + 0x10e, [CONSTANTS, 4]);
    put(program + 0x110, [ROOT_SRV, 1]);
    put(program + 0x112, [ROOT_UAV, 1]);
    put(program + 0x120, 1usize);

    let placed_raw = |addr: u64| -> Words {
        let shapes = super::super::records::Shapes::new(4);
        let mut res = [0u32; 14];
        res[0] = 1;
        let mut desc = [0u32; 16];
        desc[0] = 39;
        desc[1] = super::super::decode::BUFFER;
        desc[2] = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        desc[6] = 16;
        desc[8] = 1;
        desc[10] = addr as u32;
        desc[11] = (addr >> 32) as u32;
        super::super::records::placed(&shapes, false, &res, &desc, super::super::records::NOWHERE).expect("placed raw buffer")
    };

    // Slot 6 holds a transient placed raw buffer SRV outside the arena so it allocates a ring slot via `buffer_ring`.
    let words_v1 = placed_raw(HIGH + 0x400);
    let words_v2 = placed_raw(HIGH + 0x600);
    assert!(matches!(d.r.views.raw_view_of(&words_v1), RawView::Buffer(_)));
    let transient_rec = d.m.of(words_v1);
    [(3, 7), (4, 8), (5, 9)].iter().for_each(|&(slot, record)| d.bind(0, slot, d.record(record)));
    d.bind(0, 6, transient_rec);
    d.constants(1, ARENA + 0x40, 16);
    d.constants(2, d.arena as u64 + 0x100, 16);
    d.constants(9, ARENA + 0x200, 64);

    let (ready, constants, shader, unordered) = Pipe::Compute.values();
    d.set(at::PROGRAM, program);
    d.set(ready + 24, d.record(20) as u64 + 0x7000_0000_0000);
    d.set(constants, [1u32, 2, 1234, 4]);
    d.set(shader, HIGH + 0x204);
    d.set(unordered, RESULTS);

    let normalize = |d: &Desk, told: Vec<String>| -> Vec<String> {
        let fmt_word = |w: u32| -> String {
            if w < 0x8000_0000 && w >= SYSTEM + 4 {
                format!("ring({:#x},+{})", d.r.views.va(w), d.r.views.shift(w))
            } else {
                w.to_string()
            }
        };
        told.into_iter()
            .map(|line| {
                if let Some(rest) = line.strip_prefix("computing words ")
                    && let Some((head, tail)) = rest.split_once('[')
                    && let Some((nums, end)) = tail.split_once(']')
                {
                    let mut vals: Vec<u32> = nums.split(',').filter_map(|s| s.trim().parse().ok()).collect();
                    if vals.len() >= 3 {
                        let read_table = |encoded: u32, count: usize| -> Vec<String> {
                            let byte_at = usize::try_from(u64::from(encoded) / 8).unwrap();
                            // SAFETY: `tables.cpu` is mapped for the full tables buffer; `byte_at` is an in-bounds offset written here.
                            let raw = unsafe { std::slice::from_raw_parts((d.r.views.tables.cpu + byte_at) as *const u32, count) };
                            raw.iter().map(|&w| fmt_word(w)).collect()
                        };
                        let ta = read_table(vals[1], 8);
                        let tb = read_table(vals[2], 3);
                        vals[1] = 0;
                        vals[2] = 0;
                        return format!("computing words {head}{vals:?}{end} ta={ta:?} tb={tb:?}");
                    }
                }
                line
            })
            .collect()
    };

    let witness = Witness::new();
    let run = |d: &mut Desk, keep: bool| -> (Vec<String>, u64, u32) {
        let _guard = SwitchGuard::set(&TEST_KEEP_TABLE_CELLS, keep);
        put(transient_rec, words_v1);
        let kept_before = d.rec.tally.table_cells_kept;
        let list = alone(witness);
        // SAFETY: test context memory owned by `d`.
        unsafe {
            assert!(d.rec.begin());
            d.rec.scribe = Some(list);
            // Dispatch 0: initial table build.
            d.set(constants + 8, 1u32);
            d.rec.dispatch([1, 1, 1], None);
            // Dispatch 1: table dirtied with unchanged transient records (should keep cells and ring slot).
            d.rec.tables[1].iter_mut().for_each(|t| t.dirty = true);
            d.set(constants + 8, 2u32);
            d.rec.dispatch([2, 1, 1], None);
            // Dispatch 2: transient buffer record modified in place + table dirtied (must invalidate and rebuild).
            put(transient_rec, words_v2);
            d.rec.tables[1].iter_mut().for_each(|t| t.dirty = true);
            d.set(constants + 8, 3u32);
            d.rec.dispatch([3, 1, 1], None);
        }
        let kept_hits = d.rec.tally.table_cells_kept - kept_before;
        let ring_used = d.rec.ring.1;
        list.has_done_all();
        d.rec.scribe = None;
        d.rec.segment();
        let mut told = witness.told();
        let first = told.iter().position(|said| said.starts_with("dispatch ")).expect("a dispatch");
        let begins: Vec<String> = told.drain(..first).filter(|said| !said.starts_with("barriers ")).collect();
        (normalize(d, [begins, told].concat()), kept_hits, ring_used)
    };

    // Disable `read_cache` so ring-slot savings come strictly from `KEEP_TABLE_CELLS`.
    d.rec.read_cache = None;
    let _ = run(&mut d, false);
    d.rec.room(PIECE, 16);
    d.rec.ring_slots(BLOCK);
    let (piece, block) = (d.rec.piece.0, d.rec.ring.0);
    let reset = |d: &mut Desk| {
        (d.rec.piece, d.rec.ring) = ((piece, 0), (block, 0));
        d.rec.copies.clear();
        d.rec.same.clear();
        d.rec.table_words.clear();
    };

    reset(&mut d);
    let (without, kept_off, ring_off) = run(&mut d, false);
    reset(&mut d);
    let (with, kept_on, ring_on) = run(&mut d, true);
    assert_eq!(with, without, "KEEP_TABLE_CELLS must preserve every command-list call and table word");
    assert_eq!(kept_off, 0);
    assert!(kept_on >= 2, "expected unchanged transient cells to be kept on mid-list rebuild, got {kept_on}");
    assert!(ring_on < ring_off, "KEEP_TABLE_CELLS should allocate fewer ring slots ({ring_on} vs {ring_off})");
}

/// With `XIAOHU_NATIVE_PC_ASIDE_INLINE=1`, `Recorder::aside` runs inside the already-open graphics command list
/// instead of closing before and after, turning a `work -> aside -> work` stretch from 3 submitted lists into 1
/// while preserving `last()` and resetting cached D3D12 command-list state.
#[test]
fn aside_inline_keeps_open_list_and_resets_cached_state() {
    use crate::engine::parts::TEST_ASIDE_INLINE;

    let Some(mut d) = Desk::new("aside-inline", &[], &[]) else { return };

    // Default / off: work -> aside -> work closes before and after aside (3 submitted lists).
    {
        let _guard = SwitchGuard::set(&TEST_ASIDE_INLINE, false);
        let before = d.ran.lock().unwrap().tokens.len();
        let mut ran_cb = 0u32;
        // SAFETY: test context owned by `d`.
        unsafe {
            assert!(d.rec.begin());
            d.rec.worked = true;
            assert!(d.rec.aside(&[], |_| ran_cb += 1));
            assert!(d.rec.open.is_none(), "with ASIDE_INLINE off, aside closes its own list");
            assert!(d.rec.begin());
            d.rec.worked = true;
            d.rec.end();
        }
        assert_eq!(ran_cb, 1);
        assert_eq!(d.ran.lock().unwrap().tokens.len() - before, 3);
        d.rec.segment();
    }

    // With ASIDE_INLINE on: work -> aside -> work stays on 1 open list (1 submitted list).
    {
        let _guard = SwitchGuard::set(&TEST_ASIDE_INLINE, true);
        let before = d.ran.lock().unwrap().tokens.len();
        let mut ran_cb = 0u32;
        // SAFETY: test context owned by `d`.
        unsafe {
            assert!(d.rec.begin());
            let first_name = d.rec.last();
            d.rec.worked = true;
            d.rec.state = 0x1234;
            d.rec.targets_of = Some(([1; 9], 2));
            d.rec.hits = 7;
            d.rec.no_sort = true;
            d.rec.tables[0][0].dirty = false;
            assert!(d.rec.aside(&[], |_| ran_cb += 1));
            assert!(d.rec.open.is_some(), "inline aside must leave the graphics list open");
            assert!(d.rec.aside_reenter, "inline aside must defer tracker re-entry until engine work resumes");
            assert_eq!(d.rec.last(), first_name, "inline aside must preserve the open list's number");
            assert_eq!(d.rec.state, 0, "inline aside must invalidate cached pipeline state");
            assert!(d.rec.targets_of.is_none(), "inline aside must invalidate cached render targets");
            assert!(d.rec.bound.is_empty(), "inline aside must clear cached bound targets");
            assert_eq!(d.rec.hits, 0, "inline aside must reset hit-shade counter");
            assert!(!d.rec.no_sort, "inline aside must reset pending sort-skip state");
            assert!(d.rec.tables[0][0].dirty, "inline aside must dirty cached descriptor tables");
            // Back-to-back inline aside stays on the same list and keeps re-entry deferred.
            assert!(d.rec.aside(&[], |_| ran_cb += 1));
            assert!(d.rec.aside_reenter);
            assert_eq!(d.rec.last(), first_name);
            assert!(d.rec.begin());
            assert!(!d.rec.aside_reenter, "begin() must complete deferred tracker re-entry");
            assert_eq!(d.rec.last(), first_name, "subsequent work must stay on the same list");
            d.rec.worked = true;
            d.rec.end();
        }
        assert_eq!(ran_cb, 2);
        assert_eq!(d.ran.lock().unwrap().tokens.len() - before, 1);
        d.rec.segment();
    }

    // Even with ASIDE_INLINE on, `aside_alone` (used by external upscaler DLLs) always splits into its own list.
    {
        let _guard = SwitchGuard::set(&TEST_ASIDE_INLINE, true);
        let before = d.ran.lock().unwrap().tokens.len();
        let mut ran_cb = 0u32;
        // SAFETY: test context owned by `d`.
        unsafe {
            assert!(d.rec.begin());
            d.rec.worked = true;
            assert!(d.rec.aside_alone(&[], |_| ran_cb += 1));
            assert!(d.rec.open.is_none(), "aside_alone must close its own list even when ASIDE_INLINE is on");
            assert!(!d.rec.aside_reenter);
            assert!(d.rec.begin());
            d.rec.worked = true;
            d.rec.end();
        }
        assert_eq!(ran_cb, 1);
        assert_eq!(d.ran.lock().unwrap().tokens.len() - before, 3);
        d.rec.segment();
    }

    // Inline aside at the start of a segment (no list open yet) opens once and stays open for following work.
    {
        let _guard = SwitchGuard::set(&TEST_ASIDE_INLINE, true);
        let before = d.ran.lock().unwrap().tokens.len();
        let mut ran_cb = 0u32;
        // SAFETY: test context owned by `d`.
        unsafe {
            assert!(d.rec.open.is_none());
            assert!(d.rec.aside(&[], |_| ran_cb += 1));
            assert!(d.rec.open.is_some());
            let name = d.rec.last();
            assert!(d.rec.begin());
            assert_eq!(d.rec.last(), name);
            d.rec.end();
        }
        assert_eq!(ran_cb, 1);
        assert_eq!(d.ran.lock().unwrap().tokens.len() - before, 1);
        d.rec.segment();
    }

    d.r.frame();
    d.quiet();
}

/// With `XIAOHU_NATIVE_PC_DRAW_FAST_STATE=1`, empty `barriers_for` calls return before touching `said`/`waiting`,
/// and raw index/vertex caches skip redundant VA lookups while invalidating on header mutation or list reset.
#[test]
fn draw_fast_state_caches_index_vertex_and_barriers_without_stale_state() {
    use crate::engine::parts::TEST_DRAW_FAST_STATE;

    let Some(mut d) = Desk::new("draw-fast-state", &[], &[]) else { return };
    let _guard = SwitchGuard::set(&TEST_DRAW_FAST_STATE, true);

    const VB_A: u64 = 0x7_1000_0000;
    const VB_B: u64 = 0x7_1001_0000;
    const IB_A: u64 = 0x7_1002_0000;
    const IB_B: u64 = 0x7_1003_0000;
    for addr in [VB_A, VB_B, IB_A, IB_B] {
        d.r.space.hold(addr, 1 << 16).expect("buffer space");
    }

    let vb_obj = d.m.take(0x40);
    put(vb_obj + 8, 64u32);
    put(vb_obj + 0xc, 16u16);
    put(vb_obj + 0x38, VB_A);

    let ib_obj = d.m.take(0x40);
    put(ib_obj + 8, 96u32);
    put(ib_obj + 0xc, 2u16);
    put(ib_obj + 0x38, IB_A);

    d.set(at::VERTEX_COUNT, 1u32);
    d.set(at::VERTEX, vb_obj);
    d.set(at::VERTEX_PLACE, 16u64);

    // SAFETY: test context owned by `d`.
    unsafe {
        assert!(d.rec.begin());
        assert!(!d.rec.inbox.pending());
        // Empty barrier fast path leaves inbox/said untouched and processes queued barriers once present.
        d.rec.barriers();
        assert!(d.rec.said.is_empty());
        d.rec.inbox.put([Said::Memory { sync: [0; 2], access: [0; 2] }]);
        assert!(d.rec.inbox.pending());
        d.rec.barriers();
        assert!(!d.rec.inbox.pending());

        let list = d.rec.list();
        // First bind populates both resolved views and raw caches.
        d.rec.vertex_buffers(&list);
        assert_eq!(d.rec.vertex_raw, vec![(VB_A, 64, 16, 16)]);
        assert_eq!(d.rec.vertices.len(), 1);
        assert_eq!(d.rec.vertices[0].BufferLocation, d.r.space.va(VB_A));

        d.rec.index_buffer(&list, ib_obj);
        assert_eq!(d.rec.fixed.index_raw, Some((IB_A, 96, 2)));
        assert_eq!(d.rec.fixed.index, Some((d.r.space.va(IB_A), 192, false)));

        // Repeated bind with identical raw headers hits fast path and keeps exact bindings.
        d.rec.vertex_buffers(&list);
        d.rec.index_buffer(&list, ib_obj);
        assert_eq!(d.rec.vertices[0].BufferLocation, d.r.space.va(VB_A));
        assert_eq!(d.rec.fixed.index, Some((d.r.space.va(IB_A), 192, false)));

        // In-place header mutation misses raw cache and updates bound GPU VA.
        put(vb_obj + 0x38, VB_B);
        put(ib_obj + 0x38, IB_B);
        put(ib_obj + 0xc, 4u16);
        d.rec.vertex_buffers(&list);
        d.rec.index_buffer(&list, ib_obj);
        assert_eq!(d.rec.vertex_raw, vec![(VB_B, 64, 16, 16)]);
        assert_eq!(d.rec.vertices[0].BufferLocation, d.r.space.va(VB_B));
        assert_eq!(d.rec.fixed.index_raw, Some((IB_B, 96, 4)));
        assert_eq!(d.rec.fixed.index, Some((d.r.space.va(IB_B), 384, true)));

        // Unbinding index buffer (`object == 0`) clears `index_raw`.
        d.rec.index_buffer(&list, 0);
        assert_eq!(d.rec.fixed.index_raw, None);
        assert_eq!(d.rec.fixed.index, Some((0, 0, false)));
        drop(list);

        // List boundary clears both raw caches.
        d.rec.worked = true;
        d.rec.end();
        assert!(d.rec.begin());
        assert!(d.rec.vertex_raw.is_empty());
        assert_eq!(d.rec.fixed.index_raw, None);
        assert_eq!(d.rec.fixed.raw_scissor, None);
        d.rec.end();
    }
    d.rec.segment();
    d.r.frame();
    d.quiet();
}
