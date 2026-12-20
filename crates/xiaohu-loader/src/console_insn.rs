//! Clean-room AMD Zen 2 console-instruction emulation (GPL-3.0-or-later).
//!
//! Emulates the small set of AMD Zen 2 / Xbox Series instructions that raise
//! `STATUS_ILLEGAL_INSTRUCTION` on Intel hosts (`clzero`, `clwb`, `monitorx`,
//! `mwaitx`, `rdpru`, `rdpid`), with:
//! - Re-entrancy-safe per-thread writable-region caching (`Cell`, zero
//!   `RefCell` panic risk in a vectored exception handler, retained until LRU
//!   slot eviction), eliminating periodic `VirtualQuery` stall spikes on Intel
//!   CPUs. A remembered span only bounds how many lines one `clzero` exception
//!   zeroes; each line write still goes through normal page protection and any
//!   earlier write-watch VEH handler.
//! - Fast `clzero` loop step-ahead for tight compiler-emitted zeroing loops
//!   (both pointer-compare `add rax, 0x40; cmp rax, rEnd; jb/jbe/jne` and
//!   counted `add rax, 0x40; sub/dec rCnt; jne` forms), collapsing thousands
//!   of per-cache-line exceptions into a single contiguous `write_bytes` pass
//!   while preserving exact registers, `EFLAGS`, and page-boundary fault
//!   semantics.
//! - Fault-time `insertq` native thunk patching ([`insertq_thunk`]) so any
//!   immediate-form `insertq` not patched ahead of time becomes a `call rel32`
//!   to an SSE2 thunk on its first fault instead of trapping on every run.

#![cfg(windows)]

mod insertq_thunk;

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Relaxed};

use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_CONTINUE_EXECUTION};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
    PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessorNumber;

/// Maximum bytes read from `ctx.Rip` (strictly clamped to the current 4 KiB
/// page so instruction fetch never crosses into an unmapped adjacent page).
const MAX_FETCH_BYTES: usize = 24;

/// Maximum bytes zeroed in a single loop step-ahead batch (16 MiB).
const MAX_STEP_BYTES: usize = 16 * 1024 * 1024;
const MAX_STEP_LINES: usize = MAX_STEP_BYTES / 64;

/// `EFLAGS` status bits updated by `cmp` / `sub`: CF(0), PF(2), AF(4), ZF(6), SF(7), OF(11).
const STATUS_FLAGS_MASK: u32 = 0x08D5;
/// `EFLAGS` status bits updated by `dec` (identical to `sub` except `CF` is preserved).
const DEC_FLAGS_MASK: u32 = 0x08D4;

static EMULATED_COUNT: AtomicU64 = AtomicU64::new(0);
static VIRTUAL_QUERY_COUNT: AtomicU64 = AtomicU64::new(0);
static ZEROED_BYTES: AtomicU64 = AtomicU64::new(0);
/// A thread is replacing an `insertq` site in place ([`insertq_thunk`]).
static REPLACING: AtomicBool = AtomicBool::new(false);

/// Reads this module's runtime switches; call once before running title code.
pub(crate) fn configure() {
    insertq_thunk::configure();
}

/// Whether native `insertq` patching is allowed by environment switches
/// (`XIAOHU_PATCH_INSERTQ` / `XIAOHU_INSERTQ_PATCH`, default on).
pub(crate) fn insertq_patch_allowed_by_env() -> bool {
    insertq_thunk::env_enabled()
}

/// `insertq` bit-field insertion on the low 64 bits.
pub(crate) fn insertq(dst: u64, src: u64, len: u8, index: u8) -> u64 {
    let n = u32::from(len & 63);
    let bits = if n == 0 { 64 } else { n };
    let at_bit = u32::from(index & 63);
    let mask = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
    let value = (src & mask) << at_bit;
    (dst & !(mask << at_bit)) | value
}

/// Console-instruction categories counted lock-free inside the VEH.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum InsnKind {
    ClwbLoop = 0,
    Clwb = 1,
    ClzeroLoop = 2,
    Clzero = 3,
    Monitorx = 4,
    Mwaitx = 5,
    Rdpru = 6,
    Rdpid = 7,
    Sse4a = 8,
}

const INSN_KIND_COUNT: usize = 9;
const TRACE_NAMES: [&str; INSN_KIND_COUNT] = [
    "clwb_loop",
    "clwb",
    "clzero_loop",
    "clzero",
    "monitorx",
    "mwaitx",
    "rdpru",
    "rdpid",
    "sse4a",
];

static KIND_COUNTS: [AtomicU64; INSN_KIND_COUNT] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

/// Lock-free open-addressed table of faulting RIPs (populated only when
/// `XIAOHU_INSN_TRACE=1` so the VEH never allocates or blocks).
const RVA_SLOTS: usize = 128;

struct RvaSlot {
    addr: AtomicUsize,
    count: AtomicU64,
}

impl RvaSlot {
    const fn empty() -> Self {
        Self {
            addr: AtomicUsize::new(0),
            count: AtomicU64::new(0),
        }
    }
}

static RVA_TABLE: [RvaSlot; RVA_SLOTS] = [const { RvaSlot::empty() }; RVA_SLOTS];

/// `XIAOHU_INSN_TRACE=1`: once a second, log per-instruction exception counts
/// and the top 5 faulting title RVAs.
fn insn_trace_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("XIAOHU_INSN_TRACE").is_some_and(|v| v == "1")
            || std::env::var_os("VICTORY_INSN_TRACE").is_some_and(|v| v == "1")
    })
}

/// Rate threshold (exceptions per second) above which the ordinary log always
/// emits `"emulated instructions: N a second (...)"`.
const HIGH_EMULATION_RATE: u64 = 1_000;

fn record_rva(rip: usize) {
    if rip == 0 {
        return;
    }
    let start = ((rip >> 4) ^ (rip >> 12)) & (RVA_SLOTS - 1);
    for step in 0..RVA_SLOTS {
        let slot = &RVA_TABLE[(start + step) & (RVA_SLOTS - 1)];
        let cur = slot.addr.load(Relaxed);
        if cur == rip {
            slot.count.fetch_add(1, Relaxed);
            return;
        }
        if cur == 0 {
            match slot.addr.compare_exchange(0, rip, AcqRel, Relaxed) {
                Ok(_) => {
                    slot.count.fetch_add(1, Relaxed);
                    return;
                }
                Err(existing) if existing == rip => {
                    slot.count.fetch_add(1, Relaxed);
                    return;
                }
                Err(_) => {}
            }
        }
    }
}

pub(crate) fn record_emulated(kind: InsnKind, rip: usize) {
    EMULATED_COUNT.fetch_add(1, Relaxed);
    KIND_COUNTS[kind as usize].fetch_add(1, Relaxed);
    if insn_trace_enabled() {
        record_rva(rip);
    }
}

/// Records an SSE4a (`extrq`/`insertq`) instruction emulated by `crash.rs`.
pub(crate) fn record_sse4a(rip: usize) {
    record_emulated(InsnKind::Sse4a, rip);
}

/// Console Zen 2 instruction features queried from CPUID on the host CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostCpuFeatures {
    pub clwb: bool,
    pub clflushopt: bool,
    pub clzero: bool,
    pub monitorx: bool,
    pub rdpru: bool,
    pub rdpid: bool,
    pub sse4a: bool,
}

impl HostCpuFeatures {
    /// Names of console instructions this host CPU lacks (comma-free tokens so
    /// logs and `scripts\report.ps1` stay unambiguous).
    pub fn missing_names(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if !self.clwb {
            out.push("clwb");
        }
        if !self.clzero {
            out.push("clzero");
        }
        if !self.monitorx {
            out.push("monitorx");
            out.push("mwaitx");
        }
        if !self.rdpru {
            out.push("rdpru");
        }
        if !self.rdpid {
            out.push("rdpid");
        }
        if !self.sse4a {
            out.push("sse4a");
        }
        out
    }
}

/// Queries the host processor's console-instruction feature bits once via CPUID.
pub fn host_features() -> HostCpuFeatures {
    static FEATURES: OnceLock<HostCpuFeatures> = OnceLock::new();
    *FEATURES.get_or_init(query_host_features)
}

#[cfg(target_arch = "x86_64")]
fn query_host_features() -> HostCpuFeatures {
    use std::arch::x86_64::{__cpuid, __cpuid_count};
    let mut f = HostCpuFeatures {
        clwb: false,
        clflushopt: false,
        clzero: false,
        monitorx: false,
        rdpru: false,
        rdpid: false,
        sse4a: false,
    };
    let max_std = __cpuid(0).eax;
    if max_std >= 7 {
        let leaf7 = __cpuid_count(7, 0);
        f.clflushopt = (leaf7.ebx & (1 << 23)) != 0;
        f.clwb = (leaf7.ebx & (1 << 24)) != 0;
        f.rdpid = (leaf7.ecx & (1 << 22)) != 0;
    }
    let max_ext = __cpuid(0x8000_0000).eax;
    if max_ext >= 0x8000_0001 {
        let ext1 = __cpuid(0x8000_0001);
        f.sse4a = (ext1.ecx & (1 << 6)) != 0;
        f.monitorx = (ext1.ecx & (1 << 29)) != 0;
    }
    if max_ext >= 0x8000_0008 {
        let ext8 = __cpuid(0x8000_0008);
        f.clzero = (ext8.ebx & (1 << 0)) != 0;
        f.rdpru = (ext8.ebx & (1 << 4)) != 0;
    }
    f
}

#[cfg(not(target_arch = "x86_64"))]
fn query_host_features() -> HostCpuFeatures {
    HostCpuFeatures {
        clwb: false,
        clflushopt: false,
        clzero: false,
        monitorx: false,
        rdpru: false,
        rdpid: false,
        sse4a: false,
    }
}

#[cfg(target_arch = "x86_64")]
fn cpu_brand_string() -> String {
    use std::arch::x86_64::__cpuid;
    let max_ext = __cpuid(0x8000_0000).eax;
    if max_ext < 0x8000_0004 {
        return "unknown".to_owned();
    }
    let mut bytes = [0u8; 48];
    for (idx, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004].into_iter().enumerate() {
        let r = __cpuid(leaf);
        let base = idx * 16;
        bytes[base..base + 4].copy_from_slice(&r.eax.to_le_bytes());
        bytes[base + 4..base + 8].copy_from_slice(&r.ebx.to_le_bytes());
        bytes[base + 8..base + 12].copy_from_slice(&r.ecx.to_le_bytes());
        bytes[base + 12..base + 16].copy_from_slice(&r.edx.to_le_bytes());
    }
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_owned()
}

#[cfg(not(target_arch = "x86_64"))]
fn cpu_brand_string() -> String {
    "unknown".to_owned()
}

/// Logs the host processor's console-instruction features once at startup so
/// reports from slower CPUs name missing features immediately.
pub(crate) fn log_startup_features() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let f = host_features();
        let brand = cpu_brand_string();
        tracing::info!(
            target: "xiaohu_loader::console_insn",
            "processor: {brand} (clwb={}, clflushopt={}, clzero={}, monitorx={}, rdpru={}, rdpid={}, sse4a={})",
            f.clwb,
            f.clflushopt,
            f.clzero,
            f.monitorx,
            f.rdpru,
            f.rdpid,
            f.sse4a
        );
        let missing = f.missing_names();
        if !missing.is_empty() {
            tracing::info!(
                target: "xiaohu_loader::console_insn",
                "this processor lacks: {}",
                missing.join(", ")
            );
        }
        let intel_mode = test_intel_mode();
        if intel_mode.is_active() {
            tracing::info!(
                target: "xiaohu_loader::console_insn",
                mode = ?intel_mode,
                "XIAOHU_TEST_INTEL={intel_mode:?} active (simulating Intel missing AMD instructions)"
            );
        }
    });
}

/// Formats the ordinary-log summary line emitted whenever emulated exceptions
/// exceed `HIGH_EMULATION_RATE` per second.
pub(crate) fn format_emulated_rate(total_per_sec: u64, per_sec: &[u64; INSN_KIND_COUNT]) -> String {
    let mut grouped = [
        ("clwb", per_sec[InsnKind::Clwb as usize] + per_sec[InsnKind::ClwbLoop as usize]),
        ("clzero", per_sec[InsnKind::Clzero as usize] + per_sec[InsnKind::ClzeroLoop as usize]),
        ("monitorx", per_sec[InsnKind::Monitorx as usize]),
        ("mwaitx", per_sec[InsnKind::Mwaitx as usize]),
        ("rdpru", per_sec[InsnKind::Rdpru as usize]),
        ("rdpid", per_sec[InsnKind::Rdpid as usize]),
        ("sse4a", per_sec[InsnKind::Sse4a as usize]),
    ];
    grouped.sort_by(|a, b| b.1.cmp(&a.1));
    let parts: Vec<String> = grouped
        .iter()
        .filter(|&&(_, n)| n > 0)
        .map(|&(name, n)| format!("{name} {n}"))
        .collect();
    if parts.is_empty() {
        format!("emulated by exception: {total_per_sec} a second")
    } else {
        format!("emulated by exception: {total_per_sec} a second ({})", parts.join(", "))
    }
}

/// Formats the once-a-second `XIAOHU_INSN_TRACE=1` line with per-kind counts
/// and top 5 faulting title RVAs.
fn format_trace_line(
    total: u64,
    elapsed_s: f64,
    deltas: &[u64; INSN_KIND_COUNT],
    top_rvas: &[(String, u64)],
) -> String {
    let mut kinds: Vec<(&str, u64)> = TRACE_NAMES
        .iter()
        .copied()
        .zip(deltas.iter().copied())
        .filter(|&(_, n)| n > 0)
        .collect();
    kinds.sort_by(|a, b| b.1.cmp(&a.1));
    let k_str: Vec<String> = kinds.into_iter().map(|(k, n)| format!("{k} {n}")).collect();
    let r_str: Vec<String> = top_rvas
        .iter()
        .map(|(loc, n)| format!("{loc}={n}"))
        .collect();
    format!(
        "insn trace: {total} in {elapsed_s:.2}s ({}); top RVAs: {}",
        k_str.join(", "),
        if r_str.is_empty() {
            "none".to_owned()
        } else {
            r_str.join(", ")
        }
    )
}

/// Starts the low-overhead 1-second emulation monitor thread once. When zero
/// exceptions occur it only reads 9 atomics per second.
pub(crate) fn start_stats_thread() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("xiaohu-insn-stat".to_owned())
            .spawn(|| {
                let mut prev = [0u64; INSN_KIND_COUNT];
                let mut prev_rvas = [0u64; RVA_SLOTS];
                let mut last_tick = std::time::Instant::now();
                let mut last_high_log: Option<std::time::Instant> = None;
                let trace = insn_trace_enabled();
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    let now = std::time::Instant::now();
                    let elapsed_s = now.duration_since(last_tick).as_secs_f64().max(0.001);
                    last_tick = now;

                    let mut deltas = [0u64; INSN_KIND_COUNT];
                    let mut total = 0u64;
                    for i in 0..INSN_KIND_COUNT {
                        let cur = KIND_COUNTS[i].load(Relaxed);
                        let d = cur.saturating_sub(prev[i]);
                        prev[i] = cur;
                        deltas[i] = d;
                        total += d;
                    }
                    if total == 0 {
                        continue;
                    }
                    let rate = (total as f64 / elapsed_s).round() as u64;
                    if trace {
                        let mut rva_hits: Vec<(usize, u64)> = Vec::new();
                        for i in 0..RVA_SLOTS {
                            let addr = RVA_TABLE[i].addr.load(Relaxed);
                            if addr == 0 {
                                continue;
                            }
                            let cur = RVA_TABLE[i].count.load(Relaxed);
                            let d = cur.saturating_sub(prev_rvas[i]);
                            prev_rvas[i] = cur;
                            if d > 0 {
                                rva_hits.push((addr, d));
                            }
                        }
                        rva_hits.sort_by(|a, b| b.1.cmp(&a.1));
                        rva_hits.truncate(8);
                        let top: Vec<(String, u64)> = rva_hits
                            .into_iter()
                            .map(|(a, n)| (crate::crash::locate(a), n))
                            .collect();
                        tracing::info!(
                            target: "xiaohu_loader::console_insn",
                            "{}",
                            format_trace_line(total, elapsed_s, &deltas, &top)
                        );
                    }
                    if rate >= HIGH_EMULATION_RATE
                        && last_high_log
                            .is_none_or(|t| now.duration_since(t) >= std::time::Duration::from_secs(5))
                    {
                        let mut per_sec = [0u64; INSN_KIND_COUNT];
                        for i in 0..INSN_KIND_COUNT {
                            per_sec[i] = (deltas[i] as f64 / elapsed_s).round() as u64;
                        }
                        tracing::info!(
                            target: "xiaohu_loader::console_insn",
                            "{}",
                            format_emulated_rate(rate, &per_sec)
                        );
                        last_high_log = Some(now);
                    }
                }
            });
    });
}

/// Total console-only instructions/loops emulated since startup.
#[allow(dead_code)]
pub fn emulated_count() -> u64 {
    EMULATED_COUNT.load(Relaxed)
}

/// Total `VirtualQuery` calls made by `console_insn` since startup.
#[allow(dead_code)]
pub fn virtual_query_count() -> u64 {
    VIRTUAL_QUERY_COUNT.load(Relaxed)
}

/// Total bytes zeroed by `clzero` emulation since startup.
#[allow(dead_code)]
pub fn zeroed_bytes() -> u64 {
    ZEROED_BYTES.load(Relaxed)
}

/// Caching is enabled by default; `VICTORY_CLZERO_ASK=1` / `XIAOHU_CLZERO_ASK=1`
/// forces `VirtualQuery` on every `clzero` for diagnostics.
fn cache_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("XIAOHU_CLZERO_ASK")
            .or_else(|| std::env::var_os("VICTORY_CLZERO_ASK"))
            .is_none_or(|v| v != "1")
    })
}

#[derive(Clone, Copy)]
struct WritableSpan {
    start: usize,
    end: usize,
}

#[derive(Clone, Copy)]
struct WritableCache {
    spans: [WritableSpan; 8],
}

impl WritableCache {
    const fn empty() -> Self {
        Self {
            spans: [WritableSpan { start: 0, end: 0 }; 8],
        }
    }

    /// Returns the remembered span end covering `[addr, end)`. Spans stay
    /// cached until evicted by LRU when a 9th distinct region is inserted;
    /// each actual write still enforces page protection.
    fn lookup(&mut self, addr: usize, end: usize) -> Option<usize> {
        for i in 0..self.spans.len() {
            let s = self.spans[i];
            if addr >= s.start && end <= s.end {
                if i != 0 {
                    // Move-to-front so active zeroing regions hit slot 0 immediately.
                    self.spans[..=i].rotate_right(1);
                }
                return Some(s.end);
            }
        }
        None
    }

    fn insert(&mut self, start: usize, end: usize) {
        self.spans.rotate_right(1);
        self.spans[0] = WritableSpan { start, end };
    }
}

thread_local! {
    static WRITABLE_CACHE: Cell<WritableCache> = const { Cell::new(WritableCache::empty()) };
}

/// Verifies that `[addr, addr + len)` is committed and writable, returning the
/// exclusive end address of the verified contiguous writable region.
fn writable_span_end(addr: usize, len: usize) -> Option<usize> {
    let end = addr.checked_add(len)?;
    if cache_enabled() {
        let cached = WRITABLE_CACHE.with(|cell| {
            let mut cache = cell.get();
            let hit = cache.lookup(addr, end);
            cell.set(cache);
            hit
        });
        if let Some(span_end) = cached {
            return Some(span_end);
        }
    }

    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    VIRTUAL_QUERY_COUNT.fetch_add(1, Relaxed);
    // SAFETY: `mbi` is valid writable storage for `VirtualQuery`.
    let got = unsafe { VirtualQuery(addr as *const _, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
    if got == 0 || mbi.State != MEM_COMMIT {
        return None;
    }
    let prot = mbi.Protect;
    if (prot & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
        return None;
    }
    let base = prot & 0xFF;
    let writable = matches!(
        base,
        PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    );
    if !writable {
        return None;
    }
    let span_start = mbi.BaseAddress as usize;
    let span_end = span_start.saturating_add(mbi.RegionSize);
    if end > span_end {
        return None;
    }
    if cache_enabled() {
        WRITABLE_CACHE.with(|cell| {
            let mut cache = cell.get();
            cache.insert(span_start, span_end);
            cell.set(cache);
        });
    }
    Some(span_end)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CmpKind {
    /// Continue while `ptr < end` (`cmp ptr, rEnd; jb` or `cmp rEnd, ptr; ja`).
    Below,
    /// Continue while `ptr <= end` (`cmp ptr, rEnd; jbe` or `cmp rEnd, ptr; jae`).
    BelowOrEqual,
    /// Continue while `ptr != end` (`cmp ptr, rEnd; jne` or `cmp rEnd, ptr; jne`).
    NotEqual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClzeroLoopKind {
    PointerCmp {
        end_reg: u8,
        kind: CmpKind,
        /// True when the compare is `cmp rEnd, rax` instead of `cmp rax, rEnd`.
        reversed_cmp: bool,
    },
    Counted {
        count_reg: u8,
        /// True for `dec rCnt` (preserves CF); false for `sub rCnt, 1`.
        is_dec: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClzeroLoop {
    pub kind: ClzeroLoopKind,
    /// Total byte length from `clzero` through the end of the backward `jcc`.
    pub len: usize,
    /// Byte length of the leading `clzero` instruction (3 or 4).
    pub clzero_len: usize,
}

/// A tail-form `clzero` loop as emitted in the title's overflow paths
/// (`0x4e8ab4c..0x4e8abbc`):
///
/// ```text
/// top: mov rax, rPtr       ; 3 bytes
///      add rPtr, 0x40      ; 4 bytes
///      clzero              ; 3 bytes (`clzero_offset == 7`)
///      cmp rPtr, rEnd      ; 3 bytes (or reversed `cmp rEnd, rPtr`)
///      jcc top             ; 2 bytes (`rel8 == -15`)
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClzeroTailLoop {
    pub ptr_reg: u8,
    pub end_reg: u8,
    pub kind: CmpKind,
    pub reversed_cmp: bool,
    /// Byte length from `mov rax, rPtr` through the end of `jcc` (`15` for 3B `clzero`).
    pub total_len: usize,
    /// Byte length from `clzero` through the end of `jcc` (`clzero_len + 5`).
    pub tail_len: usize,
}

/// Decodes a `cmp lhs, rhs; jcc rel8` loop-exit pair targeting `-(jump_back)`
/// where one operand is `ptr_reg` and the other is `end_reg != ptr_reg`.
fn decode_ptr_cmp_jcc(
    five: &[u8; 5],
    ptr_reg: u8,
    jump_back: i32,
) -> Option<(u8, CmpKind, bool)> {
    let &[rex, op, modrm, jcc, rel8] = five;
    if (rex & 0xFA) != 0x48 || !matches!(op, 0x39 | 0x3B) || (modrm >> 6) != 3 {
        return None;
    }
    if i32::from(rel8 as i8) != -jump_back {
        return None;
    }
    let reg_field = ((modrm >> 3) & 7) | (((rex >> 2) & 1) << 3);
    let rm_field = (modrm & 7) | ((rex & 1) << 3);
    // `0x39` computes `r/m - reg`; `0x3B` computes `reg - r/m`.
    let (lhs, rhs) = if op == 0x39 {
        (rm_field, reg_field)
    } else {
        (reg_field, rm_field)
    };
    if lhs == ptr_reg && rhs != ptr_reg {
        let kind = match jcc {
            0x72 => CmpKind::Below,
            0x76 => CmpKind::BelowOrEqual,
            0x75 => CmpKind::NotEqual,
            _ => return None,
        };
        Some((rhs, kind, false))
    } else if rhs == ptr_reg && lhs != ptr_reg {
        let kind = match jcc {
            0x77 => CmpKind::Below,
            0x73 => CmpKind::BelowOrEqual,
            0x75 => CmpKind::NotEqual,
            _ => return None,
        };
        Some((lhs, kind, true))
    } else {
        None
    }
}

/// Attempts to decode a tight `clzero` zeroing loop starting at `code[0]`,
/// where `clzero_len` is the byte length of the leading `clzero` instruction
/// (3 for `0F 01 FC`, 4 with a redundant REX prefix).
pub(crate) fn match_clzero_loop(code: &[u8], clzero_len: usize) -> Option<ClzeroLoop> {
    // Must be immediately followed by `add rax, 0x40` (`48 83 C0 40`).
    let after_add = clzero_len + 4;
    if code.get(clzero_len..after_add)? != [0x48, 0x83, 0xC0, 0x40] {
        return None;
    }

    // Form 1: Pointer compare (`cmp rax, rEnd` or `cmp rEnd, rax`) + `jcc rel8`.
    if let Some(five) = code.get(after_add..after_add + 5).and_then(|s| s.try_into().ok()) {
        let loop_len = after_add + 5;
        if let Some((end_reg, kind, reversed_cmp)) = decode_ptr_cmp_jcc(five, 0, loop_len as i32) {
            return Some(ClzeroLoop {
                kind: ClzeroLoopKind::PointerCmp {
                    end_reg,
                    kind,
                    reversed_cmp,
                },
                len: loop_len,
                clzero_len,
            });
        }
    }

    // Form 2a: Counted `sub rCnt, 1` (`48|49 83 E8|rm 01`) + `jne rel8` (`75 rel8`).
    if let Some(&[rex, 0x83, modrm, 0x01, 0x75, rel8]) = code.get(after_add..after_add + 6)
        && matches!(rex, 0x48 | 0x49)
        && (modrm & 0xF8) == 0xE8
    {
        let loop_len = after_add + 6;
        let count_reg = (modrm & 7) | ((rex & 1) << 3);
        if count_reg != 0 && i32::from(rel8 as i8) == -(loop_len as i32) {
            return Some(ClzeroLoop {
                kind: ClzeroLoopKind::Counted {
                    count_reg,
                    is_dec: false,
                },
                len: loop_len,
                clzero_len,
            });
        }
    }

    // Form 2b: Counted `dec rCnt` (`48|49 FF C8|rm`) + `jne rel8` (`75 rel8`).
    if let Some(&[rex, 0xFF, modrm, 0x75, rel8]) = code.get(after_add..after_add + 5)
        && matches!(rex, 0x48 | 0x49)
        && (modrm & 0xF8) == 0xC8
    {
        let loop_len = after_add + 5;
        let count_reg = (modrm & 7) | ((rex & 1) << 3);
        if count_reg != 0 && i32::from(rel8 as i8) == -(loop_len as i32) {
            return Some(ClzeroLoop {
                kind: ClzeroLoopKind::Counted {
                    count_reg,
                    is_dec: true,
                },
                len: loop_len,
                clzero_len,
            });
        }
    }

    None
}

/// Attempts to decode a tail-form `clzero` loop where `pre` is the 7 bytes
/// immediately preceding `clzero` (`mov rax, rPtr; add rPtr, 0x40`) and `post`
/// begins at `clzero` (`clzero; cmp rPtr, rEnd; jcc -total_len`).
pub(crate) fn match_clzero_tail_loop(
    pre: &[u8; 7],
    post: &[u8],
    clzero_len: usize,
) -> Option<ClzeroTailLoop> {
    // 1. `mov rax, rPtr` (3 bytes): `48|4C 89 C0|(rPtr&7)<<3` or `48|49 8B C0|(rPtr&7)`.
    let ptr_reg = match (pre[0], pre[1], pre[2]) {
        (rex @ (0x48 | 0x4C), 0x89, modrm) if (modrm & 0xC7) == 0xC0 => {
            ((modrm >> 3) & 7) | (((rex >> 2) & 1) << 3)
        }
        (rex @ (0x48 | 0x49), 0x8B, modrm) if (modrm & 0xF8) == 0xC0 => {
            (modrm & 7) | ((rex & 1) << 3)
        }
        _ => return None,
    };
    if ptr_reg == 0 || ptr_reg == 4 {
        return None;
    }
    // 2. `add rPtr, 0x40` (4 bytes): `48|49 83 C0|(rPtr&7) 40`.
    let expected_add = [0x48 | (ptr_reg >> 3), 0x83, 0xC0 | (ptr_reg & 7), 0x40];
    if pre[3..7] != expected_add {
        return None;
    }
    // 3. `cmp rPtr, rEnd` + `jcc -total_len` (5 bytes immediately after `clzero`).
    let five: &[u8; 5] = post.get(clzero_len..clzero_len + 5)?.try_into().ok()?;
    let tail_len = clzero_len + 5;
    let total_len = 7 + tail_len;
    let (end_reg, kind, reversed_cmp) = decode_ptr_cmp_jcc(five, ptr_reg, total_len as i32)?;
    if end_reg == 4 {
        return None;
    }
    Some(ClzeroTailLoop {
        ptr_reg,
        end_reg,
        kind,
        reversed_cmp,
        total_len,
        tail_len,
    })
}

fn gpr_mut(ctx: &mut CONTEXT, reg: u8) -> &mut u64 {
    match reg & 15 {
        0 => &mut ctx.Rax,
        1 => &mut ctx.Rcx,
        2 => &mut ctx.Rdx,
        3 => &mut ctx.Rbx,
        4 => &mut ctx.Rsp,
        5 => &mut ctx.Rbp,
        6 => &mut ctx.Rsi,
        7 => &mut ctx.Rdi,
        8 => &mut ctx.R8,
        9 => &mut ctx.R9,
        10 => &mut ctx.R10,
        11 => &mut ctx.R11,
        12 => &mut ctx.R12,
        13 => &mut ctx.R13,
        14 => &mut ctx.R14,
        _ => &mut ctx.R15,
    }
}

/// Computes the x86-64 status flags (`CF, PF, AF, ZF, SF, OF`) produced by
/// 64-bit subtraction `a - b` (`cmp a, b` / `sub a, b`).
fn sub_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    let cf = u32::from(a < b);
    let pf = u32::from((r as u8).count_ones().is_multiple_of(2)) << 2;
    let af = (((a ^ b ^ r) >> 4) as u32 & 1) << 4;
    let zf = u32::from(r == 0) << 6;
    let sf = ((r >> 63) as u32) << 7;
    let of = ((((a ^ b) & (a ^ r)) >> 63) as u32) << 11;
    cf | pf | af | zf | sf | of
}

/// Attempts fast step-ahead execution of a matched `clzero` loop.
/// Returns `true` if handled (either finished the whole loop or advanced a
/// multi-line chunk up to the writable span boundary); `false` falls back to
/// single-instruction `clzero`.
fn try_step_clzero_loop(ctx: &mut CONTEXT, lp: ClzeroLoop) -> bool {
    let cur = ctx.Rax;
    let line0 = (cur as usize) & !63usize;
    let Some(span_end) = writable_span_end(line0, 64) else {
        return false;
    };
    let max_iters_in_span = span_end.saturating_sub(line0) / 64;
    if max_iters_in_span == 0 {
        return false;
    }

    let total_iters: u64 = match lp.kind {
        ClzeroLoopKind::PointerCmp { end_reg, kind, .. } => {
            let end = *gpr_mut(ctx, end_reg);
            match kind {
                CmpKind::Below => {
                    if cur >= end {
                        return false;
                    }
                    let diff = end - cur;
                    let iters = diff.div_ceil(64);
                    // Guard against u64 wrap-around on the final `add rax, 64`.
                    if cur.checked_add(iters.saturating_mul(64)).is_none() {
                        return false;
                    }
                    iters
                }
                CmpKind::BelowOrEqual => {
                    if cur > end {
                        return false;
                    }
                    let diff = end - cur;
                    let iters = (diff / 64).saturating_add(1);
                    if cur.checked_add(iters.saturating_mul(64)).is_none() {
                        return false;
                    }
                    iters
                }
                CmpKind::NotEqual => {
                    if cur >= end || !(end - cur).is_multiple_of(64) {
                        return false;
                    }
                    (end - cur) / 64
                }
            }
        }
        ClzeroLoopKind::Counted { count_reg, .. } => {
            let cnt = *gpr_mut(ctx, count_reg);
            if cnt == 0 || cur.checked_add(cnt.saturating_mul(64)).is_none() {
                return false;
            }
            cnt
        }
    };

    if total_iters == 0 {
        return false;
    }

    let step_cap = max_iters_in_span.min(MAX_STEP_LINES) as u64;
    if total_iters <= step_cap {
        let bytes = (total_iters as usize) * 64;
        // SAFETY: `[line0, line0 + bytes)` lies strictly inside `[line0, span_end)`,
        // verified committed and writable by `writable_span_end`.
        unsafe { std::ptr::write_bytes(line0 as *mut u8, 0, bytes) };
        let final_rax = cur + bytes as u64;
        ctx.Rax = final_rax;
        match lp.kind {
            ClzeroLoopKind::PointerCmp {
                end_reg,
                reversed_cmp,
                ..
            } => {
                let end = *gpr_mut(ctx, end_reg);
                let flags = if reversed_cmp {
                    sub_flags(end, final_rax)
                } else {
                    sub_flags(final_rax, end)
                };
                ctx.EFlags = (ctx.EFlags & !STATUS_FLAGS_MASK) | flags;
            }
            ClzeroLoopKind::Counted { count_reg, is_dec } => {
                *gpr_mut(ctx, count_reg) = 0;
                // Final iteration executed `1 - 1 = 0`.
                let flags = sub_flags(1, 1);
                let mask = if is_dec {
                    DEC_FLAGS_MASK
                } else {
                    STATUS_FLAGS_MASK
                };
                ctx.EFlags = (ctx.EFlags & !mask) | (flags & mask);
            }
        }
        let rip = ctx.Rip as usize;
        ctx.Rip += lp.len as u64;
        record_emulated(InsnKind::ClzeroLoop, rip);
        ZEROED_BYTES.fetch_add(bytes as u64, Relaxed);
        return true;
    }

    // Partial chunk when the loop crosses a memory-region boundary or exceeds
    // `MAX_STEP_BYTES`: zero up to `step_cap` lines while leaving at least one
    // iteration for the next entry at `ctx.Rip` so region boundaries and any
    // trailing unmapped/read-only page fault identically to hardware.
    let chunk = step_cap.min(total_iters - 1);
    if chunk < 2 {
        return false;
    }
    let bytes = (chunk as usize) * 64;
    // SAFETY: `[line0, line0 + bytes)` lies strictly inside `[line0, span_end)`.
    unsafe { std::ptr::write_bytes(line0 as *mut u8, 0, bytes) };
    ctx.Rax = cur + bytes as u64;
    if let ClzeroLoopKind::Counted { count_reg, .. } = lp.kind {
        *gpr_mut(ctx, count_reg) -= chunk;
    }
    record_emulated(InsnKind::ClzeroLoop, ctx.Rip as usize);
    ZEROED_BYTES.fetch_add(bytes as u64, Relaxed);
    true
}

/// Attempts fast step-ahead execution of a tail-form `clzero` loop
/// (`mov rax, rPtr; add rPtr, 0x40; clzero; cmp rPtr, rEnd; jcc -15`) when
/// faulting at `clzero` (where `rax == cur` and `rPtr == cur + 64`).
fn try_step_clzero_tail_loop(ctx: &mut CONTEXT, lp: ClzeroTailLoop) -> bool {
    let cur = ctx.Rax;
    let next_ptr = *gpr_mut(ctx, lp.ptr_reg);
    let Some(expected_next) = cur.checked_add(64) else {
        return false;
    };
    if next_ptr != expected_next {
        return false;
    }
    let line0 = (cur as usize) & !63usize;
    let Some(span_end) = writable_span_end(line0, 64) else {
        return false;
    };
    let max_iters_in_span = span_end.saturating_sub(line0) / 64;
    if max_iters_in_span == 0 {
        return false;
    }
    let end = *gpr_mut(ctx, lp.end_reg);
    let total_iters: u64 = match lp.kind {
        CmpKind::Below => {
            if next_ptr >= end {
                1
            } else {
                let rem = (end - next_ptr).div_ceil(64);
                let Some(iters) = rem.checked_add(1) else {
                    return false;
                };
                if cur.checked_add(iters.saturating_mul(64)).is_none() {
                    return false;
                }
                iters
            }
        }
        CmpKind::BelowOrEqual => {
            if next_ptr > end {
                1
            } else {
                let rem = (end - next_ptr) / 64 + 1;
                let Some(iters) = rem.checked_add(1) else {
                    return false;
                };
                if cur.checked_add(iters.saturating_mul(64)).is_none() {
                    return false;
                }
                iters
            }
        }
        CmpKind::NotEqual => {
            if next_ptr == end {
                1
            } else if next_ptr > end || !(end - next_ptr).is_multiple_of(64) {
                return false;
            } else {
                let rem = (end - next_ptr) / 64;
                let Some(iters) = rem.checked_add(1) else {
                    return false;
                };
                if cur.checked_add(iters.saturating_mul(64)).is_none() {
                    return false;
                }
                iters
            }
        }
    };

    let step_cap = max_iters_in_span.min(MAX_STEP_LINES) as u64;
    if total_iters <= step_cap {
        let bytes = (total_iters as usize) * 64;
        // SAFETY: `[line0, line0 + bytes)` lies inside `[line0, span_end)`.
        unsafe { std::ptr::write_bytes(line0 as *mut u8, 0, bytes) };
        let final_ptr = cur + bytes as u64;
        let final_rax = final_ptr - 64;
        ctx.Rax = final_rax;
        *gpr_mut(ctx, lp.ptr_reg) = final_ptr;
        let flags = if lp.reversed_cmp {
            sub_flags(end, final_ptr)
        } else {
            sub_flags(final_ptr, end)
        };
        ctx.EFlags = (ctx.EFlags & !STATUS_FLAGS_MASK) | flags;
        let rip = ctx.Rip as usize;
        ctx.Rip += lp.tail_len as u64;
        record_emulated(InsnKind::ClzeroLoop, rip);
        ZEROED_BYTES.fetch_add(bytes as u64, Relaxed);
        return true;
    }

    let chunk = step_cap.min(total_iters - 1);
    if chunk < 2 {
        return false;
    }
    let bytes = (chunk as usize) * 64;
    // SAFETY: `[line0, line0 + bytes)` lies inside `[line0, span_end)`.
    unsafe { std::ptr::write_bytes(line0 as *mut u8, 0, bytes) };
    ctx.Rax = cur + bytes as u64;
    *gpr_mut(ctx, lp.ptr_reg) = cur + bytes as u64 + 64;
    record_emulated(InsnKind::ClzeroLoop, ctx.Rip as usize);
    ZEROED_BYTES.fetch_add(bytes as u64, Relaxed);
    true
}

/// Decoded `clwb m8` instruction (`66 [REX] 0F AE /6`, memory operand).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClwbInsn {
    /// Total instruction length in bytes (`4..=15`).
    pub len: usize,
    /// Byte offset of the `0F AE` (or test stand-in) two-byte opcode.
    pub opcode_offset: usize,
    /// ModRM byte.
    pub modrm: u8,
    /// REX prefix byte (`0` when absent).
    pub rex: u8,
    /// True if a `0x67` address-size override prefix was present.
    pub has_67: bool,
    /// True if a segment-override prefix was present.
    pub has_seg: bool,
    /// Optional SIB byte (present when `(modrm & 7) == 4`).
    pub sib: Option<u8>,
}

/// Test switch (`XIAOHU_TEST_NO_CLWB`, off by default, never set by the
/// launcher) for reproducing and verifying missing-CLWB behavior on hosts
/// whose CPU supports `CLWB`:
/// - `1` / `loop`: replace each `clwb` in-memory with a same-length `#UD`
///   stand-in (`66 [REX] 0F 0B <modrm>...`) and handle it through the fixed
///   batched-loop VEH path.
/// - `single`: same `#UD` stand-in, but skip loop batching to reproduce the
///   released single-instruction handler order.
/// - `patch`: force ahead-of-time NOP patching even when CPUID reports `CLWB=1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestNoClwbMode {
    Off,
    BatchedLoop,
    ReleasedSingle,
    AheadOfTimePatch,
}

impl TestNoClwbMode {
    pub(crate) fn uses_standin(self) -> bool {
        matches!(self, Self::BatchedLoop | Self::ReleasedSingle)
    }

    pub(crate) fn from_str(val: &str) -> Self {
        match val.trim().to_ascii_lowercase().as_str() {
            "1" | "loop" | "true" | "on" => Self::BatchedLoop,
            "single" | "released" | "legacy" => Self::ReleasedSingle,
            "patch" | "nop" => Self::AheadOfTimePatch,
            _ => Self::Off,
        }
    }
}

pub(crate) fn test_no_clwb_mode() -> TestNoClwbMode {
    static MODE: OnceLock<TestNoClwbMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        std::env::var("XIAOHU_TEST_NO_CLWB")
            .ok()
            .map_or(TestNoClwbMode::Off, |v| TestNoClwbMode::from_str(&v))
    })
}

/// Test switch (`XIAOHU_TEST_INTEL`, off by default, never set by the launcher)
/// for reproducing and measuring Intel-CPU instruction-emulation overhead on
/// AMD Zen hosts:
/// - `1` / `current` / `on` / `true`: simulates a 12th-gen+ Intel CPU (lacks
///   `clzero`, `monitorx`, `mwaitx`, `sse4a`; has `clwb`).
/// - `old` / `pre12`: simulates a <=11th-gen Intel CPU (additionally lacks
///   `clwb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestIntelMode {
    Off,
    Current,
    Old,
}

impl TestIntelMode {
    pub(crate) fn from_str(val: &str) -> Self {
        match val.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "current" => Self::Current,
            "old" | "pre12" => Self::Old,
            _ => Self::Off,
        }
    }

    pub(crate) fn is_active(self) -> bool {
        self != Self::Off
    }
}

pub(crate) fn test_intel_mode() -> TestIntelMode {
    static MODE: OnceLock<TestIntelMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        std::env::var("XIAOHU_TEST_INTEL")
            .ok()
            .map_or(TestIntelMode::Off, |v| TestIntelMode::from_str(&v))
    })
}

pub(crate) fn intel_standin_enabled() -> bool {
    test_intel_mode().is_active()
}

/// Effective CPU features used by ahead-of-time patching: pure host CPUID in
/// normal runs, or simulated Intel feature sets when `XIAOHU_TEST_INTEL=1|old`.
pub(crate) fn effective_features() -> HostCpuFeatures {
    let mut f = host_features();
    match test_intel_mode() {
        TestIntelMode::Off => f,
        TestIntelMode::Current => {
            f.clzero = false;
            f.monitorx = false;
            f.rdpru = false;
            f.sse4a = false;
            f
        }
        TestIntelMode::Old => {
            f.clwb = false;
            f.clzero = false;
            f.monitorx = false;
            f.rdpru = false;
            f.sse4a = false;
            f
        }
    }
}

/// Opt-out switch (`XIAOHU_INSN_PATCH=0` / `VICTORY_INSN_PATCH=0`) to disable
/// all ahead-of-time instruction patching/detouring and fall back to VEH
/// emulation (with `#UD` stand-ins when `XIAOHU_TEST_INTEL` is active).
pub(crate) fn insn_patch_disabled_by_env() -> bool {
    ["XIAOHU_INSN_PATCH", "VICTORY_INSN_PATCH"]
        .into_iter()
        .any(|k| std::env::var(k).is_ok_and(|v| v.trim() == "0"))
}

/// Decoded AMD `0F 01 FA/FB/FC` instruction (`monitorx`, `mwaitx`, `clzero`) or
/// its test-only `0F B9 FA/FB/FC` (`UD1`) stand-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Amd0f01Insn {
    pub len: usize,
    pub opcode_offset: usize,
    pub sub_op: u8,
}

/// Decodes `monitorx` (`0F 01 FA`), `mwaitx` (`0F 01 FB`), or `clzero`
/// (`0F 01 FC`), optionally also matching the same-length `0F B9 FA/FB/FC`
/// (`UD1`) stand-in when `allow_standin` is true.
pub(crate) fn decode_0f01_amd(code: &[u8], allow_standin: bool) -> Option<Amd0f01Insn> {
    let limit = code.len().min(15);
    let mut i = 0usize;
    while i < limit {
        match code[i] {
            0x66 | 0x67 | 0xF3 | 0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x65 => i += 1,
            0x40..=0x4F => {
                i += 1;
                break;
            }
            _ => break,
        }
    }
    if i + 3 > limit || code[i] != 0x0F {
        return None;
    }
    let op_ok = code[i + 1] == 0x01 || (allow_standin && code[i + 1] == 0xB9);
    let sub_op = code[i + 2];
    if op_ok && matches!(sub_op, 0xFA | 0xFB | 0xFC) {
        Some(Amd0f01Insn {
            len: i + 3,
            opcode_offset: i,
            sub_op,
        })
    } else {
        None
    }
}

/// Decoded SSE4a `insertq`/`extrq` instruction (register forms only) or its
/// test-only `#UD` stand-in (`0F 0B` for `0F 78` imm, `0F B9` for `0F 79` reg).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sse4aInsn {
    pub len: usize,
    pub opcode_offset: usize,
    /// True for `insertq` (`0xF2`), false for `extrq` (`0x66`).
    pub is_insertq: bool,
    /// True for immediate form (`0F 78` / stand-in `0F 0B`), false for register
    /// form (`0F 79` / stand-in `0F B9`).
    pub immediate: bool,
    /// Destination XMM register (`0..=15`) from ModRM `reg` + `REX.R`.
    pub dst: usize,
    /// Source XMM register (`0..=15`) from ModRM `rm` + `REX.B` (also the
    /// target register for `extrq` immediate form).
    pub src: usize,
    /// Immediate `(length, index)` bytes when `immediate == true`.
    pub imm: (u8, u8),
}

/// Decodes an SSE4a `insertq` or `extrq` instruction at `code[0]`.
/// When `allow_standin` is true, also recognizes the test-only same-length
/// `#UD` stand-ins (`0F 0B` for `0F 78`, `0F B9` for `0F 79`).
pub(crate) fn decode_sse4a(code: &[u8], allow_standin: bool) -> Option<Sse4aInsn> {
    let prefix = *code.first()?;
    if !matches!(prefix, 0x66 | 0xF2) {
        return None;
    }
    let b1 = *code.get(1)?;
    let (rex, at) = if (b1 & 0xF0) == 0x40 { (b1, 2) } else { (0, 1) };
    if *code.get(at)? != 0x0F {
        return None;
    }
    let op2 = *code.get(at + 1)?;
    let immediate = match op2 {
        0x78 => true,
        0x79 => false,
        0x0B if allow_standin => true,
        0xB9 if allow_standin => false,
        _ => return None,
    };
    let modrm = *code.get(at + 2)?;
    if (modrm >> 6) != 3 {
        return None;
    }
    let is_insertq = prefix == 0xF2;
    if !is_insertq && immediate && ((modrm >> 3) & 7) != 0 {
        return None;
    }
    let dst = usize::from(((modrm >> 3) & 7) | ((rex & 4) << 1));
    let src = usize::from((modrm & 7) | ((rex & 1) << 3));
    let (imm, len) = if immediate {
        ((*code.get(at + 3)?, *code.get(at + 4)?), at + 5)
    } else {
        ((0, 0), at + 3)
    };
    Some(Sse4aInsn {
        len,
        opcode_offset: at,
        is_insertq,
        immediate,
        dst,
        src,
        imm,
    })
}

/// Decodes a `clwb m8` instruction at `code[0]`, returning its length and
/// fields or `None` for any other encoding (including `clflushopt` `/7` or
/// register-operand ModRM `mod == 3`).
pub(crate) fn decode_clwb(code: &[u8]) -> Option<ClwbInsn> {
    decode_clwb_with_standin(code, false)
}

/// Same as [`decode_clwb`], optionally also recognizing the test-only
/// `66 [REX] 0F 0B /6` (`UD2`) stand-in substituted by `XIAOHU_TEST_NO_CLWB`.
pub(crate) fn decode_clwb_with_standin(code: &[u8], allow_standin: bool) -> Option<ClwbInsn> {
    let limit = code.len().min(15);
    let mut i = 0usize;
    let mut has_66 = false;
    let mut has_67 = false;
    let mut has_seg = false;
    let mut rex = 0u8;
    while i < limit {
        match code[i] {
            0x66 => {
                has_66 = true;
                i += 1;
            }
            0x67 => {
                has_67 = true;
                i += 1;
            }
            0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x65 => {
                has_seg = true;
                i += 1;
            }
            0xF2 | 0xF3 => return None,
            b @ 0x40..=0x4F => {
                rex = b;
                i += 1;
                break;
            }
            _ => break,
        }
    }
    let op_matches = i + 3 <= limit
        && code[i] == 0x0F
        && (code[i + 1] == 0xAE || (allow_standin && code[i + 1] == 0x0B));
    if !has_66 || !op_matches {
        return None;
    }
    let modrm = code[i + 2];
    let mod_bits = modrm >> 6;
    let reg = (modrm >> 3) & 7;
    if mod_bits == 3 || reg != 6 {
        return None;
    }
    let rm = modrm & 7;
    let mut len = i + 3;
    let sib = if rm == 4 {
        let s = *code.get(len)?;
        len += 1;
        Some(s)
    } else {
        None
    };
    len += match mod_bits {
        0 if rm == 5 => 4,
        0 if sib.is_some_and(|s| (s & 7) == 5) => 4,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    if len > limit {
        return None;
    }
    Some(ClwbInsn {
        len,
        opcode_offset: i,
        modrm,
        rex,
        has_67,
        has_seg,
        sib,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClwbLoop {
    base: u8,
    limit: u8,
    kind: CmpKind,
    /// True when the compare is `cmp limit, base` instead of `cmp base, limit`.
    reversed_cmp: bool,
    /// Total byte length from `clwb` through the end of the backward `jcc`.
    len: usize,
}

/// Attempts to decode a tight `clwb` write-back loop starting at `code[0]`:
///
/// ```text
/// top: clwb [base]
///      add  base, 0x40
///      cmp  base, limit   ; or `cmp limit, base` (`0x39` / `0x3B`)
///      jcc  top           ; `jb`/`jbe`/`jne` (or `ja`/`jae`/`jne` when reversed)
/// ```
fn match_clwb_loop(code: &[u8], insn: ClwbInsn) -> Option<ClwbLoop> {
    if insn.has_67 || insn.has_seg {
        return None;
    }
    let expected_opcode_off = if insn.rex == 0 { 1 } else { 2 };
    if insn.opcode_offset != expected_opcode_off {
        return None;
    }
    let mod_bits = insn.modrm >> 6;
    let rm = insn.modrm & 7;
    let base = match (mod_bits, rm) {
        // Simple `[base]` for rax..rdi (except rsp/rbp) and r8..r15 (except r12/r13).
        (0, r) if r != 4 && r != 5 => r | ((insn.rex & 1) << 3),
        // `[r12]` with SIB `0x24` (no index, scale 1); never match `[rsp]`.
        (0, 4) if insn.sib == Some(0x24) && (insn.rex & 1) == 1 => 12,
        // `[rbp + 0]` or `[r13 + 0]`.
        (1, 5) if code.get(insn.opcode_offset + 3) == Some(&0) => 5 | ((insn.rex & 1) << 3),
        _ => return None,
    };

    // Must be immediately followed by `add base, 0x40` (`48|49 83 C0|base 40`).
    let after_add = insn.len + 4;
    let expected_add = [0x48 | (base >> 3), 0x83, 0xC0 | (base & 7), 0x40];
    if code.get(insn.len..after_add)? != expected_add {
        return None;
    }

    // `cmp base, limit` or `cmp limit, base` (`REX.W 39|3B /r`) + `jcc rel8`.
    let &[cmp_rex, cmp_op, cmp_modrm, jcc, rel8] = code.get(after_add..after_add + 5)? else {
        return None;
    };
    if (cmp_rex & 0xFA) != 0x48 || !matches!(cmp_op, 0x39 | 0x3B) || (cmp_modrm >> 6) != 3 {
        return None;
    }
    let loop_len = after_add + 5;
    if i32::from(rel8 as i8) != -(loop_len as i32) {
        return None;
    }
    let reg_field = ((cmp_modrm >> 3) & 7) | (((cmp_rex >> 2) & 1) << 3);
    let rm_field = (cmp_modrm & 7) | ((cmp_rex & 1) << 3);
    // `0x39` computes `r/m - reg`; `0x3B` computes `reg - r/m`.
    let (lhs, rhs) = if cmp_op == 0x39 {
        (rm_field, reg_field)
    } else {
        (reg_field, rm_field)
    };
    if lhs == base && rhs != base {
        let kind = match jcc {
            0x72 => CmpKind::Below,
            0x76 => CmpKind::BelowOrEqual,
            0x75 => CmpKind::NotEqual,
            _ => return None,
        };
        Some(ClwbLoop {
            base,
            limit: rhs,
            kind,
            reversed_cmp: false,
            len: loop_len,
        })
    } else if rhs == base && lhs != base {
        let kind = match jcc {
            0x77 => CmpKind::Below,
            0x73 => CmpKind::BelowOrEqual,
            0x75 => CmpKind::NotEqual,
            _ => return None,
        };
        Some(ClwbLoop {
            base,
            limit: lhs,
            kind,
            reversed_cmp: true,
            len: loop_len,
        })
    } else {
        None
    }
}

/// Steps a whole `clwb` write-back loop in one exception using checked
/// arithmetic. Returns `false` (falling back to single-instruction `clwb`) if
/// the loop pointer would wrap `u64` or a `jne` loop does not hit `limit`
/// cleanly.
fn try_step_clwb_loop(ctx: &mut CONTEXT, lp: ClwbLoop) -> bool {
    let cur = *gpr_mut(ctx, lp.base);
    let end = *gpr_mut(ctx, lp.limit);
    let final_base = match lp.kind {
        CmpKind::BelowOrEqual => {
            if cur <= end {
                let iters = (end - cur) / 64 + 1;
                let Some(delta) = iters.checked_mul(64) else {
                    return false;
                };
                let Some(next) = cur.checked_add(delta) else {
                    return false;
                };
                next
            } else {
                let Some(next) = cur.checked_add(64) else {
                    return false;
                };
                next
            }
        }
        CmpKind::Below => {
            if cur < end {
                let iters = (end - cur).div_ceil(64);
                let Some(delta) = iters.checked_mul(64) else {
                    return false;
                };
                let Some(next) = cur.checked_add(delta) else {
                    return false;
                };
                next
            } else {
                let Some(next) = cur.checked_add(64) else {
                    return false;
                };
                next
            }
        }
        CmpKind::NotEqual => {
            if cur >= end || !(end - cur).is_multiple_of(64) {
                return false;
            }
            end
        }
    };
    *gpr_mut(ctx, lp.base) = final_base;
    let flags = if lp.reversed_cmp {
        sub_flags(end, final_base)
    } else {
        sub_flags(final_base, end)
    };
    ctx.EFlags = (ctx.EFlags & !STATUS_FLAGS_MASK) | flags;
    let rip = ctx.Rip as usize;
    ctx.Rip += lp.len as u64;
    record_emulated(InsnKind::ClwbLoop, rip);
    true
}

/// Emulates a console-only x86-64 instruction at `ctx.Rip`.
///
/// Returns `EXCEPTION_CONTINUE_EXECUTION` (`-1`) if handled, or `0` to let
/// subsequent exception handlers run.
///
/// # Safety
/// `ctx` must point to a valid faulting thread context whose `Rip` is readable.
pub unsafe fn emulate(ctx: &mut CONTEXT) -> i32 {
    let mode = test_no_clwb_mode();
    let intel = test_intel_mode();
    let allow_clwb_standin = mode.uses_standin() || intel == TestIntelMode::Old;
    let allow_intel_standin = intel.is_active();
    // SAFETY: forwarded from caller.
    unsafe {
        emulate_with_options(
            ctx,
            allow_clwb_standin,
            mode == TestNoClwbMode::ReleasedSingle,
            allow_intel_standin,
        )
    }
}

/// Inner implementation of [`emulate`], parameterized for deterministic unit
/// tests without mutating process-wide environment variables.
///
/// # Safety
/// Same as [`emulate`].
pub(crate) unsafe fn emulate_with_options(
    ctx: &mut CONTEXT,
    allow_clwb_standin: bool,
    force_single_clwb: bool,
    allow_intel_standin: bool,
) -> i32 {
    let rip = ctx.Rip as usize;
    if rip < 0x10000 {
        return 0;
    }
    // Read up to 24 bytes without crossing a 4 KiB page boundary.
    let avail = (0x1000 - (rip & 0xFFF)).min(MAX_FETCH_BYTES);
    if avail < 3 {
        return 0;
    }
    let mut code = [0u8; MAX_FETCH_BYTES];
    // SAFETY: caller guarantees `Rip` lies on a readable code page.
    unsafe {
        std::ptr::copy_nonoverlapping(rip as *const u8, code.as_mut_ptr(), avail);
    }

    // Legacy prefixes (`0x66`, `0x67`, `0xF3`) and optional REX (`0x40..=0x4F`).
    let mut i = 0usize;
    let mut has_66 = false;
    let mut has_67 = false;
    let mut has_f3 = false;
    let mut rex: u8 = 0;
    while i < avail {
        match code[i] {
            0x66 => {
                has_66 = true;
                i += 1;
            }
            0x67 => {
                has_67 = true;
                i += 1;
            }
            0xF3 => {
                has_f3 = true;
                i += 1;
            }
            b @ 0x40..=0x4F => {
                rex = b;
                i += 1;
                break;
            }
            _ => break,
        }
    }

    let is_0f_01 = i + 3 <= avail && code[i] == 0x0F && code[i + 1] == 0x01;
    // Test-only `UD1` (`0F B9 FA/FB/FC`) stand-in substituted by
    // `XIAOHU_TEST_INTEL` (never matches `66 0F B9` / `F2 0F B9` SSE4a reg
    // stand-ins because `has_66` is false here and `0xF2` stops the loop).
    let is_intel_0f01_standin = allow_intel_standin
        && !has_66
        && i + 3 <= avail
        && code[i] == 0x0F
        && code[i + 1] == 0xB9;
    if is_0f_01 || is_intel_0f01_standin {
        let insn_len = i + 3;
        match code[i + 2] {
            // CLZERO: zeroes the 64-byte cache line containing rAX (or eAX with 0x67).
            0xFC => {
                if !has_67 && !has_66 && !has_f3 {
                    if let Some(lp) = match_clzero_loop(&code[..avail], insn_len)
                        && try_step_clzero_loop(ctx, lp)
                    {
                        return EXCEPTION_CONTINUE_EXECUTION;
                    }
                    if (rip & 0xFFF) >= 7 {
                        let mut pre = [0u8; 7];
                        // SAFETY: `(rip & 0xFFF) >= 7`, so `rip - 7..rip` lies on the same readable page as `rip`.
                        unsafe {
                            std::ptr::copy_nonoverlapping((rip - 7) as *const u8, pre.as_mut_ptr(), 7);
                        }
                        if let Some(lp) = match_clzero_tail_loop(&pre, &code[..avail], insn_len)
                            && try_step_clzero_tail_loop(ctx, lp)
                        {
                            return EXCEPTION_CONTINUE_EXECUTION;
                        }
                    }
                }
                let raw_addr = if has_67 {
                    (ctx.Rax as u32) as usize
                } else {
                    ctx.Rax as usize
                };
                let line = raw_addr & !63usize;
                if writable_span_end(line, 64).is_none() {
                    return 0;
                }
                // SAFETY: verified writable committed 64-byte aligned line.
                unsafe { std::ptr::write_bytes(line as *mut u8, 0, 64) };
                ctx.Rip += insn_len as u64;
                record_emulated(InsnKind::Clzero, rip);
                ZEROED_BYTES.fetch_add(64, Relaxed);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            // MONITORX: benign wait-setup hint on non-AMD hosts.
            0xFA => {
                ctx.Rip += insn_len as u64;
                record_emulated(InsnKind::Monitorx, rip);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            // MWAITX: wait hint; issue a lightweight CPU pause before resuming.
            0xFB => {
                std::hint::spin_loop();
                ctx.Rip += insn_len as u64;
                record_emulated(InsnKind::Mwaitx, rip);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            // RDPRU: read processor register (APERF/MPERF); return 0 in EDX:EAX.
            0xFD if is_0f_01 => {
                ctx.Rax = 0;
                ctx.Rdx = 0;
                ctx.Rip += insn_len as u64;
                record_emulated(InsnKind::Rdpru, rip);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            _ => {}
        }
    }

    // CLWB (`66 [REX] 0F AE /6`, memory operand): cache-line write-back hint;
    // safe no-op on coherent x86 hosts lacking the instruction. Step a whole
    // write-back loop in one exception before falling back to a single
    // instruction (unless `force_single_clwb` is requested by the test switch).
    if let Some(insn) = decode_clwb_with_standin(&code[..avail], allow_clwb_standin) {
        if !force_single_clwb
            && let Some(lp) = match_clwb_loop(&code[..avail], insn)
            && try_step_clwb_loop(ctx, lp)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        ctx.Rip += insn.len as u64;
        record_emulated(InsnKind::Clwb, rip);
        return EXCEPTION_CONTINUE_EXECUTION;
    }

    // RDPID r64 (`F3 [REX] 0F C7 /7`, ModRM mod=11, reg=7).
    if has_f3 && !has_66 && i + 3 <= avail && code[i] == 0x0F && code[i + 1] == 0xC7 {
        let modrm = code[i + 2];
        if (modrm & 0xF8) == 0xF8 {
            let dst = (modrm & 7) | ((rex & 1) << 3);
            // SAFETY: plain query of current logical processor index.
            let cpu = unsafe { GetCurrentProcessorNumber() };
            *gpr_mut(ctx, dst) = u64::from(cpu);
            ctx.Rip += (i + 3) as u64;
            record_emulated(InsnKind::Rdpid, rip);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
    }

    // SSE4a `insertq`: on the first fault of an immediate-form site in mapped
    // image code, replace it with a `call rel32` to a native SSE2 thunk so it
    // does not trap again, then complete this first execution.
    if let Some(insn) = decode_sse4a(&code[..avail], allow_intel_standin)
        && insn.is_insertq
    {
        if insn.immediate {
            // SAFETY: `ctx.Rip` is the faulting instruction, ending at `ctx.Rip + insn.len`.
            unsafe {
                insertq_thunk::patch(
                    ctx.Rip,
                    ctx.Rip + insn.len as u64,
                    insn.dst,
                    insn.src,
                    insn.imm.0,
                    insn.imm.1,
                );
            }
        }
        // SAFETY: `ctx` is a valid faulting thread context.
        let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
        let (len, index) = if insn.immediate {
            insn.imm
        } else {
            let f = xmm[insn.src].High as u64;
            (f as u8, (f >> 8) as u8)
        };
        let dst_low = xmm[insn.dst].Low;
        let src_low = xmm[insn.src].Low;
        xmm[insn.dst].Low = insertq(dst_low, src_low, len, index);
        ctx.Rip += insn.len as u64;
        record_sse4a(rip);
        return EXCEPTION_CONTINUE_EXECUTION;
    }

    // An `insertq` this thread faulted on became a `call` meanwhile: run it.
    if insertq_thunk::resumes(ctx.Rip) {
        return EXCEPTION_CONTINUE_EXECUTION;
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_RELEASE, MEM_RESERVE, PAGE_READONLY, VirtualAlloc, VirtualFree,
    };

    fn blank_ctx(rip: usize) -> CONTEXT {
        // SAFETY: zeroed CONTEXT is valid for unit-testing register/RIP updates.
        let mut ctx: CONTEXT = unsafe { std::mem::zeroed() };
        ctx.Rip = rip as u64;
        ctx
    }

    #[test]
    fn single_instructions_and_clwb_encodings() {
        // MONITORX
        let code: [u8; 3] = [0x0F, 0x01, 0xFA];
        let mut ctx = blank_ctx(code.as_ptr() as usize);
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, code.as_ptr() as u64 + 3);

        // MWAITX
        let code: [u8; 3] = [0x0F, 0x01, 0xFB];
        let mut ctx = blank_ctx(code.as_ptr() as usize);
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, code.as_ptr() as u64 + 3);

        // RDPRU zeroes RAX and RDX
        let code: [u8; 3] = [0x0F, 0x01, 0xFD];
        let mut ctx = blank_ctx(code.as_ptr() as usize);
        ctx.Rax = 0xDEAD;
        ctx.Rdx = 0xBEEF;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rax, 0);
        assert_eq!(ctx.Rdx, 0);
        assert_eq!(ctx.Rip, code.as_ptr() as u64 + 3);

        // CLWB with REX + SIB + disp32 (10 bytes total: previously truncated at 8 bytes!)
        let clwb_10: [u8; 10] = [0x66, 0x41, 0x0F, 0xAE, 0xB4, 0x24, 0x40, 0x01, 0x00, 0x00];
        let mut ctx = blank_ctx(clwb_10.as_ptr() as usize);
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, clwb_10.as_ptr() as u64 + 10);

        // CLFLUSHOPT (/7) must NOT be treated as CLWB (/6).
        let clflushopt: [u8; 4] = [0x66, 0x0F, 0xAE, 0x38];
        let mut ctx = blank_ctx(clflushopt.as_ptr() as usize);
        assert_eq!(unsafe { emulate(&mut ctx) }, 0);

        // RDPID r9 (`F3 41 0F C7 F9`)
        let rdpid_r9: [u8; 5] = [0xF3, 0x41, 0x0F, 0xC7, 0xF9];
        let mut ctx = blank_ctx(rdpid_r9.as_ptr() as usize);
        ctx.R9 = u64::MAX;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, rdpid_r9.as_ptr() as u64 + 5);
        assert!(ctx.R9 < 1024);
    }

    #[test]
    fn clzero_pointer_compare_loops_step_ahead_and_preserve_guards() {
        // Allocate an aligned buffer with 64-byte sentinel guards before and after.
        #[repr(C, align(64))]
        struct Buf([u8; 64 * 10]);
        let mut buf = Buf([0xAAu8; 64 * 10]);
        let base = buf.0.as_mut_ptr() as usize;
        let start = base + 64;
        let end = start + 64 * 8; // 8 cache lines = 512 bytes

        // Pattern A1: `clzero; add rax, 0x40; cmp rax, r10; jb top`
        let loop_jb: [u8; 12] = [
            0x0F, 0x01, 0xFC, // clzero
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x4C, 0x39, 0xD0, // cmp rax, r10
            0x72, 0xF4, // jb -12
        ];
        let mut ctx = blank_ctx(loop_jb.as_ptr() as usize);
        ctx.Rax = start as u64;
        ctx.R10 = end as u64;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, loop_jb.as_ptr() as u64 + loop_jb.len() as u64);
        assert_eq!(ctx.Rax, end as u64);
        // `cmp end, end` -> ZF=1, CF=0.
        assert_ne!(ctx.EFlags & (1 << 6), 0);
        assert_eq!(ctx.EFlags & 1, 0);
        assert!(buf.0[..64].iter().all(|&b| b == 0xAA), "leading guard untouched");
        assert!(buf.0[64..64 * 9].iter().all(|&b| b == 0), "8 lines zeroed");
        assert!(buf.0[64 * 9..].iter().all(|&b| b == 0xAA), "trailing guard untouched");

        // Pattern A2: reversed `cmp rcx, rax; ja top` (`0x39`)
        buf.0.fill(0x55);
        let loop_ja: [u8; 12] = [
            0x0F, 0x01, 0xFC, // clzero
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x48, 0x39, 0xC1, // cmp rcx, rax
            0x77, 0xF4, // ja -12
        ];
        let mut ctx = blank_ctx(loop_ja.as_ptr() as usize);
        ctx.Rax = start as u64;
        ctx.Rcx = end as u64;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, loop_ja.as_ptr() as u64 + loop_ja.len() as u64);
        assert_eq!(ctx.Rax, end as u64);
        assert!(buf.0[..64].iter().all(|&b| b == 0x55));
        assert!(buf.0[64..64 * 9].iter().all(|&b| b == 0));
        assert!(buf.0[64 * 9..].iter().all(|&b| b == 0x55));

        // Pattern A3: `cmp rax, rdx; jbe top` with inclusive last line
        buf.0.fill(0x77);
        let loop_jbe: [u8; 12] = [
            0x0F, 0x01, 0xFC, // clzero
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x48, 0x39, 0xD0, // cmp rax, rdx
            0x76, 0xF4, // jbe -12
        ];
        let mut ctx = blank_ctx(loop_jbe.as_ptr() as usize);
        ctx.Rax = start as u64;
        ctx.Rdx = (end - 64) as u64; // inclusive last line -> zeroes 8 lines, exits with rax == end
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, loop_jbe.as_ptr() as u64 + loop_jbe.len() as u64);
        assert_eq!(ctx.Rax, end as u64);
        assert!(buf.0[..64].iter().all(|&b| b == 0x77));
        assert!(buf.0[64..64 * 9].iter().all(|&b| b == 0));
        assert!(buf.0[64 * 9..].iter().all(|&b| b == 0x77));
    }

    #[test]
    fn clzero_counted_loops_and_dec_preserves_carry() {
        #[repr(C, align(64))]
        struct Buf([u8; 64 * 6]);
        let mut buf = Buf([0xCCu8; 64 * 6]);
        let start = buf.0.as_mut_ptr() as usize + 64;

        // Form 2a: `sub rcx, 1; jne top`
        let loop_sub: [u8; 13] = [
            0x0F, 0x01, 0xFC, // clzero
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x48, 0x83, 0xE9, 0x01, // sub rcx, 1
            0x75, 0xF3, // jne -13
        ];
        let mut ctx = blank_ctx(loop_sub.as_ptr() as usize);
        ctx.Rax = start as u64;
        ctx.Rcx = 4;
        ctx.EFlags = 1; // CF=1 before loop; `sub` clears CF
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, loop_sub.as_ptr() as u64 + loop_sub.len() as u64);
        assert_eq!(ctx.Rax, (start + 4 * 64) as u64);
        assert_eq!(ctx.Rcx, 0);
        assert_eq!(ctx.EFlags & 1, 0, "sub clears CF");
        assert_ne!(ctx.EFlags & (1 << 6), 0, "ZF set on zero");
        assert!(buf.0[..64].iter().all(|&b| b == 0xCC));
        assert!(buf.0[64..64 * 5].iter().all(|&b| b == 0));
        assert!(buf.0[64 * 5..].iter().all(|&b| b == 0xCC));

        // Form 2b: `dec r9; jne top` preserves CF
        buf.0.fill(0x33);
        let loop_dec: [u8; 12] = [
            0x0F, 0x01, 0xFC, // clzero
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x49, 0xFF, 0xC9, // dec r9
            0x75, 0xF4, // jne -12
        ];
        let mut ctx = blank_ctx(loop_dec.as_ptr() as usize);
        ctx.Rax = start as u64;
        ctx.R9 = 4;
        ctx.EFlags = 1; // CF=1 must be preserved by `dec`
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, loop_dec.as_ptr() as u64 + loop_dec.len() as u64);
        assert_eq!(ctx.Rax, (start + 4 * 64) as u64);
        assert_eq!(ctx.R9, 0);
        assert_eq!(ctx.EFlags & 1, 1, "dec preserves CF");
        assert_ne!(ctx.EFlags & (1 << 6), 0, "ZF set on zero");
        assert!(buf.0[..64].iter().all(|&b| b == 0x33));
        assert!(buf.0[64..64 * 5].iter().all(|&b| b == 0));
        assert!(buf.0[64 * 5..].iter().all(|&b| b == 0x33));
    }

    #[test]
    fn clzero_tail_loops_step_ahead_and_match_all_four_title_sites() {
        #[repr(C, align(64))]
        struct Buf([u8; 64 * 10]);
        let mut buf = Buf([0xAAu8; 64 * 10]);
        let start = buf.0.as_mut_ptr() as usize + 64;
        let end = start + 64 * 8;

        // All 4 exact title overflow tail-loop encodings (RVAs 0x4e8ab4c..0x4e8abbc):
        let cases: &[(&str, [u8; 15], u8, u8)] = &[
            (
                "0x4e8ab4c (r10/r11)",
                [0x4C, 0x89, 0xD0, 0x49, 0x83, 0xC2, 0x40, 0x0F, 0x01, 0xFC, 0x4D, 0x39, 0xDA, 0x72, 0xF1],
                10,
                11,
            ),
            (
                "0x4e8ab6b (r9/r10)",
                [0x4C, 0x89, 0xC8, 0x49, 0x83, 0xC1, 0x40, 0x0F, 0x01, 0xFC, 0x4D, 0x39, 0xD1, 0x72, 0xF1],
                9,
                10,
            ),
            (
                "0x4e8ab8a (r8/r9)",
                [0x4C, 0x89, 0xC0, 0x49, 0x83, 0xC0, 0x40, 0x0F, 0x01, 0xFC, 0x4D, 0x39, 0xC8, 0x72, 0xF1],
                8,
                9,
            ),
            (
                "0x4e8abad (rdx/r8)",
                [0x48, 0x89, 0xD0, 0x48, 0x83, 0xC2, 0x40, 0x0F, 0x01, 0xFC, 0x4C, 0x39, 0xC2, 0x72, 0xF1],
                2,
                8,
            ),
        ];

        for &(name, bytes, ptr_reg, end_reg) in cases {
            buf.0.fill(0xAA);
            // Fault occurs at `clzero` (offset 7), after `mov rax, rPtr; add rPtr, 0x40`.
            let mut ctx = blank_ctx(bytes.as_ptr() as usize + 7);
            ctx.Rax = start as u64;
            *gpr_mut(&mut ctx, ptr_reg) = (start + 64) as u64;
            *gpr_mut(&mut ctx, end_reg) = end as u64;
            assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION, "{name}");
            assert_eq!(ctx.Rip, bytes.as_ptr() as u64 + 15, "{name}");
            assert_eq!(ctx.Rax, (end - 64) as u64, "{name}: rax holds last line address");
            assert_eq!(*gpr_mut(&mut ctx, ptr_reg), end as u64, "{name}: rPtr advanced to end");
            assert_eq!(*gpr_mut(&mut ctx, end_reg), end as u64, "{name}: rEnd unchanged");
            assert_eq!(ctx.EFlags & STATUS_FLAGS_MASK, sub_flags(end as u64, end as u64), "{name}");
            assert!(buf.0[..64].iter().all(|&b| b == 0xAA), "{name}: leading guard");
            assert!(buf.0[64..64 * 9].iter().all(|&b| b == 0), "{name}: 8 lines zeroed");
            assert!(buf.0[64 * 9..].iter().all(|&b| b == 0xAA), "{name}: trailing guard");
        }
    }

    #[test]
    fn writable_cache_eliminates_repeated_virtual_query_and_rejects_readonly() {
        // Fresh thread so cache state and query counts are deterministic.
        std::thread::spawn(|| {
            // SAFETY: allocates a committed read-write page.
            let rw = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
            assert!(!rw.is_null());
            let code: [u8; 3] = [0x0F, 0x01, 0xFC];
            let mut ctx = blank_ctx(code.as_ptr() as usize);
            ctx.Rax = rw as u64;
            assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
            let q1 = virtual_query_count();
            // Second clzero on the same committed page hits the per-thread cache!
            ctx.Rip = code.as_ptr() as u64;
            ctx.Rax = rw as u64 + 64;
            assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
            let q2 = virtual_query_count();
            assert_eq!(q1, q2, "cached writable region must avoid VirtualQuery");

            // SAFETY: allocates a read-only page; clzero must refuse without faulting.
            let ro = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READONLY) };
            assert!(!ro.is_null());
            ctx.Rip = code.as_ptr() as u64;
            ctx.Rax = ro as u64;
            assert_eq!(unsafe { emulate(&mut ctx) }, 0);

            // SAFETY: freeing allocations made above.
            unsafe {
                VirtualFree(rw, 0, MEM_RELEASE);
                VirtualFree(ro, 0, MEM_RELEASE);
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn writable_cache_answers_past_old_hit_budget() {
        let mut cache = WritableCache::empty();
        cache.insert(0x1000, 0x2000);
        for _ in 0..10_000 {
            assert_eq!(cache.lookup(0x1000, 0x1040), Some(0x2000));
        }
    }

    #[test]
    fn writable_cache_answers_only_inside_span() {
        let mut cache = WritableCache::empty();
        cache.insert(0x1000, 0x2000);
        assert_eq!(cache.lookup(0x0FC0, 0x1000), None);
        assert_eq!(cache.lookup(0x1FC0, 0x2000), Some(0x2000));
        assert_eq!(cache.lookup(0x1FC0, 0x2040), None);
        assert_eq!(cache.lookup(0x2000, 0x2040), None);
    }

    #[test]
    fn writable_cache_evicts_lru_on_ninth_region() {
        let mut cache = WritableCache::empty();
        for i in 1..=8usize {
            cache.insert(i * 0x2000, i * 0x2000 + 0x1000);
        }
        cache.insert(0x12000, 0x13000);
        assert_eq!(cache.lookup(0x2000, 0x2040), None);
        for i in 2..=8usize {
            assert_eq!(cache.lookup(i * 0x2000, i * 0x2000 + 0x40), Some(i * 0x2000 + 0x1000));
        }
        assert_eq!(cache.lookup(0x12000, 0x12040), Some(0x13000));
    }

    #[test]
    fn remembered_region_survives_ten_thousand_lookups_after_protection_change() {
        use windows_sys::Win32::System::Memory::VirtualProtect;

        std::thread::spawn(|| {
            // SAFETY: allocates 8 committed read-write pages owned by this test.
            let base = unsafe {
                VirtualAlloc(std::ptr::null(), 8 * 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
            };
            assert!(!base.is_null());
            let start = base as usize;
            let end = start + 8 * 4096;
            assert_eq!(writable_span_end(start, 64), Some(end));

            let mut old = 0u32;
            // SAFETY: re-protects the second half of our own allocation.
            assert_ne!(
                unsafe { VirtualProtect((start + 4 * 4096) as *const _, 4 * 4096, PAGE_READONLY, &mut old) },
                0
            );
            for i in 0..10_000 {
                assert_eq!(
                    writable_span_end(start, 64),
                    Some(end),
                    "remembered span must stay cached at lookup {i}"
                );
            }

            // SAFETY: frees our own allocation.
            unsafe { VirtualFree(base, 0, MEM_RELEASE) };
        })
        .join()
        .unwrap();
    }

    #[test]
    fn clwb_title_loops_step_whole_range_in_one_exception() {
        // Exact bytes from `tex_bink_writeback_frame_planes` (RVAs 0x532f1b0,
        // 0x532f1f0, 0x532f230, 0x532f280, 0x532f2ba):
        //   clwb [rax]; add rax, 0x40; cmp rax, rcx; jbe -13
        let video_loop: [u8; 13] = [
            0x66, 0x0F, 0xAE, 0x30, // clwb [rax]
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x48, 0x39, 0xC8, // cmp rax, rcx
            0x76, 0xF3, // jbe -13
        ];
        // Multi-line range: start=0x10000, limit=0x10000 + 64*100 - 1 -> 100 iterations.
        let mut ctx = blank_ctx(video_loop.as_ptr() as usize);
        ctx.Rax = 0x10000;
        ctx.Rcx = 0x10000 + 64 * 100 - 1;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, video_loop.as_ptr() as u64 + 13);
        assert_eq!(ctx.Rax, 0x10000 + 64 * 100);
        assert_eq!(ctx.EFlags & STATUS_FLAGS_MASK, sub_flags(ctx.Rax, ctx.Rcx));

        // Exact inclusive boundary: start == limit -> 1 iteration, ends at start + 64.
        let mut ctx = blank_ctx(video_loop.as_ptr() as usize);
        ctx.Rax = 0x20000;
        ctx.Rcx = 0x20000;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, video_loop.as_ptr() as u64 + 13);
        assert_eq!(ctx.Rax, 0x20040);
        assert_eq!(ctx.EFlags & STATUS_FLAGS_MASK, sub_flags(0x20040, 0x20000));

        // Already past limit (`cur > end`): 1 iteration, ends at cur + 64.
        let mut ctx = blank_ctx(video_loop.as_ptr() as usize);
        ctx.Rax = 0x20080;
        ctx.Rcx = 0x20000;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, video_loop.as_ptr() as u64 + 13);
        assert_eq!(ctx.Rax, 0x200C0);
        assert_eq!(ctx.EFlags & STATUS_FLAGS_MASK, sub_flags(0x200C0, 0x20000));

        // Exact bytes from gameplay worker loop (RVA 0x4e4b680):
        //   clwb [rcx]; add rcx, 0x40; cmp rcx, rax; jbe -13
        let gameplay_loop: [u8; 13] = [
            0x66, 0x0F, 0xAE, 0x31, // clwb [rcx]
            0x48, 0x83, 0xC1, 0x40, // add rcx, 0x40
            0x48, 0x39, 0xC1, // cmp rcx, rax
            0x76, 0xF3, // jbe -13
        ];
        let mut ctx = blank_ctx(gameplay_loop.as_ptr() as usize);
        ctx.Rcx = 0x40000;
        ctx.Rax = 0x40000 + 64 * 256; // exact multiple -> 257 iterations (jbe)
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, gameplay_loop.as_ptr() as u64 + 13);
        assert_eq!(ctx.Rcx, 0x40000 + 64 * 257);
        assert_eq!(ctx.EFlags & STATUS_FLAGS_MASK, sub_flags(ctx.Rcx, ctx.Rax));

        // Exact bytes from RVA 0x4ecc84a (REX.B `r9` base, `rax` limit):
        //   clwb [r9]; add r9, 0x40; cmp r9, rax; jbe -14
        let r9_loop: [u8; 14] = [
            0x66, 0x41, 0x0F, 0xAE, 0x31, // clwb [r9]
            0x49, 0x83, 0xC1, 0x40, // add r9, 0x40
            0x49, 0x39, 0xC1, // cmp r9, rax
            0x76, 0xF2, // jbe -14
        ];
        let mut ctx = blank_ctx(r9_loop.as_ptr() as usize);
        ctx.R9 = 0x80000;
        ctx.Rax = 0x80000 + 64 * 12 - 1;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, r9_loop.as_ptr() as u64 + 14);
        assert_eq!(ctx.R9, 0x80000 + 64 * 12);
        assert_eq!(ctx.EFlags & STATUS_FLAGS_MASK, sub_flags(ctx.R9, ctx.Rax));

        // Exact bytes from RVA 0x50f75f5 (REX `r8` base, `r9` limit):
        //   clwb [r8]; add r8, 0x40; cmp r8, r9; jbe -14
        let r8_r9_loop: [u8; 14] = [
            0x66, 0x41, 0x0F, 0xAE, 0x30, // clwb [r8]
            0x49, 0x83, 0xC0, 0x40, // add r8, 0x40
            0x4D, 0x39, 0xC8, // cmp r8, r9
            0x76, 0xF2, // jbe -14
        ];
        let mut ctx = blank_ctx(r8_r9_loop.as_ptr() as usize);
        ctx.R8 = 0x90000;
        ctx.R9 = 0x90000 + 64 * 5 - 1;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, r8_r9_loop.as_ptr() as u64 + 14);
        assert_eq!(ctx.R8, 0x90000 + 64 * 5);
        assert_eq!(ctx.EFlags & STATUS_FLAGS_MASK, sub_flags(ctx.R8, ctx.R9));
    }

    #[test]
    fn clwb_loop_handles_reversed_cmp_jb_jne_and_rejects_overflow_and_near_misses() {
        // Keep test code buffers 32-byte aligned so `emulate_with_options`'s
        // single-page fetch (`(0x1000 - (rip & 0xFFF)).min(MAX_FETCH_BYTES)`)
        // never truncates a `.rdata` literal that happens to land at the end
        // of a 4 KiB page.
        #[repr(align(32))]
        struct AlignedCode([u8; 32]);
        let aligned = |src: &[u8]| -> AlignedCode {
            let mut buf = AlignedCode([0; 32]);
            buf.0[..src.len()].copy_from_slice(src);
            buf
        };

        // Reversed `cmp rcx, rax; jae -13` (`0x39` with r/m=rcx, reg=rax).
        let rev_jae = aligned(&[
            0x66, 0x0F, 0xAE, 0x30, // clwb [rax]
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x48, 0x39, 0xC1, // cmp rcx, rax
            0x73, 0xF3, // jae -13
        ]);
        let mut ctx = blank_ctx(rev_jae.0.as_ptr() as usize);
        ctx.Rax = 0x1000;
        ctx.Rcx = 0x10BF;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, rev_jae.0.as_ptr() as u64 + 13);
        assert_eq!(ctx.Rax, 0x10C0);
        assert_eq!(ctx.EFlags & STATUS_FLAGS_MASK, sub_flags(ctx.Rcx, ctx.Rax));

        // `0x3B` encoding: `cmp rax, rcx; jb -13`.
        let jb_3b = aligned(&[
            0x66, 0x0F, 0xAE, 0x30, // clwb [rax]
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x48, 0x3B, 0xC1, // cmp rax, rcx (`reg=rax`, `rm=rcx`)
            0x72, 0xF3, // jb -13
        ]);
        let mut ctx = blank_ctx(jb_3b.0.as_ptr() as usize);
        ctx.Rax = 0x1000;
        ctx.Rcx = 0x1100;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, jb_3b.0.as_ptr() as u64 + 13);
        assert_eq!(ctx.Rax, 0x1100);

        // `jne` with aligned distance succeeds.
        let jne_loop = aligned(&[
            0x66, 0x0F, 0xAE, 0x30, // clwb [rax]
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x48, 0x39, 0xC8, // cmp rax, rcx
            0x75, 0xF3, // jne -13
        ]);
        let mut ctx = blank_ctx(jne_loop.0.as_ptr() as usize);
        ctx.Rax = 0x1000;
        ctx.Rcx = 0x1200;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, jne_loop.0.as_ptr() as u64 + 13);
        assert_eq!(ctx.Rax, 0x1200);

        // `jne` with misaligned distance MUST refuse and fall back to 4-byte single clwb.
        let mut ctx = blank_ctx(jne_loop.0.as_ptr() as usize);
        ctx.Rax = 0x1000;
        ctx.Rcx = 0x1201;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, jne_loop.0.as_ptr() as u64 + 4);
        assert_eq!(ctx.Rax, 0x1000);

        // Overflow near u64::MAX MUST refuse and fall back to 4-byte single clwb.
        let video_loop = aligned(&[
            0x66, 0x0F, 0xAE, 0x30,
            0x48, 0x83, 0xC0, 0x40,
            0x48, 0x39, 0xC8,
            0x76, 0xF3,
        ]);
        let mut ctx = blank_ctx(video_loop.0.as_ptr() as usize);
        ctx.Rax = u64::MAX - 31;
        ctx.Rcx = u64::MAX;
        assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(ctx.Rip, video_loop.0.as_ptr() as u64 + 4);
        assert_eq!(ctx.Rax, u64::MAX - 31);

        // Near misses that MUST fall back to single-instruction clwb (Rip += clwb_len, regs/flags untouched):
        let near_misses: &[(&str, &[u8], u64)] = &[
            (
                "wrong stride (0x20)",
                &[0x66, 0x0F, 0xAE, 0x30, 0x48, 0x83, 0xC0, 0x20, 0x48, 0x39, 0xC8, 0x76, 0xF3],
                4,
            ),
            (
                "wrong jump offset (-12)",
                &[0x66, 0x0F, 0xAE, 0x30, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xC8, 0x76, 0xF4],
                4,
            ),
            (
                "wrong condition (ja on cmp rax, rcx)",
                &[0x66, 0x0F, 0xAE, 0x30, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xC8, 0x77, 0xF3],
                4,
            ),
            (
                "wrong add register (add rcx)",
                &[0x66, 0x0F, 0xAE, 0x30, 0x48, 0x83, 0xC1, 0x40, 0x48, 0x39, 0xC8, 0x76, 0xF3],
                4,
            ),
            (
                "wrong cmp register (cmp rdx, rcx)",
                &[0x66, 0x0F, 0xAE, 0x30, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xCA, 0x76, 0xF3],
                4,
            ),
            (
                "self-compare (cmp rax, rax)",
                &[0x66, 0x0F, 0xAE, 0x30, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xC0, 0x76, 0xF3],
                4,
            ),
            (
                "non-zero displacement clwb [rax+0x40]",
                &[0x66, 0x0F, 0xAE, 0x70, 0x40, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xC8, 0x76, 0xF2],
                5,
            ),
            (
                "address-size override 0x67",
                &[0x67, 0x66, 0x0F, 0xAE, 0x30, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xC8, 0x76, 0xF2],
                5,
            ),
        ];
        for &(name, bytes, single_len) in near_misses {
            let code = aligned(bytes);
            let mut ctx = blank_ctx(code.0.as_ptr() as usize);
            ctx.Rax = 0x1000;
            ctx.Rcx = 0x5000;
            ctx.EFlags = 0x246;
            assert_eq!(unsafe { emulate(&mut ctx) }, EXCEPTION_CONTINUE_EXECUTION, "{name}");
            assert_eq!(ctx.Rip, code.0.as_ptr() as u64 + single_len, "{name}");
            assert_eq!(ctx.Rax, 0x1000, "{name}");
            assert_eq!(ctx.EFlags, 0x246, "{name}");
        }
    }

    #[test]
    fn telemetry_formatting_and_cpu_missing_features() {
        let rocket_lake = HostCpuFeatures {
            clwb: false,
            clflushopt: true,
            clzero: false,
            monitorx: false,
            rdpru: false,
            rdpid: true,
            sse4a: false,
        };
        assert_eq!(
            rocket_lake.missing_names(),
            vec!["clwb", "clzero", "monitorx", "mwaitx", "rdpru", "sse4a"]
        );

        let mut per_sec = [0u64; INSN_KIND_COUNT];
        per_sec[InsnKind::Clwb as usize] = 280_000;
        per_sec[InsnKind::ClwbLoop as usize] = 50;
        per_sec[InsnKind::Clzero as usize] = 1_200;
        per_sec[InsnKind::Mwaitx as usize] = 400;
        assert_eq!(
            format_emulated_rate(281_650, &per_sec),
            "emulated by exception: 281650 a second (clwb 280050, clzero 1200, mwaitx 400)"
        );

        let top = vec![
            ("xiaohu-image-b99f876b74d4a77f.dll+0x532f1b0".to_owned(), 200_000),
            ("xiaohu-image-b99f876b74d4a77f.dll+0x4e4b680".to_owned(), 80_000),
        ];
        let line = format_trace_line(281_650, 1.0, &per_sec, &top);
        assert!(line.contains("clwb 280000"));
        assert!(line.contains("clwb_loop 50"));
        assert!(line.contains("+0x532f1b0=200000"));
        assert!(line.contains("+0x4e4b680=80000"));
    }
}
