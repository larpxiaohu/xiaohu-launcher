//! Per-present trace written to CSV when `XIAOHU_PRESENT_TRACE=<file path>`
//! (alias `VICTORY_PRESENT_TRACE`) is set.
//!
//! Default OFF: when unset or empty, every entry point is a single relaxed
//! atomic load with zero heap allocation, zero background threads, and zero
//! DXGI/QPC calls.
//!
//! When ON, every swap-chain `Present` we make — plain (`host.rs`), NGX FG
//! real and generated (`dlssfg.rs`), and Streamline (`host.rs` / `slfg.rs`) —
//! records:
//! - QPC timestamps of the `Present` call (`present_qpc`, `present_end_qpc`,
//!   and `qpc_hz`),
//! - frame kind (`real` / `generated`), present path, and title frame number,
//! - DXGI `GetLastPresentCount` and `GetFrameStatistics` (`PresentCount`,
//!   `PresentRefreshCount`, `SyncRefreshCount`, `SyncQPCTime`),
//! - `tick_qpc`, when the game tick that made the picture's frame began, right
//!   behind Reflex's sleep and before the pads are read (0: not known, as with
//!   Reflex off). `gpu_done_qpc - tick_qpc` is the age of the input in a
//!   picture the card has finished, counted alike whatever Reflex is told,
//! - `lists` with `XIAOHU_FG_EVEN_SHOW`: for a picture sent behind one of the title's
//!   lists (path `ngx_fg_midframe`) that list's number, for one sent at its time the lists
//!   the title had sent of the frame by then, for a frame's first generated picture the
//!   lists the title sent since the last one's and how many in each of its submissions
//!   (`204=25+31+...`), else 0,
//! - `begun`, the render thread's number of the frame the picture belongs to
//!   (0: not known, as without frame generation), and what
//!   [`crate::brain_marks`] was told of it: `brain` (1: on) and `rest_mask`
//!   (who rested, a bit each as in `crate::turns::Rest`), and
//! - GPU completion QPC (`gpu_done_qpc`) from a lightweight D3D12 fence
//!   signalled behind `Present` on the presenting queue, timestamped on the
//!   background thread so pacing remains measurable even when Windows +
//!   `DXGI_PRESENT_ALLOW_TEARING` zeroes `DXGI_FRAME_STATISTICS`.
//!
//! Producers push fixed-size records into a bounded lock-free ring buffer and
//! NEVER block on disk I/O or fence waits. A single background thread drains
//! the ring, timestamps completed GPU fences, buffers CSV lines, flushes
//! periodically, and flushes cleanly at exit.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_FENCE_FLAG_NONE, ID3D12CommandQueue, ID3D12Device, ID3D12Fence,
};
use windows::Win32::Graphics::Dxgi::{DXGI_FRAME_STATISTICS, IDXGISwapChain3};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{HRESULT, Interface};

/// CSV header written as line 1 of every trace file.
pub const CSV_HEADER: &str = "seq,qpc_hz,present_qpc,present_end_qpc,gpu_done_qpc,kind,path,title_frame,present_hr,last_present_count,stat_ok,stat_hr,stat_present_count,present_refresh_count,sync_refresh_count,sync_qpc,tick_qpc,lists,begun,brain,rest_mask\n";

/// Submissions of a frame told apart in `lists`; the title makes eight.
pub const CALLS: usize = 12;

/// Bounded lock-free ring capacity (power of two).
/// 8192 rows ~= 97 seconds at 84 Hz, ~800 KiB fixed memory when enabled.
const RING_CAPACITY: usize = 8192;

/// Maximum rows held in the background thread awaiting GPU fence completion.
/// Caps memory even if the GPU hangs or is removed.
const MAX_PENDING_GPU: usize = 64;

/// Periodic OS buffer flush cadence so rows reach disk even before clean exit.
const PERIODIC_FLUSH: Duration = Duration::from_millis(250);

/// Maximum wait for in-flight GPU fences during orderly shutdown flush.
const SHUTDOWN_FENCE_DRAIN: Duration = Duration::from_millis(500);

/// `0` = uninitialized, `1` = off, `2` = on.
static STATE: AtomicU8 = AtomicU8::new(0);
static INIT_LOCK: Mutex<()> = Mutex::new(());
static SESSION: OnceLock<Arc<Session>> = OnceLock::new();
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static FLUSHED: AtomicBool = AtomicBool::new(false);

/// Frame classification for a swap-chain `Present`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PresentKind {
    Real = 0,
    Generated = 1,
}

impl PresentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Real => "real",
            Self::Generated => "generated",
        }
    }
}

/// Which submission path invoked `IDXGISwapChain::Present`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PresentPath {
    Plain = 0,
    NgxFg = 1,
    NgxFgMidframe = 2,
    NgxFgCatchup = 3,
    Streamline = 4,
}

impl PresentPath {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::NgxFg => "ngx_fg",
            Self::NgxFgMidframe => "ngx_fg_midframe",
            Self::NgxFgCatchup => "ngx_fg_catchup",
            Self::Streamline => "streamline",
        }
    }
}

/// Lightweight per-present metadata passed from each `Present` call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PresentMeta {
    pub kind: PresentKind,
    pub path: PresentPath,
    pub title_frame: u64,
    /// The picture's game tick (`Presentation::tick_qpc` in `crate::reflex`); 0: not known.
    pub tick_qpc: i64,
    /// The title's lists: see `lists` in the module's description.
    pub lists: u32,
    pub calls: [u16; CALLS],
}

impl PresentMeta {
    /// With the picture's tick, unless one is known.
    #[inline]
    pub const fn or_tick(mut self, tick_qpc: i64) -> Self {
        if self.tick_qpc == 0 {
            self.tick_qpc = tick_qpc;
        }
        self
    }

    #[inline]
    pub const fn plain(title_frame: u64) -> Self {
        Self { kind: PresentKind::Real, path: PresentPath::Plain, title_frame, tick_qpc: 0, lists: 0, calls: [0; CALLS] }
    }

    #[inline]
    pub const fn streamline(title_frame: u64) -> Self {
        Self { kind: PresentKind::Real, path: PresentPath::Streamline, title_frame, tick_qpc: 0, lists: 0, calls: [0; CALLS] }
    }

    #[inline]
    pub const fn ngx_fg(interpolated: bool, title_frame: u64) -> Self {
        Self {
            kind: if interpolated { PresentKind::Generated } else { PresentKind::Real },
            path: PresentPath::NgxFg,
            title_frame,
            tick_qpc: 0,
            lists: 0,
            calls: [0; CALLS],
        }
    }

    #[inline]
    pub const fn ngx_fg_midframe(interpolated: bool, title_frame: u64) -> Self {
        Self { path: PresentPath::NgxFgMidframe, ..Self::ngx_fg(interpolated, title_frame) }
    }

    /// Sent behind the title's list `list` of the frame.
    #[inline]
    pub const fn behind_list(mut self, list: u32) -> Self {
        self.lists = list;
        self
    }

    /// The title sent `lists` lists in the frame that ends here (0: not counted).
    #[inline]
    pub fn behind_frame(mut self, lists: u32, calls: impl FnOnce() -> [u16; CALLS]) -> Self {
        if lists != 0 && enabled() {
            self.lists = lists;
            self.calls = calls();
        }
        self
    }

    #[inline]
    pub const fn ngx_fg_catchup(title_frame: u64) -> Self {
        Self { kind: PresentKind::Real, path: PresentPath::NgxFgCatchup, title_frame, tick_qpc: 0, lists: 0, calls: [0; CALLS] }
    }
}

/// One fixed-size record transferred from the presenting thread to the writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceRow {
    pub seq: u64,
    pub present_qpc: i64,
    pub present_end_qpc: i64,
    pub gpu_done_qpc: i64,
    pub fence_seq: u64,
    pub title_frame: u64,
    pub sync_qpc: i64,
    pub present_hr: i32,
    pub last_present_count: u32,
    pub stat_hr: i32,
    pub stat_present_count: u32,
    pub present_refresh_count: u32,
    pub sync_refresh_count: u32,
    pub kind: PresentKind,
    pub path: PresentPath,
    pub stat_ok: bool,
    pub tick_qpc: i64,
    pub lists: u32,
    pub calls: [u16; CALLS],
    pub begun: u64,
    pub mark: crate::brain_marks::Mark,
}

/// Formats one CSV data row (with trailing newline) into `out`.
pub fn write_csv_row<W: Write>(out: &mut W, qpc_hz: i64, row: &TraceRow) -> std::io::Result<()> {
    write!(
        out,
        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
        row.seq,
        qpc_hz,
        row.present_qpc,
        row.present_end_qpc,
        row.gpu_done_qpc,
        row.kind.as_str(),
        row.path.as_str(),
        row.title_frame,
        row.present_hr,
        row.last_present_count,
        u8::from(row.stat_ok),
        row.stat_hr,
        row.stat_present_count,
        row.present_refresh_count,
        row.sync_refresh_count,
        row.sync_qpc,
        row.tick_qpc,
        row.lists,
    )?;
    let calls = row.calls.iter().rposition(|&n| n != 0).map_or(0, |last| last + 1);
    for (i, n) in row.calls[..calls].iter().enumerate() {
        write!(out, "{}{n}", if i == 0 { '=' } else { '+' })?;
    }
    writeln!(out, ",{},{},{}", row.begun, u8::from(row.mark.on), row.mark.rest)
}

/// Owned Win32 event handle that is closed on drop.
struct WinEvent(HANDLE);

// SAFETY: Win32 event handles can be waited on and signalled from any thread.
unsafe impl Send for WinEvent {}
// SAFETY: Win32 event handles can be waited on and signalled from any thread.
unsafe impl Sync for WinEvent {}

impl WinEvent {
    fn new_auto_reset() -> windows::core::Result<Self> {
        // SAFETY: unnamed auto-reset event, initially non-signalled.
        unsafe { CreateEventW(None, false, false, None) }.map(Self)
    }

    #[inline]
    fn set(&self) {
        // SAFETY: valid owned event handle.
        let _ = unsafe { SetEvent(self.0) };
    }

    #[inline]
    fn reset(&self) {
        // SAFETY: valid owned event handle.
        let _ = unsafe { ResetEvent(self.0) };
    }

    #[inline]
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: owned handle, dropped only after all users stop.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Bounded lock-free MPSC ring buffer (Vyukov sequence-slot algorithm).
///
/// `try_push` is multi-producer safe and never blocks; when full it returns
/// `false` without allocating. `try_pop` is single-consumer.
struct RingSlot<T> {
    seq: AtomicUsize,
    val: UnsafeCell<MaybeUninit<T>>,
}

pub struct BoundedRing<T> {
    slots: Box<[RingSlot<T>]>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
}

// SAFETY: ownership of `T` transfers through acquire/release on `slot.seq`.
unsafe impl<T: Send> Send for BoundedRing<T> {}
// SAFETY: multiple producers synchronize via `head` CAS + `slot.seq`; single consumer via `tail` + `slot.seq`.
unsafe impl<T: Send> Sync for BoundedRing<T> {}

impl<T> BoundedRing<T> {
    pub fn with_power_of_two_capacity(cap: usize) -> Self {
        assert!(cap >= 2 && cap.is_power_of_two(), "ring capacity must be power of two >= 2");
        let slots = (0..cap)
            .map(|i| RingSlot {
                seq: AtomicUsize::new(i),
                val: UnsafeCell::new(MaybeUninit::uninit()),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            slots,
            mask: cap - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Lock-free, non-blocking push. Returns `false` if the ring is full.
    pub fn try_push(&self, value: T) -> bool {
        let mut pos = self.head.load(Ordering::Relaxed);
        loop {
            let slot = &self.slots[pos & self.mask];
            let seq = slot.seq.load(Ordering::Acquire);
            let diff = (seq as isize).wrapping_sub(pos as isize);
            if diff == 0 {
                match self.head.compare_exchange_weak(
                    pos,
                    pos.wrapping_add(1),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        // SAFETY: we exclusively claimed `slot` for `pos`.
                        unsafe {
                            (*slot.val.get()).write(value);
                        }
                        slot.seq.store(pos.wrapping_add(1), Ordering::Release);
                        return true;
                    }
                    Err(actual) => pos = actual,
                }
            } else if diff < 0 {
                return false;
            } else {
                pos = self.head.load(Ordering::Relaxed);
            }
        }
    }

    /// Single-consumer non-blocking pop.
    pub fn try_pop(&self) -> Option<T> {
        let pos = self.tail.load(Ordering::Relaxed);
        let slot = &self.slots[pos & self.mask];
        let seq = slot.seq.load(Ordering::Acquire);
        let diff = (seq as isize).wrapping_sub(pos.wrapping_add(1) as isize);
        if diff == 0 {
            self.tail.store(pos.wrapping_add(1), Ordering::Relaxed);
            // SAFETY: producer released initialization with `seq == pos + 1`.
            let value = unsafe { (*slot.val.get()).assume_init_read() };
            slot.seq.store(pos.wrapping_add(self.slots.len()), Ordering::Release);
            Some(value)
        } else {
            None
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        let pos = self.tail.load(Ordering::Relaxed);
        let slot = &self.slots[pos & self.mask];
        let seq = slot.seq.load(Ordering::Acquire);
        (seq as isize).wrapping_sub(pos.wrapping_add(1) as isize) != 0
    }
}

impl<T> Drop for BoundedRing<T> {
    fn drop(&mut self) {
        while self.try_pop().is_some() {}
    }
}

/// Fence owned by the producer side (created lazily on the host device).
struct ProducerFence {
    device_ptr: usize,
    fence: ID3D12Fence,
    next_seq: u64,
}

// SAFETY: `ID3D12Fence` is free-threaded COM.
unsafe impl Send for ProducerFence {}

/// Cloneable free-threaded fence handle shared with the background writer.
struct SharedFence(ID3D12Fence);

// SAFETY: `ID3D12Fence` is free-threaded COM.
unsafe impl Send for SharedFence {}
// SAFETY: `ID3D12Fence` is free-threaded COM.
unsafe impl Sync for SharedFence {}

/// Snapshot of counters emitted in the shutdown summary INFO log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TraceSummary {
    pub written: u64,
    pub dropped: u64,
    pub real: u64,
    pub generated: u64,
    pub streamline: u64,
    pub stat_ok: u64,
    pub stat_err: u64,
    pub gpu_timed: u64,
    pub write_errors: u64,
}

struct Session {
    path: PathBuf,
    qpc_hz: i64,
    ring: BoundedRing<TraceRow>,
    wake_event: WinEvent,
    fence_event: WinEvent,
    sleeping: AtomicBool,
    shutdown: AtomicBool,
    next_seq: AtomicU64,
    dropped: AtomicU64,
    written: AtomicU64,
    real: AtomicU64,
    generated: AtomicU64,
    streamline: AtomicU64,
    stat_ok: AtomicU64,
    stat_err: AtomicU64,
    gpu_timed: AtomicU64,
    write_errors: AtomicU64,
    producer_fence: Mutex<Option<ProducerFence>>,
    consumer_fence: OnceLock<SharedFence>,
}

impl Session {
    fn new(path: PathBuf, qpc_hz: i64, capacity: usize) -> windows::core::Result<Self> {
        Ok(Self {
            path,
            qpc_hz,
            ring: BoundedRing::with_power_of_two_capacity(capacity),
            wake_event: WinEvent::new_auto_reset()?,
            fence_event: WinEvent::new_auto_reset()?,
            sleeping: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            next_seq: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            written: AtomicU64::new(0),
            real: AtomicU64::new(0),
            generated: AtomicU64::new(0),
            streamline: AtomicU64::new(0),
            stat_ok: AtomicU64::new(0),
            stat_err: AtomicU64::new(0),
            gpu_timed: AtomicU64::new(0),
            write_errors: AtomicU64::new(0),
            producer_fence: Mutex::new(None),
            consumer_fence: OnceLock::new(),
        })
    }

    fn push_row(&self, mut row: TraceRow) -> bool {
        row.seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        if !self.ring.try_push(row) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if self.sleeping.load(Ordering::SeqCst) {
            self.wake_event.set();
        }
        true
    }

    fn signal_queue(&self, device: &ID3D12Device, queue: &ID3D12CommandQueue) -> u64 {
        let device_ptr = device.as_raw() as usize;
        let Ok(mut guard) = self.producer_fence.try_lock() else {
            return 0;
        };
        let state = match guard.as_mut() {
            Some(existing) => {
                if existing.device_ptr != device_ptr {
                    return 0;
                }
                existing
            }
            None => {
                // SAFETY: live D3D12 device; creates a plain unsignalled fence.
                let Ok(fence) = (unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }) else {
                    return 0;
                };
                let _ = self.consumer_fence.set(SharedFence(fence.clone()));
                guard.insert(ProducerFence { device_ptr, fence, next_seq: 0 })
            }
        };
        let seq = state.next_seq.saturating_add(1);
        // SAFETY: live queue on the same device and our owned fence.
        if unsafe { queue.Signal(&state.fence, seq) }.is_ok() {
            state.next_seq = seq;
            seq
        } else {
            0
        }
    }

    fn summary(&self) -> TraceSummary {
        TraceSummary {
            written: self.written.load(Ordering::Acquire),
            dropped: self.dropped.load(Ordering::Acquire),
            real: self.real.load(Ordering::Acquire),
            generated: self.generated.load(Ordering::Acquire),
            streamline: self.streamline.load(Ordering::Acquire),
            stat_ok: self.stat_ok.load(Ordering::Acquire),
            stat_err: self.stat_err.load(Ordering::Acquire),
            gpu_timed: self.gpu_timed.load(Ordering::Acquire),
            write_errors: self.write_errors.load(Ordering::Acquire),
        }
    }
}

/// Queries the current high-resolution QPC counter value.
#[inline]
pub fn qpc_now() -> i64 {
    let mut count = 0i64;
    // SAFETY: valid out pointer.
    unsafe {
        windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut count);
    }
    count
}

/// Queries the QPC frequency in ticks per second (cached).
pub fn qpc_frequency() -> i64 {
    static HZ: OnceLock<i64> = OnceLock::new();
    *HZ.get_or_init(|| {
        let mut hz = 0i64;
        // SAFETY: valid out pointer.
        unsafe {
            windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut hz);
        }
        hz.max(1)
    })
}

fn env_trace_path() -> Option<PathBuf> {
    for key in ["XIAOHU_PRESENT_TRACE", "VICTORY_PRESENT_TRACE"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

fn open_trace_file(path: &Path) -> std::io::Result<BufWriter<File>> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)?;
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    writer.write_all(CSV_HEADER.as_bytes())?;
    writer.flush()?;
    Ok(writer)
}

fn emit_row(session: &Session, writer: &mut BufWriter<File>, row: &TraceRow, dirty: &mut bool) {
    match write_csv_row(writer, session.qpc_hz, row) {
        Ok(()) => {
            *dirty = true;
            session.written.fetch_add(1, Ordering::Relaxed);
            match row.kind {
                PresentKind::Real => {
                    session.real.fetch_add(1, Ordering::Relaxed);
                }
                PresentKind::Generated => {
                    session.generated.fetch_add(1, Ordering::Relaxed);
                }
            }
            if row.path == PresentPath::Streamline {
                session.streamline.fetch_add(1, Ordering::Relaxed);
            }
            if row.stat_ok {
                session.stat_ok.fetch_add(1, Ordering::Relaxed);
            } else {
                session.stat_err.fetch_add(1, Ordering::Relaxed);
            }
            if row.gpu_done_qpc > 0 {
                session.gpu_timed.fetch_add(1, Ordering::Relaxed);
            }
        }
        Err(_) => {
            session.write_errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn writer_loop(session: Arc<Session>, mut writer: BufWriter<File>) {
    let mut pending: VecDeque<TraceRow> = VecDeque::with_capacity(MAX_PENDING_GPU);
    let mut armed_seq: u64 = 0;
    let mut dirty = false;
    let mut last_flush = Instant::now();
    let mut shutdown_deadline: Option<Instant> = None;

    loop {
        // 1. Drain newly pushed rows from the lock-free ring.
        while let Some(row) = session.ring.try_pop() {
            if pending.len() >= MAX_PENDING_GPU
                && let Some(oldest) = pending.pop_front()
            {
                emit_row(&session, &mut writer, &oldest, &mut dirty);
            }
            pending.push_back(row);
        }

        // 2. Complete any front rows whose GPU fence has been reached (or that have no fence).
        let fence = session.consumer_fence.get().map(|f| &f.0);
        if !pending.is_empty() {
            let completed = fence.map(|f| {
                // SAFETY: live free-threaded D3D12 fence.
                unsafe { f.GetCompletedValue() }
            });
            let device_removed = completed == Some(u64::MAX);
            let mut stamped_qpc = 0i64;
            while let Some(front) = pending.front() {
                if front.fence_seq == 0 || device_removed {
                    let row = pending.pop_front().expect("checked non-empty");
                    if armed_seq == row.fence_seq {
                        armed_seq = 0;
                    }
                    emit_row(&session, &mut writer, &row, &mut dirty);
                } else if let Some(done) = completed
                    && front.fence_seq <= done
                {
                    if stamped_qpc == 0 {
                        stamped_qpc = qpc_now();
                    }
                    let mut row = pending.pop_front().expect("checked non-empty");
                    row.gpu_done_qpc = stamped_qpc;
                    if armed_seq == row.fence_seq {
                        armed_seq = 0;
                    }
                    emit_row(&session, &mut writer, &row, &mut dirty);
                } else {
                    break;
                }
            }
        }

        // 3. Flush buffered CSV periodically or when idle so rows are durable on disk.
        if dirty && (pending.is_empty() || last_flush.elapsed() >= PERIODIC_FLUSH) {
            if writer.flush().is_err() {
                session.write_errors.fetch_add(1, Ordering::Relaxed);
            }
            dirty = false;
            last_flush = Instant::now();
        }

        // 4. Handle shutdown: finish draining ring and bounded-wait for in-flight GPU fences.
        if session.shutdown.load(Ordering::Acquire) {
            if pending.is_empty() && session.ring.is_empty() {
                break;
            }
            let deadline = *shutdown_deadline.get_or_insert_with(|| Instant::now() + SHUTDOWN_FENCE_DRAIN);
            if Instant::now() >= deadline {
                // Drain anything left in ring + pending without blocking exit further.
                while let Some(row) = session.ring.try_pop() {
                    pending.push_back(row);
                }
                while let Some(row) = pending.pop_front() {
                    emit_row(&session, &mut writer, &row, &mut dirty);
                }
                break;
            }
        }

        // 5. Sleep until either the next GPU fence completes or a producer wakes us.
        if let Some(front) = pending.front()
            && front.fence_seq != 0
            && let Some(f) = fence
        {
            if armed_seq != front.fence_seq {
                session.fence_event.reset();
                // SAFETY: live fence and valid owned auto-reset event handle.
                if unsafe { f.SetEventOnCompletion(front.fence_seq, session.fence_event.raw()) }.is_ok() {
                    armed_seq = front.fence_seq;
                }
            }
            let handles = [session.fence_event.raw(), session.wake_event.raw()];
            let wait_ms = if session.shutdown.load(Ordering::Acquire) { 10 } else { 50 };
            // SAFETY: two valid owned event handles alive for the whole loop.
            let _ = unsafe { WaitForMultipleObjects(&handles, false, wait_ms) };
        } else {
            session.sleeping.store(true, Ordering::SeqCst);
            if !session.ring.is_empty() || session.shutdown.load(Ordering::Acquire) {
                session.sleeping.store(false, Ordering::Relaxed);
                continue;
            }
            // SAFETY: valid owned event handle.
            let _ = unsafe { WaitForSingleObject(session.wake_event.raw(), 250) };
            session.sleeping.store(false, Ordering::Relaxed);
        }
    }

    if dirty && writer.flush().is_err() {
        session.write_errors.fetch_add(1, Ordering::Relaxed);
    }
}

/// Initializes the per-present trace if `XIAOHU_PRESENT_TRACE` (or
/// `VICTORY_PRESENT_TRACE`) is set to a non-empty file path.
///
/// Safe to call multiple times; does nothing when unset.
pub fn init() {
    if STATE.load(Ordering::Acquire) != 0 {
        return;
    }
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if STATE.load(Ordering::Acquire) != 0 {
        return;
    }
    let Some(path) = env_trace_path() else {
        STATE.store(1, Ordering::Release);
        return;
    };
    let qpc_hz = qpc_frequency();
    let writer = match open_trace_file(&path) {
        Ok(w) => w,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "present trace: could not open trace file (XIAOHU_PRESENT_TRACE disabled)"
            );
            STATE.store(1, Ordering::Release);
            return;
        }
    };
    let session = match Session::new(path.clone(), qpc_hz, RING_CAPACITY) {
        Ok(s) => Arc::new(s),
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "present trace: could not create wait events (XIAOHU_PRESENT_TRACE disabled)"
            );
            STATE.store(1, Ordering::Release);
            return;
        }
    };
    let thread_session = Arc::clone(&session);
    match std::thread::Builder::new()
        .name("xiaohu-present-trace".into())
        .spawn(move || writer_loop(thread_session, writer))
    {
        Ok(handle) => {
            let _ = SESSION.set(session);
            *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
            STATE.store(2, Ordering::Release);
            tracing::info!(
                path = %path.display(),
                qpc_hz,
                ring_capacity = RING_CAPACITY,
                "present trace: on (XIAOHU_PRESENT_TRACE)"
            );
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "present trace: could not spawn writer thread (XIAOHU_PRESENT_TRACE disabled)"
            );
            STATE.store(1, Ordering::Release);
        }
    }
}

/// Fast-path check: one relaxed atomic load after initialization.
#[inline]
pub(crate) fn enabled() -> bool {
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            init();
            STATE.load(Ordering::Acquire) == 2
        }
    }
}

/// Returns the current QPC timestamp when tracing is on, or `0` when off.
#[inline]
pub(crate) fn now_qpc_if_enabled() -> i64 {
    if enabled() { qpc_now() } else { 0 }
}

/// Signals the trace fence on `queue` immediately after `Present()`, returning
/// the monotonic fence value (or `0` if tracing is off or signalling failed).
#[inline]
pub(crate) fn signal_queue(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> u64 {
    if !enabled() {
        return 0;
    }
    SESSION
        .get()
        .map_or(0, |session| session.signal_queue(device, queue))
}

/// Captures DXGI display statistics and queues one trace row without blocking.
#[inline]
pub(crate) fn record(
    swap_chain: &IDXGISwapChain3,
    meta: PresentMeta,
    present_qpc: i64,
    present_hr: HRESULT,
    fence_seq: u64,
) {
    if !enabled() {
        return;
    }
    record_slow(swap_chain, meta, present_qpc, present_hr, fence_seq);
}

#[cold]
fn record_slow(
    swap_chain: &IDXGISwapChain3,
    meta: PresentMeta,
    present_qpc: i64,
    present_hr: HRESULT,
    fence_seq: u64,
) {
    let Some(session) = SESSION.get() else {
        return;
    };
    let present_end_qpc = qpc_now();
    // SAFETY: live swap chain serialized by the caller's present lock.
    let last_present_count = unsafe { swap_chain.GetLastPresentCount() }.unwrap_or(0);
    let mut stats = DXGI_FRAME_STATISTICS::default();
    // SAFETY: live swap chain; DXGI populates `stats` on success.
    let (stat_ok, stat_hr, stat_present_count, present_refresh_count, sync_refresh_count, sync_qpc) =
        match unsafe { swap_chain.GetFrameStatistics(&mut stats) } {
            Ok(()) => (
                true,
                0,
                stats.PresentCount,
                stats.PresentRefreshCount,
                stats.SyncRefreshCount,
                stats.SyncQPCTime,
            ),
            Err(e) => (false, e.code().0, 0, 0, 0, 0),
        };
    let begun = crate::brain_marks::begun_of(meta.title_frame);
    let row = TraceRow {
        seq: 0,
        present_qpc,
        present_end_qpc,
        gpu_done_qpc: 0,
        fence_seq,
        title_frame: meta.title_frame,
        sync_qpc,
        present_hr: present_hr.0,
        last_present_count,
        stat_hr,
        stat_present_count,
        present_refresh_count,
        sync_refresh_count,
        kind: meta.kind,
        path: meta.path,
        stat_ok,
        tick_qpc: meta.tick_qpc,
        lists: meta.lists,
        calls: meta.calls,
        begun,
        mark: crate::brain_marks::of(begun),
    };
    let _ = session.push_row(row);
}

/// Drains and flushes the trace file at exit and emits one summary INFO line.
/// Safe to call even when tracing is off (instant no-op) or multiple times.
pub fn flush() {
    if STATE.load(Ordering::Acquire) != 2 {
        return;
    }
    if FLUSHED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(session) = SESSION.get() else {
        return;
    };
    session.shutdown.store(true, Ordering::SeqCst);
    session.wake_event.set();
    session.fence_event.set();
    if let Some(handle) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = handle.join();
    }
    let s = session.summary();
    tracing::info!(
        path = %session.path.display(),
        written = s.written,
        dropped = s.dropped,
        real = s.real,
        generated = s.generated,
        streamline = s.streamline,
        stat_ok = s.stat_ok,
        stat_err = s.stat_err,
        gpu_timed = s.gpu_timed,
        write_errors = s.write_errors,
        "present trace: flushed"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row(kind: PresentKind, path: PresentPath, title_frame: u64, pc: u32, sync_qpc: i64) -> TraceRow {
        TraceRow {
            seq: 0,
            present_qpc: sync_qpc - 100_000,
            present_end_qpc: sync_qpc - 99_000,
            gpu_done_qpc: sync_qpc - 5_000,
            fence_seq: 0,
            title_frame,
            sync_qpc,
            present_hr: 0,
            last_present_count: pc,
            stat_hr: 0,
            stat_present_count: pc,
            present_refresh_count: pc,
            sync_refresh_count: pc,
            kind,
            path,
            stat_ok: true,
            tick_qpc: sync_qpc - 500_000,
            lists: 0,
            calls: [0; CALLS],
            begun: 0,
            mark: crate::brain_marks::Mark::default(),
        }
    }

    #[test]
    fn bounded_ring_preserves_order_and_drops_when_full() {
        let ring = BoundedRing::with_power_of_two_capacity(4);
        assert!(ring.is_empty());
        for i in 0..4u64 {
            assert!(ring.try_push(i));
        }
        assert!(!ring.try_push(99), "full ring must reject without blocking");
        assert_eq!(ring.try_pop(), Some(0));
        assert_eq!(ring.try_pop(), Some(1));
        assert!(ring.try_push(4));
        assert!(ring.try_push(5));
        assert!(!ring.try_push(100));
        assert_eq!(ring.try_pop(), Some(2));
        assert_eq!(ring.try_pop(), Some(3));
        assert_eq!(ring.try_pop(), Some(4));
        assert_eq!(ring.try_pop(), Some(5));
        assert_eq!(ring.try_pop(), None);
        assert!(ring.is_empty());
    }

    #[test]
    fn bounded_ring_concurrent_producers_never_lose_below_capacity() {
        let ring = Arc::new(BoundedRing::<u64>::with_power_of_two_capacity(1024));
        let mut threads = Vec::new();
        for t in 0..4u64 {
            let r = Arc::clone(&ring);
            threads.push(std::thread::spawn(move || {
                for i in 0..200u64 {
                    assert!(r.try_push(t * 1000 + i));
                }
            }));
        }
        for h in threads {
            h.join().unwrap();
        }
        let mut got = Vec::new();
        while let Some(v) = ring.try_pop() {
            got.push(v);
        }
        assert_eq!(got.len(), 800);
        got.sort_unstable();
        got.dedup();
        assert_eq!(got.len(), 800);
    }

    #[test]
    fn csv_header_and_row_column_counts_match() {
        let header_cols = CSV_HEADER.trim_end().split(',').count();
        let mut buf = Vec::new();
        let mut row = sample_row(PresentKind::Generated, PresentPath::NgxFg, 42, 7, 1_234_567);
        row.seq = 1;
        write_csv_row(&mut buf, 10_000_000, &row).unwrap();
        let line = String::from_utf8(buf).unwrap();
        let cols: Vec<&str> = line.trim_end().split(',').collect();
        assert_eq!(cols.len(), header_cols);
        assert_eq!(cols[0], "1");
        assert_eq!(cols[1], "10000000");
        assert_eq!(cols[5], "generated");
        assert_eq!(cols[6], "ngx_fg");
        assert_eq!(cols[7], "42");
        assert_eq!(cols[9], "7");
        assert_eq!(cols[10], "1");
        assert_eq!(cols[12], "7");
        assert_eq!(cols[15], "1234567");
        assert_eq!(cols[16], "734567", "new columns stand behind the old");
        assert_eq!(cols[17], "0");
        assert_eq!(cols[18..], ["0", "0", "0"]);
        row.lists = 57;
        row.begun = 41;
        row.mark = crate::brain_marks::Mark { on: true, rest: 6 };
        row.calls[..3].copy_from_slice(&[25, 0, 32]);
        let mut buf = Vec::new();
        write_csv_row(&mut buf, 10_000_000, &row).unwrap();
        assert!(String::from_utf8(buf).unwrap().ends_with(",57=25+0+32,41,1,6\n"));
    }

    #[test]
    fn a_pictures_own_tick_is_kept() {
        let meta = PresentMeta::ngx_fg(true, 9);
        assert_eq!(meta.or_tick(0).tick_qpc, 0);
        assert_eq!(meta.or_tick(5).tick_qpc, 5);
        assert_eq!(meta.or_tick(5).or_tick(7).tick_qpc, 5);
    }

    #[test]
    fn background_session_writes_and_flushes_all_rows_in_order() {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-pacetrace-test-{}-{}",
            std::process::id(),
            qpc_now()
        ));
        let path = dir.join("trace.csv");
        let writer = open_trace_file(&path).unwrap();
        let session = Arc::new(Session::new(path.clone(), 10_000_000, 64).unwrap());
        let bg = Arc::clone(&session);
        let handle = std::thread::spawn(move || writer_loop(bg, writer));

        for i in 1..=20u64 {
            let kind = if i % 2 == 1 {
                PresentKind::Generated
            } else {
                PresentKind::Real
            };
            let path_kind = if i == 20 {
                PresentPath::Streamline
            } else {
                PresentPath::NgxFg
            };
            let row = sample_row(kind, path_kind, (i + 1) / 2, i as u32, (i as i64) * 120_000);
            assert!(session.push_row(row));
        }

        session.shutdown.store(true, Ordering::SeqCst);
        session.wake_event.set();
        handle.join().unwrap();

        let summary = session.summary();
        assert_eq!(summary.written, 20);
        assert_eq!(summary.dropped, 0);
        assert_eq!(summary.real, 10);
        assert_eq!(summary.generated, 10);
        assert_eq!(summary.streamline, 1);
        assert_eq!(summary.stat_ok, 20);
        assert_eq!(summary.stat_err, 0);
        assert_eq!(summary.write_errors, 0);

        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 21, "1 header + 20 data rows");
        assert_eq!(lines[0], CSV_HEADER.trim_end());
        assert!(lines[1].starts_with("1,10000000,"));
        assert!(lines[1].contains(",generated,ngx_fg,1,"));
        assert!(lines[20].starts_with("20,10000000,"));
        assert!(lines[20].contains(",real,streamline,10,"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
