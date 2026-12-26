//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out,
//! and its sample-rate converter (Opus decoded then converted, or float PCM
//! converted), driven by a pitch that ramps toward a target.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. We decode each command when it is queued, so its result is ready
//! at once; the order of results is the order of commands.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use opus_pure::OpusDecoder;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds (`XApuProcessType`).
const DECODE_OPUS: u32 = 1;
const DECODE_CONVERT_OPUS: u32 = 2;
const CONVERT_PCM: u32 = 3;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command options: signal the connection's event when the result is ready;
/// give out converted frames without waiting for a whole output; (with a
/// reset) reset the decoder only.
const SIGNAL: u32 = 1;
const FLUSH: u32 = 2;
const RESET_DECODER: u32 = 4;
/// Connect options.
const DEINTERLEAVED_INPUT: u32 = 2;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

#[inline]
fn pack_counts(dequeued: u32, pending: usize) -> u64 {
    (u64::from(dequeued) << 32) | u64::from(pending as u32)
}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    /// Held in the process's working set (`XIAOHU_AUDIO_LOCK`).
    locked: bool,
    event: HANDLE,
    options: u32,
    per_stream: u32,
    /// `XApuProcessType`, and the frames of each converted output.
    process: u32,
    chunk: usize,
    /// Packed `(dequeued: u32) << 32 | (pending: u32)` updated under `state`
    /// for lock-free polls in `XApuGetResultCount` and empty `XApuDequeueResult`.
    counts: AtomicU64,
    state: Mutex<State>,
    ahead: Option<Ahead>,
}

/// Commands run on the title's audio thread, which fills blocks on a strict
/// deadline: decoding reuses `pcm_scratch` and deactivated streams are kept in
/// `spare` (bounded to the connection's stream count per channel bucket) so
/// voice churn does not contend on the process heap lock.
struct State {
    streams: Vec<Option<Box<Stream>>>,
    /// At most one connection's worth of streams per channel count.
    /// Boxes keep decoder storage stable and avoid reserving inline (~10 KiB)
    /// decoders for every unused slot in all three vectors. Buckets never grow
    /// on deactivate and avoid a linear search on activate.
    spare: [Vec<Box<Stream>>; 2],
    /// Results not yet dequeued, per stream.
    queued: Vec<u32>,
    results: VecDeque<ApuResult>,
    commands: u32,
    dequeued: u32,
    /// Reusable PCM decode scratch buffer to avoid per-packet heap allocations.
    pcm_scratch: Vec<f32>,
}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// The block for a connection's packets and output. One to be held in RAM
/// fills whole pages, so that letting go of it later touches no other block.
fn packet_layout(memory: u32, held: bool) -> Option<Layout> {
    const PAGE: usize = 4096;
    let size = memory as usize;
    if held {
        Layout::from_size_align(size.checked_next_multiple_of(PAGE)?, PAGE).ok()
    } else {
        Layout::from_size_align(size, 16).ok()
    }
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    // Converted outputs come in one of these sizes; decoding alone has none.
    match (input.process, input.frames_per_output) {
        (DECODE_OPUS, 0) => {}
        (DECODE_CONVERT_OPUS | CONVERT_PCM, 256 | 480 | 512 | 960 | 1024) => {}
        (DECODE_OPUS | DECODE_CONVERT_OPUS | CONVERT_PCM, _) => return E_INVALIDARG,
        (process, _) => {
            tracing::warn!(process, "audio decoder: unknown processing kind");
            return E_NOTIMPL;
        }
    }
    let Some(layout) = packet_layout(input.memory, super::audio::audio_lock()) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: allocated above with `layout`.
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        std::ptr::null_mut()
    };
    let locked = super::audio::lock_audio_pages(memory, layout.size());
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        locked,
        "audio decoder connected"
    );
    let connection = Box::new(Connection {
        memory,
        layout,
        locked,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        process: input.process,
        chunk: input.frames_per_output as usize,
        counts: AtomicU64::new(0),
        ahead: None,
        state: Mutex::new(State {
            streams: (0..streams).map(|_| None).collect(),
            spare: std::array::from_fn(|_| Vec::with_capacity(streams)),
            queued: vec![0; streams],
            // Room for every command the streams may have queued simultaneously.
            results: VecDeque::with_capacity(streams * input.commands_per_stream as usize),
            commands: 0,
            dequeued: 0,
            pcm_scratch: vec![0.0; MAX_FRAMES * 2],
        }),
    });
    let connection = Box::into_raw(connection);
    if apu_ahead_enabled() {
        // SAFETY: no job can arrive until the handle is returned to the title.
        unsafe {
            (*connection).ahead = Ahead::start(connection, streams);
        }
    }
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(connection);
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XApuConnect`; disconnected once. The worker drains
    // queued commands before the event and title buffers are released.
    if let Some(ahead) = unsafe { &(*handle).ahead } {
        ahead.stop();
    }
    let connection = unsafe { Box::from_raw(handle) };
    if !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { CloseHandle(connection.event) };
    }
    if connection.locked {
        super::audio::unlock_audio_pages(connection.memory, connection.layout.size());
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

fn apu_ahead_enabled() -> bool {
    let is_one = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
    is_one("XIAOHU_APU_AHEAD") || is_one("VICTORY_APU_AHEAD")
}

fn parse_default_on_switch(primary: &str, alias: &str) -> bool {
    let raw = std::env::var(primary)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var(alias)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        });
    let Some(v) = raw else {
        return true;
    };
    !(v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no"))
}

#[cfg(test)]
static TEST_APU_CMD_FAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
#[cfg(test)]
static TEST_APU_PROCESS_FAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[inline(always)]
fn apu_cmd_fast() -> bool {
    #[cfg(test)]
    match TEST_APU_CMD_FAST.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_default_on_switch("XIAOHU_APU_CMD_FAST", "VICTORY_APU_CMD_FAST"))
}

#[inline(always)]
fn apu_process_fast() -> bool {
    #[cfg(test)]
    match TEST_APU_PROCESS_FAST.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        parse_default_on_switch("XIAOHU_APU_PROCESS_FAST", "VICTORY_APU_PROCESS_FAST")
    })
}

/// Owned command header sent to the `xiaohu-apu` worker. The audio ABI keeps
/// input and output buffers live until the corresponding result is dequeued.
enum Job {
    Activate(Activate),
    Process(Process),
    Simple(CommandId),
}

// SAFETY: command pointers refer to title/connection buffers kept live until
// the title dequeues the command's result.
unsafe impl Send for Job {}

impl Job {
    fn header(&self) -> *const CommandId {
        match self {
            Self::Activate(c) => std::ptr::from_ref(c).cast(),
            Self::Process(c) => std::ptr::from_ref(c).cast(),
            Self::Simple(id) => id,
        }
    }
}

struct Admission {
    sender: Option<std::sync::mpsc::Sender<(Job, u32)>>,
    streams: Vec<u32>,
    submitted: u32,
    dequeued: u32,
}

struct Ahead {
    /// Lock-free mirror of `(dequeued << 32) | pending` for `XApuGetResultCount`
    /// and empty `XApuDequeueResult`.
    counts: AtomicU64,
    admission: Mutex<Admission>,
    /// Serialises dequeues so blocking `recv()` never holds `admission`.
    results: Mutex<std::sync::mpsc::Receiver<ApuResult>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Ahead {
    fn start(c: *mut Connection, streams: usize) -> Option<Self> {
        let address = c as usize;
        let (tx, rx) = std::sync::mpsc::channel::<(Job, u32)>();
        let (output, results) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("xiaohu-apu".into())
            .spawn(move || {
                super::placement::place_background_worker();
                let c = address as *mut Connection;
                for (job, mode) in rx {
                    super::placement::apply_audio_float_mode(mode);
                    // SAFETY: one consumer in FIFO enqueue order; `XApuDisconnect`
                    // joins this worker before freeing `c`.
                    let id = unsafe { job.header().read_unaligned() };
                    let result = if apu_cmd_fast() {
                        run_command_direct(c, job.header())
                    } else {
                        run_command(c, job.header(), std::ptr::null_mut(), false);
                        let mut result = std::mem::MaybeUninit::uninit();
                        let hr = pop_result(c, result.as_mut_ptr());
                        assert_eq!(hr, S_OK);
                        // SAFETY: `pop_result` returned `S_OK` and initialized `result`.
                        unsafe { result.assume_init() }
                    };
                    if output.send(result).is_err() {
                        break;
                    }
                    // SAFETY: `c` stays alive until this thread exits.
                    let event = unsafe { (*c).event };
                    if id.options & SIGNAL != 0 && !event.is_null() {
                        // The sender publishes counts after sending the job,
                        // under admission. Do not wake an empty-queue poll sooner.
                        // SAFETY: the connection keeps Ahead until this worker exits.
                        if let Some(ahead) = unsafe { &(*c).ahead } {
                            drop(ahead.admission.lock().unwrap_or_else(|e| e.into_inner()));
                        }
                        // SAFETY: our event handle.
                        unsafe { SetEvent(event) };
                    }
                }
            })
            .ok()?;
        Some(Self {
            counts: AtomicU64::new(0),
            admission: Mutex::new(Admission {
                sender: Some(tx),
                streams: vec![0; streams],
                submitted: 0,
                dequeued: 0,
            }),
            results: Mutex::new(results),
            worker: Mutex::new(Some(worker)),
        })
    }

    fn stop(&self) {
        self.admission
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sender
            .take();
        if let Some(t) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
    }
}

/// A round of the title's mixer that begins this long after the one before is
/// late: a round makes 5.3 ms of sound, and the device holds 16 to 21 ms.
const LATE_ROUND: Duration = Duration::from_millis(16);
/// Longer than any wait: the PC slept, or the title's sound stood.
const ROUND_STAND: Duration = Duration::from_secs(10);

/// The rounds of the title's mixer. On the console a chip decodes the Opus
/// packets; here the title's time critical mix thread does it inside
/// `XApuEnqueueCommand`. It asks for the count of results once a round
/// (title+0x4EAA86B, its only place). It only counts here; a thread of ours
/// says it.
struct Rounds {
    /// When the last round began, ns on [`round_clock`]; 0: none yet.
    began: AtomicU64,
    /// What we have decoded since then, ns.
    decoding: AtomicU64,
    rounds: AtomicU32,
    late: AtomicU32,
    /// The longest round and our decoding in it, us: `(round << 32) | ours`.
    longest: AtomicU64,
    /// All rounds together and our decoding in them, ns.
    whole: AtomicU64,
    decoded: AtomicU64,
}

/// What [`Rounds`] counted since it was last taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RoundsSeen {
    rounds: u32,
    late: u32,
    longest_us: u32,
    ours_us: u32,
    ours_percent: u32,
}

static ROUNDS: Rounds = Rounds::new();

impl Rounds {
    const fn new() -> Self {
        Self {
            began: AtomicU64::new(0),
            decoding: AtomicU64::new(0),
            rounds: AtomicU32::new(0),
            late: AtomicU32::new(0),
            longest: AtomicU64::new(0),
            whole: AtomicU64::new(0),
            decoded: AtomicU64::new(0),
        }
    }

    fn decoded(&self, ns: u64) {
        self.decoding.fetch_add(ns, Ordering::Relaxed);
    }

    /// A round begins at `now_ns` (never 0).
    fn begins(&self, now_ns: u64) {
        let before = self.began.swap(now_ns, Ordering::Relaxed);
        let ours = self.decoding.swap(0, Ordering::Relaxed);
        let took = now_ns.saturating_sub(before);
        if before == 0 || took >= ROUND_STAND.as_nanos() as u64 {
            return;
        }
        self.rounds.fetch_add(1, Ordering::Relaxed);
        self.whole.fetch_add(took, Ordering::Relaxed);
        self.decoded.fetch_add(ours, Ordering::Relaxed);
        if took >= LATE_ROUND.as_nanos() as u64 {
            // Under 10 s, so both fit.
            let us = |ns: u64| (ns / 1000).min(u64::from(u32::MAX));
            self.longest.fetch_max((us(took) << 32) | us(ours), Ordering::Relaxed);
            self.late.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn take(&self) -> RoundsSeen {
        let longest = self.longest.swap(0, Ordering::Relaxed);
        let whole = self.whole.swap(0, Ordering::Relaxed);
        let decoded = self.decoded.swap(0, Ordering::Relaxed);
        RoundsSeen {
            rounds: self.rounds.swap(0, Ordering::Relaxed),
            late: self.late.swap(0, Ordering::Relaxed),
            longest_us: (longest >> 32) as u32,
            ours_us: longest as u32,
            ours_percent: (decoded / (whole / 100).max(1)) as u32,
        }
    }
}

/// Nanoseconds on a clock of our own, from 1 on.
fn round_clock() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1
}

/// Says that the title's mixer came round late, for the last 30 s, and only if
/// it did. For a thread that is not the title's.
pub(crate) fn say_late_rounds(now: Instant) {
    const EVERY: Duration = Duration::from_secs(30);
    static NEXT: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut next = NEXT.lock().unwrap_or_else(|e| e.into_inner());
        if next.is_some_and(|next| now < next) {
            return;
        }
        *next = Some(now + EVERY);
    }
    let seen = ROUNDS.take();
    if seen.late == 0 {
        return;
    }
    tracing::info!(
        late = seen.late,
        rounds = seen.rounds,
        longest_ms = seen.longest_us / 1000,
        our_decoding_ms = seen.ours_us / 1000,
        our_decoding_percent = seen.ours_percent,
        "audio: the title's mixer came round late, over 16 ms after the round before (the longest round with our Opus decoding in it, and our share of all rounds)"
    );
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    if let Some(ahead) = &connection.ahead {
        let mut q = ahead.admission.lock().unwrap_or_else(|e| e.into_inner());
        let stream = id.stream as usize;
        let Some(&outstanding) = q.streams.get(stream) else {
            return INVALID_STREAM;
        };
        if outstanding >= connection.per_stream {
            return QUEUE_FULL;
        }
        let job = match id.kind {
            // SAFETY: command kind dictates the struct layout at `command`.
            ACTIVATE => Job::Activate(unsafe { command.cast::<Activate>().read_unaligned() }),
            PROCESS => Job::Process(unsafe { command.cast::<Process>().read_unaligned() }),
            DEACTIVATE | RESET | NOTIFY => Job::Simple(id),
            _ => return INVALID_COMMAND,
        };
        if q.sender
            .as_ref()
            .is_none_or(|tx| tx.send((job, super::placement::audio_float_mode())).is_err())
        {
            return E_OUTOFMEMORY;
        }
        q.streams[stream] += 1;
        q.submitted = q.submitted.wrapping_add(1);
        let submitted = q.submitted;
        ahead.counts.store(
            pack_counts(q.dequeued, submitted.wrapping_sub(q.dequeued) as usize),
            Ordering::Release,
        );
        drop(q);
        if !total.is_null() {
            // SAFETY: optional out parameter.
            unsafe { total.write(submitted) };
        }
        return S_OK;
    }
    let began = Instant::now();
    let hr = run_command(handle, command, total, true);
    ROUNDS.decoded(began.elapsed().as_nanos() as u64);
    hr
}

/// Executes one pre-validated command for the `xiaohu-apu` worker directly
/// under a single lock acquisition without pushing/popping `state.results`.
fn run_command_direct(handle: *mut Connection, command: *const CommandId) -> ApuResult {
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let mut state = lock(connection);
    let stream = id.stream as usize;
    let mut result = ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    };
    let State {
        streams,
        spare,
        pcm_scratch,
        ..
    } = &mut *state;
    if let Some(slot) = streams.get_mut(stream) {
        execute_command(
            handle,
            connection,
            command,
            &id,
            stream,
            slot,
            spare,
            pcm_scratch,
            &mut result,
        );
    } else {
        result.error = INVALID_STREAM;
    }
    report(&id, connection.process, &result);
    drop(state);
    result
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn execute_command(
    #[allow(unused_variables)] handle: *mut Connection,
    connection: &Connection,
    command: *const CommandId,
    id: &CommandId,
    stream: usize,
    slot: &mut Option<Box<Stream>>,
    spare: &mut [Vec<Box<Stream>>; 2],
    pcm_scratch: &mut Vec<f32>,
    result: &mut ApuResult,
) -> bool {
    match id.kind {
        ACTIVATE => {
            // SAFETY: an activate command is this struct.
            let activate = unsafe { command.cast::<Activate>().read_unaligned() };
            let (channels, start_pitch) = (activate.channels, activate.start_pitch);
            tracing::debug!(stream, channels, process = connection.process, "audio stream activated");
            result.error = if slot.is_some() {
                ALREADY_ACTIVE
            } else if !(1..=2).contains(&channels) {
                E_INVALIDARG
            } else if let Some(mut kept) = spare[channels as usize - 1].pop() {
                kept.restart(start_pitch);
                *slot = Some(kept);
                S_OK
            } else {
                match Stream::new(connection.process, channels, start_pitch) {
                    Some(s) => {
                        *slot = Some(Box::new(s));
                        S_OK
                    }
                    None => {
                        tracing::warn!(stream, channels, process = connection.process, "audio decoder: a stream of these channels is not taken");
                        E_INVALIDARG
                    }
                }
            };
        }
        DEACTIVATE => {
            if let Some(kept) = slot.take() {
                let bucket = &mut spare[kept.channels() - 1];
                // Every stream originates in one of the connection's slots.
                debug_assert!(bucket.len() < bucket.capacity());
                bucket.push(kept);
            }
            #[cfg(feature = "diagnostics")]
            opus_log(handle, stream, None);
        }
        RESET => {
            if let Some(s) = slot {
                s.reset(id.options & RESET_DECODER != 0);
            }
        }
        NOTIFY => {}
        PROCESS => {
            // SAFETY: a process command is this struct.
            let command = unsafe { command.cast::<Process>().read_unaligned() };
            match slot.as_deref_mut() {
                Some(Stream { decoder: Some(d), converter: None, .. }) => {
                    process(d, connection.options, &command, result, pcm_scratch);
                }
                Some(s) => s.convert(connection, &command, result, pcm_scratch),
                None => result.error = INVALID_STREAM,
            }
            #[cfg(feature = "diagnostics")]
            opus_log(handle, stream, Some(result.frames));
        }
        _ => return false,
    }
    true
}

fn run_command(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
    signal: bool,
) -> HRESULT {
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let mut state = lock(connection);
    let stream = id.stream as usize;
    if stream >= state.streams.len() {
        return INVALID_STREAM;
    }
    if state.queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    let mut result = ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    };
    let State {
        streams,
        spare,
        queued,
        results,
        commands,
        dequeued,
        pcm_scratch,
    } = &mut *state;
    let slot = &mut streams[stream];
    if !execute_command(
        handle,
        connection,
        command,
        &id,
        stream,
        slot,
        spare,
        pcm_scratch,
        &mut result,
    ) {
        return INVALID_COMMAND;
    }
    report(&id, connection.process, &result);
    queued[stream] += 1;
    *commands = commands.wrapping_add(1);
    let total_commands = *commands;
    results.push_back(result);
    connection
        .counts
        .store(pack_counts(*dequeued, results.len()), Ordering::Release);
    drop(state);
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(total_commands) };
    }
    if signal && id.options & SIGNAL != 0 && !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { SetEvent(connection.event) };
    }
    S_OK
}

/// The first commands of each outcome are logged (CodeFloe #243: music silent while voices and
/// effects play, with nothing in the log): the first packet decoded, and the first 16 refused
/// with what they were.
#[inline(always)]
fn report(id: &CommandId, process: u32, result: &ApuResult) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    static DECODED: AtomicBool = AtomicBool::new(false);
    static REFUSED: AtomicU32 = AtomicU32::new(0);
    let (kind, stream, error) = (id.kind, id.stream, result.error);
    let (frames, bytes, input) = (result.frames, result.input_length, result.input);
    if error == S_OK {
        if kind == PROCESS && frames > 0 {
            if apu_cmd_fast() {
                if !DECODED.load(Ordering::Relaxed) && !DECODED.swap(true, Ordering::Relaxed) {
                    tracing::info!(process, frames, bytes, "audio decoder: first packet decoded");
                }
            } else if !DECODED.swap(true, Ordering::Relaxed) {
                tracing::info!(process, frames, bytes, "audio decoder: first packet decoded");
            }
        }
        return;
    }
    if REFUSED.fetch_add(1, Ordering::Relaxed) >= 16 {
        return;
    }
    let head: Vec<u8> = if input.is_null() || bytes == 0 {
        Vec::new()
    } else {
        // SAFETY: the title's input in its connection memory, as decoded above.
        unsafe { std::slice::from_raw_parts(input, (bytes as usize).min(8)) }.to_vec()
    };
    tracing::warn!(
        kind,
        stream,
        process,
        error = format_args!("{error:#x}"),
        bytes,
        head = format_args!("{head:02x?}"),
        "audio decoder: command refused (the first 16 are logged)"
    );
}

/// An active stream: its Opus decoder (decoding kinds) and its converter
/// (converting kinds).
struct Stream {
    decoder: Option<OpusDecoder>,
    converter: Option<Converter>,
}

impl Stream {
    fn new(process: u32, channels: u32, start_pitch: f32) -> Option<Stream> {
        if !(1..=2).contains(&channels) {
            return None;
        }
        let channels = channels as usize;
        let decoder = match process {
            CONVERT_PCM => None,
            _ => Some(OpusDecoder::new(48_000, channels).ok()?),
        };
        let converter = (process != DECODE_OPUS).then(|| Converter::new(channels, start_pitch));
        Some(Stream { decoder, converter })
    }

    fn channels(&self) -> usize {
        match (&self.decoder, &self.converter) {
            (Some(decoder), _) => decoder.channels(),
            (_, Some(converter)) => converter.channels,
            _ => unreachable!("a stream has a decoder or converter"),
        }
    }

    /// A new activation, with no decoded history or queued converted samples.
    fn restart(&mut self, start_pitch: f32) {
        if let Some(converter) = &mut self.converter {
            converter.start_pitch = Converter::initial_pitch(start_pitch);
        }
        self.reset(false);
    }
    /// Back to as activated: the decoder and the converter, or with
    /// `XApuCommandOptions::Decoder` the decoder only.
    fn reset(&mut self, decoder_only: bool) {
        if let Some(d) = &mut self.decoder {
            let _ = d.reset_state();
        }
        if let Some(c) = &mut self.converter
            && !decoder_only
        {
            c.reset();
        }
    }

    /// One command of a converting kind: its frames (an Opus packet decoded,
    /// from `first_frame` on and at most `frame_count`, or the title's float
    /// PCM) go into the converter, and a whole output of converted frames
    /// comes out once there is one (all there is, with `Flush`).
    fn convert(
        &mut self,
        connection: &Connection,
        command: &Process,
        result: &mut ApuResult,
        pcm_scratch: &mut Vec<f32>,
    ) {
        let Some(converter) = &mut self.converter else {
            result.error = INVALID_STREAM;
            return;
        };
        let channels = converter.channels;
        let (input, input_length) = (command.input, command.input_length);
        let (output, output_length) = (command.output, command.output_length);
        (result.input, result.input_length, result.output) = (input, input_length, output);
        if output.is_null() || (input_length > 0 && input.is_null()) {
            result.error = E_INVALIDARG;
            return;
        }
        let unconverted_before = converter.input_frames();
        let added_frames = if input_length > 0 {
            // SAFETY: non-null `input` in the title's connection memory with `input_length > 0`.
            let bytes = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
            match &mut self.decoder {
                Some(decoder) => {
                    let needed = MAX_FRAMES * channels;
                    if pcm_scratch.len() < needed {
                        pcm_scratch.resize(needed, 0.0);
                    }
                    let Ok(decoded) = decoder.decode(bytes, MAX_FRAMES, &mut pcm_scratch[..needed]) else {
                        result.error = BAD_PACKET;
                        return;
                    };
                    let first = (command.first_frame as usize).min(decoded);
                    let count = (decoded - first).min(command.frame_count as usize);
                    converter
                        .input
                        .extend_from_slice(&pcm_scratch[first * channels..(first + count) * channels]);
                    count
                }
                None => {
                    let chunks = bytes.as_chunks::<4>().0;
                    let count = chunks.len() / channels;
                    if connection.options & DEINTERLEAVED_INPUT != 0 && channels == 2 {
                        converter.input.reserve(count * channels);
                        for i in 0..count {
                            converter.input.push(f32::from_le_bytes(chunks[i]));
                            converter.input.push(f32::from_le_bytes(chunks[count + i]));
                        }
                    } else {
                        append_pcm_le(&mut converter.input, &chunks[..count * channels]);
                    }
                    count
                }
            }
        } else {
            0
        };
        let used = converter.run(command.target_pitch, command.pitch_ramp);
        let used_here = used.min(unconverted_before + added_frames);

        let chunk = connection.chunk;
        let deinterleaved = connection.options & DEINTERLEAVED_OUTPUT != 0 && channels == 2;
        let ready = converter.output.len() / channels;
        let flush = command.id.options & FLUSH != 0;
        let mut give = if ready >= chunk { chunk } else if flush { ready } else { 0 };
        // Room: a deinterleaved output has its second channel at `chunk`.
        let room = output_length as usize / 4;
        give = give.min(if deinterleaved { room.saturating_sub(chunk).min(chunk) } else { room / channels });
        if give > 0 {
            let total_samples = give * channels;
            if apu_process_fast() && !deinterleaved {
                let (a, b) = converter.output.as_slices();
                let n0 = a.len().min(total_samples);
                // SAFETY: `output` holds at least `total_samples * 4` bytes.
                unsafe {
                    copy_interleaved_le(&a[..n0], output, n0 * 4);
                    let n1 = total_samples - n0;
                    if n1 > 0 {
                        copy_interleaved_le(&b[..n1], output.add(n0 * 4), n1 * 4);
                    }
                }
                converter.output.drain(..total_samples);
            } else if apu_process_fast() && deinterleaved && give == chunk && converter.output.as_slices().0.len() >= total_samples {
                let (a, _) = converter.output.as_slices();
                // SAFETY: `output` holds `(chunk + give) * 4 == give * 8` bytes.
                unsafe {
                    copy_deinterleaved_stereo_le(&a[..total_samples], give, output);
                }
                converter.output.drain(..total_samples);
            } else if deinterleaved {
                // SAFETY: inside the title's output buffer of `output_length` bytes
                // (checked against `room` above), written as bytes: it need not be
                // aligned.
                let write = |at: usize, v: f32| unsafe {
                    output.add(at * 4).cast::<[u8; 4]>().write_unaligned(v.to_le_bytes())
                };
                // Visit the contiguous spans before removing the whole prefix at once.
                converter
                    .output
                    .range(..total_samples)
                    .enumerate()
                    .for_each(|(i, &v)| write(i / 2 + (i % 2) * chunk, v));
                converter.output.drain(..total_samples);
            } else {
                // SAFETY: the title's writable output is separate from the host-owned queue.
                // `give` was bounded by ready frames and room, so both prefix and byte span fit.
                unsafe { write_queued_pcm_le(&converter.output, total_samples, output) };
                converter.output.drain(..total_samples);
            }
        }
        let left = converter.output.len() / channels;
        result.frames = give as u32;
        result.output_length = match (give, deinterleaved) {
            (0, _) => 0,
            (_, true) => ((chunk + give) * 4) as u32,
            _ => (give * channels * 4) as u32,
        };
        result.pitch = converter.pitch;
        result.state = (u32::from(give > 0) * OUTPUT_READY)
            | if left >= chunk { MORE_OUTPUT_AVAILABLE } else { NEED_MORE_INPUT };
        // As u16s: converted frames kept, input frames converted by this
        // command, an internal value, input frames kept unconverted.
        let kept = converter.input_frames() as u64;
        result.state_data = (left as u64).min(0xffff) | (used_here as u64).min(0xffff) << 16 | kept.min(0xffff) << 48;
    }
}

/// `XApuStateOptions`.
const OUTPUT_READY: u32 = 1;
const NEED_MORE_INPUT: u32 = 2;
const MORE_OUTPUT_AVAILABLE: u32 = 4;

/// The pitches the converter takes (1/8 to 8/1).
const PITCHES: std::ops::RangeInclusive<f32> = 0.125..=8.0;

/// A stream's sample-rate converter: `pitch` input frames per output frame,
/// read between neighbouring input frames (linear), the pitch moving toward
/// each command's target by its ramp rate per output frame.
struct Converter {
    channels: usize,
    start_pitch: f32,
    pitch: f32,
    /// Input frames not used up yet (interleaved, starting at `input_head`),
    /// and where in them the next output frame is read.
    input: Vec<f32>,
    input_head: usize,
    pos: f64,
    /// Converted frames not given out yet (interleaved).
    output: VecDeque<f32>,
}

impl Converter {
    fn initial_pitch(pitch: f32) -> f32 {
        if pitch.is_finite() { pitch.clamp(*PITCHES.start(), *PITCHES.end()) } else { 1.0 }
    }

    fn new(channels: usize, start_pitch: f32) -> Converter {
        let start_pitch = Self::initial_pitch(start_pitch);
        Converter {
            channels,
            start_pitch,
            pitch: start_pitch,
            input: Vec::new(),
            input_head: 0,
            pos: 0.0,
            output: VecDeque::new(),
        }
    }

    fn reset(&mut self) {
        self.restart(self.start_pitch);
    }

    /// Resets converter state to `start_pitch` while preserving `input`/`output`
    /// buffer capacities.
    fn restart(&mut self, start_pitch: f32) {
        let start_pitch = Self::initial_pitch(start_pitch);
        self.start_pitch = start_pitch;
        self.pitch = start_pitch;
        self.pos = 0.0;
        self.input.clear();
        self.input_head = 0;
        self.output.clear();
    }

    fn input_frames(&self) -> usize {
        (self.input.len() - self.input_head) / self.channels
    }

    /// Converts as far as the input reaches (an output frame needs the
    /// input frame after its position); the input frames used up.
    // shortcut: linear interpolation, not the hardware's filter.
    fn run(&mut self, target: f32, ramp: f32) -> usize {
        let channels = self.channels;
        let active = &self.input[self.input_head..];
        let frames = active.len() / channels;
        let target = if target.is_finite() { target.clamp(*PITCHES.start(), *PITCHES.end()) } else { self.pitch };
        let ramp = ramp.abs();
        // The zero-phase 1:1 span needs no per-frame pitch/cursor updates.
        // Keep its iterator expansion out of the general loop's codegen.
        if self.pitch == 1.0 && target == 1.0 && ramp == 0.0 && self.pos.to_bits() == 0 && frames > 1 {
            let used = frames - 1;
            Self::append_unity(&mut self.output, active, used * channels, channels);
            self.input_head += used * channels;
            self.compact_input();
            return used;
        }
        while (self.pos as usize) + 1 < frames {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..channels {
                let (a, b) = (active[i * channels + c], active[(i + 1) * channels + c]);
                self.output.push_back(a + (b - a) * t);
            }
            self.pos += f64::from(self.pitch);
            // No ramp: straight to the target.
            self.pitch = if ramp == 0.0 {
                target
            } else if self.pitch < target {
                (self.pitch + ramp).min(target)
            } else {
                (self.pitch - ramp).max(target)
            };
        }
        let used = (self.pos as usize).min(frames);
        self.input_head += used * channels;
        self.pos -= used as f64;
        self.compact_input();
        used
    }

    /// Retain the original interpolation expression, including its NaN and
    /// signed-zero behavior, while appending a whole span at once.
    #[inline(never)]
    fn append_unity(output: &mut VecDeque<f32>, active: &[f32], samples: usize, channels: usize) {
        output.extend(
            active[..samples]
                .iter()
                .zip(&active[channels..])
                .map(|(&a, &b)| a + (b - a) * 0.0),
        );
    }

    /// Reclaims consumed prefix without shifting on every command: clears
    /// immediately when empty, or compacts once at least half of `input` has
    /// been consumed.
    fn compact_input(&mut self) {
        if self.input_head == 0 {
            return;
        }
        let remaining = self.input.len() - self.input_head;
        if remaining == 0 {
            self.input.clear();
            self.input_head = 0;
        } else if self.input_head * 2 >= self.input.len() {
            self.input.copy_within(self.input_head.., 0);
            self.input.truncate(remaining);
            self.input_head = 0;
        }
    }
}

/// `XIAOHU_VOICE_LOG=<ms>`: every `ms`, a line per active stream with the
/// frames decoded for it since it was activated (`None`: deactivated).
#[cfg(feature = "diagnostics")]
fn opus_log(connection: *const Connection, stream: usize, frames: Option<u32>) {
    use std::collections::BTreeMap;
    use std::time::Instant;
    type Log = (Option<Instant>, BTreeMap<(usize, usize), u64>);
    static LOG: Mutex<Log> = Mutex::new((None, BTreeMap::new()));
    let Some(ms) = super::audio::voice_log_ms() else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let key = (connection as usize, stream);
    let Some(frames) = frames else {
        log.1.remove(&key);
        return;
    };
    *log.1.entry(key).or_default() += u64::from(frames);
    if log.0.is_some_and(|t| t.elapsed().as_millis() < ms) {
        return;
    }
    log.0 = Some(Instant::now());
    for (&(connection, stream), &frames) in &log.1 {
        tracing::info!(
            connection = format_args!("{connection:#x}"),
            stream,
            frames,
            "Opus stream position"
        );
    }
}

/// Decodes one packet into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them.
fn process(
    decoder: &mut OpusDecoder,
    options: u32,
    command: &Process,
    result: &mut ApuResult,
    pcm_scratch: &mut Vec<f32>,
) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    let needed = MAX_FRAMES * channels;
    if pcm_scratch.len() < needed {
        pcm_scratch.resize(needed, 0.0);
    }
    let decoded = match decoder.decode(packet, MAX_FRAMES, &mut pcm_scratch[..needed]) {
        Ok(n) => n,
        Err(_) => {
            result.error = BAD_PACKET;
            return;
        }
    };
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(output_length as usize / (4 * channels));
    let kept = &pcm_scratch[first * channels..(first + frames) * channels];
    let bytes = frames * channels * 4;
    if bytes > 0 {
        if apu_process_fast() {
            // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
            // `kept` holds `frames * channels` f32 values (`bytes` bytes) on little-endian x86_64.
            unsafe {
                if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
                    copy_deinterleaved_stereo_le(kept, frames, output);
                } else {
                    copy_interleaved_le(kept, output, bytes);
                }
            }
        } else if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
            // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
            let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            // SAFETY: the retained decoder samples live in host scratch, separate from the
            // non-null title output. `frames` bounded the span by `output_length`.
            unsafe { write_pcm_le(kept, output) };
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

/// Appends complete interleaved little-endian samples. The title's input can
/// be unaligned: copy its bytes into reserved, aligned f32 storage instead
/// of forming a reference to floats in the title's memory.
fn append_pcm_le(dst: &mut Vec<f32>, samples: &[[u8; 4]]) {
    if samples.is_empty() {
        return;
    }
    #[cfg(target_endian = "little")]
    {
        let start = dst.len();
        dst.reserve(samples.len());
        let spare = &mut dst.spare_capacity_mut()[..samples.len()];
        // SAFETY: reserve made room for every new sample after the initialized prefix.
        // Each f32 accepts every 32-bit pattern; little-endian byte order matches the title.
        // The input slice is disjoint from the vector's exclusive storage. Byte copies
        // impose no source alignment, and every new element is initialized before set_len.
        unsafe {
            std::ptr::copy_nonoverlapping(
                samples.as_ptr().cast::<u8>(),
                spare.as_mut_ptr().cast::<u8>(),
                size_of_val(samples),
            );
            dst.set_len(start + samples.len());
        }
    }
    #[cfg(target_endian = "big")]
    dst.extend(samples.iter().map(|sample| f32::from_le_bytes(*sample)));
}

/// Writes a contiguous span as interleaved little-endian samples, without
/// interpreting each float or requiring alignment of the title buffer.
///
/// # Safety
/// `dst` is writable for `size_of_val(samples)` bytes and disjoint from
/// the source slice. It may be unaligned or not initialized yet.
unsafe fn write_pcm_le(samples: &[f32], dst: *mut u8) {
    if samples.is_empty() {
        return;
    }
    #[cfg(target_endian = "little")]
    // SAFETY: the caller provides a disjoint byte span; all f32 bytes are initialized,
    // and their native representation on a little-endian host is the required format.
    unsafe {
        std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), dst, size_of_val(samples));
    }
    #[cfg(target_endian = "big")]
    for (i, &sample) in samples.iter().enumerate() {
        // SAFETY: each four-byte write lies within the specified span; no alignment required.
        unsafe { dst.add(i * 4).cast::<[u8; 4]>().write_unaligned(sample.to_le_bytes()) };
    }
}

/// Writes exactly the requested queue prefix in at most two contiguous spans.
/// The caller removes that prefix only after both spans have been written.
///
/// # Safety
/// `count <= queue.len()`; `dst` is writable for `count * 4` bytes,
/// disjoint from the queue, and may be unaligned.
unsafe fn write_queued_pcm_le(queue: &VecDeque<f32>, count: usize, dst: *mut u8) {
    if count == 0 {
        return;
    }
    let (first, second) = queue.as_slices();
    let first = &first[..count.min(first.len())];
    let second = &second[..count - first.len()];
    // SAFETY: the bounded spans partition the prefix and destination; the second
    // starts immediately after the first. The caller guarantees writable, disjoint bytes.
    unsafe {
        write_pcm_le(first, dst);
        write_pcm_le(second, dst.add(size_of_val(first)));
    }
}

/// Copies interleaved `f32` samples as little-endian bytes into an arbitrarily aligned `dst`.
#[inline(always)]
unsafe fn copy_interleaved_le(src: &[f32], dst: *mut u8, bytes: usize) {
    debug_assert_eq!(src.len() * 4, bytes);
    #[cfg(target_endian = "little")]
    // SAFETY: caller guarantees `dst` has `bytes` writable bytes and does not overlap `src`.
    unsafe {
        std::ptr::copy_nonoverlapping(src.as_ptr().cast::<u8>(), dst, bytes);
    }
    #[cfg(not(target_endian = "little"))]
    {
        let out = unsafe { std::slice::from_raw_parts_mut(dst, bytes) };
        for (d, &s) in out.as_chunks_mut::<4>().0.iter_mut().zip(src) {
            *d = s.to_le_bytes();
        }
    }
}

/// Deinterleaves `frames` stereo `f32` pairs `[L0, R0, L1, R1, ...]` into planar
/// `[L0..Ln, R0..Rn]` little-endian bytes at an arbitrarily aligned `dst`.
#[inline(always)]
unsafe fn copy_deinterleaved_stereo_le(src: &[f32], frames: usize, dst: *mut u8) {
    debug_assert!(src.len() >= frames * 2);
    let left_dst = dst;
    let right_dst = unsafe { dst.add(frames * 4) };
    let mut i = 0usize;
    #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
    {
        use std::arch::x86_64::*;
        let src_ptr = src.as_ptr();
        while i + 4 <= frames {
            // SAFETY: `i * 2 + 8 <= frames * 2 <= src.len()`, and `dst` holds `frames * 8` bytes.
            // Pure bit-level shuffles/unaligned moves preserve every float bit (incl. NaN/-0.0).
            unsafe {
                let v0 = _mm_loadu_ps(src_ptr.add(i * 2));
                let v1 = _mm_loadu_ps(src_ptr.add(i * 2 + 4));
                let l = _mm_shuffle_ps(v0, v1, 0b10_00_10_00);
                let r = _mm_shuffle_ps(v0, v1, 0b11_01_11_01);
                _mm_storeu_ps(left_dst.add(i * 4).cast::<f32>(), l);
                _mm_storeu_ps(right_dst.add(i * 4).cast::<f32>(), r);
            }
            i += 4;
        }
    }
    while i < frames {
        // SAFETY: `i < frames`; unaligned 4-byte writes are always valid.
        unsafe {
            left_dst
                .add(i * 4)
                .cast::<[u8; 4]>()
                .write_unaligned(src[i * 2].to_le_bytes());
            right_dst
                .add(i * 4)
                .cast::<[u8; 4]>()
                .write_unaligned(src[i * 2 + 1].to_le_bytes());
        }
        i += 1;
    }
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let connection = unsafe { &*handle };
    if let Some(ahead) = &connection.ahead {
        if (ahead.counts.load(Ordering::Acquire) as u32) == 0 {
            return PENDING_RESULTS;
        }
        let rx = ahead.results.lock().unwrap_or_else(|e| e.into_inner());
        {
            let q = ahead.admission.lock().unwrap_or_else(|e| e.into_inner());
            if q.submitted == q.dequeued {
                return PENDING_RESULTS;
            }
        }
        let Ok(result) = rx.recv() else {
            return PENDING_RESULTS;
        };
        {
            let mut q = ahead.admission.lock().unwrap_or_else(|e| e.into_inner());
            q.streams[result.id.stream as usize] -= 1;
            q.dequeued = q.dequeued.wrapping_add(1);
            ahead.counts.store(
                pack_counts(q.dequeued, q.submitted.wrapping_sub(q.dequeued) as usize),
                Ordering::Release,
            );
        }
        drop(rx);
        // SAFETY: the title passes room for one result.
        unsafe { out.write_unaligned(result) };
        return S_OK;
    }
    pop_result(handle, out)
}

fn pop_result(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    // SAFETY: a connection from `XApuConnect`.
    let connection = unsafe { &*handle };
    if (connection.counts.load(Ordering::Acquire) as u32) == 0 {
        return PENDING_RESULTS;
    }
    let mut state = lock(connection);
    let Some(result) = state.results.pop_front() else {
        return PENDING_RESULTS;
    };
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    connection
        .counts
        .store(pack_counts(state.dequeued, state.results.len()), Ordering::Release);
    drop(state);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    ROUNDS.begins(round_clock());
    // SAFETY: a connection from `XApuConnect`.
    let connection = unsafe { &*handle };
    let packed = match &connection.ahead {
        Some(ahead) => ahead.counts.load(Ordering::Acquire),
        None => connection.counts.load(Ordering::Acquire),
    };
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write((packed >> 32) as u32) };
    }
    packed as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    #[test]
    fn a_late_round_of_the_mixer_is_counted_with_our_part_in_it() {
        const MS: u64 = 1_000_000;
        let rounds = Rounds::new();
        // Before the first round there is nothing to measure from.
        rounds.decoded(3 * MS);
        rounds.begins(5 * MS);
        assert_eq!(rounds.take(), RoundsSeen::default());
        // Ten rounds of 5 ms with 1 ms of ours in each, then one of 20 with 12
        // and one of 30 with 1.
        let mut now = 5 * MS;
        for (took, ours) in std::iter::repeat_n((5, 1), 10).chain([(20, 12), (30, 1)]) {
            rounds.decoded(ours * MS);
            now += took * MS;
            rounds.begins(now);
        }
        let seen = rounds.take();
        assert_eq!((seen.rounds, seen.late), (12, 2));
        assert_eq!((seen.longest_us, seen.ours_us), (30_000, 1_000));
        assert_eq!(seen.ours_percent, 23);
        // A night's sleep is no round; the next one counts again.
        now += 8 * 3_600_000 * MS;
        rounds.begins(now);
        assert_eq!(rounds.take(), RoundsSeen::default());
        rounds.begins(now + 16 * MS);
        assert_eq!(rounds.take().late, 1);
    }

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    fn reference_run(converter: &mut Converter, target: f32, ramp: f32) -> usize {
        let channels = converter.channels;
        let active = &converter.input[converter.input_head..];
        let frames = active.len() / channels;
        let target = if target.is_finite() { target.clamp(*PITCHES.start(), *PITCHES.end()) } else { converter.pitch };
        let ramp = ramp.abs();
        while (converter.pos as usize) + 1 < frames {
            let i = converter.pos as usize;
            let t = (converter.pos - i as f64) as f32;
            for c in 0..channels {
                let (a, b) = (active[i * channels + c], active[(i + 1) * channels + c]);
                converter.output.push_back(a + (b - a) * t);
            }
            converter.pos += f64::from(converter.pitch);
            // No ramp: straight to the target.
            converter.pitch = if ramp == 0.0 {
                target
            } else if converter.pitch < target {
                (converter.pitch + ramp).min(target)
            } else {
                (converter.pitch - ramp).max(target)
            };
        }
        let used = (converter.pos as usize).min(frames);
        converter.input_head += used * channels;
        converter.pos -= used as f64;
        converter.compact_input();
        used
    }


    /// Preserve every output bit and retained cursor across unity/pitched
    /// transitions, short commands, queue wrapping and unusual float inputs.
    #[test]
    fn unity_span_matches_general_conversion_and_retained_state() {
        for channels in [1, 2] {
            for phase in [0.0f64, -0.0, 0.5, 1.25, 7.0] {
                for start_pitch in [0.125, 0.5, 1.0, 8.0] {
                    let mut got = Converter::new(channels, start_pitch);
                    let mut expected = Converter::new(channels, start_pitch);
                    got.pos = phase;
                    expected.pos = phase;
                    let values = [0.0, -0.0, f32::from_bits(1), -f32::from_bits(1),
                        0.25, -0.75, f32::MAX, -f32::MAX, f32::INFINITY,
                        f32::NEG_INFINITY, f32::from_bits(0x7fc01234),
                        f32::from_bits(0x7f801234)];
                    for step in 0..32 {
                        let frames = [0, 1, 2, 256, 960, 1024, 3, 0][step % 8];
                        let input = (0..frames * channels).map(|i| values[(i + step) % values.len()]);
                        got.input.extend(input.clone());
                        expected.input.extend(input);
                        let (target, ramp) = match step % 8 {
                            0..=3 => (1.0, 0.0),
                            4 => (0.5, 0.0),
                            5 => (1.0, 0.125),
                            6 => (f32::NAN, 0.0),
                            _ => (1.0, f32::NAN),
                        };
                        assert_eq!(got.run(target, ramp), reference_run(&mut expected, target, ramp));
                        assert_eq!(got.pitch.to_bits(), expected.pitch.to_bits());
                        assert_eq!(got.pos.to_bits(), expected.pos.to_bits());
                        assert_eq!(got.input_frames(), expected.input_frames());
                        assert!(got.input[got.input_head..].iter().zip(&expected.input[expected.input_head..])
                            .all(|(a,b)| a.to_bits() == b.to_bits()));
                        assert_eq!(got.output.len(), expected.output.len());
                        assert!(got.output.iter().zip(&expected.output).all(|(a,b)| a.to_bits() == b.to_bits()),
                            "channels={channels} phase={phase:?} start_pitch={start_pitch} step={step}");
                        let take = if step % 3 == 0 { got.output.len() / 2 } else { got.output.len() };
                        got.output.drain(..take);
                        expected.output.drain(..take);
                        if step % 13 == 12 {
                            got.reset();
                            expected.reset();
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_converter_follows_its_pitch() {
        // Pitch 1: the input as it is (behind by the one frame it needs).
        let mut c = Converter::new(1, 1.0);
        c.input.extend((0..100).map(|i| i as f32));
        assert_eq!(c.run(1.0, 0.0), 99);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), (0..99).map(|i| i as f32).collect::<Vec<_>>());
        // Pitch 2: every other frame; half as many.
        let mut c = Converter::new(2, 2.0);
        c.input.extend((0..200).flat_map(|i| [i as f32, -(i as f32)]));
        c.run(2.0, 0.0);
        assert_eq!(c.output.len() / 2, 100);
        assert_eq!((c.output[2], c.output[3]), (2.0, -2.0));
        // Pitch 0.5: between frames, twice as many.
        let mut c = Converter::new(1, 0.5);
        c.input.extend([0.0, 1.0, 2.0]);
        c.run(0.5, 0.0);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), [0.0, 0.5, 1.0, 1.5]);
        // A ramp moves the pitch by its rate per output frame, up to the target.
        let mut c = Converter::new(1, 1.0);
        c.input.extend(std::iter::repeat_n(0.0, 50));
        c.run(1.5, 0.01);
        assert!((c.pitch - 1.4).abs() < 0.02 || c.pitch == 1.5, "{}", c.pitch);
        c.input.extend(std::iter::repeat_n(0.0, 500));
        c.run(1.5, 0.01);
        assert_eq!(c.pitch, 1.5);
        // Pitches outside 1/8 to 8 are taken to the nearest.
        assert_eq!(Converter::new(1, 20.0).pitch, 8.0);
    }

    #[test]
    fn held_packet_memory_fills_its_pages() {
        for memory in [1, 0x1000, 0x1001, 0x10_4000, u32::MAX] {
            let held = packet_layout(memory, true).unwrap();
            assert!(held.size() >= memory as usize);
            assert_eq!((held.size() % 4096, held.align()), (0, 4096));
            let plain = packet_layout(memory, false).unwrap();
            assert_eq!((plain.size(), plain.align()), (memory as usize, 16));
        }
    }

    fn connect(process: u32, chunk: u32, options: u32) -> (*mut Connection, *mut u8) {
        let input = ConnectInput { process, streams: 2, commands_per_stream: 4, memory: 0x4_0000, frames_per_output: chunk, options };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        (handle, output.memory.cast())
    }

    fn run(handle: *mut Connection, command: *const CommandId) -> ApuResult {
        assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        unsafe { result.assume_init() }
    }

    fn activate(stream: u32, channels: u32, pitch: f32) -> Activate {
        Activate {
            id: id(ACTIVATE, stream),
            channels,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: pitch,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        }
    }

    /// Float PCM converted at pitch 1 comes out in whole outputs of the
    /// connection's size, the rest kept; `Flush` gives out what there is.
    #[test]
    fn pcm_converts_in_whole_outputs() {
        // A converting kind needs an output size; decoding alone has none.
        let bad = ConnectInput { process: CONVERT_PCM, streams: 1, commands_per_stream: 1, memory: 0x1000, frames_per_output: 300, options: 0 };
        let mut out = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut h = std::ptr::null_mut();
        assert_eq!(XApuConnect(&bad, &mut out, &mut h), E_INVALIDARG);

        for deinterleaved in [false, true] {
            let options = if deinterleaved { DEINTERLEAVED_OUTPUT } else { 0 };
            let (handle, base) = connect(CONVERT_PCM, 256, options);
            let start = activate(0, 2, 1.0);
            let error = run(handle, (&raw const start).cast()).error;
            assert_eq!(error, S_OK);
            // 200 stereo frames: left counts up, right down.
            let frames = 200usize;
            let samples: Vec<f32> = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), base, samples.len() * 4) };
            let mut command = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: frames as u32,
                input_length: (samples.len() * 4) as u32,
                input: base,
                output_length: 256 * 2 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            // 199 converted: less than an output, kept.
            let first = run(handle, (&raw const command).cast());
            let (error, given, state, data) = (first.error, first.frames, first.state, first.state_data);
            assert_eq!((error, given, state & NEED_MORE_INPUT), (S_OK, 0, NEED_MORE_INPUT));
            assert_eq!(data & 0xffff, 199, "converted and kept");
            // 399 converted: one output of 256 frames, 143 kept.
            let second = run(handle, (&raw const command).cast());
            let (given, state, data) = (second.frames, second.state, second.state_data);
            assert_eq!((given, state & OUTPUT_READY), (256, OUTPUT_READY));
            assert_eq!(data & 0xffff, 143);
            let frame = |i: usize| {
                // SAFETY: the full output initialized all 512 samples. Borrow only between commands.
                let pcm = unsafe { std::slice::from_raw_parts(base.wrapping_add(0x1_0000).cast::<f32>(), 512) };
                if deinterleaved { (pcm[i], pcm[256 + i]) } else { (pcm[2 * i], pcm[2 * i + 1]) }
            };
            for i in [0, 1, 199, 200, 255] {
                assert_eq!(frame(i), ((i % 200) as f32, -((i % 200) as f32)), "frame {i}");
            }
            // Flush: the 143 kept (and what this command adds) at once.
            command.id.options = FLUSH;
            command.input_length = 0;
            let flushed = run(handle, (&raw const command).cast());
            let (given, bytes) = (flushed.frames, flushed.output_length);
            assert_eq!((given, bytes), (143, 4 * if deinterleaved { 256 + 143 } else { 2 * 143 }));
            assert_eq!(frame(0), (56.0, -56.0));
            assert_eq!(frame(142), (198.0, -198.0));
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// Stereo PCM at unity pitch, including command enqueue and result dequeue.
    /// `cargo test --release -p xiaohu-hle --lib pcm_output_throughput -- --ignored --nocapture`
    /// The byte transport must not alter NaN payloads, signed zero, subnormals
    /// or an already buffered prefix; neither title pointer needs float alignment.
    #[test]
    fn interleaved_pcm_byte_spans_preserve_exact_bits() {
        let bits = [
            0u32, 0x80000000, 1, 0x80000001, 0x7f800000, 0xff800000,
            0x7fc01234, 0x7f801234, 0xffc05678, 0x3f800000, 0xdeadbeef,
        ];
        let bytes: Vec<u8> = std::iter::once(0xa5)
            .chain(bits.iter().flat_map(|b| b.to_le_bytes()))
            .chain([0x5a])
            .collect();
        let samples = bytes[1..bytes.len() - 1].as_chunks::<4>().0;
        let mut dst = Vec::with_capacity(bits.len() + 2);
        dst.push(f32::from_bits(0x12345678));
        let capacity = dst.capacity();
        let pointer = dst.as_ptr();
        append_pcm_le(&mut dst, samples);
        assert_eq!(dst.capacity(), capacity);
        assert_eq!(dst.as_ptr(), pointer);
        assert_eq!(
            dst.iter().map(|f| f.to_bits()).collect::<Vec<_>>(),
            std::iter::once(0x12345678).chain(bits).collect::<Vec<_>>()
        );
        append_pcm_le(&mut dst, &[]);
        assert_eq!(dst.len(), bits.len() + 1);

        // Force a physical wrap without reallocation, then exercise prefixes on
        // either side of the wrap and across it, including an empty prefix.
        let mut queue = VecDeque::with_capacity(8);
        let capacity = queue.capacity();
        queue.extend((0..capacity).map(|i| f32::from_bits(bits[i % bits.len()])));
        queue.drain(..capacity - 2);
        queue.extend(bits[4..8].iter().map(|&b| f32::from_bits(b)));
        let (first, second) = queue.as_slices();
        assert!(!first.is_empty() && !second.is_empty(), "fixture must wrap");
        assert_eq!(queue.capacity(), capacity);
        let oracle: Vec<u8> = queue.iter().flat_map(|f| f.to_le_bytes()).collect();
        for count in 0..=queue.len() {
            let mut out = vec![0x5au8; oracle.len() + 3];
            // SAFETY: exactly count*4 bytes fit in out starting one byte past its
            // beginning; queue occupies a distinct allocation.
            unsafe { write_queued_pcm_le(&queue, count, out.as_mut_ptr().add(1)) };
            assert_eq!(out[0], 0x5a);
            assert_eq!(&out[1..1 + count * 4], &oracle[..count * 4]);
            assert!(out[1 + count * 4..].iter().all(|&b| b == 0x5a));
            assert_eq!(queue.len(), oracle.len() / 4);
        }
        let mut out = vec![0x5au8; bits.len() * 4 + 2];
        // SAFETY: distinct valid source and destination, with one-byte guards.
        unsafe { write_pcm_le(&dst[1..], out.as_mut_ptr().add(1)) };
        assert_eq!(&out[1..out.len() - 1], &bytes[1..bytes.len() - 1]);
        assert_eq!((out[0], out[out.len() - 1]), (0x5a, 0x5a));
    }

    /// Drive the real PCM command path using disjoint but deliberately unaligned
    /// title spans. Compare command accounting and bytes with the old interpolation
    /// and scalar serializer, with truncated frames/tails and output room limits.
    #[test]
    fn interleaved_pcm_commands_match_scalar_reference_with_short_buffers() {
        const CHUNK: usize = 256;
        let cases = [
            (130, 256, false, 1.0, 0.0),
            (200, 180, false, 1.0, 0.0),
            (0, 128, true, 1.0, 0.0),
            (513, 255, false, 0.75, 0.0),
            (0, 17, true, 1.25, 0.01),
            (12, 0, true, 1.0, 0.0),
            (0, 256, true, 1.0, 0.0),
            (0, 256, true, 1.0, 0.0),
        ];
        for channels in [1usize, 2] {
            let (handle, base) = connect(CONVERT_PCM, CHUNK as u32, 0);
            let start = activate(0, channels as u32, 1.0);
            assert_eq!({ run(handle, (&raw const start).cast()).error }, S_OK);
            let mut reference = Converter::new(channels, 1.0);
            for (step, (frames, room, flush, pitch, ramp)) in cases.into_iter().enumerate() {
                let samples: Vec<f32> = (0..frames * channels)
                    .map(|i| ((i + step * 19) as f32 * 0.03125) - 8.0)
                    .collect();
                let mut input: Vec<u8> = samples.iter().flat_map(|f| f.to_le_bytes()).collect();
                if frames > 0 {
                    if channels == 2 {
                        input.extend_from_slice(&0xdeadbeefu32.to_le_bytes());
                    }
                    input.extend_from_slice(&[0x12, 0x34, 0x56]);
                }
                let input_length = input.len() as u32;
                let output_length = (room * channels * 4 + 3) as u32;
                let out_bytes = output_length as usize;
                // SAFETY: the two disjoint spans including guards lie well inside the
                // connection's 256 KiB memory. Initialize output before the command.
                unsafe {
                    std::ptr::copy_nonoverlapping(input.as_ptr(), base.add(1), input.len());
                    base.add(0x10000).write_bytes(0x5a, out_bytes + 2);
                }
                let command = Process {
                    id: CommandId { options: if flush { FLUSH } else { 0 }, ..id(PROCESS, 0) },
                    pitch_ramp: ramp,
                    target_pitch: pitch,
                    first_frame: 0,
                    frame_count: frames as u32,
                    input_length,
                    input: base.wrapping_add(1),
                    output_length,
                    output: base.wrapping_add(0x10001),
                };
                reference.input.extend_from_slice(&samples);
                let total = reference.input_frames();
                let used = reference_run(&mut reference, pitch, ramp).min(total);
                let ready = reference.output.len() / channels;
                let give = if ready >= CHUNK { CHUNK } else if flush { ready } else { 0 };
                let give = give.min(room);
                let expected: Vec<u8> = reference
                    .output
                    .drain(..give * channels)
                    .flat_map(|f| f.to_le_bytes())
                    .collect();
                let left = reference.output.len() / channels;
                let kept = reference.input_frames() as u64;
                let expected_state = (u32::from(give > 0) * OUTPUT_READY)
                    | if left >= CHUNK { MORE_OUTPUT_AVAILABLE } else { NEED_MORE_INPUT };
                let expected_data = (left as u64).min(0xffff)
                    | (used as u64).min(0xffff) << 16
                    | kept.min(0xffff) << 48;
                let got = run(handle, (&raw const command).cast());
                let (error, got_frames, got_bytes, got_state, got_data, got_pitch) =
                    (got.error, got.frames, got.output_length, got.state, got.state_data, got.pitch);
                assert_eq!(
                    (error, got_frames, got_bytes, got_state, got_data, got_pitch.to_bits()),
                    (S_OK, give as u32, expected.len() as u32, expected_state, expected_data, reference.pitch.to_bits()),
                    "channels={channels}, step={step}"
                );
                // SAFETY: exact initialized output span and guards, borrowed only between commands.
                let out = unsafe { std::slice::from_raw_parts(base.add(0x10000), out_bytes + 2) };
                assert_eq!(out[0], 0x5a);
                assert_eq!(&out[1..1 + expected.len()], &expected);
                assert!(out[1 + expected.len()..].iter().all(|&b| b == 0x5a));
            }
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn pcm_output_throughput() {
        const FRAMES: u32 = 960;
        const RUNS: u32 = 8192;
        for options in [0, DEINTERLEAVED_OUTPUT] {
            let (handle, base) = connect(CONVERT_PCM, FRAMES, options);
            let start = activate(0, 2, 1.0);
            assert_eq!({ run(handle, (&raw const start).cast()).error }, S_OK);
            // The connection provides zeroed input and a separate output block.
            let command = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: FRAMES,
                input_length: FRAMES * 2 * 4,
                input: base,
                output_length: FRAMES * 2 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            let process = || run(handle, (&raw const command).cast()).frames;
            for _ in 0..64 {
                process();
            }
            let before = std::time::Instant::now();
            let frames: u32 = (0..RUNS).map(|_| process()).sum();
            let elapsed = before.elapsed();
            assert_eq!(frames, RUNS * FRAMES);
            let layout = if options == 0 { "interleaved" } else { "planar" };
            println!("{layout} {FRAMES} frames: {:?} per command", elapsed / RUNS);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// Opus decoded and converted at pitch 2: half the frames, in outputs.
    #[test]
    fn decoded_opus_converts_at_its_pitch() {
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let (handle, base) = connect(DECODE_CONVERT_OPUS, 480, 0);
        let start = activate(1, 1, 2.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 2.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 480 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        // 960 frames at pitch 2: 480 out, one whole output.
        let result = run(handle, (&raw const command).cast());
        let (error, frames, pitch) = (result.error, result.frames, result.pitch);
        assert_eq!((error, frames, pitch), (S_OK, 480, 2.0));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decode_convert_opus_drains_and_flushes_empty_input_without_plc() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let (handle, base) = connect(DECODE_CONVERT_OPUS, 256, 0);
        let start = activate(1, 1, 1.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let mut command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 256 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        // First call decodes 960 frames: emits 256, keeps 703 (1 frame held for interpolation).
        let first = run(handle, (&raw const command).cast());
        let (error, frames, state, kept_after_first) = (
            first.error,
            first.frames,
            first.state,
            (first.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_ne!(state & MORE_OUTPUT_AVAILABLE, 0);
        assert!(kept_after_first >= 512, "expected multiple buffered chunks, got {kept_after_first}");

        // Drain with null input and `input_length == 0` must succeed without `E_INVALIDARG` or PLC.
        command.input = std::ptr::null();
        command.input_length = 0;
        let drain_null = run(handle, (&raw const command).cast());
        let (error, frames, kept_after_second) = (
            drain_null.error,
            drain_null.frames,
            (drain_null.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_eq!(kept_after_second, kept_after_first - 256);

        // Drain with non-null input and `input_length == 0` must NOT invoke Opus PLC.
        command.input = base;
        let drain_empty = run(handle, (&raw const command).cast());
        let (error, frames, kept_after_third) = (
            drain_empty.error,
            drain_empty.frames,
            (drain_empty.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_eq!(kept_after_third, kept_after_second - 256);

        // FLUSH with null empty input drains the exact tail and leaves 0 buffered frames.
        command.id.options = FLUSH;
        command.input = std::ptr::null();
        let flushed = run(handle, (&raw const command).cast());
        let (error, frames, left) = (
            flushed.error,
            flushed.frames,
            (flushed.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames, left), (S_OK, kept_after_third, 0));

        // Non-zero length with null input is still rejected.
        command.id.options = 0;
        command.input_length = 4;
        let bad = run(handle, (&raw const command).cast());
        assert_eq!({ bad.error }, E_INVALIDARG);

        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        // 256 mono/stereo streams, two commands each, as the title connects.
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );

        // A 20 ms stereo packet of a 440 Hz tone.
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        // Two results queued for stream 3: its queue is full.
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 2);

        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let first = unsafe { result.assume_init() };
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        // A process on a stream that was never activated fails in its result.
        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            let base = output.memory.cast::<u8>();

            // Invalid channel counts fail cleanly without activating the stream.
            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            // Activate two identical stereo decoders so aligned and unaligned outputs match bit-for-bit.
            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001); // 1 mod 4: misaligned for f32

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32), // zero frames at misaligned ptr
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let decoded = unsafe { res.assume_init() };
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// Deactivated streams are recycled through `State::spare` (capped at
    /// `SPARE_STREAM_CAP`), `Converter::reset`/`restart` preserve buffer
    /// capacities, and `results` is preallocated for full queue depth.
    #[test]
    fn recycled_stream_reuses_spare_pool_and_preserves_converter_capacity() {
        let mut c = Converter::new(2, 0.5);
        c.input.extend((0..128).flat_map(|i| [i as f32, -(i as f32)]));
        c.run(1.5, 0.0);
        let (in_cap, out_cap) = (c.input.capacity(), c.output.capacity());
        assert!(in_cap > 0 && out_cap > 0);
        c.reset();
        assert!(c.input.is_empty() && c.output.is_empty());
        assert_eq!((c.start_pitch, c.pitch, c.pos), (0.5, 0.5, 0.0));
        assert_eq!((c.input.capacity(), c.output.capacity()), (in_cap, out_cap));
        c.restart(2.0);
        assert_eq!((c.start_pitch, c.pitch, c.pos), (2.0, 2.0, 0.0));
        assert_eq!((c.input.capacity(), c.output.capacity()), (in_cap, out_cap));

        let (handle, base) = connect(CONVERT_PCM, 256, 0);
        let frames = 200usize;
        let samples: Vec<f32> = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
        // SAFETY: inside the connection memory.
        unsafe {
            std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), base, samples.len() * 4);
        }
        let command = Process {
            id: id(PROCESS, 0),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: frames as u32,
            input_length: (samples.len() * 4) as u32,
            input: base,
            output_length: 256 * 2 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        let start = activate(0, 2, 0.5);
        let err = run(handle, (&raw const start).cast()).error;
        assert_eq!(err, S_OK);
        run(handle, (&raw const command).cast());
        let stop = id(DEACTIVATE, 0);
        let err = run(handle, (&raw const stop).cast()).error;
        assert_eq!(err, S_OK);
        // SAFETY: connection handle from `connect`.
        assert_eq!(lock(unsafe { &*handle }).spare[1].len(), 1);

        let again = activate(0, 2, 1.0);
        let err = run(handle, (&raw const again).cast()).error;
        assert_eq!(err, S_OK);
        // SAFETY: as above.
        assert_eq!(lock(unsafe { &*handle }).spare[1].len(), 0, "spare stream reused");
        let first = run(handle, (&raw const command).cast());
        let (given, data) = (first.frames, first.state_data);
        assert_eq!(given, 0);
        assert_eq!(data & 0xffff, 199, "restarted cleanly at pitch 1");
        assert_eq!(XApuDisconnect(handle), S_OK);

        // Full results capacity and per-channel spare bucket retention.
        let input = ConnectInput {
            process: CONVERT_PCM,
            streams: 80,
            commands_per_stream: 10,
            memory: 0x4_0000,
            frames_per_output: 256,
            options: 0,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut cap_handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut cap_handle), S_OK);
        // SAFETY: connection handle from `XApuConnect`.
        assert!(lock(unsafe { &*cap_handle }).results.capacity() >= 80 * 10);
        for s in 0..70u32 {
            let act = activate(s, 1, 1.0);
            let err = run(cap_handle, (&raw const act).cast()).error;
            assert_eq!(err, S_OK);
        }
        for s in 0..70u32 {
            let deact = id(DEACTIVATE, s);
            let err = run(cap_handle, (&raw const deact).cast()).error;
            assert_eq!(err, S_OK);
        }
        // SAFETY: connection handle from `XApuConnect`.
        assert_eq!(lock(unsafe { &*cap_handle }).spare[0].len(), 70);
        assert_eq!(XApuDisconnect(cap_handle), S_OK);
    }

    #[test]
    fn reactivation_resets_converter_and_keeps_its_allocations() {
        let (handle, _) = connect(CONVERT_PCM, 256, 0);
        let start = activate(0, 2, 0.5);
        assert_eq!({ run(handle, (&raw const start).cast()).error }, S_OK);
        // SAFETY: the connection remains alive until the final disconnect.
        let connection = unsafe { &*handle };
        let (stream_at, input_at, output_at, input_room, output_room) = {
            let mut state = lock(connection);
            assert_eq!(state.pcm_scratch.len(), MAX_FRAMES * 2);
            assert!(state.results.capacity() >= 8);
            let stream = state.streams[0].as_deref_mut().unwrap();
            let stream_at = stream as *mut Stream;
            let c = stream.converter.as_mut().unwrap();
            c.input.extend([0.25; 32]);
            c.input_head = 8;
            c.output.extend([0.5; 32]);
            c.pos = 0.25;
            c.pitch = 0.25;
            (stream_at, c.input.as_ptr(), c.output.as_slices().0.as_ptr(), c.input.capacity(), c.output.capacity())
        };
        let stop = id(DEACTIVATE, 0);
        assert_eq!({ run(handle, &stop).error }, S_OK);
        assert_eq!(lock(connection).spare[1].len(), 1);
        let start = activate(0, 2, 0.75);
        assert_eq!({ run(handle, (&raw const start).cast()).error }, S_OK);
        {
            let state = lock(connection);
            let stream = state.streams[0].as_deref().unwrap();
            assert_eq!(stream as *const Stream, stream_at.cast_const());
            let c = stream.converter.as_ref().unwrap();
            assert!(c.input.is_empty() && c.output.is_empty());
            assert_eq!(c.input_head, 0, "the #1585 compaction cursor resets too");
            assert_eq!((c.start_pitch, c.pitch, c.pos), (0.75, 0.75, 0.0));
            assert_eq!((c.input.as_ptr(), c.output.as_slices().0.as_ptr()), (input_at, output_at));
            assert_eq!((c.input.capacity(), c.output.capacity()), (input_room, output_room));
        }
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn inactive_streams_are_bounded_and_kept_by_channels() {
        for process in [DECODE_OPUS, DECODE_CONVERT_OPUS, CONVERT_PCM] {
            let (handle, _) = connect(process, if process == DECODE_OPUS { 0 } else { 256 }, 0);
            // SAFETY: a live connection from connect.
            let connection = unsafe { &*handle };
            let rooms = lock(connection).spare.each_ref().map(Vec::capacity);
            let mut first = [[std::ptr::null(); 2]; 2];
            for cycle in 0..8 {
                for channels in 1..=2 {
                    for index in 0..2 {
                        let start = activate(index, channels, 1.0);
                        assert_eq!({ run(handle, (&raw const start).cast()).error }, S_OK);
                        let state = lock(connection);
                        let stream = state.streams[index as usize].as_deref().unwrap();
                        assert_eq!(stream.channels(), channels as usize);
                        if cycle == 0 { first[channels as usize - 1][index as usize] = stream as *const Stream; }
                        else { assert!(first[channels as usize - 1].contains(&(stream as *const Stream))); }
                    }
                    for index in 0..2 {
                        let stop = id(DEACTIVATE, index);
                        assert_eq!({ run(handle, &stop).error }, S_OK);
                        assert_eq!({ run(handle, &stop).error }, S_OK, "a repeated stop adds no duplicate");
                    }
                    let state = lock(connection);
                    assert_eq!(state.spare[channels as usize - 1].len(), 2);
                    assert_eq!(state.spare.each_ref().map(Vec::capacity), rooms);
                }
            }
            let invalid = activate(0, 3, 1.0);
            assert_eq!({ run(handle, (&raw const invalid).cast()).error }, E_INVALIDARG);
            assert_eq!(lock(connection).spare.each_ref().map(Vec::len), [2, 2]);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    #[test]
    fn a_restarted_opus_decoder_matches_a_fresh_stream() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let mut used = Stream::new(DECODE_CONVERT_OPUS, 2, 0.5).unwrap();
        let mut actual = vec![0.0; MAX_FRAMES * 2];
        used.decoder.as_mut().unwrap().decode(&packet[..n], MAX_FRAMES, &mut actual).unwrap();
        used.restart(2.0);
        let mut fresh = Stream::new(DECODE_CONVERT_OPUS, 2, 2.0).unwrap();
        let mut expected = vec![0.0; MAX_FRAMES * 2];
        let a = used.decoder.as_mut().unwrap().decode(&packet[..n], MAX_FRAMES, &mut actual).unwrap();
        let b = fresh.decoder.as_mut().unwrap().decode(&packet[..n], MAX_FRAMES, &mut expected).unwrap();
        assert_eq!(a, b);
        assert_eq!(&actual[..a * 2], &expected[..b * 2]);
    }

    #[test]
    fn converter_compacts_input_lazily_and_reuses_capacity() {
        let mut conv = Converter::new(2, 1.0);
        for f in 0..8 {
            conv.input.push(f as f32);
            conv.input.push(-(f as f32));
        }
        let cap_before = conv.input.capacity();
        // Advance halfway: input_head < len / 2 until consumed >= len / 2.
        let used = conv.run(1.0, 0.0);
        assert_eq!(used, 7);
        assert_eq!(conv.input_head, 0, ">= half consumed should trigger compaction");
        assert_eq!(conv.input_frames(), 1);
        assert_eq!(&conv.input, &[7.0, -7.0]);
        assert_eq!(conv.input.capacity(), cap_before);

        // Append lots so remaining keeps input_head < half, then check output consistency.
        for f in 8..20 {
            conv.input.push(f as f32);
            conv.input.push(-(f as f32));
        }
        conv.input_head = 0;
        // Consume only 2 of 13 frames by temporarily checking compact_input threshold directly.
        conv.input_head = 4; // 4 < 26 / 2
        conv.compact_input();
        assert_eq!(conv.input_head, 4, "prefix under half stays unshifted");
        assert_eq!(conv.input_frames(), 11);

        conv.reset();
        assert_eq!(conv.input_head, 0);
        assert_eq!(conv.input_frames(), 0);
        assert!(conv.output.is_empty());
    }

    #[test]
    fn ahead_result_event_waits_for_the_submitted_count() {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        let (handle, _) = connect(DECODE_OPUS, 0, RESULT_EVENT);
        // SAFETY: newly connected and idle, event owned until disconnect.
        unsafe {
            if (*handle).ahead.is_none() {
                (*handle).ahead = Ahead::start(handle, 2);
            }
        }
        // SAFETY: shared while the worker runs, until disconnect below.
        let connection = unsafe { &*handle };
        let ahead = connection.ahead.as_ref().unwrap();
        let mut q = ahead.admission.lock().unwrap();
        let mut notify = id(NOTIFY, 0);
        notify.options = SIGNAL;
        let job = (Job::Simple(notify), super::super::placement::audio_float_mode());
        assert!(q.sender.as_ref().unwrap().send(job).is_ok());
        // Hold the submitter just before it publishes the first command.
        let event = connection.event;
        // SAFETY: the connection remains open during both waits.
        assert_eq!(unsafe { WaitForSingleObject(event, 50) }, WAIT_TIMEOUT);
        q.streams[0] = 1;
        q.submitted = 1;
        ahead.counts.store(pack_counts(0, 1), Ordering::Release);
        drop(q);
        assert_eq!(unsafe { WaitForSingleObject(event, 5000) }, WAIT_OBJECT_0);
        let mut result = std::mem::MaybeUninit::uninit();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn ahead_opus_decode_convert_matches_inline_bits() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let (inline_h, inline_base) = connect(DECODE_CONVERT_OPUS, 256, 0);
        let (ahead_h, ahead_base) = connect(DECODE_CONVERT_OPUS, 256, 0);
        // SAFETY: `ahead_h` is newly connected and idle.
        unsafe {
            (*ahead_h).ahead = Ahead::start(ahead_h, 2);
            assert!((*ahead_h).ahead.is_some());
        }

        let start = activate(1, 1, 1.0);
        let e_in = run(inline_h, (&raw const start).cast()).error;
        let e_ah = run(ahead_h, (&raw const start).cast()).error;
        assert_eq!((e_in, e_ah), (S_OK, S_OK));

        // SAFETY: both connections allocated >= 64 KiB of work memory.
        unsafe {
            std::ptr::copy_nonoverlapping(packet.as_ptr(), inline_base, n);
            std::ptr::copy_nonoverlapping(packet.as_ptr(), ahead_base, n);
        }
        let mk = |base: *mut u8, options: u32, input_length: u32| Process {
            id: CommandId { options, ..id(PROCESS, 1) },
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length,
            input: if input_length == 0 { std::ptr::null() } else { base },
            output_length: 256 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        for &(options, input_len) in &[(0, n as u32), (0, 0), (FLUSH, 0)] {
            let c_in = mk(inline_base, options, input_len);
            let c_ah = mk(ahead_base, options, input_len);
            assert_eq!(XApuEnqueueCommand(inline_h, (&raw const c_in).cast(), std::ptr::null_mut()), S_OK);
            assert_eq!(XApuEnqueueCommand(ahead_h, (&raw const c_ah).cast(), std::ptr::null_mut()), S_OK);
            assert_eq!(XApuGetResultCount(ahead_h, std::ptr::null_mut()), 1);
            let mut r_in = std::mem::MaybeUninit::<ApuResult>::zeroed();
            let mut r_ah = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(XApuDequeueResult(inline_h, r_in.as_mut_ptr()), S_OK);
            assert_eq!(XApuDequeueResult(ahead_h, r_ah.as_mut_ptr()), S_OK);
            // SAFETY: both dequeues returned `S_OK`.
            let (r_in, r_ah) = unsafe { (r_in.assume_init(), r_ah.assume_init()) };
            assert_eq!(
                (r_ah.error, r_ah.frames, r_ah.output_length, r_ah.state, r_ah.state_data),
                (r_in.error, r_in.frames, r_in.output_length, r_in.state, r_in.state_data)
            );
            let bytes = r_in.output_length as usize;
            // SAFETY: `bytes <= output_length` inside each connection's memory.
            let b_in = unsafe { std::slice::from_raw_parts(inline_base.wrapping_add(0x1_0000), bytes) };
            let b_ah = unsafe { std::slice::from_raw_parts(ahead_base.wrapping_add(0x1_0000), bytes) };
            assert_eq!(b_ah, b_in);
        }
        assert_eq!(XApuGetResultCount(ahead_h, std::ptr::null_mut()), 0);
        assert_eq!(XApuDisconnect(inline_h), S_OK);
        assert_eq!(XApuDisconnect(ahead_h), S_OK);
    }

    #[test]
    #[ignore]
    fn bench_apu_ahead_ms_per_frame() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let (inline_h, inline_base) = connect(DECODE_OPUS, 0, 0);
        let (ahead_h, ahead_base) = connect(DECODE_OPUS, 0, 0);
        // SAFETY: `ahead_h` is idle.
        unsafe { (*ahead_h).ahead = Ahead::start(ahead_h, 2); }
        let start = activate(1, 1, 1.0);
        let e_in = run(inline_h, (&raw const start).cast()).error;
        let e_ah = run(ahead_h, (&raw const start).cast()).error;
        assert_eq!((e_in, e_ah), (S_OK, S_OK));
        unsafe {
            std::ptr::copy_nonoverlapping(packet.as_ptr(), inline_base, n);
            std::ptr::copy_nonoverlapping(packet.as_ptr(), ahead_base, n);
        }
        // ~12 Opus packets/frame across active streams (matching ~2.95% on 4c = ~2.0 ms/frame at 60Hz / 3.9 ms at 30Hz).
        const PACKETS_PER_FRAME: usize = 12;
        const FRAMES: usize = 100;
        let cmd_in = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: inline_base,
            output_length: 960 * 4,
            output: inline_base.wrapping_add(0x1_0000),
        };
        let cmd_ah = Process {
            input: ahead_base,
            output: ahead_base.wrapping_add(0x1_0000),
            ..cmd_in
        };
        let t0 = std::time::Instant::now();
        for _ in 0..(FRAMES * PACKETS_PER_FRAME) {
            assert_eq!(XApuEnqueueCommand(inline_h, (&raw const cmd_in).cast(), std::ptr::null_mut()), S_OK);
            let mut r = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(XApuDequeueResult(inline_h, r.as_mut_ptr()), S_OK);
        }
        let inline_ms = t0.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;
        // Measure title-thread enqueue cost in batches of 4 (matching `commands_per_stream = 4`).
        let mut enq_ns = 0u128;
        for _ in 0..FRAMES {
            for _ in 0..(PACKETS_PER_FRAME / 4) {
                for _ in 0..4 {
                    let ts = std::time::Instant::now();
                    assert_eq!(XApuEnqueueCommand(ahead_h, (&raw const cmd_ah).cast(), std::ptr::null_mut()), S_OK);
                    enq_ns += ts.elapsed().as_nanos();
                }
                for _ in 0..4 {
                    let mut r = std::mem::MaybeUninit::<ApuResult>::zeroed();
                    assert_eq!(XApuDequeueResult(ahead_h, r.as_mut_ptr()), S_OK);
                }
            }
        }
        let ahead_enq_ms = (enq_ns as f64 / 1e6) / FRAMES as f64;
        assert_eq!(XApuDisconnect(inline_h), S_OK);
        assert_eq!(XApuDisconnect(ahead_h), S_OK);
        println!(
            "BENCH apu_ahead ({PACKETS_PER_FRAME} packets/frame): inline={inline_ms:.4} ms/frame ahead_title_enqueue={ahead_enq_ms:.4} ms/frame offloaded={:.4} ms/frame",
            inline_ms - ahead_enq_ms
        );
    }

    #[test]
    fn cpuh_apu_process_and_cmd_fast_are_bit_identical_and_bench() {
        let mut enc = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let src: Vec<f32> = (0..960 * 2)
            .map(|i| ((i as f32) * 0.021).sin() * 0.6 + ((i as f32) * 0.053).cos() * 0.3)
            .collect();
        let mut packet = vec![0u8; 4000];
        let pkt_len = enc.encode(&src, 960, &mut packet).unwrap();
        packet.truncate(pkt_len);

        // Verify interleaved and deinterleaved bit-identity (including unaligned output offset +1).
        for options in [0u32, DEINTERLEAVED_OUTPUT] {
            let (h_ref, base_ref) = connect(DECODE_OPUS, 0, options);
            let (h_fast, base_fast) = connect(DECODE_OPUS, 0, options);
            let act = activate(0, 2, 1.0);
            let e_ref = run(h_ref, (&raw const act).cast()).error;
            let e_fast = run(h_fast, (&raw const act).cast()).error;
            assert_eq!(e_ref, S_OK);
            assert_eq!(e_fast, S_OK);

            // Copy packet into each connection's memory.
            unsafe {
                std::ptr::copy_nonoverlapping(packet.as_ptr(), base_ref, pkt_len);
                std::ptr::copy_nonoverlapping(packet.as_ptr(), base_fast, pkt_len);
            }
            let out_len = 960 * 2 * 4;
            let cmd_ref = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: u32::MAX,
                input_length: pkt_len as u32,
                input: base_ref,
                output_length: out_len as u32,
                output: base_ref.wrapping_add(0x1_0001), // intentionally unaligned
            };
            let cmd_fast = Process {
                input: base_fast,
                output: base_fast.wrapping_add(0x1_0001),
                ..cmd_ref
            };

            TEST_APU_CMD_FAST.store(1, Ordering::Relaxed);
            TEST_APU_PROCESS_FAST.store(1, Ordering::Relaxed);
            let r_ref = run(h_ref, (&raw const cmd_ref).cast());
            TEST_APU_CMD_FAST.store(2, Ordering::Relaxed);
            TEST_APU_PROCESS_FAST.store(2, Ordering::Relaxed);
            let r_fast = run(h_fast, (&raw const cmd_fast).cast());
            TEST_APU_CMD_FAST.store(0, Ordering::Relaxed);
            TEST_APU_PROCESS_FAST.store(0, Ordering::Relaxed);

            assert_eq!({ r_ref.error }, S_OK);
            assert_eq!({ r_fast.error }, S_OK);
            assert_eq!({ r_fast.frames }, { r_ref.frames });
            assert_eq!({ r_fast.output_length }, { r_ref.output_length });
            let out_len_ref = r_ref.output_length as usize;
            let out_len_fast = r_fast.output_length as usize;
            let b_ref = unsafe { std::slice::from_raw_parts(cmd_ref.output, out_len_ref) };
            let b_fast = unsafe { std::slice::from_raw_parts(cmd_fast.output, out_len_fast) };
            assert_eq!(b_fast, b_ref, "apu::process output mismatch for options={options}");

            assert_eq!(XApuDisconnect(h_ref), S_OK);
            assert_eq!(XApuDisconnect(h_fast), S_OK);
        }

        // Microbenchmark copy_interleaved_le + copy_deinterleaved_stereo_le and report/run_command overhead.
        let frames = 960usize;
        let bytes = frames * 2 * 4;
        let mut dst = vec![0u8; bytes + 16];
        let iters = 50_000u32;

        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            let out = &mut dst[1..1 + bytes];
            for (d, &s) in out.as_chunks_mut::<4>().0.iter_mut().zip(&src) {
                *d = s.to_le_bytes();
            }
            std::hint::black_box(&dst);
        }
        let dt_inter_off = t0.elapsed().as_nanos() as f64 / iters as f64;
        let t1 = std::time::Instant::now();
        for _ in 0..iters {
            unsafe { copy_interleaved_le(std::hint::black_box(&src), dst.as_mut_ptr().add(1), bytes) };
            std::hint::black_box(&dst);
        }
        let dt_inter_on = t1.elapsed().as_nanos() as f64 / iters as f64;

        let t2 = std::time::Instant::now();
        for _ in 0..iters {
            let out = &mut dst[1..1 + bytes];
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in src.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
            std::hint::black_box(&dst);
        }
        let dt_deinter_off = t2.elapsed().as_nanos() as f64 / iters as f64;
        let t3 = std::time::Instant::now();
        for _ in 0..iters {
            unsafe { copy_deinterleaved_stereo_le(std::hint::black_box(&src), frames, dst.as_mut_ptr().add(1)) };
            std::hint::black_box(&dst);
        }
        let dt_deinter_on = t3.elapsed().as_nanos() as f64 / iters as f64;

        // Microbenchmark report() / run_command overhead (NOTIFY + report with PROCESS result).
        let (h_cmd, _) = connect(DECODE_OPUS, 0, 0);
        let notify = id(NOTIFY, 0);
        let dummy_proc_id = id(PROCESS, 0);
        let dummy_res = ApuResult {
            id: dummy_proc_id,
            state: 0,
            state_data: 0,
            usec: 0,
            error: S_OK,
            frames: 960,
            output_length: bytes as u32,
            output: std::ptr::null_mut(),
            pitch: 1.0,
            input_length: pkt_len as u32,
            input: std::ptr::null(),
        };
        // Prime DECODED once.
        report(&dummy_proc_id, DECODE_OPUS, &dummy_res);
        TEST_APU_CMD_FAST.store(1, Ordering::Relaxed);
        let t4 = std::time::Instant::now();
        for _ in 0..iters {
            report(std::hint::black_box(&dummy_proc_id), DECODE_OPUS, std::hint::black_box(&dummy_res));
            assert_eq!(run_command(h_cmd, (&raw const notify).cast(), std::ptr::null_mut(), false), S_OK);
            let mut r = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(pop_result(h_cmd, r.as_mut_ptr()), S_OK);
        }
        let dt_cmd_off = t4.elapsed().as_nanos() as f64 / iters as f64;
        TEST_APU_CMD_FAST.store(2, Ordering::Relaxed);
        let t5 = std::time::Instant::now();
        for _ in 0..iters {
            report(std::hint::black_box(&dummy_proc_id), DECODE_OPUS, std::hint::black_box(&dummy_res));
            let _ = std::hint::black_box(run_command_direct(h_cmd, (&raw const notify).cast()));
        }
        let dt_cmd_on = t5.elapsed().as_nanos() as f64 / iters as f64;
        TEST_APU_CMD_FAST.store(0, Ordering::Relaxed);
        assert_eq!(XApuDisconnect(h_cmd), S_OK);

        eprintln!("CPUH_BENCH apu::process(interleaved960st): {dt_inter_off:.1} -> {dt_inter_on:.1} ns/call");
        eprintln!("CPUH_BENCH apu::process(deinterleaved960st): {dt_deinter_off:.1} -> {dt_deinter_on:.1} ns/call");
        eprintln!("CPUH_BENCH apu::run_command(worker+report): {dt_cmd_off:.1} -> {dt_cmd_on:.1} ns/call");
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ConnectInput, 24, {
            process: 0, streams: 4, commands_per_stream: 8, memory: 12, frames_per_output: 16, options: 20,
        });
        assert_layout!(ConnectOutput, 16, { memory: 0, result_event: 8 });
        assert_layout!(CommandId, 24, { kind: 0, stream: 4, sequence: 8, options: 12, context: 16 });
        assert_layout!(Activate, 56, {
            id: 0, channels: 24, init_length: 28, init: 32, start_pitch: 40, processing_length: 44,
            processing: 48,
        });
        assert_layout!(Process, 64, {
            id: 0, pitch_ramp: 24, target_pitch: 28, first_frame: 32, frame_count: 36,
            input_length: 40, input: 44, output_length: 52, output: 56,
        });
        assert_layout!(ApuResult, 80, {
            id: 0, state: 24, state_data: 28, usec: 36, error: 44, frames: 48, output_length: 52,
            output: 56, pitch: 64, input_length: 68, input: 72,
        });
    }
}
