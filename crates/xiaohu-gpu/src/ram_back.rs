//! Memory given back to Windows on purpose, two ways, each a switch of its own
//! and off by default.
//!
//! **`XIAOHU_RAM_LEAVE_START`.** Between the start and the world the game
//! touches gigabytes once: the driver's shader files, what was unpacked, what
//! pipelines were made from. All of it stays in the process's working set for
//! the session. With the switch on the whole process leaves the RAM once
//! (`EmptyWorkingSet`) when the start is over and before the world is there,
//! and only what is used again comes back. No byte is lost: a page that is
//! read again comes from Windows' standby list, or from the page file if
//! another program needed the RAM meanwhile. Once a session, never after the
//! world is there. Locked pages (`XIAOHU_AUDIO_LOCK`) stay. Not where a page
//! file is on a hard disk: Windows may write to it while the game reads.
//!
//! **`XIAOHU_HEAP_GIVE_BACK`.** Windows' heap keeps blocks ready that were
//! freed, and the pages under them. When the commit limit is close
//! (`crate::commit_pressure`, a rise to `Critical`) it is asked to let go of
//! both. The heap is held meanwhile and every thread that wants a block waits,
//! so the thread that asks runs above the others until it is done.

use std::ffi::c_void;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

const LEAVE: &str = "XIAOHU_RAM_LEAVE_START";
const HEAP: &str = "XIAOHU_HEAP_GIVE_BACK";

/// The game holds this much before its start counts as one worth leaving.
const STARTED_WITH: u64 = 4 << 30;
/// No pipeline was being made for this long.
const QUIET: Duration = Duration::from_secs(1);
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// What came back is said after this long.
const TOLD_AFTER: Duration = Duration::from_secs(60);

fn leave_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either(LEAVE, "VICTORY_RAM_LEAVE_START"))
}

fn heap_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either(HEAP, "VICTORY_HEAP_GIVE_BACK"))
}

/// What to do at one look between the start and the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Wait,
    Leave,
    /// The world came first: never in this session.
    TooLate,
}

fn look(world: bool, quiet_for: Duration, in_ram: u64) -> Look {
    if world {
        Look::TooLate
    } else if quiet_for >= QUIET && in_ram >= STARTED_WITH {
        Look::Leave
    } else {
        Look::Wait
    }
}

/// At each of the title's frames: starts the thread that waits for the end of
/// the start, once, with the switch on.
pub(crate) fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        if !leave_on() {
            return;
        }
        let made = std::thread::Builder::new().name("xiaohu-ram-leave".into()).spawn(wait_and_leave);
        if let Err(error) = made {
            tracing::warn!(%error, "memory: no thread to leave the RAM once ({LEAVE})");
        }
    });
}

fn wait_and_leave() {
    let world = || crate::pipeline::world_entered(crate::queue::presented());
    let mut quiet_since = Instant::now();
    loop {
        if crate::pipeline::is_busy() {
            quiet_since = Instant::now();
        }
        match look(world(), quiet_since.elapsed(), in_ram()) {
            Look::Wait => std::thread::sleep(LOOK_EVERY),
            Look::Leave => break,
            Look::TooLate => {
                tracing::info!("memory: the world was there before the start was over; the game stays in the RAM ({LEAVE})");
                return;
            }
        }
    }
    if let Some(file) = page_files().into_iter().find(|file| on_a_hard_disk(file)) {
        tracing::info!("memory: {file} is on a hard disk; the game stays in the RAM ({LEAVE})");
        return;
    }
    let (before, began) = (in_ram(), Instant::now());
    let done = leave_ram();
    tracing::info!(
        done,
        ms = began.elapsed().as_millis() as u64,
        before_mb = before >> 20,
        after_mb = in_ram() >> 20,
        "memory: the start is over; the game left the RAM once, and what it uses comes back ({LEAVE})"
    );
    std::thread::sleep(TOLD_AFTER);
    tracing::info!(
        now_mb = in_ram() >> 20,
        before_mb = before >> 20,
        world = world(),
        "memory: in the RAM a minute after the game left it ({LEAVE})"
    );
}

fn leave_ram() -> bool {
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: this process; its pages keep their bytes and come back when used.
    unsafe { K32EmptyWorkingSet(GetCurrentProcess()) != 0 }
}

/// This process's bytes in the RAM.
fn in_ram() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: plain data the call fills in, and its size.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = size;
    // SAFETY: as above.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) } == 0 {
        return 0;
    }
    counters.WorkingSetSize as u64
}

/// The names of the PC's page files; empty if there are none or the system
/// does not say.
fn page_files() -> Vec<String> {
    use windows_sys::Win32::System::ProcessStatus::{ENUM_PAGE_FILE_INFORMATION, K32EnumPageFilesW};
    unsafe extern "system" fn add(
        names: *mut c_void,
        _: *mut ENUM_PAGE_FILE_INFORMATION,
        name: windows_sys::core::PCWSTR,
    ) -> windows_sys::core::BOOL {
        if !name.is_null() {
            let mut len = 0;
            // SAFETY: the system's name ends with a zero.
            while unsafe { *name.add(len) } != 0 {
                len += 1;
            }
            // SAFETY: `len` units before that zero; `names` is the caller's
            // list, on this thread, for the length of the call.
            unsafe {
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
                (*names.cast::<Vec<String>>()).push(name);
            }
        }
        1
    }
    let mut names: Vec<String> = Vec::new();
    // SAFETY: `add` runs inside the call only.
    unsafe { K32EnumPageFilesW(Some(add), (&raw mut names).cast()) };
    names
}

/// The volume a file name's drive letter stands for, to open: `\\.\C:`.
fn volume_of(file: &str) -> Option<String> {
    let letter = file[..file.find(':')?].chars().next_back().filter(char::is_ascii_alphabetic)?;
    Some(format!(r"\\.\{letter}:"))
}

/// Whether the disk of `file` has to seek. A disk that does not say is none.
fn on_a_hard_disk(file: &str) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
        StorageDeviceSeekPenaltyProperty,
    };
    let Some(volume) = volume_of(file) else { return false };
    let name: Vec<u16> = volume.encode_utf16().chain([0]).collect();
    // SAFETY: a name that ends with a zero; no access is asked for, which
    // needs no rights and is enough for the question.
    let disk = unsafe {
        CreateFileW(
            name.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if disk == INVALID_HANDLE_VALUE {
        return false;
    }
    let question = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut len = 0u32;
    // SAFETY: both blocks with their sizes; the call ends before it returns.
    let told = unsafe {
        DeviceIoControl(
            disk,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const question).cast(),
            size_of_val(&question) as u32,
            (&raw mut answer).cast(),
            size_of_val(&answer) as u32,
            &mut len,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(disk) };
    told != 0 && len as usize >= size_of_val(&answer) && answer.IncursSeekPenalty
}

/// The commit limit is close: Windows' heap lets go of what it keeps ready,
/// with the switch on. The caller holds no lock.
pub(crate) fn commit_is_short() {
    if !heap_on() {
        return;
    }
    use windows_sys::Win32::System::Memory::GetProcessHeap;
    let (before, began) = (private_bytes(), Instant::now());
    // SAFETY: the process's heap, live for the run.
    give_back_heap(unsafe { GetProcessHeap() });
    let took = began.elapsed();
    tracing::info!(
        ms = format_args!("{:.1}", took.as_secs_f64() * 1e3),
        before_mb = before >> 20,
        after_mb = private_bytes() >> 20,
        "memory: the commit limit is close; Windows' heap let go of what it kept ready ({HEAP})"
    );
}

/// `HEAP_OPTIMIZE_RESOURCES_INFORMATION`.
#[repr(C)]
struct OptimizeResources {
    version: u32,
    flags: u32,
}

fn give_back_heap(heap: windows_sys::Win32::Foundation::HANDLE) {
    use windows_sys::Win32::System::Memory::{HeapCompact, HeapOptimizeResources, HeapSetInformation};
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    // SAFETY: the calling thread's own priority, raised for the calls below
    // and set back; a failed question answers above the highest.
    let (me, usual) = unsafe { (GetCurrentThread(), GetThreadPriority(GetCurrentThread())) };
    // SAFETY: as above.
    let raised = usual < THREAD_PRIORITY_HIGHEST && unsafe { SetThreadPriority(me, THREAD_PRIORITY_HIGHEST) } != 0;
    let asked = OptimizeResources { version: 1, flags: 0 };
    // SAFETY: a live heap, and the block the call reads with its size. First
    // the blocks kept ready, then the pages that frees. No block in use moves.
    unsafe {
        HeapSetInformation(heap, HeapOptimizeResources, (&raw const asked).cast(), size_of_val(&asked));
        HeapCompact(heap, 0);
    }
    if raised {
        // SAFETY: as above.
        unsafe { SetThreadPriority(me, usual) };
    }
}

/// What this process has promised of the commit limit.
fn private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: plain data the call fills in, and its size.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = size;
    // SAFETY: as above.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) } == 0 {
        return 0;
    }
    counters.PagefileUsage as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_game_leaves_once_the_start_is_over_and_never_in_the_world() {
        let second = Duration::from_secs(1);
        assert_eq!(look(false, second, 4 << 30), Look::Leave);
        assert_eq!(look(false, second, (4 << 30) - 1), Look::Wait, "nothing much to leave yet");
        assert_eq!(look(false, second / 2, 9 << 30), Look::Wait, "a pipeline was just made");
        assert_eq!(look(true, second * 60, 9 << 30), Look::TooLate);
        assert_eq!(look(true, Duration::ZERO, 0), Look::TooLate);
    }

    #[test]
    fn a_page_files_volume_is_its_drive_letter() {
        assert_eq!(volume_of(r"C:\pagefile.sys").as_deref(), Some(r"\\.\C:"));
        assert_eq!(volume_of(r"\??\d:\pagefile.sys").as_deref(), Some(r"\\.\d:"));
        assert_eq!(volume_of(r"\Device\HarddiskVolume3\pagefile.sys"), None);
        assert_eq!(volume_of(""), None);
        assert!(!on_a_hard_disk(r"\Device\HarddiskVolume3\pagefile.sys"), "one that does not say is none");
    }

    #[test]
    fn a_heap_lets_go_of_what_was_freed_and_keeps_every_byte_in_use() {
        use windows_sys::Win32::System::Memory::{
            HEAP_SUMMARY, HeapAlloc, HeapCreate, HeapDestroy, HeapFree, HeapSummary,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        // SAFETY: a heap of the test's own; each block is written and read
        // inside its length and freed once.
        unsafe {
            let heap = HeapCreate(0, 0, 0);
            assert!(!heap.is_null());
            let committed = || {
                let mut sum: HEAP_SUMMARY = std::mem::zeroed();
                sum.cb = size_of::<HEAP_SUMMARY>() as u32;
                assert_ne!(HeapSummary(heap, 0, &mut sum), 0);
                sum.cbCommitted
            };
            let blocks: Vec<(*mut u8, usize)> = (0..40_000usize)
                .map(|n| {
                    let len = 64 + n % 7 * 400;
                    let at = HeapAlloc(heap, 0, len).cast::<u8>();
                    assert!(!at.is_null());
                    at.write_bytes(n as u8, len);
                    (at, len)
                })
                .collect();
            for (n, &(at, _)) in blocks.iter().enumerate() {
                if n % 100 != 0 {
                    assert_ne!(HeapFree(heap, 0, at.cast()), 0);
                }
            }
            let (before, usual) = (committed(), GetThreadPriority(GetCurrentThread()));
            give_back_heap(heap);
            assert!(committed() <= before, "{} bytes, then {}", before, committed());
            assert_eq!(GetThreadPriority(GetCurrentThread()), usual);
            for (n, &(at, len)) in blocks.iter().enumerate().step_by(100) {
                assert!(std::slice::from_raw_parts(at, len).iter().all(|&byte| byte == n as u8));
            }
            assert_ne!(HeapDestroy(heap), 0);
        }
    }
}
