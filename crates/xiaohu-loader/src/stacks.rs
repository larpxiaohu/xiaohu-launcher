//! Where every thread is: `VICTORY_STACKS=<seconds>[,<seconds>...]` (or
//! `XIAOHU_STACKS`) prints each thread's unwound stack as `module+rva` that many
//! seconds after [`dump_stacks_on_schedule`], to find what a title waits on.

use std::ffi::c_void;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, ReadProcessMemory,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread, ResumeThread,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate, module_handle_and_offset, unwind_copy};

/// The most of a stack copied for a walk ([`frames_of`]), and the zeros after.
const COPY_BYTES: usize = 512 << 10;
const COPY_SLACK: usize = 64 << 10;

thread_local! {
    /// A walking thread's copy of the stack it walks, made before any suspend.
    static COPY: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; COPY_BYTES + COPY_SLACK]);
}

/// Reads `VICTORY_STACKS` (or `XIAOHU_STACKS`) and, if set, starts a thread
/// that prints every thread's stack at each listed time (seconds from now).
pub fn dump_stacks_on_schedule() {
    let Ok(list) = std::env::var("XIAOHU_STACKS").or_else(|_| std::env::var("VICTORY_STACKS")) else {
        return;
    };
    let times = schedule(&list);
    if times.is_empty() {
        return;
    }
    let start = std::time::Instant::now();
    std::thread::spawn(move || {
        for at in times {
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            dump_stacks();
        }
    });
}

/// The times in a `VICTORY_STACKS` / `XIAOHU_STACKS` list (seconds,
/// comma-separated), in order. Negative times are now; times no `Duration`
/// holds (`inf`, `NaN`, `1e20`) are left out instead of panicking the dump
/// thread.
fn schedule(list: &str) -> Vec<std::time::Duration> {
    let mut times: Vec<_> = list
        .split(',')
        .filter_map(|t| t.trim().parse::<f64>().ok())
        .filter(|t| !t.is_nan())
        .filter_map(|t| std::time::Duration::try_from_secs_f64(t.max(0.0)).ok())
        .collect();
    times.sort();
    times
}

/// `THREAD_BASIC_INFORMATION` (ntddk).
#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// The ids of this process's threads except the caller's.
fn other_threads() -> Vec<u32> {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut ids = Vec::new();
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    ids
}

/// Prints every other thread's stack to stderr. Each thread is suspended
/// only while its TEB/context are read and unwound into a buffer allocated
/// beforehand (it may hold the heap lock).
pub fn dump_stacks() {
    let ids = other_threads();
    eprintln!("xiaohu: stacks of {} threads", ids.len());
    for id in ids {
        // SAFETY: opens a thread of our own process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        if thread.is_null() {
            continue;
        }
        let (frames, (priority, base, affinity)) = frames_of(thread);
        // Format after resume so a slow pipe takes the stderr lock once per thread.
        use std::fmt::Write;
        let mut report = format!(
            "  thread {id} \"{}\" start {} priority {priority} (base {base}) affinity {affinity:#x}",
            name_of(thread),
            locate(start_of(thread))
        );
        for (i, pc) in frames.into_iter().enumerate() {
            let _ = write!(report, "\n    #{i:<2} {}", locate(pc as usize));
        }
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
        eprintln!("{report}");
    }
}

/// The ids of this process's threads except the caller's.
pub fn threads() -> Vec<u32> {
    other_threads()
}

/// The stack of thread `id` of this process, innermost first, into `frames`; how many it has
/// there. 0 for the caller's own and for one that is gone.
pub fn stack_of(id: u32, frames: &mut [u64]) -> usize {
    // SAFETY: a plain query, and a handle to a thread of our own process.
    let thread = unsafe {
        if id == GetCurrentThreadId() {
            return 0;
        }
        OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id)
    };
    if thread.is_null() {
        return 0;
    }
    let (found, _) = frames_of(thread);
    // SAFETY: we opened it.
    unsafe { CloseHandle(thread) };
    let n = found.len().min(frames.len());
    frames[..n].copy_from_slice(&found[..n]);
    n
}

/// The thread's frames and its current priority, base priority (0-31), and
/// affinity mask.
fn frames_of(thread: HANDLE) -> (Vec<u64>, (i32, i32, usize)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    // The copy's buffer is made now, before the suspend below (a suspended
    // thread may hold the heap's lock).
    COPY.with(|_| ());
    let mut info: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // Suspended first: a running thread may exit and free its TEB between
    // `NtQueryInformationThread` and the TEB read below.
    // SAFETY: a thread of this process that is not this one.
    if unsafe { SuspendThread(thread) } == u32::MAX {
        return (frames, (0, 0, 0));
    }
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.teb.is_null() {
        // SAFETY: suspended above.
        unsafe { ResumeThread(thread) };
        return (frames, (0, 0, 0));
    }
    // SAFETY: the TEB of a suspended thread of this process: its NT_TIB holds
    // the stack base at +8 and the stack limit at +0x10.
    let (high, low) = unsafe { (info.teb.add(1).read(), info.teb.add(2).read()) };
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // The stack is copied while the thread is suspended and unwound after
    // the resume, in the copy (`unwind_copy`): unwinding the live stack can
    // read pages the thread never committed and fault. The read goes through
    // the kernel, which fails where memory is missing instead of faulting;
    // the buffer was made before the suspend.
    COPY.with(|copy| {
        let mut copy = copy.borrow_mut();
        let mut got = None;
        // SAFETY: reads and resumes the thread suspended above; nothing until
        // the resume allocates or takes a lock the thread could hold.
        unsafe {
            if GetThreadContext(thread, &mut context.0) != 0 {
                let rsp = context.0.Rsp as usize;
                let want = high.saturating_sub(rsp).min(COPY_BYTES);
                let mut read = 0usize;
                let ok = rsp >= low
                    && want > 0
                    && ReadProcessMemory(
                        GetCurrentProcess(),
                        rsp as *const c_void,
                        copy.as_mut_ptr().cast(),
                        want,
                        &mut read,
                    ) != 0;
                got = Some(if ok { want } else { read });
            }
            ResumeThread(thread);
        }
        if let Some(len) = got {
            copy[len..].fill(0);
            unwind_copy(context.0, &copy, len, &mut frames);
        }
    });
    (frames, (info.priority, info.base_priority, info.affinity))
}

/// The exported functions of a module: where each begins (from the module's start) and its name.
type Exports = Vec<(u32, String)>;

/// Further from the last exported name than this, an address is in another function.
const FAR: usize = 0x4000;

/// `module!function+offset` by the module's exports, where it has one at or shortly before
/// `address`; else as [`locate`]. Our own program always as [`locate`].
pub fn name_at(address: usize) -> String {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, PoisonError};
    static KNOWN: Mutex<Option<HashMap<usize, Arc<Exports>>>> = Mutex::new(None);
    let Some((module, name, rva)) = module_handle_and_offset(address) else { return locate(address) };
    // SAFETY: the handle of the program itself.
    let own = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) };
    if module == own {
        return locate(address);
    }
    let known = KNOWN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashMap::new)
        .entry(module as usize)
        .or_insert_with(|| Arc::new(exports(module as usize)))
        .clone();
    match known.partition_point(|(at, _)| *at as usize <= rva).checked_sub(1).map(|i| &known[i]) {
        Some((at, function)) if rva - (*at as usize) < FAR => format!("{name}!{function}+{:#x}", rva - *at as usize),
        _ => format!("{name}+{rva:#x}"),
    }
}

/// Read through the kernel: a module that is unloaded meanwhile gives nothing and no fault.
fn exports(module: usize) -> Exports {
    let bytes = |rva: usize, n: usize| -> Option<Vec<u8>> {
        let (mut out, mut read) = (vec![0u8; n], 0usize);
        // SAFETY: the buffer has `n` bytes; the kernel checks the source.
        let ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                module.wrapping_add(rva) as *const c_void,
                out.as_mut_ptr().cast(),
                n,
                &mut read,
            )
        };
        (ok != 0 && read == n).then_some(out)
    };
    let words = |rva: usize, n: usize| -> Option<Vec<u32>> {
        let all = bytes(rva, n.checked_mul(4)?)?;
        Some(all.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
    };
    let found = || -> Option<Exports> {
        let header = words(0x3c, 1)?[0] as usize;
        // The first data directory of a 64-bit image: the exports.
        let [at, size] = words(header + 0x88, 2)?[..] else { return None };
        if at == 0 {
            return None;
        }
        // (from +0x14: functions, names, and where each table lies)
        let [functions, names, functions_at, names_at, ordinals_at] = words(at as usize + 0x14, 5)?[..] else {
            return None;
        };
        let (functions, names) = (functions.min(1 << 16) as usize, names.min(1 << 16) as usize);
        let starts = words(functions_at as usize, functions)?;
        let texts = words(names_at as usize, names)?;
        let ordinals = bytes(ordinals_at as usize, names * 2)?;
        // The names lie inside the directory.
        let all = bytes(at as usize, size as usize)?;
        let mut out = Exports::with_capacity(names);
        for (text, ordinal) in texts.iter().zip(ordinals.chunks_exact(2)) {
            let Some(&start) = starts.get(usize::from(u16::from_le_bytes([ordinal[0], ordinal[1]]))) else { continue };
            // (one that begins inside the directory names a function of another module)
            if (at..at.saturating_add(size)).contains(&start) {
                continue;
            }
            let Some(text) = text.checked_sub(at).and_then(|from| all.get(from as usize..)) else { continue };
            let end = text.iter().position(|&b| b == 0).unwrap_or(0);
            out.push((start, String::from_utf8_lossy(&text[..end]).into_owned()));
        }
        // Of two names of one function `Nt...` stands before `Zw...`, and is kept.
        out.sort();
        out.dedup_by_key(|(start, _)| *start);
        Some(out)
    };
    found().unwrap_or_default()
}

fn start_of(thread: HANDLE) -> usize {
    let mut start = 0usize;
    // SAFETY: writes one pointer-sized start address.
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

fn name_of(thread: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_threads_stack_unwinds_to_its_start() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let parked = std::thread::spawn(move || {
            // SAFETY: plain query.
            tx.send(unsafe { GetCurrentThreadId() }).unwrap();
            stop_rx.recv().ok();
        });
        let id = rx.recv().unwrap();
        // SAFETY: a thread of this process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        assert!(!thread.is_null());
        let (frames, _) = frames_of(thread);
        assert!(frames.len() >= 3, "{frames:?}");
        assert!(start_of(thread) != 0);
        // SAFETY: opened above.
        unsafe { CloseHandle(thread) };
        dump_stacks();
        stop_tx.send(()).unwrap();
        parked.join().unwrap();
    }

    #[test]
    fn a_waiting_thread_is_seen_in_the_systems_call_by_name() {
        let (tx, rx) = std::sync::mpsc::channel();
        let sleeper = std::thread::spawn(move || {
            // SAFETY: plain query.
            tx.send(unsafe { GetCurrentThreadId() }).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(400));
        });
        let id = rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(threads().contains(&id));
        let mut frames = [0u64; 24];
        let n = stack_of(id, &mut frames);
        assert!(n >= 3);
        let innermost = name_at(frames[0] as usize);
        assert!(innermost.starts_with("ntdll.dll!Nt"), "{innermost}");
        // The caller itself is not stopped, a thread that never was gives nothing.
        // SAFETY: plain query.
        assert_eq!(stack_of(unsafe { GetCurrentThreadId() }, &mut frames), 0);
        assert_eq!(stack_of(3, &mut frames), 0);
        // Our own code by its offset, no module by the bare address.
        assert!(name_at(name_at as *const () as usize).contains("+0x"));
        assert_eq!(name_at(0x10), "0x10");
        sleeper.join().unwrap();
    }

    #[test]
    fn schedules_skip_times_out_of_range() {
        let secs = |list| {
            schedule(list)
                .iter()
                .map(|d| d.as_secs_f64())
                .collect::<Vec<_>>()
        };
        assert_eq!(secs("30, 5,x,-2,inf,NaN,1e20"), [0.0, 5.0, 30.0]);
        assert!(schedule("").is_empty());
    }
}
