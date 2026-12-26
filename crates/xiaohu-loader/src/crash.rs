//! Names the faulting code when title code crashes.
//!
//! A vectored handler sees every exception first, so it only prints the
//! kinds that end a process (access violations and the like, and
//! breakpoints: titles assert with `int3`, fatal without a debugger) as
//! first-chance, since a handler may still take them (ntdll's loader does
//! with its own probes). What nobody handles, of any kind (an uncaught C++
//! exception too), is reported from the unhandled-exception filter
//! (`report_unhandled`, which the runtime calls ahead of the title's own)
//! and appended to the crash log, with the title's last debug output, which
//! often states the reason. Panics of ours go to the crash log too.

use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_PRIV_INSTRUCTION, EXCEPTION_STACK_OVERFLOW, HMODULE,
};

use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, IMAGE_RUNTIME_FUNCTION_ENTRY, M128A,
    RtlLookupFunctionEntry, RtlVirtualUnwind, SetUnhandledExceptionFilter, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Threading::{GetCurrentThreadId, GetCurrentThreadStackLimits};

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
/// Frames listed per report.
pub(crate) const MAX_FRAMES: usize = 40;

/// The file crash reports are appended to, besides being printed.
static LOG: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Also appends every unhandled-exception report and panic to `file`, so a
/// crash can be read after the console is gone.
pub fn log_crashes_to(file: std::path::PathBuf) {
    if LOG.set(file).is_ok() {
        std::panic::set_hook(Box::new(|info| {
            let name = std::thread::current().name().unwrap_or("?").to_owned();
            let backtrace = std::backtrace::Backtrace::capture();
            let mut report = format!(
                "xiaohu: panic on thread {name:?}: {info}\n{}{}{}",
                in_flight_block(Some(current_thread_id())),
                title_output(),
                xiaohu_core::guests::remembered_crash_line()
            );
            let mut stderr = format!("thread '{name}' {info}");
            if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
                report.push_str(&format!("\n{backtrace}"));
                stderr.push_str(&format!("\n{backtrace}"));
            }
            if ends_the_program(&stderr) {
                // Ours, not the driver's: no pipeline is to blame for it.
                xiaohu_core::pipeline_in_flight::crashed(current_thread_id(), "");
            }
            // Keep the crash report even when stderr is full or closed.
            append_to_log(&report);
            // A panic in a function the title calls cannot unwind: `abort`
            // comes next and runs no handler. Instant where nothing waits.
            xiaohu_core::logging::flush();
            stderr.push('\n');
            write_stderr_best_effort(&stderr);
        }));
    }
}

/// Whether the panic that `said` this is the one after which the process ends: it
/// came to a function that cannot unwind (Rust then calls the hook a second time,
/// with these words of its own, and stops the program past every handler of ours).
/// Any other is caught, or ends its thread, and play goes on: told as a crash, it
/// took the names of the driver's compiles under way out of their file, and one
/// that then ended the run was not found again at the next start.
fn ends_the_program(said: &str) -> bool {
    [
        "panic in a function that cannot unwind",
        "panic in a destructor during cleanup",
    ]
    .iter()
    .any(|words| said.contains(words))
}

fn write_best_effort(writer: &mut impl std::io::Write, text: &str) {
    let _ = std::io::Write::write_all(writer, text.as_bytes());
}

fn write_stderr_best_effort(text: &str) {
    write_best_effort(&mut std::io::stderr().lock(), text);
}

/// Appends a failure that is not an exception (the host GPU's, or a host CRT
/// `abort()` caught via `SIGABRT`) to the crash log, with any pipelines
/// currently being made and the title's last debug output, and best-effort
/// prints it (a full or closed stderr does not lose the log entry).
pub fn log_crash(text: &str) {
    xiaohu_core::logging::flush_on_termination();
    let text = format!(
        "{text}\n{}{}{}",
        in_flight_block(Some(current_thread_id())),
        title_output(),
        xiaohu_core::guests::remembered_crash_line()
    );
    append_to_log(&text);
    write_stderr_best_effort(&text);
}

fn current_thread_id() -> u32 {
    // SAFETY: plain Win32 query of the current thread's numeric ID.
    unsafe { GetCurrentThreadId() }
}

/// Lock-free snapshot of every non-empty pipeline/root-signature creation slot
/// formatted as `  being made: thread <id> [...] (...)` lines, followed by
/// active host D3D12 call markers (`  calling: thread <id> <Call>`) and, where
/// creations are traced, the last ones (`  begun before: thread <id> [...] (...)`).
fn in_flight_lines(faulting_thread: Option<u32>) -> Vec<String> {
    let mut lines = xiaohu_core::pipeline_in_flight::format_crash_lines(
        &xiaohu_core::pipeline_in_flight::IN_FLIGHT,
        faulting_thread,
    );
    lines.extend(xiaohu_core::host_call::format_crash_lines(faulting_thread));
    lines.extend(xiaohu_core::pipeline_in_flight::RECENT.format_crash_lines());
    lines
}

fn in_flight_block(faulting_thread: Option<u32>) -> String {
    let lines = in_flight_lines(faulting_thread);
    if lines.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for l in lines {
        out.push_str(&l);
        out.push('\n');
    }
    out
}

fn write_log_record(writer: &mut impl std::io::Write, now: u64, pid: u32, text: &str) {
    let record = format!("unix time {now}, process {pid}\n{text}\n");
    let _ = writer.write_all(record.as_bytes());
}

/// The crash log opened with a new record's first line in it, for a report
/// that is written line by line; [`append_to_log`] writes one at once.
fn begin_log_record() -> Option<std::fs::File> {
    let file = LOG.get()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file).ok()?;
    let _ = std::io::Write::write_all(&mut f, format!("unix time {now}, process {}\n", std::process::id()).as_bytes());
    Some(f)
}

fn append_to_log(text: &str) {
    let Some(file) = LOG.get() else { return };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let opened = std::fs::OpenOptions::new().create(true).append(true).open(file);
    if let Ok(mut f) = opened {
        write_log_record(&mut f, now, std::process::id(), text);
    }
}

/// The title's last lines of debug output, kept for crash reports.
static SAID: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
const SAID_LINES: usize = 8;

/// Keeps a line of the title's debug output for the next crash report.
pub fn note_title_output(line: &str) {
    if line.is_empty() {
        return;
    }
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.len() == SAID_LINES {
        said.pop_front();
    }
    said.push_back(line.to_owned());
}

/// The kept lines, one per report line; nothing if another thread holds
/// them (it may be the one that faulted).
fn title_output() -> String {
    let Ok(said) = SAID.try_lock() else {
        return String::new();
    };
    said.iter().map(|l| format!("  title said: {l}\n")).collect()
}

/// Installs the handlers; call once before running title code.
pub fn report_crashes() {
    // `set XIAOHU_STACKS_AT_KILL=1 && ...` in cmd stores `"1 "`.
    STACKS_AT_KILL.store(
        xiaohu_core::switch::on_either("XIAOHU_STACKS_AT_KILL", "VICTORY_STACKS_AT_KILL"),
        std::sync::atomic::Ordering::Relaxed,
    );
    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        unsafe { report_unhandled(info) };
        EXCEPTION_CONTINUE_SEARCH
    }
    // SAFETY: registers handlers that only read the exception they are
    // given; the title's own filter, once it sets one, takes the place of
    // ours and calls `report_unhandled` first.
    unsafe {
        AddVectoredExceptionHandler(0, Some(handler));
        SetUnhandledExceptionFilter(Some(filter));
    }
    crate::console_insn::configure();
    crate::console_insn::log_startup_features();
    crate::console_insn::start_stats_thread();
    #[cfg(feature = "diagnostics")]
    crate::tls_watch::install();
}

/// What the vectored handler reports as it happens.
const FATAL: [i32; 6] = [
    EXCEPTION_ACCESS_VIOLATION,
    EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_PRIV_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO,
    EXCEPTION_STACK_OVERFLOW,
    EXCEPTION_BREAKPOINT,
];

/// Console CPUs are Zen 2: titles use AMD-only instructions Intel CPUs
/// lack. Does their job instead: `clzero` (`0f 01 fc`) zeroes the 64-byte
/// line at `rax`; `monitorx`/`mwaitx` (`0f 01 fa`/`fb`) are wait hints, so
/// a spin loop around them works with mwaitx as a yield.
unsafe fn emulate_amd_only(info: *mut EXCEPTION_POINTERS) -> bool {
    // SAFETY: the system passes valid exception pointers. The faulting
    // instruction's first byte was readable when the CPU fetched it, and
    // with it the rest of its page; that it still is rests on the title
    // not unmapping or protecting code another of its threads is running
    // (as `console_insn::emulate`, which reads it first, rests on it).
    unsafe {
        let record = &*(*info).ExceptionRecord;
        let context = &mut *(*info).ContextRecord;
        if record.ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
            return false;
        }
        let code = context.Rip as *const u8;
        // Only bytes inside the faulting instruction's page are read, by
        // every form below: the next page may not be mapped, and an
        // instruction the CPU refused may be one byte long.
        let room = 0x1000 - (context.Rip as usize & 0xfff);
        let mut bytes = [0u8; 32];
        let n = room.min(bytes.len());
        std::ptr::copy_nonoverlapping(code, bytes.as_mut_ptr(), n);
        match bytes[..n] {
            [0x0f, 0x01, 0xfc, ..] => ((context.Rax & !63) as *mut u8).write_bytes(0, 64),
            [0x0f, 0x01, 0xfa, ..] => {}
            [0x0f, 0x01, 0xfb, ..] => std::thread::yield_now(),
            _ => {
                if let Some(pass) = clwb_loop(&bytes[..n])
                    && let Some(end) =
                        clwb_loop_end(*gpr(context, pass.base), *gpr(context, pass.limit))
                {
                    // A whole write-back loop in one exception (see `clwb_loop`).
                    let limit = *gpr(context, pass.limit);
                    *gpr(context, pass.base) = end;
                    let flags = cmp_flags(end, limit);
                    context.EFlags = context.EFlags & !CMP_FLAGS | flags;
                    context.Rip += pass.len as u64;
                    return true;
                }
                if let Some(len) = clwb_len(&bytes[..n]) {
                    // A write-back hint: the PC's memory is coherent, so it has nothing to do.
                    context.Rip += len as u64;
                    return true;
                }
                let Some(len) = sse4a_with_standin(
                    &bytes[..n],
                    &mut context.Anonymous.FltSave.XmmRegisters,
                    crate::console_insn::intel_standin_enabled(),
                ) else {
                    return false;
                };
                let rip = context.Rip as usize;
                context.Rip += len as u64;
                crate::console_insn::record_sse4a(rip);
                return true;
            }
        }
        context.Rip += 3;
    }
    true
}

/// `clwb m8` (`66 [rex] 0f ae /6`, a memory operand), which Intel CPUs before
/// Ice Lake lack: its length, or `None` for any other instruction or one
/// that does not end inside `code` (the bytes read of the faulting page).
fn clwb_len(code: &[u8]) -> Option<usize> {
    let at = if *code.get(1)? & 0xf0 == 0x40 { 2 } else { 1 };
    if *code.first()? != 0x66 || code.get(at..at + 2)? != [0x0f, 0xae] {
        return None;
    }
    let modrm = *code.get(at + 2)?;
    let (mode, rm) = (modrm >> 6, modrm & 7);
    if mode == 3 || (modrm >> 3) & 7 != 6 {
        return None;
    }
    let mut len = at + 3;
    let mut base = rm;
    if rm == 4 {
        base = *code.get(len)? & 7;
        len += 1;
    }
    len += match mode {
        0 if rm == 5 || (rm == 4 && base == 5) => 4,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    (len <= code.len()).then_some(len)
}

/// A `clwb` write-back loop as the title's compilers build it, one cache line a
/// pass (`base` and `limit` any registers):
///
/// ```text
/// top: clwb [base]
///      add  base, 0x40
///      cmp  base, limit
///      jbe  top
/// ```
///
/// An exception costs about a microsecond and the title writes back whole
/// buffers this way while it loads, so the loop is done in one: `clwb` has
/// nothing to do on the PC, `base` ends past `limit` as the last pass leaves it.
struct ClwbLoop {
    base: u8,
    limit: u8,
    /// Bytes from `clwb` to the instruction after `jbe`.
    len: usize,
}

/// The `base` a [`clwb_loop`] leaves when it ends without `add base, 0x40`
/// carrying past `u64::MAX`, or `None` if it would (the loop is then left to
/// the processor, its `clwb` done alone).
fn clwb_loop_end(base: u64, limit: u64) -> Option<u64> {
    let step = if base <= limit {
        ((limit - base) / 64 + 1).checked_mul(64)?
    } else {
        64
    };
    let end = base.checked_add(step)?;
    (end > limit).then_some(end)
}

fn clwb_loop(code: &[u8]) -> Option<ClwbLoop> {
    // clwb [base]: 66 [40|41] 0f ae, ModRM mod 00, reg 6, no SIB or displacement.
    let (rex, at) = match code.get(1)? {
        0x40 | 0x41 => (code[1], 2),
        _ => (0, 1),
    };
    if *code.first()? != 0x66 || code.get(at..at + 2)? != [0x0f, 0xae] {
        return None;
    }
    let modrm = *code.get(at + 2)?;
    let rm = modrm & 7;
    if modrm >> 6 != 0 || (modrm >> 3) & 7 != 6 || rm == 4 || rm == 5 {
        return None;
    }
    let base = rm | (rex & 1) << 3;
    // add base, 0x40: REX.W(+B) 83 /0 ib.
    let add = at + 3;
    if *code.get(add..add + 4)? != [0x48 | base >> 3, 0x83, 0xc0 | (base & 7), 0x40] {
        return None;
    }
    // cmp base, limit: REX.W 39 /r with base in r/m.
    let cmp = add + 4;
    let &[cmp_rex @ 0x48..=0x4f, 0x39, cmp_modrm] = code.get(cmp..cmp + 3)? else {
        return None;
    };
    if cmp_modrm >> 6 != 3 || (cmp_modrm & 7 | (cmp_rex & 1) << 3) != base {
        return None;
    }
    let limit = (cmp_modrm >> 3) & 7 | (cmp_rex & 4) << 1;
    // jbe top.
    let jump = cmp + 3;
    let len = jump + 2;
    if *code.get(jump)? != 0x76 || i64::from(*code.get(jump + 1)? as i8) != -(len as i64) {
        return None;
    }
    (limit != base).then_some(ClwbLoop { base, limit, len })
}

/// The general register numbered `n` as instructions encode it.
pub(crate) fn gpr(context: &mut CONTEXT, n: u8) -> &mut u64 {
    match n & 15 {
        0 => &mut context.Rax,
        1 => &mut context.Rcx,
        2 => &mut context.Rdx,
        3 => &mut context.Rbx,
        4 => &mut context.Rsp,
        5 => &mut context.Rbp,
        6 => &mut context.Rsi,
        7 => &mut context.Rdi,
        8 => &mut context.R8,
        9 => &mut context.R9,
        10 => &mut context.R10,
        11 => &mut context.R11,
        12 => &mut context.R12,
        13 => &mut context.R13,
        14 => &mut context.R14,
        _ => &mut context.R15,
    }
}

/// The status flags `cmp a, b` leaves (CF, PF, AF, ZF, SF, OF) as `EFLAGS` bits.
fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    u32::from(a < b)
        | u32::from((r as u8).count_ones().is_multiple_of(2)) << 2
        | (((a ^ b ^ r) >> 4) as u32 & 1) << 4
        | u32::from(r == 0) << 6
        | ((r >> 63) as u32) << 7
        | ((((a ^ b) & (a ^ r)) >> 63) as u32) << 11
}
pub(crate) const CMP_FLAGS: u32 = 0x8d5;

/// SSE4a's `extrq`/`insertq` (register forms, the only ones there are) on
/// the saved XMM registers; returns the instruction's length. When
/// `allow_standin` is true, also handles the test-only `#UD` stand-ins
/// (`0F 0B` for `0F 78`, `0F B9` for `0F 79`) installed by `XIAOHU_TEST_INTEL`.
pub(crate) fn sse4a_with_standin(
    code: &[u8],
    xmm: &mut [M128A; 16],
    allow_standin: bool,
) -> Option<usize> {
    let insn = crate::console_insn::decode_sse4a(code, allow_standin)?;
    let fields = if insn.immediate {
        insn.imm
    } else {
        // extrq reads its fields from src's low half, insertq from its high.
        let f = if !insn.is_insertq {
            xmm[insn.src].Low
        } else {
            xmm[insn.src].High as u64
        };
        (f as u8, (f >> 8) as u8)
    };
    let (n, at_bit) = (u32::from(fields.0 & 63), u32::from(fields.1 & 63));
    let bits = if n == 0 { 64 } else { n };
    let mask = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
    if !insn.is_insertq {
        let target = if insn.immediate { insn.src } else { insn.dst };
        xmm[target].Low = (xmm[target].Low >> at_bit) & mask;
    } else {
        let value = (xmm[insn.src].Low & mask) << at_bit;
        xmm[insn.dst].Low = xmm[insn.dst].Low & !(mask << at_bit) | value;
    }
    Some(insn.len)
}

/// Lock-free per-address rate limiter for repeated handled first-chance access
/// violations (e.g. SEH memory probes), keeping VEH overhead bounded without
/// taking any mutex inside the exception handler.
const FIRST_CHANCE_AV_SLOTS: usize = 8;
const FIRST_CHANCE_AV_LIMIT: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstChanceAction {
    Report,
    SuppressNotice,
    Suppress,
}

struct AvRateLimiter {
    addrs: [std::sync::atomic::AtomicU64; FIRST_CHANCE_AV_SLOTS],
    counts: [std::sync::atomic::AtomicU64; FIRST_CHANCE_AV_SLOTS],
}

impl AvRateLimiter {
    const fn new() -> Self {
        Self {
            addrs: [const { std::sync::atomic::AtomicU64::new(0) }; FIRST_CHANCE_AV_SLOTS],
            counts: [const { std::sync::atomic::AtomicU64::new(0) }; FIRST_CHANCE_AV_SLOTS],
        }
    }

    fn classify(&self, rip: u64) -> FirstChanceAction {
        use std::sync::atomic::Ordering;
        let key = if rip == 0 { u64::MAX } else { rip };
        for i in 0..FIRST_CHANCE_AV_SLOTS {
            let cur = self.addrs[i].load(Ordering::Acquire);
            let matched = if cur == key {
                true
            } else if cur == 0 {
                match self.addrs[i].compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => true,
                    Err(existing) => existing == key,
                }
            } else {
                false
            };
            if matched {
                let seen = self.counts[i].fetch_add(1, Ordering::Relaxed) + 1;
                return if seen <= FIRST_CHANCE_AV_LIMIT {
                    FirstChanceAction::Report
                } else if seen == FIRST_CHANCE_AV_LIMIT + 1 {
                    FirstChanceAction::SuppressNotice
                } else {
                    FirstChanceAction::Suppress
                };
            }
        }
        FirstChanceAction::Report
    }
}

static FIRST_CHANCE_AV_LIMITER: AvRateLimiter = AvRateLimiter::new();

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    if info.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: the system passes a valid EXCEPTION_POINTERS structure.
    let pointers = unsafe { &*info };
    if pointers.ExceptionRecord.is_null() || pointers.ContextRecord.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: both pointers were checked and come from the system, for the
    // exception being dispatched; nothing else uses the context meanwhile.
    if unsafe { crate::empty_reads::answer(&*pointers.ExceptionRecord, &mut *pointers.ContextRecord) } {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }

    // an instruction of the console's CPU this one lacks: emulated, the title goes on
    // SAFETY: the system passed a non-null exception record above.
    if unsafe { (*pointers.ExceptionRecord).ExceptionCode } == EXCEPTION_ILLEGAL_INSTRUCTION {
        // SAFETY: the faulting thread's context, for the exception being dispatched.
        let r = unsafe { crate::console_insn::emulate(&mut *(*info).ContextRecord) };
        if r != 0 {
            return r;
        }
    }
    // SAFETY: the system passes valid exception pointers.
    if unsafe { emulate_amd_only(info) } {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    // SAFETY: as above.
    let record = unsafe { &*(*info).ExceptionRecord };
    if FATAL.contains(&record.ExceptionCode) {
        let is_kill_write = writes_zero(record);
        let action = if record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION && !is_kill_write {
            FIRST_CHANCE_AV_LIMITER.classify(record.ExceptionAddress as usize as u64)
        } else {
            FirstChanceAction::Report
        };
        match action {
            FirstChanceAction::Report => {
                // SAFETY: as above.
                unsafe { report("first-chance exception", info, false) };
            }
            FirstChanceAction::SuppressNotice => {
                let at = record.ExceptionAddress as usize;
                write_stderr_best_effort(&format!(
                    "xiaohu: suppressing repeated first-chance access violations at {}\n",
                    locate(at)
                ));
            }
            FirstChanceAction::Suppress => {}
        }
        if is_kill_write && stacks_at_kill() {
            crate::stacks::dump_stacks();
        }
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// A write to address 0: how the title kills itself on purpose. Its
/// watchdog (`hooks::HEARTBEAT`) writes there 30 s after the frame loop
/// stops (`+0x23cf683`).
fn writes_zero(record: &windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD) -> bool {
    record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && record.NumberParameters >= 2
        && record.ExceptionInformation[0] == 1
        && record.ExceptionInformation[1] == 0
}

/// `XIAOHU_STACKS_AT_KILL` (alias `VICTORY_STACKS_AT_KILL`), read with the
/// shared switch words when the handlers are installed ([`report_crashes`]),
/// not inside the handler.
static STACKS_AT_KILL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `XIAOHU_STACKS_AT_KILL=1`: on the first such write, every other thread's
/// stack, to name what the frame loop was stuck in.
fn stacks_at_kill() -> bool {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    STACKS_AT_KILL.load(std::sync::atomic::Ordering::Relaxed)
        && !DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// Whether [`report_unhandled`] ran in this process.
static UNHANDLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether an unhandled exception was reported in this process: by the
/// filter installed here ([`report_crashes`]) or by the one that stands in
/// front of the title's own, as both report through [`report_unhandled`].
/// Never reset: a run that went on after such a report still counts as one
/// that crashed.
pub fn unhandled_reported() -> bool {
    UNHANDLED.load(std::sync::atomic::Ordering::Acquire)
}

/// For an unhandled-exception filter: reports the exception that is about
/// to end the process, and appends it to the crash log. From then on
/// [`unhandled_reported`] is true.
///
/// # Safety
/// `info` is null or comes from the system, for an exception being
/// dispatched on this thread. Null still marks the process as having
/// reported one; the report then says the pointers were null, and a dump,
/// if one is set up, is written without the exception's details.
pub unsafe fn report_unhandled(info: *const EXCEPTION_POINTERS) {
    UNHANDLED.store(true, std::sync::atomic::Ordering::Release);
    // SAFETY: null, or valid as the caller says; the record is read, not kept.
    let at = unsafe { info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) }.map_or(0, |r| r.ExceptionAddress as usize);
    let module = module_handle_and_offset(at).map_or_else(String::new, |(_, name, _)| name);
    xiaohu_core::pipeline_in_flight::crashed(current_thread_id(), &module);
    xiaohu_core::logging::flush_on_termination();
    // SAFETY: forwarded from the caller.
    unsafe { report("unhandled exception", info, true) };
}

/// The bytes at `at` as hex, as many as the longest x86 instruction (15),
/// but none past the end of `at`'s page: the next page may not be mapped.
/// For an instruction the CPU refused, they name it (`0f 01 fd` is
/// `rdpru`), which the address alone does not.
///
/// # Safety
/// `at`'s page is readable.
unsafe fn instruction_bytes(at: usize) -> String {
    let n = (0x1000 - (at & 0xfff)).min(15);
    // SAFETY: `n` bytes from `at` stay inside its page, which the caller
    // says is readable.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, n) };
    let hex: Vec<_> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    hex.join(" ")
}

/// Reads a `u32` only when `[at, at + 4)` is committed readable memory.
fn read_u32_if_readable(at: usize) -> Option<u32> {
    if at == 0 || !readable(at, size_of::<u32>()) {
        return None;
    }
    // SAFETY: `[at, at + 4)` is committed readable memory per `readable`.
    Some(unsafe { (at as *const u32).read_unaligned() })
}

/// Reads a `usize` only when `[at, at + size_of::<usize>())` is committed
/// readable memory.
pub(crate) fn read_usize_if_readable(at: usize) -> Option<usize> {
    if at == 0 || !readable(at, size_of::<usize>()) {
        return None;
    }
    // SAFETY: `[at, at + size_of::<usize>())` is committed readable memory per `readable`.
    Some(unsafe { (at as *const usize).read_unaligned() })
}

/// Reads a NUL-terminated byte string up to `max_len` bytes, checking
/// page-by-page with [`readable`] so short strings near page boundaries work
/// while dangling or unterminated pointers never fault inside the crash
/// handler.
fn read_cstr_if_readable(at: usize, max_len: usize) -> Option<String> {
    if at == 0 || max_len == 0 {
        return None;
    }
    let mut cur = at;
    let mut buf = Vec::new();
    while buf.len() < max_len {
        let remain = max_len - buf.len();
        let room_in_page = 0x1000 - (cur & 0xfff);
        let take = remain.min(room_in_page);
        if !readable(cur, take) {
            return None;
        }
        // SAFETY: `[cur, cur + take)` is committed readable memory per `readable`.
        let slice = unsafe { std::slice::from_raw_parts(cur as *const u8, take) };
        if let Some(nul) = slice.iter().position(|&b| b == 0) {
            buf.extend_from_slice(&slice[..nul]);
            return Some(String::from_utf8_lossy(&buf).into_owned());
        }
        buf.extend_from_slice(slice);
        cur = cur.checked_add(take)?;
    }
    Some(format!("{}...", String::from_utf8_lossy(&buf)))
}

/// Reads the title TLS slot for `index` and its `+0x180..+0x1d0` diagnostic
/// words only when both the TLS pointer slot and the block are readable.
fn read_tls_block_words(array: usize, index: u32) -> Option<(usize, [u64; 10])> {
    let slot = (array != 0)
        .then(|| {
            usize::try_from(index)
                .ok()
                .and_then(|i| i.checked_mul(size_of::<usize>()))
                .and_then(|off| array.checked_add(off))
        })
        .flatten()?;
    let block = read_usize_if_readable(slot)?;
    if block == 0 || block.checked_add(0x1D0).is_none() || !readable(block, 0x1D0) {
        return None;
    }
    let mut words = [0u64; 10];
    for (i, word) in words.iter_mut().enumerate() {
        // SAFETY: `[block, block + 0x1D0)` is committed readable memory per `readable`.
        *word = unsafe { ((block + 0x180 + i * 8) as *const u64).read_unaligned() };
    }
    Some((block, words))
}

/// MSVC's code for a C++ `throw`, and its magic first parameter.
const CPP_EXCEPTION: i32 = 0xE06D_7363_u32 as i32;
const CPP_MAGIC: usize = 0x1993_0520;

/// What a C++ throw threw: the decorated name of its type, then its value
/// where that names the cause (an integer, e.g. an HRESULT; a standard
/// exception's message).
///
/// # Safety
/// `p` are the parameters of a live MSVC throw (`p[0]` the magic).
unsafe fn thrown(p: &[usize]) -> Option<String> {
    if p.len() < 4 || p[0] != CPP_MAGIC || p[2] == 0 || p[3] == 0 {
        return None;
    }

    // A corrupted count must not make the crash handler walk an unbounded
    // array while the process is already failing.
    const MAX_CATCHABLE_TYPES: usize = 64;
    let rva = |at: usize| -> Option<usize> {
        let value = read_u32_if_readable(at)? as usize;
        (value != 0).then_some(value)
    };

    let types = p[3].checked_add(rva(p[2].checked_add(12)?)?)?;
    let count = read_u32_if_readable(types)? as usize;
    if count == 0 || count > MAX_CATCHABLE_TYPES {
        return None;
    }

    let name = |i: usize| -> Option<String> {
        let entry = types.checked_add(4usize.checked_add(i.checked_mul(4)?)?)?;
        let catchable = p[3].checked_add(rva(entry)?)?;
        let descriptor = p[3].checked_add(rva(catchable.checked_add(4)?)?)?;
        let at = descriptor.checked_add(16)?;
        read_cstr_if_readable(at, 256)
    };

    // Do not read the first entry until the array's count has been checked.
    let first = name(0)?;
    let value = match first.as_str() {
        // int, unsigned, long (HRESULT), unsigned long
        ".H" | ".I" | ".J" | ".K" if p[1] != 0 => {
            if let Some(value) = read_u32_if_readable(p[1]) {
                format!(" = {value:#010x}")
            } else {
                String::new()
            }
        }
        // std::exception keeps its message after the table pointer.
        _ if (0..count).any(|i| name(i).as_deref() == Some(".?AVexception@std@@")) => {
            if let Some(at) = (p[1] != 0).then(|| p[1].checked_add(size_of::<usize>())).flatten()
                && let Some(message) = read_usize_if_readable(at)
                && let Some(text) = read_cstr_if_readable(message, 512)
            {
                format!(": {text}")
            } else {
                String::new()
            }
        }
        _ => String::new(),
    };
    Some(format!("{first}{value}"))
}

fn access_violation_detail(
    record: &windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD,
) -> String {
    if record.NumberParameters < 2 {
        return format!(
            " (access violation details unavailable: {} exception parameter(s))",
            record.NumberParameters
        );
    }

    let p = record.ExceptionInformation;
    let kind = match p[0] {
        0 => "read",
        1 => "write",
        _ => "execute",
    };
    format!(" ({kind} {:#x}: {})", p[1], memory_at(p[1]))
}

/// # Safety
/// See [`report_unhandled`].
unsafe fn report(what: &str, info: *const EXCEPTION_POINTERS, to_file: bool) {
    if info.is_null() {
        let text = format!("xiaohu: {what}: null exception pointers\n");
        if to_file {
            append_to_log(&text);
        }
        eprint!("{text}");
        return;
    }
    // SAFETY: the system passes a valid EXCEPTION_POINTERS structure.
    let pointers = unsafe { &*info };
    if pointers.ExceptionRecord.is_null() || pointers.ContextRecord.is_null() {
        let text = format!("xiaohu: {what}: exception record or context is null\n");
        if to_file {
            append_to_log(&text);
        }
        eprint!("{text}");
        return;
    }
    // SAFETY: both pointers were checked above and come from the system.
    let (record, context) = unsafe { (&*pointers.ExceptionRecord, &*pointers.ContextRecord) };
    let code = record.ExceptionCode;
    let at = record.ExceptionAddress as usize;
    let p = record.ExceptionInformation;
    let detail = if code == EXCEPTION_ACCESS_VIOLATION {
        access_violation_detail(record)
    } else if code == CPP_EXCEPTION && record.NumberParameters >= 4 && p[0] == CPP_MAGIC {
        // SAFETY: the exception record has the four parameters required for an MSVC throw.
        match unsafe { thrown(&p) } {
            Some(thrown) => format!(" (C++ {thrown} thrown)"),
            None => " (C++ exception metadata unavailable)".into(),
        }
    } else if (code == EXCEPTION_ILLEGAL_INSTRUCTION || code == EXCEPTION_PRIV_INSTRUCTION) && readable(at, 1) {
        // SAFETY: `at`'s page is readable, checked above.
        format!(" (code {})", unsafe { instruction_bytes(at) })
    } else {
        String::new()
    };
    // Line by line (a fault while unwinding must not lose the lines before
    // it). What goes to the file goes there alone and is printed at the end:
    // the console may be full, or its lock held by the thread that faulted,
    // and then the print never returns.
    let mut text = String::new();
    let mut file = if to_file { begin_log_record() } else { None };
    let mut line = |l: String| {
        if !to_file {
            eprintln!("{l}");
            return;
        }
        if let Some(f) = &mut file {
            let _ = std::io::Write::write_all(f, format!("{l}\n").as_bytes());
        }
        text.push_str(&l);
        text.push('\n');
    };
    line(format!(
        "xiaohu: {what} {:#010x} at {}{detail}",
        code as u32,
        locate(at)
    ));
    // Said right under the address, where it is read first, and before the
    // frames: a fault while unwinding must not lose it.
    if to_file && let Some(lines) = known_end_lines(at) {
        for l in lines {
            line(l);
        }
    }
    if to_file && let Some(l) = crate::empty_reads::note() {
        line(l);
    }
    // A crash a refused commit may explain: the refusal and the system's
    // commit, with what the player can do, before the frames too.
    if to_file && let Some(note) = commit_note(record) {
        for l in note.lines() {
            line(l.to_owned());
        }
    }
    line(format!(
        "  rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rsp {:#x} rbp {:#x}",
        context.Rax,
        context.Rbx,
        context.Rcx,
        context.Rdx,
        context.Rsi,
        context.Rdi,
        context.Rsp,
        context.Rbp
    ));
    line(format!(
        "  r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}",
        context.R8,
        context.R9,
        context.R10,
        context.R11,
        context.R12,
        context.R13,
        context.R14,
        context.R15
    ));
    for (i, pc) in unwind(*context).into_iter().enumerate() {
        line(format!("  #{i:<2} {}", locate(pc as usize)));
    }
    for slot_line in in_flight_lines(Some(current_thread_id())) {
        line(slot_line);
    }
    // A breakpoint is a title assertion. One of them fires on a pointer
    // read from the thread's static block (the texture-request job's lists
    // at +0x188 to +0x1C8): the words
    // there say how wide the write that spoiled it was.
    if code as u32 == 0x8000_0003
        && let Some(index) = crate::tls::title_tls_index()
    {
        let array: usize;
        // SAFETY: the thread's TLS array pointer, a plain load.
        unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
        if let Some((block, words)) = read_tls_block_words(array, index) {
            let formatted: Vec<String> = words.iter().map(|w| format!("{w:#x}")).collect();
            line(format!(
                "  the title's thread-local block at {block:#x}, +0x180 to +0x1c8: {}",
                formatted.join(" ")
            ));
            #[cfg(feature = "diagnostics")]
            line(crate::tls_watch::at_assertion(block));
        }
    }
    // An access violation nobody handled: the faulting instruction (which
    // register it read through, without the reporter's disassembler) and
    // the memory the registers point at. A field of ours that was written
    // over (#3345: a vector's pointer and length) is told from a wild
    // pointer by the words beside it, which also show how wide the write
    // was. After the frames: a fault here loses none of them.
    if to_file && code == EXCEPTION_ACCESS_VIOLATION {
        if readable(at, 1) {
            // SAFETY: the instruction's page is readable, checked above.
            line(format!("  code {}", unsafe { instruction_bytes(at) }));
        }
        let registers = [
            ("rax", context.Rax),
            ("rbx", context.Rbx),
            ("rcx", context.Rcx),
            ("rdx", context.Rdx),
            ("rsi", context.Rsi),
            ("rdi", context.Rdi),
            ("r8", context.R8),
            ("r9", context.R9),
            ("r10", context.R10),
            ("r11", context.R11),
            ("r12", context.R12),
            ("r13", context.R13),
            ("r14", context.R14),
            ("r15", context.R15),
        ];
        let mut shown: Vec<usize> = Vec::new();
        for (name, value) in registers {
            let value = value as usize;
            // (Registers that hold the same pointer, or one a few fields
            // on, are shown once.)
            if shown.iter().any(|s| value.abs_diff(*s) < WORDS_BEFORE * 8) {
                continue;
            }
            if let Some(words) = words_near(value) {
                shown.push(value);
                line(format!("  {name} -> {words}"));
            }
        }
    }
    if to_file {
        // What earlier looks found of other programs' modules: a look now would
        // ask Windows' loader, which a hung thread may hold, and never return.
        let ending = format!("{}{}", title_output(), xiaohu_core::guests::remembered_crash_line());
        end_report(file.as_mut(), &text, &ending, write_stderr_best_effort);
    }
}

/// Ends a crash report whose lines `text` are in the `file` already: the
/// `ending` and the empty line after a record go there first, and only then
/// is all of it given to `print`. A console that is full, or whose lock the
/// thread that faulted holds, may never come back.
fn end_report(
    file: Option<&mut impl std::io::Write>,
    text: &str,
    ending: &str,
    print: impl FnOnce(&str),
) {
    if let Some(file) = file {
        write_best_effort(file, &format!("{ending}\n"));
    }
    print(&format!("{text}{ending}"));
}

/// Words listed below and in all around a register's value ([`words_near`]).
const WORDS_BEFORE: usize = 4;
const WORDS_NEAR: usize = 16;

/// Whether `len` bytes at `address` are committed memory that reads do not
/// fault on (no guard page, some access), by the address space's
/// bookkeeping: nothing at `address` is read.
fn readable(address: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    let Some(end) = address.checked_add(len) else {
        return false;
    };
    let mut at = address;
    while at < end {
        // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: reads the address space's bookkeeping, not `at` itself.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0
            || info.State != MEM_COMMIT
            || info.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
            || info.Protect & 0xff == 0
        {
            return false;
        }
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at {
            return false;
        }
        at = next;
    }
    true
}

/// The [`WORDS_NEAR`] 8-byte words around `address`, from [`WORDS_BEFORE`]
/// words below it (the address taken down to a word), as hex after the
/// address of the first: for a register of a crash report. None for a value
/// that is no pointer to data (a small number, memory that is not there or
/// not readable, an image's pages: code and constants say nothing here).
fn words_near(address: usize) -> Option<String> {
    let start = (address & !7).checked_sub(WORDS_BEFORE * 8)?;
    if start < 0x1_0000 || !readable(start, WORDS_NEAR * 8) || module_of(address).is_some() {
        return None;
    }
    let mut words = Vec::with_capacity(WORDS_NEAR);
    for i in 0..WORDS_NEAR {
        // SAFETY: the words are readable memory, checked above.
        let word = unsafe { ((start + i * 8) as *const u64).read_volatile() };
        words.push(format!("{word:x}"));
    }
    Some(format!("{start:#x}: {}", words.join(" ")))
}

/// Return addresses of the faulting thread's frames, from the faulting
/// instruction up, by the unwind data of each image (the Windows loader
/// registered it for title images too). Code without unwind data (our
/// thunks, leaf functions) is taken to have its return address at `rsp`.
pub(crate) fn unwind(context: CONTEXT) -> Vec<u64> {
    let (mut low, mut high) = (0, 0);
    // SAFETY: writes the current thread's stack bounds.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    unwind_into(context, low, high, &mut frames);
    frames
}

/// A `CONTEXT` at the 16-byte alignment the unwind and capture functions need.
#[repr(C, align(16))]
pub(crate) struct Aligned16(pub(crate) CONTEXT);

/// [`unwind`] for any thread of the process, its stack being `low..high`;
/// pushes no more than `MAX_FRAMES`, so it does not allocate when `frames`
/// has that capacity (another thread may be suspended holding the heap).
pub(crate) fn unwind_into(context: CONTEXT, low: usize, high: usize, frames: &mut Vec<u64>) {
    // `RtlVirtualUnwind` writes the context with 16-byte aligned stores, and
    // windows-sys declares `CONTEXT` without that alignment: a by-value copy on
    // the stack can land 8 bytes off and fault (seen in a debug build).
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    while frames.len() < MAX_FRAMES {
        // Stop where reading the stack would fault inside this handler.
        let rsp = context.Rsp as usize;
        if !word_inside(rsp, low, high) {
            break;
        }
        let (entry, image, pc) = function_at(context.Rip, frames.len() > 1);
        if entry.is_null() {
            // SAFETY: `rsp` is inside this thread's stack.
            context.Rip = unsafe { (rsp as *const u64).read() };
            context.Rsp += 8;
        } else {
            // A function that keeps a frame register is unwound through it:
            // RtlVirtualUnwind reads the stack at that register. Walking a
            // thread that was stopped anywhere (`stacks::dump_stacks`), the
            // register can hold anything, and the read faulted inside ntdll.
            // Stop where it does not point into this thread's stack.
            // SAFETY: `entry` is the table entry the lookup gave for `image`.
            let (number, offset) = unsafe { frame_register(image, entry) };
            if number != 0 && !frame_inside(register(context, number) as usize, offset, low, high) {
                break;
            }
            let (mut data, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`; the context is our copy.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    pc,
                    entry,
                    context,
                    &mut data,
                    &mut frame,
                    null_mut(),
                )
            };
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// Whether the 8 bytes at `rsp` lie in `low..high`. A spoiled stack pointer
/// near the top of the address space must not wrap into looking right.
fn word_inside(rsp: usize, low: usize, high: usize) -> bool {
    rsp >= low && rsp.checked_add(8).is_some_and(|end| end <= high)
}

/// The function table entry for the frame at `rip`, its image, and the
/// address to unwind from. `called`: `rip` is a return address (every frame
/// but the first). A call that never returns can be the last instruction of
/// its function: the return address is then past the function's end, in no
/// function or at the start of the next one, whose unwind data is the wrong
/// one. The byte before it is in the call.
fn function_at(rip: u64, called: bool) -> (*mut IMAGE_RUNTIME_FUNCTION_ENTRY, u64, u64) {
    let lookup = |pc: u64| {
        let mut image = 0;
        // SAFETY: looks up the function table entry covering `pc`, if any.
        let entry = unsafe { RtlLookupFunctionEntry(pc, &mut image, null_mut()) };
        (entry, image, pc)
    };
    let found = lookup(rip);
    let (entry, image, _) = found;
    // SAFETY: a non-null `entry` is a table entry the system knows.
    let begins_here = !entry.is_null() && image + u64::from(unsafe { (*entry).BeginAddress }) == rip;
    if called && rip != 0 && (entry.is_null() || begins_here) {
        let caller = lookup(rip - 1);
        if !caller.0.is_null() {
            return caller;
        }
    }
    found
}

/// The number of the register `entry`'s function keeps its frame in (0:
/// none), and how far above the stack pointer of its set-up that register
/// points: the fourth byte of its unwind information, the distance in units
/// of 16 bytes.
///
/// # Safety
/// `entry` is what the system's lookup gave for `image`.
unsafe fn frame_register(image: u64, entry: *const IMAGE_RUNTIME_FUNCTION_ENTRY) -> (u8, usize) {
    // SAFETY: the entry's unwind information lies in its image.
    let byte = unsafe {
        let info = image as usize + (*entry).Anonymous.UnwindInfoAddress as usize;
        (info as *const u8).add(3).read()
    };
    (byte & 0x0F, usize::from(byte >> 4) * 16)
}

/// Whether a frame register's value and the stack pointer it stands for,
/// `offset` bytes below, both lie in `low..high`: `RtlVirtualUnwind` reads
/// the stack from the lower one up.
fn frame_inside(value: usize, offset: usize, low: usize, high: usize) -> bool {
    value < high && value.checked_sub(offset).is_some_and(|at| word_inside(at, low, high))
}

/// The general register an unwind code numbers `n` (0 rax .. 15 r15).
fn register(context: &CONTEXT, n: u8) -> u64 {
    match n {
        1 => context.Rcx,
        2 => context.Rdx,
        3 => context.Rbx,
        4 => context.Rsp,
        5 => context.Rbp,
        6 => context.Rsi,
        7 => context.Rdi,
        8 => context.R8,
        9 => context.R9,
        10 => context.R10,
        11 => context.R11,
        12 => context.R12,
        13 => context.R13,
        14 => context.R14,
        15 => context.R15,
        _ => context.Rax,
    }
}

/// [`unwind_into`] over a copy of a thread's stack: `copy` holds the bytes
/// from `context.Rsp` up (`len` of them, then zeros), taken while the
/// thread was suspended. Every address the unwind data makes it read is
/// then in the copy, never in a live stack the thread may have grown or
/// left (walking live threads read reserved stack pages and faulted).
/// Registers that point into the copied range are moved into the copy; a
/// frame register that points elsewhere ends the walk.
pub(crate) fn unwind_copy(context: CONTEXT, copy: &[u8], len: usize, frames: &mut Vec<u64>) {
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    let (real_lo, buf_lo) = (context.Rsp as usize, copy.as_ptr() as usize);
    let (real_hi, buf_hi) = (real_lo + len, buf_lo + len);
    let moved = |x: u64| -> u64 {
        let x = x as usize;
        (if x >= real_lo && x < real_hi { x - real_lo + buf_lo } else { x }) as u64
    };
    let move_all = |c: &mut CONTEXT| {
        for r in [
            &mut c.Rbx, &mut c.Rbp, &mut c.Rsi, &mut c.Rdi, &mut c.R12, &mut c.R13, &mut c.R14,
            &mut c.R15,
        ] {
            *r = moved(*r);
        }
    };
    context.Rsp = buf_lo as u64;
    move_all(context);
    while frames.len() < MAX_FRAMES {
        let rsp = context.Rsp as usize;
        if !word_inside(rsp, buf_lo, buf_hi) {
            break;
        }
        let (entry, image, pc) = function_at(context.Rip, frames.len() > 1);
        if entry.is_null() {
            // SAFETY: `rsp` is inside the copy.
            context.Rip = unsafe { (rsp as *const u64).read_unaligned() };
            context.Rsp += 8;
        } else {
            // SAFETY: as in `unwind_into`.
            let (number, offset) = unsafe { frame_register(image, entry) };
            if number != 0 {
                let register = match number {
                    1 => &mut context.Rcx,
                    2 => &mut context.Rdx,
                    3 => &mut context.Rbx,
                    5 => &mut context.Rbp,
                    6 => &mut context.Rsi,
                    7 => &mut context.Rdi,
                    8 => &mut context.R8,
                    9 => &mut context.R9,
                    10 => &mut context.R10,
                    11 => &mut context.R11,
                    12 => &mut context.R12,
                    13 => &mut context.R13,
                    14 => &mut context.R14,
                    15 => &mut context.R15,
                    _ => break,
                };
                *register = moved(*register);
                if !frame_inside(*register as usize, offset, buf_lo, buf_hi) {
                    break;
                }
            }
            let (mut data, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`; the context is our copy and
            // its stack registers point into `copy`, whose zeros after `len`
            // take reads past the frames copied.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    pc,
                    entry,
                    context,
                    &mut data,
                    &mut frame,
                    null_mut(),
                )
            };
            move_all(context);
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// The first `len` UTF-16 units of `buf`, clamped to `buf`'s length.
/// `GetModuleFileNameW`'s contract says `len` never exceeds the buffer, but a
/// crash reporter must never panic: an unexpected `len` is clamped instead of
/// indexing out of range.
fn path_name(buf: &[u16], len: usize) -> &[u16] {
    &buf[..len.min(buf.len())]
}

/// `module+rva`, or the bare address.
pub fn locate(address: usize) -> String {
    module_of(address).unwrap_or_else(|| format!("{address:#x}"))
}

fn module_of(address: usize) -> Option<String> {
    let (module, name, rva) = module_handle_and_offset(address)?;
    // For frames in our own executable, also report the function's start RVA
    // and offset within the function from the PE unwind table.
    // SAFETY: `GetModuleHandleW(null)` returns the current executable's handle.
    let self_mod =
        unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) };
    if !self_mod.is_null() && module == self_mod {
        let mut image = 0u64;
        // SAFETY: looks up the PE RUNTIME_FUNCTION entry covering `address`.
        let entry = unsafe { RtlLookupFunctionEntry(address as u64, &mut image, null_mut()) };
        if !entry.is_null() && image == module as u64 {
            // SAFETY: `entry` is non-null and points into the mapped PE unwind table.
            let begin = unsafe { (*entry).BeginAddress as usize };
            if rva >= begin {
                return Some(format!("{name}+{rva:#x} (fn {begin:#x}+{:#x})", rva - begin));
            }
        }
    }
    Some(format!("{name}+{rva:#x}"))
}

/// The module handle, file name, and offset in the module `address` is in.
pub(crate) fn module_handle_and_offset(address: usize) -> Option<(HMODULE, String, usize)> {
    let mut module: HMODULE = std::ptr::null_mut();
    // SAFETY: looks up the module containing `address`; no reference taken.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    if found == 0 {
        return None;
    }
    let mut path = [0u16; 260];
    // SAFETY: `module` is a loaded module; the buffer length is passed.
    let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
    let path = String::from_utf16_lossy(path_name(&path, len as usize));
    let name = path.rsplit('\\').next().unwrap_or(&path);
    Some((module, name.to_owned(), address - module as usize))
}

/// The file name of the module `address` is in, and the address's offset
/// in it.
fn module_and_offset(address: usize) -> Option<(String, usize)> {
    let (_, name, rva) = module_handle_and_offset(address)?;
    Some((name, rva))
}

/// For an end of the title whose cause is known (`hooks::known_end`), the
/// report's lines that say it, for the user who reads the address and would
/// otherwise look it up in the troubleshooting page.
fn known_end_lines(at: usize) -> Option<[String; 2]> {
    let (image, rva) = module_and_offset(at)?;
    let end = crate::hooks::known_end(&image, rva)?;
    Some([
        format!("  known cause: {}", end.cause),
        format!(
            "  what helps: {} (docs/troubleshooting-and-crashes.md, +{rva:#x})",
            end.what_helps
        ),
    ])
}

/// The commit note ([`xiaohu_core::commit::format_crash_note`]) for the
/// exception `record`, when a refused commit may explain it
/// ([`commit_may_explain`]).
fn commit_note(record: &windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD) -> Option<String> {
    let failure = xiaohu_core::commit::last_failure();
    let recorded_limit = failure.is_some_and(|f| xiaohu_core::commit::is_commitment_limit_code(Some(f.os_error)));
    let reserved = record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && record.NumberParameters >= 2
        && reserved_uncommitted(record.ExceptionInformation[1]);
    if !commit_may_explain(record.ExceptionCode, reserved, recorded_limit) {
        return None;
    }
    xiaohu_core::commit::format_crash_note(failure, xiaohu_core::commit::system_commit_mib())
}

/// Whether a refused commit may explain an exception of `code`: one was
/// recorded in this run, the access hit memory reserved but never committed
/// (`reserved_target`: an allocation whose commit failed), or a stack could
/// not grow (a stack overflow is also what a refused commit of the next
/// stack page raises).
fn commit_may_explain(code: i32, reserved_target: bool, recorded: bool) -> bool {
    recorded || code == EXCEPTION_STACK_OVERFLOW || (code == EXCEPTION_ACCESS_VIOLATION && reserved_target)
}

/// The address space's record of the region holding `address`, or `None`
/// above the process's address space.
fn query(address: usize) -> Option<windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: reads the address space's bookkeeping, not `address` itself.
    let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
    (n != 0).then_some(info)
}

/// Whether `address` is memory reserved but never committed.
fn reserved_uncommitted(address: usize) -> bool {
    query(address).is_some_and(|info| only_reserved(&info))
}

/// Whether what [`query`] answered is memory reserved and not committed.
fn only_reserved(info: &windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION) -> bool {
    info.State == windows_sys::Win32::System::Memory::MEM_RESERVE
}

/// What is at `address`, for an access violation there: nothing, memory
/// reserved but never committed, a guard page, or the protection the access
/// broke (with the module, for an image's pages). Each points at a different
/// cause: a wild pointer, an allocation whose commit failed, a stack
/// overrun, a write to code or constants.
fn memory_at(address: usize) -> String {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_IMAGE, MEM_RESERVE, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
    };
    let Some(info) = query(address) else {
        // Above the process's address space: Windows reports a
        // non-canonical address as all ones.
        return "outside the address space".into();
    };
    let protect = match info.State {
        MEM_FREE => return "nothing mapped there".into(),
        MEM_RESERVE => return "reserved, never committed".into(),
        _ if info.Protect & PAGE_GUARD != 0 => return "a guard page".into(),
        _ => match info.Protect & 0xff {
            PAGE_NOACCESS => "no access".into(),
            PAGE_READONLY => "read-only".into(),
            PAGE_READWRITE => "read-write".into(),
            PAGE_WRITECOPY => "copy-on-write".into(),
            PAGE_EXECUTE => "execute-only".into(),
            PAGE_EXECUTE_READ => "read-execute".into(),
            PAGE_EXECUTE_READWRITE => "read-write-execute".into(),
            PAGE_EXECUTE_WRITECOPY => "copy-on-write, executable".into(),
            _ => format!("protection {:#x}", info.Protect),
        },
    };
    match module_of(address) {
        Some(module) if info.Type == MEM_IMAGE => format!("{protect}, in {module}"),
        _ => protect,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C, align(8))]
    struct ThrowStorage([u8; 128]);

    fn put_u32(storage: &mut ThrowStorage, offset: usize, value: u32) {
        // SAFETY: callers use offsets within the 128-byte test buffer.
        unsafe {
            storage
                .0
                .as_mut_ptr()
                .add(offset)
                .cast::<u32>()
                .write_unaligned(value);
        }
    }

    #[test]
    fn words_near_lists_the_words_around_a_pointer_and_nothing_for_a_number() {
        let words: Vec<u64> = (0..32).map(|i| 0xA000 + i).collect();
        let at = words.as_ptr() as usize + 8 * 8;
        // From four words below, sixteen words; an address inside a word
        // is taken down to it.
        let want: Vec<String> = words[4..20].iter().map(|w| format!("{w:x}")).collect();
        let want = format!("{:#x}: {}", at - 32, want.join(" "));
        assert_eq!(words_near(at).as_deref(), Some(want.as_str()));
        assert_eq!(words_near(at + 3).as_deref(), Some(want.as_str()));
        // A vector's pointer and length written over, as in #3345: the
        // zero and the all-ones stand beside their neighbours.
        let spoiled = [7u64, 0x40, 0, u64::MAX, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let listed = words_near(spoiled.as_ptr() as usize + 4 * 8).unwrap();
        assert!(listed.contains(": 7 40 0 ffffffffffffffff 9 0 "), "{listed}");
        // Not pointers to data: small numbers, an address with nothing
        // mapped, the top of the address space, code.
        for number in [0usize, 4, 0x5f, 0x17ed, usize::MAX - 3, usize::MAX] {
            assert_eq!(words_near(number), None, "{number:#x}");
        }
        assert_eq!(words_near(words_near as fn(usize) -> Option<String> as usize), None);
    }

    #[test]
    fn readable_is_false_for_memory_that_is_not_there() {
        let word = 5u64;
        assert!(readable(std::ptr::from_ref(&word) as usize, 8));
        assert!(!readable(0, 1));
        assert!(!readable(usize::MAX - 7, 16));
        // SAFETY: reserves (does not commit) a page, released below.
        let reserved = unsafe {
            windows_sys::Win32::System::Memory::VirtualAlloc(
                std::ptr::null(),
                0x1000,
                windows_sys::Win32::System::Memory::MEM_RESERVE,
                windows_sys::Win32::System::Memory::PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(reserved, 0);
        assert!(!readable(reserved, 8));
        assert_eq!(words_near(reserved + 0x100), None);
        // SAFETY: the reservation made above.
        unsafe {
            windows_sys::Win32::System::Memory::VirtualFree(
                reserved as *mut _,
                0,
                windows_sys::Win32::System::Memory::MEM_RELEASE,
            )
        };
    }

    #[test]
    fn a_commit_note_is_for_crashes_a_refused_commit_may_explain() {
        // A refusal recorded explains any exception.
        for code in [EXCEPTION_ACCESS_VIOLATION, EXCEPTION_STACK_OVERFLOW, EXCEPTION_BREAKPOINT] {
            assert!(commit_may_explain(code, false, true), "{code:#x}");
        }
        // With none: a stack overflow, or an access to reserved memory.
        assert!(commit_may_explain(EXCEPTION_STACK_OVERFLOW, false, false));
        assert!(commit_may_explain(EXCEPTION_ACCESS_VIOLATION, true, false));
        // Not a wild pointer into unmapped or committed memory, nor another
        // exception whose address happens to be reserved.
        assert!(!commit_may_explain(EXCEPTION_ACCESS_VIOLATION, false, false));
        assert!(!commit_may_explain(EXCEPTION_BREAKPOINT, true, false));
        assert!(!commit_may_explain(EXCEPTION_ILLEGAL_INSTRUCTION, false, false));
    }

    #[test]
    fn reserved_uncommitted_tells_a_reservation_from_committed_and_free_memory() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_FREE, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: reserves two pages, released below; the second is committed.
        let reserved = unsafe { VirtualAlloc(std::ptr::null(), 0x2000, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(reserved, 0);
        // SAFETY: the second page of the reservation above.
        let committed = unsafe { VirtualAlloc((reserved + 0x1000) as *const _, 0x1000, MEM_COMMIT, PAGE_READWRITE) };
        assert!(!committed.is_null());
        assert!(reserved_uncommitted(reserved + 0x10));
        assert_eq!(memory_at(reserved + 0x10), "reserved, never committed");
        assert!(!reserved_uncommitted(reserved + 0x1010), "a committed page");
        let local = 0u64;
        assert!(!reserved_uncommitted(std::ptr::from_ref(&local) as usize), "the stack's committed page");
        assert!(!reserved_uncommitted(usize::MAX - 7), "outside the address space");
        // SAFETY: the reservation made above.
        assert_ne!(unsafe { VirtualFree(reserved as *mut _, 0, MEM_RELEASE) }, 0);
        // Another test may be given the released address before it is asked
        // about: then the next one is tried. One answer is both checked to
        // say free and judged, so nothing can come in between.
        let free = (0..100).find_map(|_| {
            // SAFETY: a reservation of this test's own, released at once.
            let at = unsafe { VirtualAlloc(std::ptr::null(), 0x2000, MEM_RESERVE, PAGE_READWRITE) };
            assert!(!at.is_null());
            // SAFETY: the reservation just made.
            assert_ne!(unsafe { VirtualFree(at, 0, MEM_RELEASE) }, 0);
            query(at as usize + 0x10).filter(|info| info.State == MEM_FREE)
        });
        assert!(!only_reserved(&free.expect("a released address nobody took")), "released: free now");
    }

    #[test]
    fn access_violation_without_two_parameters_has_no_memory_detail() {
        let mut record: windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD =
            // SAFETY: EXCEPTION_RECORD is a C record; zero is a valid empty value.
            unsafe { std::mem::zeroed() };
        for count in [0, 1] {
            record.NumberParameters = count;
            assert_eq!(
                access_violation_detail(&record),
                format!(" (access violation details unavailable: {count} exception parameter(s))")
            );
        }
    }

    #[test]
    fn thrown_rejects_null_throw_metadata() {
        let parameters = [CPP_MAGIC, 0, 0, 0];
        assert_eq!(unsafe { thrown(&parameters) }, None);
    }

    #[test]
    fn thrown_rejects_empty_catchable_type_array() {
        let mut storage = ThrowStorage([0; 128]);
        let base = storage.0.as_mut_ptr() as usize;
        put_u32(&mut storage, 12, 32); // ThrowInfo::pCatchableTypeArray RVA.
        put_u32(&mut storage, 32, 0); // Empty catchable type array.
        let parameters = [CPP_MAGIC, 0, base, base];

        assert_eq!(unsafe { thrown(&parameters) }, None);
    }

    #[test]
    fn thrown_handles_null_std_exception_object() {
        let mut storage = ThrowStorage([0; 128]);
        let base = storage.0.as_mut_ptr() as usize;
        put_u32(&mut storage, 12, 32); // ThrowInfo::pCatchableTypeArray RVA.
        put_u32(&mut storage, 32, 1); // One catchable type.
        put_u32(&mut storage, 36, 48); // CatchableType RVA.
        put_u32(&mut storage, 52, 64); // TypeDescriptor RVA.
        let name = b".?AVexception@std@@\0";
        // SAFETY: the name and its NUL terminator fit in the test buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                storage.0.as_mut_ptr().add(80),
                name.len(),
            );
        }
        let parameters = [CPP_MAGIC, 0, base, base];

        assert_eq!(
            unsafe { thrown(&parameters) },
            Some(".?AVexception@std@@".into())
        );
    }
}


#[cfg(test)]
mod handler_tests {
    use super::*;

    #[test]
    fn handler_ignores_null_exception_pointers() {
        assert_eq!(
            unsafe { handler(std::ptr::null_mut()) },
            EXCEPTION_CONTINUE_SEARCH
        );
    }
}


#[cfg(test)]
mod handler_record_tests {
    use super::*;

    #[test]
    fn handler_ignores_missing_record_or_context() {
        let mut record: windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD =
            // SAFETY: EXCEPTION_RECORD is a C record; zero is a valid empty value.
            unsafe { std::mem::zeroed() };
        let mut context: CONTEXT =
            // SAFETY: CONTEXT is a C record; zero is a valid empty value.
            unsafe { std::mem::zeroed() };

        let mut pointers = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: std::ptr::null_mut(),
        };
        assert_eq!(
            unsafe { handler(&mut pointers) },
            EXCEPTION_CONTINUE_SEARCH
        );

        pointers.ExceptionRecord = std::ptr::null_mut();
        pointers.ContextRecord = &mut context;
        assert_eq!(
            unsafe { handler(&mut pointers) },
            EXCEPTION_CONTINUE_SEARCH
        );
    }

    #[test]
    fn a_caught_panic_is_not_told_as_a_crash() {
        use std::sync::atomic::{AtomicU32, Ordering};
        const CHILD: &str = "TEST_XIAOHU_CAUGHT_PANIC";
        static TOLD: AtomicU32 = AtomicU32::new(0);
        fn tell(_: u32, _: &str) {
            TOLD.fetch_add(1, Ordering::Relaxed);
        }
        // The hook is the whole process's: in one of its own.
        if std::env::var_os(CHILD).is_none() {
            let name = std::thread::current().name().unwrap().to_owned();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "{stdout}"
            );
            return;
        }
        let log = std::env::temp_dir().join(format!("xiaohu-caught-{}.txt", std::process::id()));
        log_crashes_to(log.clone());
        xiaohu_core::pipeline_in_flight::on_crash(tell);
        assert!(std::panic::catch_unwind(|| panic!("(a test's own panic)")).is_err());
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_file(&log);
        assert!(said.contains("a test's own panic"), "it is in the crash log: {said:?}");
        assert_eq!(TOLD.load(Ordering::Relaxed), 0);
        // What Rust says as it ends the program for one that cannot unwind.
        assert!(ends_the_program("thread 'x' panicked at a.rs:1:1:\npanic in a function that cannot unwind"));
        assert!(!ends_the_program("thread 'x' panicked at a.rs:1:1:\nindex out of bounds"));
    }

    #[test]
    fn in_flight_block_formats_active_slots_and_clears() {
        use xiaohu_core::pipeline_in_flight::{IN_FLIGHT, Kind, ShaderRef, Stage, parse_hex16};

        let tid = current_thread_id();
        let vs = ShaderRef {
            stage: Stage::Vertex,
            hash: parse_hex16("1a2b3c4d5e6f7081"),
            replaced: false,
        };
        let ps = ShaderRef {
            stage: Stage::Pixel,
            hash: parse_hex16("9a8b7c6d5e4f3021"),
            replaced: true,
        };
        let guard = IN_FLIGHT.enter(tid, Kind::Pipeline, &[vs, ps], 42);
        let block = in_flight_block(Some(tid));
        let expected_prefix = format!(
            "  being made: thread {tid} [vertex 1a2b3c4d5e6f7081, pixel 9a8b7c6d5e4f3021 (replacement)] (faulting, pipelines created: "
        );
        assert!(
            block.starts_with(&expected_prefix),
            "unexpected crash block: {block:?}"
        );
        drop(guard);
        assert!(
            !in_flight_block(Some(tid)).contains("1a2b3c4d5e6f7081"),
            "cleared slot remained in crash block"
        );
    }
}

#[cfg(test)]
mod clwb_loop_tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;

    #[repr(align(32))]
    struct AlignedCode([u8; 32]);

    #[repr(align(16))]
    struct AlignedContext(CONTEXT);

    /// `base` and `limit` through one exception at the loop: the bytes
    /// stepped over and `base` after.
    fn run_loop(base: u64, limit: u64) -> (u64, u64) {
        // clwb [rax]; add rax, 0x40; cmp rax, rdx; jbe -13
        let mut code = AlignedCode([0xcc; 32]);
        let loop_bytes = [
            0x66, 0x0f, 0xae, 0x30, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x76, 0xf3,
        ];
        code.0[..loop_bytes.len()].copy_from_slice(&loop_bytes);

        let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        record.ExceptionCode = EXCEPTION_ILLEGAL_INSTRUCTION;

        let mut ctx = AlignedContext(unsafe { std::mem::zeroed() });
        ctx.0.Rip = code.0.as_ptr() as u64;
        ctx.0.Rax = base;
        ctx.0.Rdx = limit;

        let mut ptrs = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: &mut ctx.0,
        };

        assert!(unsafe { emulate_amd_only(&mut ptrs) });
        (ctx.0.Rip - code.0.as_ptr() as u64, ctx.0.Rax)
    }

    /// A loop whose last `add` would carry past `u64::MAX` is not done in
    /// one (the processor would go round again from a small `base`): its
    /// `clwb` alone is stepped over and the processor runs the rest.
    #[test]
    fn clwb_loop_does_not_overflow_near_u64_max() {
        assert_eq!(run_loop(0x1000, 0x1080), (13, 0x10c0));
        assert_eq!(run_loop(0x10c0, 0x1080), (13, 0x1100));
        assert_eq!(run_loop(0, u64::MAX - 63), (4, 0));
        assert_eq!(run_loop(0, u64::MAX - 10), (4, 0));
        assert_eq!(run_loop(u64::MAX - 16, 0x100), (4, u64::MAX - 16));
    }

    /// One exception at the last `code.len()` bytes of a page whose next
    /// page is reserved and not committed: whether it was emulated, and the
    /// bytes stepped over. A read past the page would fault here.
    fn at_page_end(code: &[u8]) -> (bool, u64) {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: two pages reserved, the first committed; released below.
        let pages = unsafe { VirtualAlloc(std::ptr::null(), 0x2000, MEM_RESERVE, PAGE_NOACCESS) } as *mut u8;
        assert!(!pages.is_null());
        // SAFETY: the first page of the reservation.
        assert!(!unsafe { VirtualAlloc(pages.cast(), 0x1000, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        // SAFETY: inside the committed page.
        let start = unsafe { pages.add(0x1000 - code.len()) };
        // SAFETY: as above, `code.len()` bytes to the page's end.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), start, code.len()) };

        // SAFETY: plain data, for which all zeros is a value.
        let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        record.ExceptionCode = EXCEPTION_ILLEGAL_INSTRUCTION;
        // SAFETY: as above.
        let mut ctx = AlignedContext(unsafe { std::mem::zeroed() });
        ctx.0.Rip = start as u64;
        ctx.0.Rax = 0x1000;
        let mut ptrs = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: &mut ctx.0,
        };
        // SAFETY: valid exception pointers, and `Rip` at readable bytes
        // that run to the end of their page, which is what the handler is
        // given by the system.
        let done = unsafe { emulate_amd_only(&mut ptrs) };
        let stepped = ctx.0.Rip - start as u64;
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(pages.cast(), 0, MEM_RELEASE) };
        (done, stepped)
    }

    /// A whole `clwb` in the last four bytes of a page is emulated: the
    /// bytes left in the page are what is read, not a fixed count.
    #[test]
    fn a_clwb_at_the_end_of_a_page_is_emulated() {
        assert_eq!(at_page_end(&[0x66, 0x0f, 0xae, 0x30]), (true, 4)); // clwb [rax]
        assert_eq!(at_page_end(&[0x66, 0x41, 0x0f, 0xae, 0x31]), (true, 5)); // clwb [r9]
    }

    /// An instruction the CPU refused in the last bytes of a page, with
    /// the next page not there, is read no further than the page: no fault
    /// of the handler's own, and nothing emulated.
    #[test]
    fn a_short_refused_instruction_at_the_end_of_a_page_is_not_read_past() {
        for code in [&[0x06][..], &[0x66], &[0x0f], &[0xf2], &[0x0f, 0x01], &[0x66, 0x0f], &[0x66, 0x41, 0x0f, 0x78]] {
            assert_eq!(at_page_end(code), (false, 0), "{code:02x?}");
        }
    }

    #[test]
    fn clwb_loop_ends_are_checked() {
        assert_eq!(clwb_loop_end(0x1000, 0x1080), Some(0x10c0));
        assert_eq!(clwb_loop_end(0x10c0, 0x1080), Some(0x1100));
        assert_eq!(clwb_loop_end(0, u64::MAX - 10), None);
        assert_eq!(clwb_loop_end(u64::MAX - 16, 0x100), None);
        assert_eq!(clwb_loop_end(u64::MAX - 63, u64::MAX), None);
        assert_eq!(clwb_loop_end(u64::MAX - 127, u64::MAX - 64), Some(u64::MAX - 63));
    }

    #[test]
    fn clwb_lengths_stay_inside_the_bytes_read() {
        assert_eq!(clwb_len(&[0x66, 0x41, 0x0f, 0xae, 0x31]), Some(5)); // clwb [r9]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x30]), Some(4)); // clwb [rax]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x70, 0x40]), Some(5)); // clwb [rax+0x40]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0xb0, 0, 1, 0, 0]), Some(8)); // [rax+disp32]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x34, 0x24]), Some(5)); // clwb [rsp]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x35, 0, 0, 0, 0]), Some(8)); // [rip+disp32]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x38]), None); // clflushopt, /7
        assert_eq!(clwb_len(&[0x0f, 0xae, 0x30]), None); // xsaveopt, no 66
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0xf0]), None); // register form
        // Cut off by the end of the page: no length past the bytes read.
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0xb0, 0, 1]), None);
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x34]), None);
        assert_eq!(clwb_len(&[0x66, 0x41, 0x0f]), None);
        assert_eq!(clwb_len(&[]), None);
    }
}

#[cfg(test)]
mod readable_metadata_tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };

    /// Two-page virtual region whose first page is committed R/W and whose
    /// second page stays uncommitted (`MEM_RESERVE`), letting tests place
    /// pointers near or across an unreadable boundary safely.
    struct HalfCommittedPages {
        base: *mut u8,
    }

    impl HalfCommittedPages {
        fn new() -> Self {
            // SAFETY: reserves 2 pages and commits only the first.
            unsafe {
                let base = VirtualAlloc(std::ptr::null(), 0x2000, MEM_RESERVE, PAGE_READWRITE).cast::<u8>();
                assert!(!base.is_null(), "VirtualAlloc reserve failed");
                let page0 = VirtualAlloc(base.cast(), 0x1000, MEM_COMMIT, PAGE_READWRITE);
                assert!(!page0.is_null(), "VirtualAlloc commit failed");
                Self { base }
            }
        }

        fn page0(&self) -> usize {
            self.base as usize
        }

        fn page1(&self) -> usize {
            self.base as usize + 0x1000
        }

        fn put_u32(&self, offset: usize, value: u32) {
            assert!(offset + 4 <= 0x1000);
            // SAFETY: inside committed page 0.
            unsafe { self.base.add(offset).cast::<u32>().write_unaligned(value) };
        }

        fn put_u64(&self, offset: usize, value: u64) {
            assert!(offset + 8 <= 0x1000);
            // SAFETY: inside committed page 0.
            unsafe { self.base.add(offset).cast::<u64>().write_unaligned(value) };
        }

        fn put_bytes(&self, offset: usize, bytes: &[u8]) {
            assert!(offset + bytes.len() <= 0x1000);
            // SAFETY: inside committed page 0.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.base.add(offset), bytes.len()) };
        }
    }

    impl Drop for HalfCommittedPages {
        fn drop(&mut self) {
            // SAFETY: releases the reserved+committed region owned by `self`.
            unsafe { VirtualFree(self.base.cast(), 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn thrown_guards_unreadable_throw_info_object_and_message() {
        let pages = HalfCommittedPages::new();
        let base = pages.page0();
        let unmapped = pages.page1();

        // Unreadable ThrowInfo pointer must return None instead of faulting.
        assert_eq!(unsafe { thrown(&[CPP_MAGIC, 0, unmapped, base]) }, None);

        // Build valid ThrowInfo + CatchableType + TypeDescriptor (".?AVexception@std@@").
        pages.put_u32(12, 32); // ThrowInfo::pCatchableTypeArray
        pages.put_u32(32, 1);  // CatchableTypeArray::nCatchableTypes
        pages.put_u32(36, 48); // array[0] -> CatchableType
        pages.put_u32(52, 64); // CatchableType::pType
        pages.put_bytes(80, b".?AVexception@std@@\0");

        // Dangling exception object pointer (`p[1]` in uncommitted page 1).
        assert_eq!(
            unsafe { thrown(&[CPP_MAGIC, unmapped, base, base]) },
            Some(".?AVexception@std@@".into())
        );

        // Valid exception object at +0x100 whose `_What` pointer points to uncommitted page 1.
        let exc_obj = base + 0x100;
        pages.put_u64(0x100 + size_of::<usize>(), unmapped as u64);
        assert_eq!(
            unsafe { thrown(&[CPP_MAGIC, exc_obj, base, base]) },
            Some(".?AVexception@std@@".into())
        );

        // Short NUL-terminated message sitting at the very tail of page 0 succeeds cleanly.
        let tail_offset = 0x1000 - 5;
        pages.put_bytes(tail_offset, b"boom\0");
        pages.put_u64(0x100 + size_of::<usize>(), (base + tail_offset) as u64);
        assert_eq!(
            unsafe { thrown(&[CPP_MAGIC, exc_obj, base, base]) },
            Some(".?AVexception@std@@: boom".into())
        );

        // Unterminated message running into uncommitted page 1 returns type without faulting.
        pages.put_bytes(tail_offset, b"boomm");
        assert_eq!(
            unsafe { thrown(&[CPP_MAGIC, exc_obj, base, base]) },
            Some(".?AVexception@std@@".into())
        );

        // Primitive integer throw with unreadable `p[1]` degrades to bare type name.
        pages.put_bytes(80, b".H\0");
        assert_eq!(
            unsafe { thrown(&[CPP_MAGIC, unmapped, base, base]) },
            Some(".H".into())
        );
    }

    #[test]
    fn read_cstr_if_readable_handles_boundaries_and_truncates_at_max_len() {
        let pages = HalfCommittedPages::new();
        assert_eq!(read_cstr_if_readable(0, 64), None);
        assert_eq!(read_cstr_if_readable(pages.page1(), 64), None);

        pages.put_bytes(0x200, b"abcdefghij");
        assert_eq!(read_cstr_if_readable(pages.page0() + 0x200, 4), Some("abcd...".into()));
    }

    #[test]
    fn read_tls_block_words_guards_unmapped_slots_and_short_blocks() {
        let pages = HalfCommittedPages::new();
        let base = pages.page0();
        let unmapped = pages.page1();

        assert_eq!(read_tls_block_words(0, 0), None);
        assert_eq!(read_tls_block_words(unmapped, 0), None);

        // Slot points into an index whose slot address lies on uncommitted page 1.
        assert_eq!(read_tls_block_words(base, (0x1000 / size_of::<usize>()) as u32), None);

        // Valid slot containing a block whose `+0x180..+0x1D0` crosses into uncommitted page 1.
        let short_block = base + 0x1000 - 0x190;
        pages.put_u64(0, short_block as u64);
        assert_eq!(read_tls_block_words(base, 0), None);

        // Valid 0x1D0-byte block entirely in page 0.
        let valid_block = base + 0x100;
        pages.put_u64(0, valid_block as u64);
        for i in 0..10u64 {
            pages.put_u64(0x100 + 0x180 + i as usize * 8, 0x1111_0000 + i);
        }
        let expected = std::array::from_fn(|i| 0x1111_0000 + i as u64);
        assert_eq!(read_tls_block_words(base, 0), Some((valid_block, expected)));
    }
}

#[cfg(test)]
mod path_name_tests {
    use super::*;

    #[test]
    fn path_name_clamps_to_buffer() {
        let buf = [7u16; 260];
        // Valid length: the first `len` units, unchanged.
        let got = path_name(&buf, 10);
        assert_eq!(got.len(), 10);
        assert!(got.iter().all(|&u| u == 7));
        // An out-of-range `len` would panic on `&buf[..len]` without the
        // clamp; now the whole buffer comes back.
        assert_eq!(path_name(&buf, 300).len(), 260);
        assert_eq!(path_name(&buf, 260).len(), 260);
        assert_eq!(path_name(&buf, 0).len(), 0);
    }
}

#[cfg(test)]
mod stderr_tests {
    use super::{end_report, write_best_effort};

    /// The record is whole in the file when the console is asked, which may
    /// never come back; and the report goes to the console alone without one.
    #[test]
    fn a_crash_record_is_whole_in_the_file_before_the_console_is_asked() {
        struct File<'a>(&'a std::cell::RefCell<Vec<u8>>);
        impl std::io::Write for File<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.borrow_mut().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let written = std::cell::RefCell::new(b"head\n".to_vec());
        let ending = "  title said: x\n  other programs' modules in the process: y\n";
        let mut printed = String::new();
        end_report(Some(&mut File(&written)), "head\n", ending, |report| {
            assert_eq!(*written.borrow(), format!("head\n{ending}\n").into_bytes());
            printed = report.to_owned();
        });
        assert_eq!(printed, format!("head\n{ending}"));
        end_report(None::<&mut File<'_>>, "head\n", "", |report| assert_eq!(report, "head\n"));
    }

    struct FullDisk {
        attempted: bool,
    }

    impl std::io::Write for FullDisk {
        fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
            self.attempted = true;
            Err(std::io::Error::other("disk full"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn stderr_write_failure_is_ignored() {
        let mut writer = FullDisk { attempted: false };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            write_best_effort(&mut writer, "panic report\n");
        }));
        assert!(result.is_ok(), "a failed stderr write must not panic");
        assert!(writer.attempted, "the failing writer must be exercised");
    }

    #[test]
    fn crash_log_record_is_emitted_in_single_write_call() {
        struct CountingWriter {
            writes: usize,
            buf: Vec<u8>,
        }
        impl std::io::Write for CountingWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.writes += 1;
                self.buf.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut w = CountingWriter { writes: 0, buf: Vec::new() };
        super::write_log_record(&mut w, 1700000000, 4242, "boom\nline2");
        assert_eq!(w.writes, 1, "entire crash record must be written in one syscall");
        assert_eq!(
            String::from_utf8(w.buf).unwrap(),
            "unix time 1700000000, process 4242\nboom\nline2\n"
        );
    }

    #[test]
    fn first_chance_av_rate_limiter_reports_burst_then_suppresses_per_rip() {
        use super::{AvRateLimiter, FIRST_CHANCE_AV_LIMIT, FirstChanceAction};
        let limiter = AvRateLimiter::new();
        for _ in 0..FIRST_CHANCE_AV_LIMIT {
            assert_eq!(limiter.classify(0x1400_1234), FirstChanceAction::Report);
        }
        assert_eq!(limiter.classify(0x1400_1234), FirstChanceAction::SuppressNotice);
        assert_eq!(limiter.classify(0x1400_1234), FirstChanceAction::Suppress);
        // Different RIP gets its own budget.
        assert_eq!(limiter.classify(0x1400_5678), FirstChanceAction::Report);
    }
}

#[cfg(test)]
mod walk_tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{IMAGE_RUNTIME_FUNCTION_ENTRY_0, RtlAddFunctionTable};
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

    #[test]
    fn a_stack_pointer_near_the_top_of_the_address_space_ends_the_walk() {
        assert!(word_inside(0x1000, 0x1000, 0x1008));
        assert!(!word_inside(0x1001, 0x1000, 0x1008));
        assert!(!word_inside(0xff8, 0x1000, 0x2000));
        for rsp in [usize::MAX, usize::MAX - 3, usize::MAX - 7] {
            assert!(!word_inside(rsp, 0x1000, 0x2000), "{rsp:#x}");
        }
        // SAFETY: CONTEXT is a C record; zero is a valid empty value.
        let mut context: CONTEXT = unsafe { std::mem::zeroed() };
        context.Rip = 0x1234;
        context.Rsp = u64::MAX - 3;
        assert_eq!(unwind(context), [0x1234]);
    }

    /// The unwinder reads from the register less its offset: a register just
    /// inside the stack is not enough.
    #[test]
    fn a_frame_register_counts_with_its_offset() {
        assert!(frame_inside(0x1080, 0x80, 0x1000, 0x2000));
        assert!(!frame_inside(0x1078, 0x80, 0x1000, 0x2000));
        assert!(!frame_inside(0x40, 0x80, 0, 0x2000));
        assert!(!frame_inside(0x2000, 0x80, 0x1000, 0x2000));
        assert!(frame_inside(0x1000, 0, 0x1000, 0x2000));
        // A whole word must lie below the end: it is read.
        assert!(!frame_inside(0x1FFC, 0, 0x1000, 0x2000));
        assert!(frame_inside(0x1FF8, 0, 0x1000, 0x2000));
    }

    /// Two functions side by side. The first ends in a call that never
    /// returns, so the return address is where the second begins: the walk
    /// takes the first one's frame (0x28 bytes) off the stack, live and
    /// copied.
    #[test]
    fn a_call_at_the_very_end_of_a_function_is_unwound_as_that_function() {
        const FIRST: u32 = 0x100;
        const SECOND: u32 = 0x110;
        const END: u32 = 0x120;
        const INFO: u32 = 0x200;
        const TABLE: usize = 0x300;
        // SAFETY: a page of our own, never freed (the system keeps the table).
        let page = unsafe { VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!page.is_null());
        let page = page.cast::<u8>();
        // Version 1, a prolog of 4 bytes, one code: at 4, 0x28 bytes taken.
        let info = [1u8, 4, 1, 0, 4, 0x42, 0, 0];
        let entry = |begin, end| IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: begin,
            EndAddress: end,
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 { UnwindInfoAddress: INFO },
        };
        let base = page as u64;
        // SAFETY: inside the page, at an offset aligned for the entries.
        unsafe {
            page.add(INFO as usize).copy_from_nonoverlapping(info.as_ptr(), info.len());
            let table = page.add(TABLE).cast::<IMAGE_RUNTIME_FUNCTION_ENTRY>();
            table.write(entry(FIRST, SECOND));
            table.add(1).write(entry(SECOND, END));
            assert!(RtlAddFunctionTable(table, 2, base));
        }
        let back = base + u64::from(SECOND);
        let from = |rip, called| function_at(rip, called).2;
        assert_eq!(from(back, true), back - 1);
        assert_eq!(from(back, false), back, "a fault at a function's first instruction is that function's");
        assert_eq!(from(back - 4, true), back - 4, "a return address inside its function stays");
        let past = base + u64::from(END);
        assert_eq!(from(past, true), past - 1, "in no function, right after one");

        // The stack: the return address, the first function's 0x28 bytes,
        // its caller (in no function), then the end.
        let stack = [back, 1, 2, 3, 4, 5, 0x4321, 0, 0, 0, 0, 0];
        // SAFETY: CONTEXT is a C record; zero is a valid empty value.
        let mut context: CONTEXT = unsafe { std::mem::zeroed() };
        context.Rip = 0x1234;
        context.Rsp = stack.as_ptr() as u64;
        let want = [0x1234, back, 0x4321];
        assert_eq!(unwind(context), want);
        let bytes: Vec<u8> = stack.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut frames = Vec::with_capacity(MAX_FRAMES);
        unwind_copy(context, &bytes, bytes.len(), &mut frames);
        assert_eq!(frames, want);
    }
}
