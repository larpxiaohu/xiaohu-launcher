//! Lock-free fixed table of pipelines and root signatures currently being
//! created by the host GPU driver, keyed by thread.
//!
//! Written right before calling D3D12 (`CreateGraphicsPipelineState`,
//! `CreateComputePipelineState`, `CreatePipelineState`, `CreateRootSignature`)
//! and cleared right after, using plain atomics with no locks, no heap
//! allocations, and no formatting on the hot path.
//!
//! Lives in `xiaohu-core` so both `xiaohu-gpu` (writer) and `xiaohu-loader`
//! (crash-handler reader) can share it without introducing a dependency cycle.

use std::fmt::Write as _;
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

/// Who wants to know of a crash while the driver compiles (`xiaohu-gpu`'s
/// journal of what it compiles).
static ON_CRASH: std::sync::OnceLock<fn(u32, &str)> = std::sync::OnceLock::new();

/// `tell` is called on a crash, with the thread it is on and the file name of the
/// module it is in. The first one stays.
pub fn on_crash(tell: fn(u32, &str)) {
    let _ = ON_CRASH.set(tell);
}

/// For the crash handler: something crashed that may end the run.
pub fn crashed(thread: u32, module: &str) {
    if let Some(tell) = ON_CRASH.get() {
        tell(thread, module);
    }
}

/// Fixed capacity of concurrent driver-call slots.
///
/// Covers up to 32 background workers, 4 urgent workers, preload threads, and
/// recording/title threads with headroom.
pub const MAX_SLOTS: usize = 64;

/// Maximum shader stages recorded per in-flight pipeline slot.
pub const MAX_SHADERS: usize = 4;

/// Threshold (2 seconds, in microseconds) after which an in-flight or completed
/// driver creation is logged so even a fail-fast (`0xC0000409`) crash leaves
/// the shader names in the run log.
pub const SLOW_THRESHOLD_US: u64 = 2_000_000;

const STATE_EMPTY: u8 = 0;
const STATE_WRITING: u8 = 1;
const STATE_ACTIVE: u8 = 2;

const FLAG_REPLACED: u8 = 1 << 4;
/// Beside a [`Kind`] in a slot of [`Recent`]: loaded from its blob.
const FLAG_FROM_BLOB: u8 = 1 << 4;
const STAGE_MASK: u8 = 0x0f;

/// Shader stage recorded in an in-flight slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Stage {
    None = 0,
    Vertex = 1,
    Pixel = 2,
    Compute = 3,
    Mesh = 4,
    Geometry = 5,
    Hull = 6,
    Domain = 7,
    Amplification = 8,
}

impl Stage {
    /// Maps the layer's lowercase stage name to its compact tag.
    #[inline]
    pub fn from_name(name: &str) -> Self {
        match name {
            "vertex" => Self::Vertex,
            "pixel" => Self::Pixel,
            "compute" => Self::Compute,
            "mesh" => Self::Mesh,
            "geometry" => Self::Geometry,
            "hull" => Self::Hull,
            "domain" => Self::Domain,
            "amplification" => Self::Amplification,
            _ => Self::None,
        }
    }

    #[inline]
    pub fn from_u8(v: u8) -> Self {
        match v & STAGE_MASK {
            1 => Self::Vertex,
            2 => Self::Pixel,
            3 => Self::Compute,
            4 => Self::Mesh,
            5 => Self::Geometry,
            6 => Self::Hull,
            7 => Self::Domain,
            8 => Self::Amplification,
            _ => Self::None,
        }
    }

    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "unknown",
            Self::Vertex => "vertex",
            Self::Pixel => "pixel",
            Self::Compute => "compute",
            Self::Mesh => "mesh",
            Self::Geometry => "geometry",
            Self::Hull => "hull",
            Self::Domain => "domain",
            Self::Amplification => "amplification",
        }
    }
}

/// Kind of shader-dependent D3D12 driver object being created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Pipeline = 0,
    RootSignature = 1,
}

impl Kind {
    #[inline]
    pub fn from_u8(v: u8) -> Self {
        match v & !FLAG_FROM_BLOB {
            1 => Self::RootSignature,
            _ => Self::Pipeline,
        }
    }
}

/// Compact description of one shader in a pipeline being created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderRef {
    pub stage: Stage,
    /// First 8 bytes of the shader's BLAKE3 hash (big-endian; formats as the
    /// exact 16 lowercase hex digits logged by the layer).
    pub hash: u64,
    /// True when the DXIL comes from `shader-replace/`, false when produced by
    /// the translator.
    pub replaced: bool,
}

impl ShaderRef {
    pub const EMPTY: Self = Self {
        stage: Stage::None,
        hash: 0,
        replaced: false,
    };

    #[inline]
    fn pack_meta(self) -> u8 {
        (self.stage as u8 & STAGE_MASK) | if self.replaced { FLAG_REPLACED } else { 0 }
    }

    #[inline]
    fn unpack(meta: u8, hash: u64) -> Self {
        Self {
            stage: Stage::from_u8(meta),
            hash,
            replaced: (meta & FLAG_REPLACED) != 0,
        }
    }
}

/// Parses up to the first 16 ASCII hex digits of `s` into a big-endian `u64`
/// without allocating or panicking.
pub fn parse_hex16(s: &str) -> u64 {
    let mut out = 0u64;
    let mut digits = 0usize;
    for b in s.bytes() {
        let nibble = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => break,
        };
        out = (out << 4) | u64::from(nibble);
        digits += 1;
        if digits == 16 {
            break;
        }
    }
    out
}

/// Consistent point-in-time snapshot of one occupied slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub thread_id: u32,
    pub kind: Kind,
    pub count: u8,
    pub shaders: [ShaderRef; MAX_SHADERS],
    pub started_us: u64,
    /// The driver was given what it compiled before (told in [`Recent`] alone).
    pub from_blob: bool,
}

impl Entry {
    #[inline]
    pub fn shaders(&self) -> &[ShaderRef] {
        let n = usize::from(self.count).min(MAX_SHADERS);
        &self.shaders[..n]
    }

    /// Formats this slot as a crash-record line:
    /// `  being made: thread <id> [vertex <hash>, pixel <hash> (replacement)] (...)`
    pub fn format_crash_line(&self, created: u64, faulting_thread: Option<u32>) -> String {
        let mut out = String::with_capacity(128);
        let _ = write!(out, "  being made: thread {} [", self.thread_id);
        write_shaders(&mut out, self.shaders());
        out.push_str("] (");
        let mut need_comma = false;
        if self.kind == Kind::RootSignature {
            out.push_str("root signature");
            need_comma = true;
        }
        if faulting_thread == Some(self.thread_id) {
            if need_comma {
                out.push_str(", ");
            }
            out.push_str("faulting");
            need_comma = true;
        }
        if need_comma {
            out.push_str(", ");
        }
        let _ = write!(out, "pipelines created: {created})");
        out
    }
}

/// Formats a slice of shaders as `vertex <16-hex>, pixel <16-hex> (replacement)`.
pub fn format_shaders(shaders: &[ShaderRef]) -> String {
    let mut out = String::with_capacity(shaders.len() * 32);
    write_shaders(&mut out, shaders);
    out
}

fn write_shaders(out: &mut String, shaders: &[ShaderRef]) {
    if shaders.is_empty() {
        out.push_str("none");
        return;
    }
    for (i, s) in shaders.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{} {:016x}", s.stage.as_str(), s.hash);
        if s.replaced {
            out.push_str(" (replacement)");
        }
    }
}

struct AtomicShader {
    meta: AtomicU8,
    hash: AtomicU64,
}

impl AtomicShader {
    const fn new() -> Self {
        Self {
            meta: AtomicU8::new(0),
            hash: AtomicU64::new(0),
        }
    }
}

/// One cache-line-aligned slot to avoid false sharing across worker threads.
#[repr(align(64))]
struct Slot {
    owner_tid: AtomicU32,
    state: AtomicU8,
    kind: AtomicU8,
    count: AtomicU8,
    slow_logged: AtomicBool,
    seq: AtomicU64,
    started_us: AtomicU64,
    shaders: [AtomicShader; MAX_SHADERS],
}

impl Slot {
    const fn new() -> Self {
        Self {
            owner_tid: AtomicU32::new(0),
            state: AtomicU8::new(STATE_EMPTY),
            kind: AtomicU8::new(0),
            count: AtomicU8::new(0),
            slow_logged: AtomicBool::new(false),
            seq: AtomicU64::new(0),
            started_us: AtomicU64::new(0),
            shaders: [const { AtomicShader::new() }; MAX_SHADERS],
        }
    }

    /// Describes one creation in this slot, which `thread_id` holds: only one thread may be in
    /// here for a slot at a time. `kind`: a [`Kind`], with [`FLAG_FROM_BLOB`] or without.
    #[inline]
    fn fill(&self, thread_id: u32, kind: u8, shaders: &[ShaderRef], now_us: u64) {
        let g = self.seq.load(Relaxed).wrapping_add(1);
        self.seq.store(g, Release);
        // Nothing below is seen before the odd number is.
        std::sync::atomic::fence(Release);
        self.state.store(STATE_WRITING, Relaxed);
        self.owner_tid.store(thread_id, Relaxed);
        self.kind.store(kind, Relaxed);
        let n = shaders.len().min(MAX_SHADERS);
        self.count.store(n as u8, Relaxed);
        self.started_us.store(now_us, Relaxed);
        self.slow_logged.store(false, Relaxed);
        for (i, s) in shaders.iter().take(n).enumerate() {
            self.shaders[i].meta.store(s.pack_meta(), Relaxed);
            self.shaders[i].hash.store(s.hash, Relaxed);
        }
        self.state.store(STATE_ACTIVE, Release);
        self.seq.store(g.wrapping_add(1), Release);
    }

    /// Lock-free, bounded-retry snapshot of this slot (never spins indefinitely
    /// even if a writer thread crashed mid-update).
    fn read_consistent(&self) -> Option<(Entry, u64)> {
        for _ in 0..2 {
            let g1 = self.seq.load(Acquire);
            if g1 & 1 != 0 {
                continue;
            }
            if self.state.load(Acquire) != STATE_ACTIVE {
                return None;
            }
            let tid = self.owner_tid.load(Relaxed);
            if tid == 0 {
                return None;
            }
            let packed = self.kind.load(Relaxed);
            let count = self.count.load(Relaxed).min(MAX_SHADERS as u8);
            let started_us = self.started_us.load(Relaxed);
            let mut shaders = [ShaderRef::EMPTY; MAX_SHADERS];
            for (i, dst) in shaders.iter_mut().enumerate().take(usize::from(count)) {
                let meta = self.shaders[i].meta.load(Relaxed);
                let hash = self.shaders[i].hash.load(Relaxed);
                *dst = ShaderRef::unpack(meta, hash);
            }
            std::sync::atomic::fence(Acquire);
            let g2 = self.seq.load(Relaxed);
            let st2 = self.state.load(Relaxed);
            if g1 == g2 && st2 == STATE_ACTIVE {
                return Some((
                    Entry {
                        thread_id: tid,
                        kind: Kind::from_u8(packed),
                        count,
                        shaders,
                        started_us,
                        from_blob: packed & FLAG_FROM_BLOB != 0,
                    },
                    g1,
                ));
            }
        }
        None
    }
}

/// Fixed-size lock-free table of currently active driver pipeline/root-signature
/// creations.
pub struct Table<const N: usize = MAX_SLOTS> {
    slots: [Slot; N],
    created: AtomicU64,
    overflows: AtomicU64,
}

impl<const N: usize> Default for Table<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Table<N> {
    pub const fn new() -> Self {
        Self {
            slots: [const { Slot::new() }; N],
            created: AtomicU64::new(0),
            overflows: AtomicU64::new(0),
        }
    }

    /// Claims a free slot for `thread_id`, stores the shaders with relaxed
    /// atomics, and publishes the slot. Clears automatically when the returned
    /// [`Guard`] drops. Never locks, allocates, or blocks.
    #[inline]
    pub fn enter(
        &self,
        thread_id: u32,
        kind: Kind,
        shaders: &[ShaderRef],
        now_us: u64,
    ) -> Guard<'_, N> {
        if N == 0 {
            self.overflows.fetch_add(1, Relaxed);
            return Guard {
                table: self,
                slot: None,
            };
        }
        let tid = if thread_id == 0 { u32::MAX } else { thread_id };
        let start = (tid as usize).wrapping_mul(0x9e37_79b9) % N;
        for step in 0..N {
            let idx = (start + step) % N;
            let slot = &self.slots[idx];
            if slot.owner_tid.load(Relaxed) != 0 {
                continue;
            }
            if slot.owner_tid.compare_exchange(0, tid, Acquire, Relaxed).is_ok() {
                slot.fill(tid, kind as u8, shaders, now_us);
                return Guard {
                    table: self,
                    slot: Some(idx),
                };
            }
        }
        self.overflows.fetch_add(1, Relaxed);
        Guard {
            table: self,
            slot: None,
        }
    }

    /// Empties the slots of `thread_id`, which is parked for good inside the driver: its
    /// [`Guard`]s never drop. Not for a thread that still runs.
    pub fn clear_owner(&self, thread_id: u32) {
        let tid = if thread_id == 0 { u32::MAX } else { thread_id };
        for slot in &self.slots {
            if slot.owner_tid.load(Relaxed) == tid {
                slot.state.store(STATE_EMPTY, Release);
                slot.owner_tid.store(0, Release);
            }
        }
    }

    /// Increments the total count of pipelines created so far and returns the
    /// new value.
    #[inline]
    pub fn note_created(&self) -> u64 {
        self.created.fetch_add(1, Relaxed) + 1
    }

    /// Total pipelines created so far.
    #[inline]
    pub fn created_count(&self) -> u64 {
        self.created.load(Relaxed)
    }

    /// Number of times `enter` found every slot occupied.
    #[inline]
    pub fn overflow_count(&self) -> u64 {
        self.overflows.load(Relaxed)
    }

    /// Visits every active slot lock-free without heap allocation.
    pub fn for_each_active(&self, mut f: impl FnMut(Entry)) {
        for slot in &self.slots {
            if let Some((entry, _)) = slot.read_consistent() {
                f(entry);
            }
        }
    }

    /// Visits every active slot that has been running for at least
    /// `threshold_us` microseconds and has not yet been reported as slow,
    /// marking each reported slot once so it is not logged twice.
    pub fn take_slow(&self, now_us: u64, threshold_us: u64, mut f: impl FnMut(Entry, u64)) {
        for slot in &self.slots {
            let Some((entry, seq)) = slot.read_consistent() else {
                continue;
            };
            if entry.started_us == 0 {
                continue;
            }
            let elapsed = now_us.saturating_sub(entry.started_us);
            if elapsed < threshold_us {
                continue;
            }
            if !slot.slow_logged.swap(true, Relaxed)
                && slot.seq.load(Acquire) == seq
                && slot.state.load(Relaxed) == STATE_ACTIVE
            {
                f(entry, elapsed);
            }
        }
    }
}

/// RAII guard clearing the claimed slot on drop.
pub struct Guard<'a, const N: usize = MAX_SLOTS> {
    table: &'a Table<N>,
    slot: Option<usize>,
}

impl<const N: usize> Guard<'_, N> {
    /// Returns `true` if this guard holds a slot in the table (`false` on table
    /// overflow).
    #[inline]
    pub fn has_slot(&self) -> bool {
        self.slot.is_some()
    }

    /// Marks this slot as having logged its slow-creation line; returns `true`
    /// only for the first caller (between the background poller and the
    /// finishing thread).
    #[inline]
    pub fn mark_slow_logged(&self) -> bool {
        match self.slot {
            Some(idx) => !self.table.slots[idx].slow_logged.swap(true, Relaxed),
            None => true,
        }
    }
}

impl<const N: usize> Drop for Guard<'_, N> {
    #[inline]
    fn drop(&mut self) {
        if let Some(idx) = self.slot {
            let slot = &self.table.slots[idx];
            slot.state.store(STATE_EMPTY, Release);
            slot.owner_tid.store(0, Release);
        }
    }
}

/// Process-wide table shared by `xiaohu-gpu` and `xiaohu-loader`.
pub static IN_FLIGHT: Table<MAX_SLOTS> = Table::new();

/// How many creations [`Recent`] remembers.
pub const RECENT_MOST: usize = 16;

/// The last creations handed to the driver, finished or not, for a crash record: what a log
/// line before each of them was for, without the drive.
pub struct Recent<const N: usize = RECENT_MOST> {
    begun: AtomicU64,
    /// Each with whether a thread writes it now.
    slots: [(Slot, AtomicBool); N],
}

impl<const N: usize> Default for Recent<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Recent<N> {
    pub const fn new() -> Self {
        Self { begun: AtomicU64::new(0), slots: [const { (Slot::new(), AtomicBool::new(false)) }; N] }
    }

    /// `thread_id` hands a creation to the driver, `from_blob` with what it compiled before.
    /// Never locks, allocates, or blocks: a slot another thread still writes, held up there while
    /// the others went once round, is passed over.
    #[inline]
    pub fn note(&self, thread_id: u32, kind: Kind, from_blob: bool, shaders: &[ShaderRef], now_us: u64) {
        let kind = kind as u8 | if from_blob { FLAG_FROM_BLOB } else { 0 };
        for _ in 0..N {
            let (slot, writing) = &self.slots[(self.begun.fetch_add(1, Relaxed) % N as u64) as usize];
            if writing.compare_exchange(false, true, Acquire, Relaxed).is_ok() {
                slot.fill(thread_id.max(1), kind, shaders, now_us);
                writing.store(false, Release);
                return;
            }
        }
    }

    /// One line each, the newest first.
    pub fn format_crash_lines(&self) -> Vec<String> {
        let begun = self.begun.load(Relaxed);
        let mut lines = Vec::new();
        for back in 1..=begun.min(N as u64) {
            let (slot, _) = &self.slots[((begun - back) % N as u64) as usize];
            let Some((entry, _)) = slot.read_consistent() else {
                continue;
            };
            let what = match (entry.kind, entry.from_blob) {
                (Kind::RootSignature, _) => "root signature",
                (Kind::Pipeline, true) => "from its blob",
                (Kind::Pipeline, false) => "compiled",
            };
            let mut line = format!("  begun before: thread {} [", entry.thread_id);
            write_shaders(&mut line, entry.shaders());
            let _ = write!(line, "] ({what})");
            lines.push(line);
        }
        lines
    }
}

/// Filled where pipeline creations are traced (`XIAOHU_PIPELINE_TRACE`: on Intel cards), empty
/// elsewhere.
pub static RECENT: Recent = Recent::new();

/// Formats every non-empty slot in `table` for the crash record, placing any
/// slot owned by `faulting_thread` first. Returns an empty `Vec` (zero heap
/// allocation) when no slot is active.
pub fn format_crash_lines<const N: usize>(
    table: &Table<N>,
    faulting_thread: Option<u32>,
) -> Vec<String> {
    let mut buf: [Option<Entry>; N] = [None; N];
    let mut len = 0usize;
    table.for_each_active(|entry| {
        if len < N {
            buf[len] = Some(entry);
            len += 1;
        }
    });
    if len == 0 {
        return Vec::new();
    }
    let created = table.created_count();
    let mut lines = Vec::with_capacity(len);
    if let Some(ft) = faulting_thread {
        for entry in buf[..len].iter().flatten() {
            if entry.thread_id == ft {
                lines.push(entry.format_crash_line(created, faulting_thread));
            }
        }
        for entry in buf[..len].iter().flatten() {
            if entry.thread_id != ft {
                lines.push(entry.format_crash_line(created, faulting_thread));
            }
        }
    } else {
        for entry in buf[..len].iter().flatten() {
            lines.push(entry.format_crash_line(created, None));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shader(stage: Stage, hex: &str, replaced: bool) -> ShaderRef {
        ShaderRef {
            stage,
            hash: parse_hex16(hex),
            replaced,
        }
    }

    #[test]
    fn set_and_clear_slot() {
        let table = Table::<8>::new();
        assert!(format_crash_lines(&table, Some(42)).is_empty());

        let vs = shader(Stage::Vertex, "0123456789abcdef", false);
        let ps = shader(Stage::Pixel, "fedcba9876543210", true);
        {
            let guard = table.enter(42, Kind::Pipeline, &[vs, ps], 1_000);
            assert!(guard.has_slot());
            let mut seen = Vec::new();
            table.for_each_active(|e| seen.push(e));
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].thread_id, 42);
            assert_eq!(seen[0].kind, Kind::Pipeline);
            assert_eq!(seen[0].shaders(), &[vs, ps]);
            assert_eq!(seen[0].started_us, 1_000);
        }

        let mut after = Vec::new();
        table.for_each_active(|e| after.push(e));
        assert!(after.is_empty());
        assert_eq!(table.overflow_count(), 0);
    }

    #[test]
    fn a_parked_threads_slots_are_emptied_and_no_others() {
        let table = Table::<4>::new();
        let cs = shader(Stage::Compute, "0123456789abcdef", false);
        // Its thread never comes back.
        std::mem::forget(table.enter(42, Kind::Pipeline, &[cs], 1_000));
        std::mem::forget(table.enter(42, Kind::RootSignature, &[cs], 1_000));
        let _other = table.enter(43, Kind::Pipeline, &[cs], 1_000);
        table.clear_owner(42);
        let mut left = Vec::new();
        table.for_each_active(|e| left.push(e.thread_id));
        assert_eq!(left, [43]);
        let mut slow = Vec::new();
        table.take_slow(60_000_000, SLOW_THRESHOLD_US, |e, _| slow.push(e.thread_id));
        assert_eq!(slow, [43]);
        // The room is there again.
        let more: Vec<_> = (50..53).map(|tid| table.enter(tid, Kind::Pipeline, &[cs], 1_000)).collect();
        assert!(more.iter().all(Guard::has_slot));
    }

    #[test]
    fn multiple_threads_concurrent_slots() {
        use std::sync::{Arc, Barrier};

        let table = Arc::new(Table::<16>::new());
        let threads = 8usize;
        let entered = Arc::new(Barrier::new(threads + 1));
        let release = Arc::new(Barrier::new(threads + 1));
        let mut handles = Vec::new();

        for i in 0..threads {
            let t = Arc::clone(&table);
            let b_in = Arc::clone(&entered);
            let b_out = Arc::clone(&release);
            handles.push(std::thread::spawn(move || {
                let tid = 1000 + i as u32;
                let s = ShaderRef {
                    stage: Stage::Compute,
                    hash: 0x1000_0000_0000_0000 + i as u64,
                    replaced: i % 2 == 1,
                };
                let guard = t.enter(tid, Kind::Pipeline, &[s], 5_000 + i as u64);
                assert!(guard.has_slot());
                b_in.wait();
                b_out.wait();
                drop(guard);
            }));
        }

        entered.wait();
        let mut active = Vec::new();
        table.for_each_active(|e| active.push(e));
        assert_eq!(active.len(), threads);
        for i in 0..threads {
            let tid = 1000 + i as u32;
            let e = active.iter().find(|e| e.thread_id == tid).expect("thread slot present");
            assert_eq!(e.shaders().len(), 1);
            assert_eq!(e.shaders()[0].hash, 0x1000_0000_0000_0000 + i as u64);
            assert_eq!(e.shaders()[0].replaced, i % 2 == 1);
        }

        release.wait();
        for h in handles {
            h.join().unwrap();
        }
        let mut after = Vec::new();
        table.for_each_active(|e| after.push(e));
        assert!(after.is_empty());
        assert_eq!(table.overflow_count(), 0);
    }

    #[test]
    fn table_overflow_is_handled_without_panic_and_recovers() {
        let table = Table::<2>::new();
        let s1 = shader(Stage::Vertex, "1111111111111111", false);
        let s2 = shader(Stage::Compute, "2222222222222222", true);
        let s3 = shader(Stage::Mesh, "3333333333333333", false);

        let g1 = table.enter(10, Kind::Pipeline, &[s1], 100);
        let g2 = table.enter(20, Kind::Pipeline, &[s2], 200);
        let g3 = table.enter(30, Kind::Pipeline, &[s3], 300);
        assert!(g1.has_slot());
        assert!(g2.has_slot());
        assert!(!g3.has_slot());
        assert_eq!(table.overflow_count(), 1);

        let mut active = Vec::new();
        table.for_each_active(|e| active.push(e));
        assert_eq!(active.len(), 2);

        drop(g3);
        drop(g1);

        // Once a slot frees up, a new enter succeeds.
        let g4 = table.enter(40, Kind::Pipeline, &[s3], 400);
        assert!(g4.has_slot());
        assert_eq!(table.overflow_count(), 1);
        drop(g2);
        drop(g4);

        let mut end = Vec::new();
        table.for_each_active(|e| end.push(e));
        assert!(end.is_empty());
    }

    #[test]
    fn format_crash_lines_orders_faulting_thread_first_and_labels_origin() {
        let table = Table::<8>::new();
        for _ in 0..17 {
            table.note_created();
        }
        let vs = shader(Stage::Vertex, "0123456789abcdef", false);
        let ps = shader(Stage::Pixel, "fedcba9876543210", true);
        let cs = shader(Stage::Compute, "191ecaed66eea3b1", true);

        let _g_other = table.enter(4220, Kind::Pipeline, &[cs], 1_000);
        let _g_fault = table.enter(4216, Kind::Pipeline, &[vs, ps], 2_000);
        let _g_root = table.enter(4224, Kind::RootSignature, &[vs], 3_000);

        let lines = format_crash_lines(&table, Some(4216));
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[0],
            "  being made: thread 4216 [vertex 0123456789abcdef, pixel fedcba9876543210 (replacement)] (faulting, pipelines created: 17)"
        );
        assert!(lines.contains(&"  being made: thread 4220 [compute 191ecaed66eea3b1 (replacement)] (pipelines created: 17)".to_owned()));
        assert!(lines.contains(&"  being made: thread 4224 [vertex 0123456789abcdef] (root signature, pipelines created: 17)".to_owned()));
    }

    #[test]
    fn the_last_creations_are_told_newest_first() {
        let recent = Recent::<3>::new();
        assert!(recent.format_crash_lines().is_empty(), "no trace: nothing in the record");
        let cs = |n: u64| ShaderRef { stage: Stage::Compute, hash: n, replaced: false };
        recent.note(7, Kind::Pipeline, false, &[cs(1)], 10);
        recent.note(8, Kind::Pipeline, true, &[cs(2)], 20);
        assert_eq!(
            recent.format_crash_lines(),
            [
                "  begun before: thread 8 [compute 0000000000000002] (from its blob)",
                "  begun before: thread 7 [compute 0000000000000001] (compiled)",
            ]
        );
        recent.note(7, Kind::RootSignature, false, &[cs(3)], 30);
        recent.note(9, Kind::Pipeline, false, &[cs(4)], 40);
        assert_eq!(
            recent.format_crash_lines(),
            [
                "  begun before: thread 9 [compute 0000000000000004] (compiled)",
                "  begun before: thread 7 [compute 0000000000000003] (root signature)",
                "  begun before: thread 8 [compute 0000000000000002] (from its blob)",
            ]
        );
    }

    #[test]
    fn a_slot_another_thread_still_writes_is_passed_over() {
        let recent = Recent::<3>::new();
        let cs = |n: u64| ShaderRef { stage: Stage::Compute, hash: n, replaced: false };
        // A thread held up in the middle of the first slot, while others go round twice.
        recent.slots[0].1.store(true, Relaxed);
        for n in 1..=4 {
            recent.note(n as u32, Kind::Pipeline, false, &[cs(n)], n);
        }
        assert_eq!(recent.slots[0].0.seq.load(Relaxed), 0, "nobody else wrote there");
        let lines = recent.format_crash_lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("thread 4 ")) && lines.iter().any(|l| l.contains("thread 3 ")));
        // All of them held up: left out, and no thread waits.
        for (_, writing) in &recent.slots {
            writing.store(true, Relaxed);
        }
        recent.note(9, Kind::Pipeline, false, &[cs(9)], 9);
        assert!(!recent.format_crash_lines().iter().any(|l| l.contains("thread 9 ")));
    }

    /// Many threads in a small ring: what is told of a creation is its own, and no slot is left
    /// as if it were still written.
    #[test]
    fn creations_of_many_threads_are_never_mixed_up() {
        let recent = Recent::<2>::new();
        let told = |line: &str| {
            // Thread n: compute n, from its blob where n is even.
            (1..=8u64).any(|n| {
                let how = if n % 2 == 0 { "from its blob" } else { "compiled" };
                line == format!("  begun before: thread {n} [compute {n:016x}] ({how})")
            })
        };
        std::thread::scope(|s| {
            for n in 1..=8u64 {
                let recent = &recent;
                s.spawn(move || {
                    let shader = ShaderRef { stage: Stage::Compute, hash: n, replaced: false };
                    for _ in 0..20_000 {
                        recent.note(n as u32, Kind::Pipeline, n % 2 == 0, &[shader], n);
                    }
                });
            }
            for _ in 0..2_000 {
                for line in recent.format_crash_lines() {
                    assert!(told(&line), "{line}");
                }
            }
        });
        for (slot, writing) in &recent.slots {
            assert_eq!(slot.seq.load(Relaxed) % 2, 0);
            assert!(!writing.load(Relaxed));
        }
        assert_eq!(recent.format_crash_lines().len(), 2);
    }

    #[test]
    fn take_slow_fires_once_past_threshold() {
        let table = Table::<4>::new();
        let cs = shader(Stage::Compute, "191ecaed66eea3b1", true);
        let guard = table.enter(77, Kind::Pipeline, &[cs], 1_000_000);

        let mut calls = Vec::new();
        table.take_slow(2_500_000, SLOW_THRESHOLD_US, |e, us| calls.push((e.thread_id, us)));
        assert!(calls.is_empty());

        table.take_slow(3_100_000, SLOW_THRESHOLD_US, |e, us| calls.push((e.thread_id, us)));
        assert_eq!(calls, vec![(77, 2_100_000)]);

        // Second poll does not duplicate, and guard sees it was already logged.
        table.take_slow(5_000_000, SLOW_THRESHOLD_US, |e, us| calls.push((e.thread_id, us)));
        assert_eq!(calls.len(), 1);
        assert!(!guard.mark_slow_logged());
    }

    #[test]
    fn up_to_four_shaders_are_clamped_and_parsed() {
        let table = Table::<4>::new();
        let list = [
            shader(Stage::Vertex, "aaaaaaaaaaaaaaaa", false),
            shader(Stage::Hull, "bbbbbbbbbbbbbbbb", false),
            shader(Stage::Domain, "cccccccccccccccc", false),
            shader(Stage::Pixel, "dddddddddddddddd-quad-mask", true),
            shader(Stage::Geometry, "eeeeeeeeeeeeeeee", false),
        ];
        let _g = table.enter(5, Kind::Pipeline, &list, 10);
        let lines = format_crash_lines(&table, None);
        assert_eq!(
            lines,
            vec![
                "  being made: thread 5 [vertex aaaaaaaaaaaaaaaa, hull bbbbbbbbbbbbbbbb, domain cccccccccccccccc, pixel dddddddddddddddd (replacement)] (pipelines created: 0)"
            ]
        );
    }
}
