//! How much of what is drawn nobody ever sees (`XIAOHU_VIS_AUDIT=1`, off).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! For measuring only. In one frame out of [`EVERY`] each draw the title
//! records stands between two host queries: the pipeline's statistics (mesh
//! groups, triangles, pixels) and the samples that passed the depth and
//! stencil tests. Every five seconds a table says, for each render phase, how
//! many draws had nothing to draw, how many drew and left no sample, and how
//! much work those took. It decides whether leaving unseen things out by a
//! pass of our own can pay ([`verdict`]).
//!
//! The picture stays as it is: a query only counts, no shader, state or
//! barrier changes. Nothing waits: the counts are read when the list's flight
//! has landed, as the timestamps of `crate::cardzones` are, and a list keeps
//! its heaps until it is reset. Draws while a query of the title's is open are
//! left out and counted (one list may have one open query of a kind).
//!
//! What the numbers are NOT:
//! - A sample counts when it is drawn. What a later draw covers was "seen":
//!   the share of unseen work is a lower bound, and `over` (samples for each
//!   pixel of the view) says how much is covered later.
//! - A query knows draws, not the mesh groups inside one. So the unseen groups
//!   are given as a range. Low: all groups of draws without a sample, and those
//!   a seen draw has more of than samples or triangles. High: what the share of
//!   unseen draws of a size allows if the groups of a draw are hidden
//!   independently of each other ([`upper`]); in truth neighbours are hidden
//!   together, which lies below.
//! - A draw whose shaders also write to buffers or images is not called unseen:
//!   it may have been made for what it writes.
//! - The frames that are counted take longer. Do not judge frame times with it.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use crate::cardzones::ProgramTag;
use crate::host::HostList;

/// One frame out of so many is counted.
const EVERY: u64 = 30;
/// Draws a chunk of queries holds; its results fit one 64 KiB block.
const CHUNK: usize = 512;
/// Chunks a list may take; draws past them are left out and counted.
const CHUNKS_MOST: usize = 16;
/// So many frames after its begin a counted frame has landed for sure.
const LANDED_AFTER: u64 = 20;
/// Words of `D3D12_QUERY_DATA_PIPELINE_STATISTICS1`, and of the older form
/// without the mesh stages.
const WORDS: usize = 14;
const WORDS_OLD: usize = 11;
/// The rows of single programs in the table.
const PROGRAMS_SHOWN: usize = 16;
const OUTSIDE: &str = "outside render phases";

/// Whether the switch is set. Read once, before the title runs.
pub fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_VIS_AUDIT",
        "VICTORY_VIS_AUDIT",
        "count the draws nobody sees (a measurement, makes one frame in 30 longer)",
    )
}

/// The number of the frame being counted; 0: this frame is not.
static NOW: AtomicU64 = AtomicU64::new(0);
/// Frames begun.
static FRAME: AtomicU64 = AtomicU64::new(0);
/// The title's render thread says when a frame begins ([`frame_begins`]).
static HOOKED: AtomicBool = AtomicBool::new(false);
static PAUSED: AtomicBool = AtomicBool::new(false);
/// Queries could not be made: nothing is counted any more.
static FAILED: AtomicBool = AtomicBool::new(false);

/// Whether draws recorded now are counted.
#[inline(always)]
pub(crate) fn now() -> bool {
    NOW.load(Relaxed) != 0
}

/// Counts or stops counting from the next frame on (`XIAOHU_AT`). False if
/// the switch was not set at the start: the render phases have no names then.
pub(crate) fn ask(on: bool) -> bool {
    PAUSED.store(!on, Relaxed);
    configured()
}

/// The title's render thread begins a frame.
pub fn frame_begins() {
    if configured() {
        HOOKED.store(true, Relaxed);
        next_frame();
    }
}

/// A frame was presented: stands in for [`frame_begins`] on a build of the
/// title without that hook.
pub(crate) fn presented() {
    if configured() && !HOOKED.load(Relaxed) {
        next_frame();
    }
}

fn next_frame() {
    let frame = FRAME.fetch_add(1, Relaxed) + 1;
    let counted = frame.is_multiple_of(EVERY) && !PAUSED.load(Relaxed) && !FAILED.load(Relaxed);
    NOW.store(if counted { frame } else { 0 }, Relaxed);
}

/// The programs of a draw, as the table names them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Program {
    name: &'static str,
    /// What `XIAOHU_CARD_TIMES=full` sums the time under.
    tag: Option<ProgramTag>,
    /// A shader of it can write to buffers or images.
    writes: bool,
}

impl Program {
    pub(crate) fn of(p: &crate::pipeline::host::HostPipeline) -> Self {
        let _ = crate::cardzones::pipeline(p);
        let name = p.card_name.get().copied().unwrap_or("draws");
        Self {
            name: name.strip_prefix("draws: ").unwrap_or(name),
            tag: crate::cardzones::pipeline_program(p),
            writes: p.stages.iter().any(|s| {
                let meta = s.meta();
                meta.stores || meta.stores_images
            }),
        }
    }
}

/// What the card counted for one draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Vertices read and vertex shaders run.
    vertices: u64,
    /// Amplification shaders run.
    tasks: u64,
    /// Mesh shaders run: groups, or their threads ([`threads`]).
    meshes: u64,
    /// Triangles handed to the rasterizer, those of no size among them.
    made: u64,
    /// Triangles left behind the clipper.
    clipped: u64,
    /// Pixel shaders run.
    pixels: u64,
    /// Samples that passed the depth and stencil tests.
    samples: u64,
}

impl Counts {
    /// From the words of the pipeline's statistics (either form) and the
    /// samples.
    pub(crate) fn read(words: &[u64], samples: u64) -> Self {
        let word = |i: usize| words.get(i).copied().unwrap_or(0);
        Self {
            vertices: word(0).max(word(2)),
            tasks: word(11),
            meshes: word(12),
            made: word(5).max(word(13)),
            clipped: word(6),
            pixels: word(7),
            samples,
        }
    }

    /// Its arguments held nothing: no shader ran.
    fn nothing(&self) -> bool {
        self.vertices + self.tasks + self.meshes + self.made == 0
    }

    /// About how many mesh groups ran, by the triangles they made (a group makes
    /// 128, those of no size among them); 0 only if none did.
    pub(crate) fn groups(&self) -> u32 {
        if self.nothing() {
            0
        } else {
            self.made.div_ceil(128).clamp(1, u64::from(u32::MAX)) as u32
        }
    }
}

/// What came of a draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// Its arguments held nothing: no shader ran.
    Empty,
    Unseen,
    /// No sample, but its shaders can write elsewhere.
    UnseenWrites,
    Seen,
}

/// One counted draw.
#[derive(Clone, Copy, Debug)]
struct Draw {
    frame: u64,
    phase: &'static str,
    program: Program,
    /// Records an indirect draw may read; `None`: a direct one.
    records: Option<u32>,
    /// Pixels of its viewport.
    area: u64,
    counts: Counts,
}

impl Draw {
    fn end(&self) -> End {
        let c = &self.counts;
        if c.nothing() {
            End::Empty
        } else if c.samples != 0 {
            End::Seen
        } else if self.program.writes {
            End::UnseenWrites
        } else {
            End::Unseen
        }
    }
}

/// The two query heaps of [`CHUNK`] draws and where they are read: the
/// statistics first, the samples behind them.
struct Chunk {
    statistics: ID3D12QueryHeap,
    samples: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// `back`, mapped for as long as it lives.
    at: *const u64,
}

// SAFETY: D3D12 objects are free-threaded; `at` is a mapping `back` holds,
// read only once the list that wrote it has run.
unsafe impl Send for Chunk {}

/// Chunks no list holds.
static SPARE: Mutex<Vec<Chunk>> = Mutex::new(Vec::new());

/// The form of the pipeline's statistics this card gives.
#[derive(Clone, Copy)]
pub(crate) struct Form {
    pub(crate) heap: D3D12_QUERY_HEAP_TYPE,
    pub(crate) query: D3D12_QUERY_TYPE,
    pub(crate) words: usize,
}

pub(crate) fn form() -> Form {
    static FORM: OnceLock<Form> = OnceLock::new();
    *FORM.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS9::default();
        let mesh = crate::host::host().is_some_and(|host| {
            // SAFETY: a plain query into a struct of its size.
            let asked = unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS9,
                    (&raw mut o).cast(),
                    size_of_val(&o) as u32,
                )
            };
            asked.is_ok() && o.MeshShaderPipelineStatsSupported.as_bool()
        });
        if mesh {
            Form {
                heap: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS1,
                query: D3D12_QUERY_TYPE_PIPELINE_STATISTICS1,
                words: WORDS,
            }
        } else {
            tracing::warn!(
                "XIAOHU_VIS_AUDIT: this driver does not count mesh shaders; a mesh draw without a triangle is called empty"
            );
            Form {
                heap: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS,
                query: D3D12_QUERY_TYPE_PIPELINE_STATISTICS,
                words: WORDS_OLD,
            }
        }
    })
}

fn make_chunk() -> Option<Chunk> {
    let device = &crate::host::host()?.device;
    let form = form();
    let heap = |kind: D3D12_QUERY_HEAP_TYPE| -> windows::core::Result<ID3D12QueryHeap> {
        let desc = D3D12_QUERY_HEAP_DESC {
            Type: kind,
            Count: CHUNK as u32,
            NodeMask: 0,
        };
        let mut made: Option<ID3D12QueryHeap> = None;
        // SAFETY: plain object creation.
        unsafe { device.CreateQueryHeap(&desc, &mut made) }?;
        made.ok_or_else(windows::core::Error::empty)
    };
    let readback = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: ((form.words + 1) * CHUNK * 8) as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let made = || -> windows::core::Result<Chunk> {
        let (statistics, samples) = (heap(form.heap)?, heap(D3D12_QUERY_HEAP_TYPE_OCCLUSION)?);
        let mut back: Option<ID3D12Resource> = None;
        let mut at = std::ptr::null_mut();
        // SAFETY: plain object creation; a read-back buffer may stay mapped.
        unsafe {
            device.CreateCommittedResource(
                &readback,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )?;
            let back = back.ok_or_else(windows::core::Error::empty)?;
            back.Map(0, None, Some(&mut at))?;
            Ok(Chunk {
                statistics,
                samples,
                back,
                at: at.cast_const().cast(),
            })
        }
    };
    match made() {
        Ok(chunk) if !chunk.at.is_null() => {
            crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &readback, &chunk.back);
            Some(chunk)
        }
        other => {
            if !FAILED.swap(true, Relaxed) {
                let error = other.err();
                tracing::warn!(
                    ?error,
                    "XIAOHU_VIS_AUDIT: no queries could be made; nothing is counted from here on"
                );
            }
            None
        }
    }
}

/// A host list's counted draws.
#[derive(Default)]
pub(crate) struct OnList {
    /// It holds chunks or draws.
    used: AtomicBool,
    state: Mutex<Taken>,
}

#[derive(Default)]
struct Taken {
    /// Draw `i` is at place `i % CHUNK` of chunk `i / CHUNK`. Kept until the
    /// reset: the list may run again and writes them again.
    chunks: Vec<Chunk>,
    draws: Vec<Draw>,
    /// The list's close copied the results out, and they were not read yet.
    closed: bool,
}

impl OnList {
    fn state(&self) -> MutexGuard<'_, Taken> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Draws not counted since the last report, by why.
static IN_QUERIES: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());
static NO_ROOM: AtomicU64 = AtomicU64::new(0);
static NOT_READ: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);

/// Right before one draw call of the title's is recorded into `list`, with
/// everything set: its queries begin. `records`: those of an indirect one.
/// What it returns goes to [`ends`] right behind the call. Call only if
/// [`now`].
#[cold]
pub(crate) fn begins(
    list: &HostList,
    program: Program,
    records: Option<u32>,
    area: u64,
) -> Option<u32> {
    let frame = NOW.load(Relaxed);
    if frame == 0 {
        return None;
    }
    let phase = crate::cardzones::recording_scope().unwrap_or(OUTSIDE);
    if list.queries().open() {
        let mut left = IN_QUERIES.lock().unwrap_or_else(|e| e.into_inner());
        match left.iter_mut().find(|(name, _)| *name == phase) {
            Some((_, n)) => *n += 1,
            None => left.push((phase, 1)),
        }
        return None;
    }
    let mut taken = list.vis_audit.state();
    let slot = taken.draws.len();
    if slot == taken.chunks.len() * CHUNK {
        let spare = || SPARE.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let Some(chunk) = (slot < CHUNKS_MOST * CHUNK)
            .then(|| spare().or_else(make_chunk))
            .flatten()
        else {
            NO_ROOM.fetch_add(1, Relaxed);
            return None;
        };
        taken.chunks.push(chunk);
        list.vis_audit.used.store(true, Relaxed);
    }
    let chunk = &taken.chunks[slot / CHUNK];
    let place = (slot % CHUNK) as u32;
    // SAFETY: an open list and our heaps, places not used on it yet; no other
    // query of these kinds is open on it.
    unsafe {
        list.list.BeginQuery(&chunk.statistics, form().query, place);
        list.list
            .BeginQuery(&chunk.samples, D3D12_QUERY_TYPE_OCCLUSION, place);
    }
    taken.draws.push(Draw {
        frame,
        phase,
        program,
        records,
        area,
        counts: Counts::default(),
    });
    Some(slot as u32)
}

/// Right behind the draw call [`begins`] was asked before.
#[inline(always)]
pub(crate) fn ends(list: &HostList, begun: Option<u32>) {
    if let Some(slot) = begun {
        end_queries(list, slot as usize);
    }
}

#[cold]
fn end_queries(list: &HostList, slot: usize) {
    let taken = list.vis_audit.state();
    let Some(chunk) = taken.chunks.get(slot / CHUNK) else {
        return;
    };
    let place = (slot % CHUNK) as u32;
    // SAFETY: an open list, and the queries `begins` began on it.
    unsafe {
        list.list
            .EndQuery(&chunk.samples, D3D12_QUERY_TYPE_OCCLUSION, place);
        list.list.EndQuery(&chunk.statistics, form().query, place);
    }
}

/// How many of `draws` lie in chunk `i`.
fn in_chunk(draws: usize, i: usize) -> usize {
    draws.saturating_sub(i * CHUNK).min(CHUNK)
}

/// Before `list` closes: its results are copied to where they are read.
pub(crate) fn close(list: &HostList) {
    if !list.vis_audit.used.load(Relaxed) {
        return;
    }
    let mut taken = list.vis_audit.state();
    if taken.draws.is_empty() {
        return;
    }
    let form = form();
    crate::barriers::drop_covered::work(list);
    for (i, chunk) in taken.chunks.iter().enumerate() {
        let n = in_chunk(taken.draws.len(), i) as u32;
        if n == 0 {
            break;
        }
        let behind = (form.words * CHUNK * 8) as u64;
        // SAFETY: an open list, our heaps and read-back buffer, queries begun
        // and ended on this list.
        unsafe {
            list.list
                .ResolveQueryData(&chunk.statistics, form.query, 0, n, &chunk.back, 0);
            list.list.ResolveQueryData(
                &chunk.samples,
                D3D12_QUERY_TYPE_OCCLUSION,
                0,
                n,
                &chunk.back,
                behind,
            );
        }
    }
    taken.closed = true;
}

/// `list` is not sent after all: nothing of it is read.
pub(crate) fn discard(list: &HostList) {
    if list.vis_audit.used.load(Relaxed) {
        let mut taken = list.vis_audit.state();
        taken.draws.clear();
        taken.closed = false;
    }
}

/// `list` is reset, its last run over: what it held is free.
pub(crate) fn reset(list: &HostList) {
    if !list.vis_audit.used.swap(false, Relaxed) {
        return;
    }
    let chunks = {
        let mut taken = list.vis_audit.state();
        NOT_READ.fetch_add(taken.draws.len() as u64, Relaxed);
        taken.draws.clear();
        taken.closed = false;
        std::mem::take(&mut taken.chunks)
    };
    SPARE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(chunks);
}

/// Counted draws whose lists have run, for the next report.
static SEEN: Mutex<Vec<Draw>> = Mutex::new(Vec::new());
/// Frames up to this one were reported.
static REPORTED: AtomicU64 = AtomicU64::new(0);

/// The card has run `list`: its counts are read. Once for a recording.
pub(crate) fn landed(list: &HostList) {
    if !list.vis_audit.used.load(Relaxed) {
        return;
    }
    let mut taken = list.vis_audit.state();
    if !std::mem::take(&mut taken.closed) {
        return;
    }
    let mut draws = std::mem::take(&mut taken.draws);
    let words = form().words;
    for (i, draw) in draws.iter_mut().enumerate() {
        let (chunk, place) = (&taken.chunks[i / CHUNK], i % CHUNK);
        // SAFETY: inside the mapped buffer (`words + 1` words for each of
        // `CHUNK` draws), which the list's run has written; the run is over.
        draw.counts = unsafe {
            let statistics = std::slice::from_raw_parts(chunk.at.add(place * words), words);
            Counts::read(statistics, chunk.at.add(words * CHUNK + place).read())
        };
    }
    drop(taken);
    let reported = REPORTED.load(Relaxed);
    let before = draws.len();
    draws.retain(|d| d.frame > reported);
    LATE.fetch_add((before - draws.len()) as u64, Relaxed);
    SEEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .append(&mut draws);
}

/// The card's milliseconds a frame by phase and program.
type Times = HashMap<(&'static str, ProgramTag), f64>;

static TIMES: Mutex<Option<Times>> = Mutex::new(None);

/// With `XIAOHU_CARD_TIMES=full`: what the card's report, made right before
/// ours, knows of a phase's program.
pub(crate) fn card_time(phase: &'static str, program: ProgramTag, ms: f64) {
    let mut times = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    *times
        .get_or_insert_default()
        .entry((phase, program))
        .or_default() += ms;
}

/// What the switch's phases are part of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// The picture's own geometry: g-buffer and the forward passes behind it.
    Main,
    Shadow,
    Other,
}

/// By the number in a phase's name ("phase 67: g-buffer, opaque").
fn part(phase: &str) -> Part {
    let number = phase
        .strip_prefix("phase ")
        .and_then(|rest| rest.split(':').next())
        .and_then(|n| n.trim().parse::<u32>().ok());
    match number {
        Some(13 | 14 | 35 | 65..=77 | 79..=82) => Part::Main,
        Some(21..=26 | 48) => Part::Shadow,
        _ => Part::Other,
    }
}

/// How many threads a program's mesh groups have, by its name, if the card
/// counted threads; 1 if it counted groups. Drivers may do either: the
/// numbers of a card that counts threads are all multiples of 32.
fn threads(draws: &[Draw]) -> HashMap<&'static str, u64> {
    fn divisor(a: u64, b: u64) -> u64 {
        if b == 0 { a } else { divisor(b, a % b) }
    }
    let mut each: HashMap<&'static str, u64> = HashMap::new();
    for draw in draws.iter().filter(|d| d.counts.meshes != 0) {
        let known = each.entry(draw.program.name).or_default();
        *known = divisor(*known, draw.counts.meshes);
    }
    let of_threads = each.values().all(|n| n.is_multiple_of(32));
    for n in each.values_mut() {
        *n = if of_threads {
            [128, 96, 64, 32]
                .into_iter()
                .find(|t| n.is_multiple_of(*t))
                .unwrap_or(1)
        } else {
            1
        };
    }
    each
}

/// Draws of about one size, in mesh groups.
#[derive(Clone, Copy, Debug, Default)]
struct Size {
    draws: u64,
    unseen: u64,
    groups: u64,
    /// The groups of the largest.
    most: u64,
}

/// One row of the table.
#[derive(Clone, Copy, Debug, Default)]
struct Row {
    draws: u64,
    indirect: u64,
    records: u64,
    empty: u64,
    unseen: u64,
    unseen_writes: u64,
    /// Lanes of vertex and mesh shaders: what the card's time is split by.
    work: u64,
    work_unseen: u64,
    groups: u64,
    groups_unseen: u64,
    made: u64,
    clipped: u64,
    clipped_unseen: u64,
    pixels: u64,
    samples: u64,
    area: u64,
    /// Draws with mesh groups: 1, 2 to 3, 4 to 7 and so on, 64 and more.
    sizes: [Size; 7],
}

impl Row {
    fn add(&mut self, draw: &Draw, threads: u64) {
        let (c, end) = (&draw.counts, draw.end());
        self.draws += 1;
        self.indirect += u64::from(draw.records.is_some());
        self.records += u64::from(draw.records.unwrap_or(0));
        self.area = self.area.max(draw.area);
        match end {
            End::Empty => {
                self.empty += 1;
                return;
            }
            End::Unseen => self.unseen += 1,
            End::UnseenWrites => self.unseen_writes += 1,
            End::Seen => {}
        }
        let groups = c.meshes.div_ceil(threads.max(1));
        let work = c.vertices + groups * 128;
        self.work += work;
        self.groups += groups;
        self.made += c.made;
        self.clipped += c.clipped;
        self.pixels += c.pixels;
        self.samples += c.samples;
        if end == End::Unseen {
            self.work_unseen += work;
            self.groups_unseen += groups;
            self.clipped_unseen += c.clipped;
        } else if end == End::Seen {
            // A group that is seen has a triangle and a sample of its own.
            let triangles = if c.clipped == 0 { c.samples } else { c.clipped };
            self.groups_unseen += groups - groups.min(c.samples).min(triangles);
        }
        if groups != 0 {
            let size = &mut self.sizes[(groups.ilog2() as usize).min(6)];
            size.draws += 1;
            // (For the upper limit those that write elsewhere are unseen too.)
            size.unseen += u64::from(end != End::Seen);
            size.groups += groups;
            size.most = size.most.max(groups);
        }
    }

    /// The share of its mesh groups that ended without a sample: at least,
    /// at most.
    fn unseen_groups(&self) -> (f64, f64) {
        let low = share(self.groups_unseen, self.groups);
        (low, upper(&self.sizes).max(low))
    }
}

fn share(part: u64, all: u64) -> f64 {
    if all == 0 {
        0.0
    } else {
        part as f64 / all as f64
    }
}

/// The most the share of unseen groups can be. If a group is unseen with the
/// chance p and the groups of a draw do not hide one another's fate, a draw of
/// k groups is wholly unseen in p^k of the cases; if they are hidden together,
/// as neighbours are, more often than that. So p is at most the k-th root of
/// the share of unseen draws. (One draw is added to both, so that few draws
/// prove little: for large draws this says nothing, and it should not.)
fn upper(sizes: &[Size]) -> f64 {
    let groups: u64 = sizes.iter().map(|s| s.groups).sum();
    let most: f64 = sizes
        .iter()
        .filter(|s| s.draws != 0)
        .map(|s| {
            let unseen = (s.unseen + 1) as f64 / (s.draws + 1) as f64;
            s.groups as f64 * unseen.powf(1.0 / s.most.max(1) as f64)
        })
        .sum();
    if groups == 0 {
        0.0
    } else {
        most / groups as f64
    }
}

/// The rule, written before the first run: under 20 % unseen groups the
/// title's own culling is good enough and the idea ends; from 25 % on, sure
/// from 35 %, a cull of our own is worth building.
fn verdict(low: f64, high: f64) -> &'static str {
    if high < 0.20 {
        "ENDS the idea (under 20 % even at most)"
    } else if low >= 0.35 {
        "OPENS it (35 % and more, at least)"
    } else if low >= 0.25 {
        "OPENS it for one try (25 to 35 % at least)"
    } else {
        "NOT DECIDED: the range spans the limits; look at the phases and the small draws"
    }
}

/// The report's lines for the draws of `frames` counted frames.
fn table(
    draws: &[Draw],
    frames: usize,
    times: Option<&Times>,
    left: &[(&'static str, u64)],
) -> Vec<String> {
    let threads = threads(draws);
    let mut phases: HashMap<&'static str, Row> = HashMap::new();
    let mut programs: HashMap<(&'static str, &'static str), (Option<ProgramTag>, Row)> =
        HashMap::new();
    let mut work: HashMap<(&'static str, ProgramTag), u64> = HashMap::new();
    let (mut main, mut shadow) = (Row::default(), Row::default());
    for draw in draws {
        let n = threads.get(draw.program.name).copied().unwrap_or(1);
        phases.entry(draw.phase).or_default().add(draw, n);
        let (tag, row) = programs.entry((draw.phase, draw.program.name)).or_default();
        *tag = draw.program.tag;
        row.add(draw, n);
        match part(draw.phase) {
            Part::Main => main.add(draw, n),
            Part::Shadow => shadow.add(draw, n),
            Part::Other => {}
        }
    }
    for ((phase, _), (tag, row)) in &programs {
        if let Some(tag) = tag {
            *work.entry((*phase, *tag)).or_default() += row.work;
        }
    }
    // A program's time is split among its draws by the lanes they ran: its
    // draws without a sample ran few pixels, so their part is at most this.
    let cost = |phase: &'static str, tag: Option<ProgramTag>, row: &Row| -> (f64, f64) {
        let Some((tag, times)) = tag.zip(times) else {
            return (0.0, 0.0);
        };
        let all = times.get(&(phase, tag)).copied().unwrap_or(0.0);
        let of = work.get(&(phase, tag)).copied().unwrap_or(0);
        (all * share(row.work_unseen, of), all * share(row.work, of))
    };
    let mut costs: HashMap<&'static str, (f64, f64)> = HashMap::new();
    for ((phase, _), (tag, row)) in &programs {
        let (unseen, all) = cost(*phase, *tag, row);
        let sum = costs.entry(*phase).or_default();
        *sum = (sum.0 + unseen, sum.1 + all);
    }
    let summed = |which: Part| {
        costs
            .iter()
            .filter(|(phase, _)| part(phase) == which)
            .fold((0.0f64, 0.0f64), |a, (_, c)| (a.0 + c.0, a.1 + c.1))
    };
    let per = |n: u64| n as f64 / frames.max(1) as f64;
    let line = |name: &str, row: &Row, cost: (f64, f64), left: u64| {
        let (low, high) = row.unseen_groups();
        let ms = if times.is_some() {
            format!("{:.3} of {:.3}", cost.0, cost.1)
        } else {
            "-".to_owned()
        };
        format!(
            "vis audit | {name} | {:.0} | {:.0} | {:.0} | {:.0} | {ms} | {:.0} | {:.0}-{:.0} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} | {:.2} | {:.0}",
            per(row.draws),
            per(row.empty),
            per(row.unseen),
            per(row.unseen_writes),
            per(row.groups),
            low * 100.0,
            high * 100.0,
            per(row.made),
            per(row.clipped),
            share(row.clipped_unseen, row.clipped) * 100.0,
            per(row.pixels),
            per(row.samples),
            per(row.samples) / row.area.max(1) as f64,
            per(left),
        )
    };
    let mut out = vec![
        "vis audit | phase | draws | empty | unseen | unseen but writing elsewhere | ms of the unseen (at most) of all | mesh \
         groups | % of them unseen, from-to | triangles made (padding too) | behind the clipper | % of these in unseen \
         draws | pixel shaders | samples passed | over (samples for a pixel of the view) | left out in the title's queries"
            .to_owned(),
    ];
    let left_in = |phase: &str| {
        left.iter()
            .filter(|(name, _)| *name == phase)
            .map(|(_, n)| n)
            .sum::<u64>()
    };
    let mut names: Vec<&'static str> = phases.keys().copied().collect();
    names.extend(
        left.iter()
            .map(|(name, _)| *name)
            .filter(|name| !phases.contains_key(name)),
    );
    names.sort_by_key(|name| {
        (
            std::cmp::Reverse(phases.get(name).map_or(0, |r| r.draws)),
            *name,
        )
    });
    names.dedup();
    for name in names {
        let row = phases.get(name).copied().unwrap_or_default();
        out.push(line(
            name,
            &row,
            costs.get(name).copied().unwrap_or_default(),
            left_in(name),
        ));
    }
    let of_part = |which: Part| {
        left.iter()
            .filter(|(name, _)| part(name) == which)
            .map(|(_, n)| n)
            .sum::<u64>()
    };
    out.push(line(
        "ALL OF THE MAIN VIEW",
        &main,
        summed(Part::Main),
        of_part(Part::Main),
    ));
    out.push(line(
        "ALL SHADOW MAPS (`over` means nothing here)",
        &shadow,
        summed(Part::Shadow),
        of_part(Part::Shadow),
    ));

    let mut heaviest: Vec<_> = programs
        .iter()
        .filter(|(_, (_, row))| row.work_unseen + row.groups_unseen != 0)
        .collect();
    heaviest.sort_by_key(|((phase, name), (_, row))| {
        (
            std::cmp::Reverse(row.work_unseen.max(row.groups_unseen * 128)),
            *phase,
            *name,
        )
    });
    for ((phase, name), (tag, row)) in heaviest.into_iter().take(PROGRAMS_SHOWN) {
        out.push(line(
            &format!("program {name} in {phase}"),
            row,
            cost(*phase, *tag, row),
            0,
        ));
    }
    let sizes: Vec<String> = main
        .sizes
        .iter()
        .enumerate()
        .filter(|(_, s)| s.draws != 0)
        .map(|(i, s)| {
            let name = if i == 6 {
                "64 and more".to_owned()
            } else {
                format!("{} to {}", 1 << i, (2 << i) - 1)
            };
            format!(
                "{name}: {:.0} draws, {:.0} % unseen, {:.0} groups",
                per(s.draws),
                share(s.unseen, s.draws) * 100.0,
                per(s.groups)
            )
        })
        .collect();
    out.push(format!(
        "vis audit: the main view's draws by their mesh groups: {}",
        sizes.join("; ")
    ));
    let (low, high) = main.unseen_groups();
    out.push(format!(
        "vis audit: in the main view {:.1} to {:.1} % of the mesh groups that ran left no sample (when drawn), {:.2} samples \
         for a pixel. The rule: this {}",
        low * 100.0,
        high * 100.0,
        per(main.samples) / main.area.max(1) as f64,
        verdict(low, high),
    ));
    let records = main.records + shadow.records;
    if records != main.indirect + shadow.indirect {
        out.push(format!(
            "vis audit: {:.0} indirect draws may read {:.0} records: a draw with several is empty only if all are",
            per(main.indirect + shadow.indirect),
            per(records),
        ));
    }
    out
}

/// Behind the frame line and the card's report, every five seconds: the
/// table of the counted frames that have landed. Worked out on a thread of its
/// own, for the submit thread is waited for.
pub(crate) fn report() {
    if !configured() {
        return;
    }
    let until = FRAME.load(Relaxed).saturating_sub(LANDED_AFTER);
    let draws = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        REPORTED.store(until, Relaxed);
        let (now, later): (Vec<Draw>, Vec<Draw>) = seen.drain(..).partition(|d| d.frame <= until);
        *seen = later;
        now
    };
    let times = TIMES.lock().unwrap_or_else(|e| e.into_inner()).take();
    let left = std::mem::take(&mut *IN_QUERIES.lock().unwrap_or_else(|e| e.into_inner()));
    let lost = [&NO_ROOM, &NOT_READ, &LATE].map(|n| n.swap(0, Relaxed));
    if draws.is_empty() {
        return;
    }
    let work = move || {
        xiaohu_core::threads::hint_background();
        let frames = draws.iter().map(|d| d.frame).collect::<HashSet<_>>().len();
        tracing::info!(
            "vis audit (XIAOHU_VIS_AUDIT): what was drawn and not seen, a frame, over {frames} counted frames (one in \
             {EVERY}); draws not in it: {} without a free query, {} of lists that were not read, {} that came late",
            lost[0],
            lost[1],
            lost[2],
        );
        for line in table(&draws, frames, times.as_ref(), &left) {
            tracing::info!("{line}");
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("xiaohu-vis-audit".into())
        .spawn(work)
    {
        tracing::warn!(%error, "XIAOHU_VIS_AUDIT: no thread for the report; this one is left out");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPAQUE: &str = "phase 67: g-buffer, opaque";
    const TAG: ProgramTag = ProgramTag {
        stage: "pixel",
        hash: "aa",
        compute: false,
        replaced: false,
    };

    fn draw(meshes: u64, clipped: u64, samples: u64) -> Draw {
        Draw {
            frame: 30,
            phase: OPAQUE,
            program: Program {
                name: "mesh a + pixel b",
                tag: Some(TAG),
                writes: false,
            },
            records: Some(1),
            area: 100,
            counts: Counts {
                meshes,
                made: meshes,
                clipped,
                samples,
                pixels: samples,
                ..Default::default()
            },
        }
    }

    fn row(draws: &[Draw]) -> Row {
        let mut row = Row::default();
        for d in draws {
            row.add(d, 1);
        }
        row
    }

    #[test]
    fn the_statistics_are_read_by_the_places_of_the_struct() {
        let words: Vec<u64> = (1..=WORDS as u64).collect();
        let new = Counts::read(&words, 99);
        assert_eq!(
            new,
            Counts {
                vertices: 3,
                tasks: 12,
                meshes: 13,
                made: 14,
                clipped: 7,
                pixels: 8,
                samples: 99
            }
        );
        let old = Counts::read(&words[..WORDS_OLD], 99);
        assert_eq!((old.tasks, old.meshes, old.made), (0, 0, 6));
        assert_eq!(
            WORDS * 8,
            size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>()
        );
        assert_eq!(
            WORDS_OLD * 8,
            size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>()
        );
        assert!((WORDS + 1) * CHUNK * 8 <= 64 << 10);
    }

    #[test]
    fn groups_are_none_only_where_nothing_ran() {
        let groups = |meshes, made| {
            Counts {
                meshes,
                made,
                ..Default::default()
            }
            .groups()
        };
        assert_eq!(
            [groups(0, 0), groups(5, 0), groups(5, 640), groups(640, 641)],
            [0, 1, 5, 6]
        );
    }

    #[test]
    fn a_draw_that_writes_elsewhere_is_not_called_unseen() {
        assert_eq!(draw(0, 0, 0).end(), End::Empty);
        assert_eq!(draw(4, 0, 0).end(), End::Unseen);
        assert_eq!(draw(4, 9, 1).end(), End::Seen);
        let mut writing = draw(4, 0, 0);
        writing.program.writes = true;
        assert_eq!(writing.end(), End::UnseenWrites);
        // It is no proof that anything is unseen, but it may be.
        assert_eq!(row(&[writing]).unseen_groups(), (0.0, 1.0));
    }

    #[test]
    fn unseen_groups_lie_between_whole_draws_and_independent_ones() {
        // Draws of one group are exact, but for the one draw added.
        let mut ones = vec![draw(1, 1, 5); 750];
        ones.extend(vec![draw(1, 0, 0); 250]);
        let (low, high) = row(&ones).unseen_groups();
        assert_eq!(low, 0.25);
        assert!((0.25..0.252).contains(&high), "{high}");
        // A quarter of the draws of two unseen: up to half of their groups.
        let mut twos = vec![draw(2, 9, 9); 750];
        twos.extend(vec![draw(2, 0, 0); 250]);
        let (low, high) = row(&twos).unseen_groups();
        assert_eq!(low, 0.25);
        assert!((0.5..0.502).contains(&high), "{high}");
        // Ten groups with three samples: seven at least were not seen.
        assert_eq!(row(&[draw(10, 40, 3)]).unseen_groups().0, 0.7);
        assert_eq!(row(&[draw(10, 4, 300)]).unseen_groups().0, 0.6);
        // Empty ones are no groups at all.
        assert_eq!(row(&[draw(0, 0, 0)]).unseen_groups(), (0.0, 0.0));
    }

    #[test]
    fn a_card_that_counts_threads_is_told_from_one_that_counts_groups() {
        assert_eq!(
            threads(&[draw(256, 1, 1), draw(384, 1, 1)])["mesh a + pixel b"],
            128
        );
        assert_eq!(
            threads(&[draw(64, 1, 1), draw(192, 1, 1)])["mesh a + pixel b"],
            64
        );
        assert_eq!(
            threads(&[draw(128, 1, 1), draw(3, 1, 1)])["mesh a + pixel b"],
            1
        );
        assert!(threads(&[draw(0, 0, 0)]).is_empty());
    }

    #[test]
    fn the_rule_is_the_one_written_down() {
        assert!(verdict(0.05, 0.19).starts_with("ENDS"));
        assert!(verdict(0.05, 0.21).starts_with("NOT DECIDED"));
        assert!(verdict(0.24, 0.60).starts_with("NOT DECIDED"));
        assert!(verdict(0.25, 0.60).starts_with("OPENS it for one try"));
        assert!(verdict(0.35, 0.60).starts_with("OPENS it (35"));
    }

    #[test]
    fn phases_are_sorted_by_their_number() {
        assert_eq!(part(OPAQUE), Part::Main);
        assert_eq!(part("phase 13"), Part::Main);
        assert_eq!(
            part("phase 78: g-buffer, ray-tracing structures"),
            Part::Other
        );
        assert_eq!(part("phase 25: cascade shadows 2"), Part::Shadow);
        assert_eq!(part(OUTSIDE), Part::Other);
    }

    #[test]
    fn the_table_gives_the_unseen_their_part_of_the_time() {
        let draws = [draw(3, 5, 150), draw(1, 0, 0), draw(0, 0, 0)];
        let times = Times::from([((OPAQUE, TAG), 2.0)]);
        let lines = table(&draws, 1, Some(&times), &[(OPAQUE, 4)]);
        let cells: Vec<&str> = lines[1].split(" | ").collect();
        assert_eq!(cells[1], OPAQUE);
        assert_eq!(&cells[2..7], ["3", "1", "1", "0", "0.500 of 2.000"]);
        assert_eq!(*cells.last().unwrap(), "4");
        assert_eq!(cells.len(), lines[0].split(" | ").count());
        assert!(lines.iter().any(|l| l.contains("The rule: this")));
        let without = table(&draws, 1, None, &[]);
        assert_eq!(without[1].split(" | ").nth(6), Some("-"));
    }

    #[test]
    fn draws_fill_chunk_after_chunk() {
        let whole = CHUNK + 3;
        assert_eq!([0, 1, 2].map(|i| in_chunk(whole, i)), [CHUNK, 3, 0]);
    }
}
