//! Diagnostic, `XIAOHU_LONG_FRAME_THREADS` (off): looks at the PC's threads
//! INSIDE a long frame, for the line of [`crate::long_frames`].
//!
//! While other programs hold the processors, the title's threads wait for each
//! other for most of a long frame, and nothing said why: a thread of the game
//! that has work stood ready and got no processor, or none was ready and all
//! waited for something outside the game. The two ask for different cures (an
//! order among threads, or none on our side), so this tells them apart.
//!
//! A thread of the highest ordinary priority sleeps 4 ms at a time. Once the
//! picture on the screen is older than [`FIRST_US`] and than half over the
//! usual frame, it asks Windows for the state of every thread
//! (`NtQuerySystemInformation`, some ms), up to [`MOST_LOOKS`] times a frame.
//! Looks into a frame that did not become long are thrown away.
//!
//! Off: one load a present and one at each of two calls of the title's.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use crate::hitch_more::Role;

/// The first look, at the earliest.
const FIRST_US: u64 = 30_000;
/// Between two looks into one frame.
const EVERY_US: u64 = 8_000;
const MOST_LOOKS: usize = 8;
/// As in `crate::long_frames`: only looks into longer frames count.
const LONG_US: u64 = 40_000;
/// A thread of normal priority in a process of normal priority.
const NORMAL: i32 = 8;

/// Whether the looks are made.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::perf_flags::opt_in_with_alias("XIAOHU_LONG_FRAME_THREADS", "VICTORY_LONG_FRAME_THREADS");
        tracing::info!(on, "long frames: looks at the PC's threads inside them (XIAOHU_LONG_FRAME_THREADS)");
        on
    })
}

/// What a thread was at, of what matters here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum At {
    #[default]
    Unknown,
    /// It has work and no processor.
    Ready,
    Running,
    Waiting,
}

impl At {
    /// `KTHREAD_STATE`.
    fn from(state: u32) -> At {
        match state {
            // Ready; chosen for a processor; ready and not yet given to one.
            1 | 3 | 7 => At::Ready,
            2 => At::Running,
            5 | 6 | 8 => At::Waiting,
            _ => At::Unknown,
        }
    }
}

const ROLES: usize = 3;
const ROLE_NAMES: [&str; ROLES] = ["update", "render", "submit"];

/// One look. The looking thread itself is left out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    ready: u32,
    /// Of them, those of normal priority or above.
    ready_normal: u32,
    running: u32,
    others_running: u32,
    /// Of those, the ones below the highest thread of ours that stood ready.
    others_below: u32,
    roles: [At; ROLES],
    took_us: u64,
    late_us: u64,
}

// `SYSTEM_PROCESS_INFORMATION` and the `SYSTEM_THREAD_INFORMATION`s behind it,
// on 64-bit Windows.
const PROCESS_BYTES: usize = 0x100;
const THREADS: usize = 0x04;
const PROCESS_ID: usize = 0x50;
/// A `UNICODE_STRING`: bytes (u16), and at +8 the address.
const IMAGE_NAME: usize = 0x38;
const THREAD_BYTES: usize = 0x50;
const THREAD_ID: usize = 0x30;
const PRIORITY: usize = 0x38;
const STATE: usize = 0x44;

/// Counts the threads in what Windows wrote (`bytes`). `own`: our process,
/// `me`: the looking thread, `roles`: the title's threads, 0 for one not known.
/// `None` if our process is not in it.
fn count(bytes: &[u8], own: u64, me: u64, roles: [u32; ROLES]) -> Option<Look> {
    let u32_at = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")));
    let u64_at = |at: usize| bytes.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().expect("eight bytes")));
    let mut look = Look::default();
    let mut found = false;
    let mut highest_ready = i32::MIN;
    let mut others: Vec<i32> = Vec::with_capacity(64);
    let mut process = 0usize;
    loop {
        let next = u32_at(process)? as usize;
        let id = u64_at(process + PROCESS_ID)?;
        // Process 0's threads are the idle processors.
        let threads = if id == 0 { 0 } else { u32_at(process + THREADS)? as usize };
        let ours = id == own;
        found |= ours;
        for i in 0..threads {
            let thread = process + PROCESS_BYTES + i * THREAD_BYTES;
            let (Some(tid), Some(priority), Some(state)) =
                (u64_at(thread + THREAD_ID), u32_at(thread + PRIORITY), u32_at(thread + STATE))
            else {
                break;
            };
            let (priority, at) = (priority as i32, At::from(state));
            if !ours {
                if at == At::Running {
                    others.push(priority);
                }
                continue;
            }
            if tid == me {
                continue;
            }
            match at {
                At::Ready => {
                    look.ready += 1;
                    look.ready_normal += u32::from(priority >= NORMAL);
                    highest_ready = highest_ready.max(priority);
                }
                At::Running => look.running += 1,
                _ => {}
            }
            if let Some(role) = roles.iter().position(|&r| r != 0 && u64::from(r) == tid) {
                look.roles[role] = at;
            }
        }
        if next == 0 {
            break;
        }
        process += next;
    }
    look.others_running = others.len() as u32;
    look.others_below = others.iter().filter(|&&p| p < highest_ready).count() as u32;
    found.then_some(look)
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, info: *mut std::ffi::c_void, length: u32, returned: *mut u32) -> i32;
}

/// Who has the processors at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Others {
    ours_running: u32,
    ours_ready: u32,
    /// Windows' own, by name, and how many of its threads ran.
    windows: Vec<(String, u32)>,
    /// Threads of all other programs. (No names: a log may be sent away.)
    programs: u32,
}

/// Windows' own programs, as far as they are told by name.
const WINDOWS: [&str; 12] = [
    "system",
    "svchost.exe",
    "dwm.exe",
    "csrss.exe",
    "msmpeng.exe",
    "audiodg.exe",
    "searchindexer.exe",
    "tiworker.exe",
    "compattelrunner.exe",
    "wmiprvse.exe",
    "services.exe",
    "explorer.exe",
];

impl std::fmt::Display for Others {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (running, ready, programs) = (self.ours_running, self.ours_ready, self.programs);
        write!(f, "the processors then: {running} threads of the game running, {ready} ready without one")?;
        write!(f, "; of other programs {programs} running")?;
        for (name, n) in &self.windows {
            write!(f, ", of {name} {n}")?;
        }
        Ok(())
    }
}

/// `bytes`: what Windows wrote at `base`, `me` the thread that asks.
fn who(bytes: &[u8], base: usize, own: u64, me: u64) -> Option<Others> {
    let u16_at = |at: usize| bytes.get(at..at + 2).map(|b| u16::from_le_bytes(b.try_into().expect("two bytes")));
    let u32_at = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")));
    let u64_at = |at: usize| bytes.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().expect("eight bytes")));
    let mut found = Others::default();
    let mut process = 0usize;
    loop {
        let next = u32_at(process)? as usize;
        let id = u64_at(process + PROCESS_ID)?;
        let threads = if id == 0 { 0 } else { u32_at(process + THREADS)? as usize };
        let (mut running, mut ready) = (0, 0);
        for i in 0..threads {
            let thread = process + PROCESS_BYTES + i * THREAD_BYTES;
            let (Some(tid), Some(state)) = (u64_at(thread + THREAD_ID), u32_at(thread + STATE)) else { break };
            match At::from(state) {
                At::Running if id != own || tid != me => running += 1,
                At::Ready => ready += 1,
                _ => {}
            }
        }
        if id == own {
            (found.ours_running, found.ours_ready) = (running, ready);
        } else if running != 0 {
            // The name lies behind the entry, by its address.
            let units = usize::from(u16_at(process + IMAGE_NAME)?) / 2;
            let at = (u64_at(process + IMAGE_NAME + 8)? as usize).wrapping_sub(base);
            let name: Vec<u16> = (0..units.min(64)).map_while(|i| u16_at(at.wrapping_add(2 * i))).collect();
            let name = String::from_utf16_lossy(&name).to_ascii_lowercase();
            if !WINDOWS.contains(&name.as_str()) {
                found.programs += running;
            } else if let Some((_, n)) = found.windows.iter_mut().find(|(known, _)| *known == name) {
                *n += running;
            } else {
                found.windows.push((name, running));
            }
        }
        if next == 0 {
            return Some(found);
        }
        process += next;
    }
}

/// Who has the processors now. Takes some milliseconds; `buffer` as in [`ask`].
pub(crate) fn others(buffer: &mut Vec<u64>) -> Option<Others> {
    let length = ask(buffer)?;
    // SAFETY: the buffer holds at least `length` bytes, all of them written; any byte is a `u8`.
    let written = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), length) };
    // SAFETY: a plain query.
    let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    who(written, buffer.as_ptr() as usize, u64::from(std::process::id()), u64::from(me))
}

fn look(buffer: &mut Vec<u64>, me: u32, roles: [u32; ROLES]) -> Option<Look> {
    let began = Instant::now();
    let length = ask(buffer)?;
    // SAFETY: the buffer holds at least `length` bytes, all of them written; any byte is a `u8`.
    let written = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), length) };
    let mut look = count(written, u64::from(std::process::id()), u64::from(me), roles)?;
    look.took_us = began.elapsed().as_micros() as u64;
    Some(look)
}

/// Asks Windows for every thread; the bytes it wrote. `buffer` is kept between
/// calls and grows.
fn ask(buffer: &mut Vec<u64>) -> Option<usize> {
    const SYSTEM_PROCESS_INFORMATION: u32 = 5;
    const LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    for _ in 0..3 {
        let bytes = buffer.len() * 8;
        let length = u32::try_from(bytes).ok()?;
        let mut returned = 0u32;
        // SAFETY: the buffer and its length describe writable memory for the call.
        let status = unsafe {
            NtQuerySystemInformation(SYSTEM_PROCESS_INFORMATION, buffer.as_mut_ptr().cast(), length, &mut returned)
        };
        if status == LENGTH_MISMATCH {
            // (Processes start meanwhile: some room more than asked for.)
            let wanted = (returned as usize / 8 + 8_192).max(buffer.len() * 2);
            *buffer = vec![0; wanted];
            continue;
        }
        if status < 0 {
            return None;
        }
        return Some((returned as usize).min(bytes));
    }
    None
}

/// Whether a look is due in a frame `age_us` old that had `looks`.
fn due(age_us: u64, usual_us: u64, looks: usize) -> bool {
    looks < MOST_LOOKS && age_us >= FIRST_US.max(usual_us * 3 / 2) + looks as u64 * EVERY_US
}

/// The looks into long frames since the start.
#[derive(Clone, Copy, Debug)]
struct Sum {
    looks: u64,
    frames: u64,
    ready: u64,
    ready_normal: u64,
    running: u64,
    others_running: u64,
    others_below: u64,
    /// By role: ready, running, waiting.
    roles: [[u64; 3]; ROLES],
    took_us: u64,
    latest_us: u64,
}

impl Sum {
    const NONE: Sum = Sum {
        looks: 0,
        frames: 0,
        ready: 0,
        ready_normal: 0,
        running: 0,
        others_running: 0,
        others_below: 0,
        roles: [[0; 3]; ROLES],
        took_us: 0,
        latest_us: 0,
    };

    fn add(&mut self, frame: &[Look]) {
        self.frames += u64::from(!frame.is_empty());
        for l in frame {
            self.looks += 1;
            self.ready += u64::from(l.ready);
            self.ready_normal += u64::from(l.ready_normal);
            self.running += u64::from(l.running);
            self.others_running += u64::from(l.others_running);
            self.others_below += u64::from(l.others_below);
            for (sum, at) in self.roles.iter_mut().zip(l.roles) {
                match at {
                    At::Ready => sum[0] += 1,
                    At::Running => sum[1] += 1,
                    At::Waiting => sum[2] += 1,
                    At::Unknown => {}
                }
            }
            self.took_us += l.took_us;
            self.latest_us = self.latest_us.max(l.late_us);
        }
    }

    fn text(&self) -> Option<String> {
        if self.looks == 0 {
            return None;
        }
        let mean = |n: u64| n as f64 / self.looks as f64;
        let mut out = format!(
            "; {} looks at the PC's threads inside {} long ones, the mean of them: of the game {:.1} threads running and \
             {:.1} ready without a processor ({:.1} of normal priority or above), of all else {:.1} running, {:.1} of \
             them below a thread of the game that stood ready",
            self.looks,
            self.frames,
            mean(self.running),
            mean(self.ready),
            mean(self.ready_normal),
            mean(self.others_running),
            mean(self.others_below),
        );
        for (name, [ready, running, waiting]) in ROLE_NAMES.iter().zip(self.roles) {
            let _ = write!(
                out,
                "; the title's {name} thread ready in {:.0} %, running in {:.0} %, waiting in {:.0} %",
                100.0 * mean(ready),
                100.0 * mean(running),
                100.0 * mean(waiting)
            );
        }
        let _ = write!(
            out,
            "; a look took {:.1} ms, its thread of the highest priority woke up to {:.1} ms late",
            mean(self.took_us) / 1e3,
            self.latest_us as f64 / 1e3
        );
        Some(out)
    }
}

static SUM: Mutex<Sum> = Mutex::new(Sum::NONE);
/// When the last picture of a world was presented (`crate::host::now_us`); 0:
/// no world on the screen.
static SHOWN_US: AtomicU64 = AtomicU64::new(0);
static USUAL_US: AtomicU64 = AtomicU64::new(0);

/// The title presented at `at` (`crate::host::now_us`), on its own thread. Only
/// with the switch on.
pub(crate) fn presented(at: u64, world: bool, usual_us: Option<u64>) {
    static STARTED: Once = Once::new();
    crate::hitch_more::title_thread(Role::Submit);
    USUAL_US.store(usual_us.unwrap_or(0), Relaxed);
    SHOWN_US.store(if world { at.max(1) } else { 0 }, Relaxed);
    STARTED.call_once(|| {
        if let Err(error) = std::thread::Builder::new().name("xiaohu-look".into()).spawn(watch) {
            tracing::warn!(%error, "long frames: no thread to look at the others");
        }
    });
}

/// For the line: what the looks saw since the start.
pub(crate) fn text() -> Option<String> {
    SUM.lock().unwrap_or_else(|e| e.into_inner()).text()
}

fn watch() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    };
    // It has to run while the threads it looks at do not.
    // SAFETY: the calling thread's own pseudo-handle and a documented priority.
    let me = unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        GetCurrentThreadId()
    };
    let mut buffer = vec![0u64; 1 << 17];
    let mut frame = 0u64;
    let mut looks: Vec<Look> = Vec::with_capacity(MOST_LOOKS);
    loop {
        let rest = Duration::from_millis(if frame == 0 { 100 } else { 4 });
        let asleep = Instant::now();
        std::thread::sleep(rest);
        let late_us = asleep.elapsed().saturating_sub(rest).as_micros() as u64;
        let shown = SHOWN_US.load(Relaxed);
        if shown != frame {
            if frame != 0 && shown.saturating_sub(frame) > LONG_US {
                SUM.lock().unwrap_or_else(|e| e.into_inner()).add(&looks);
            }
            looks.clear();
            frame = shown;
        }
        let age = crate::host::now_us().saturating_sub(shown);
        if shown != 0
            && due(age, USUAL_US.load(Relaxed), looks.len())
            && let Some(seen) = look(&mut buffer, me, crate::hitch_more::role_tids())
        {
            looks.push(Look { late_us, ..seen });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process as Windows writes it: its threads as (id, priority, state).
    fn process(out: &mut Vec<u8>, id: u64, threads: &[(u64, i32, u32)], last: bool) {
        // Entries may have more behind their threads.
        let size = PROCESS_BYTES + threads.len() * THREAD_BYTES + 32;
        let at = out.len();
        out.resize(at + size, 0);
        let mut put = |i: usize, b: &[u8]| out[at + i..at + i + b.len()].copy_from_slice(b);
        put(0, &(if last { 0 } else { size as u32 }).to_le_bytes());
        put(THREADS, &(threads.len() as u32).to_le_bytes());
        put(PROCESS_ID, &id.to_le_bytes());
        for (i, &(tid, priority, state)) in threads.iter().enumerate() {
            let t = PROCESS_BYTES + i * THREAD_BYTES;
            put(t + THREAD_ID, &tid.to_le_bytes());
            put(t + PRIORITY, &priority.to_le_bytes());
            put(t + STATE, &state.to_le_bytes());
        }
    }

    #[test]
    fn threads_that_stand_ready_are_told_from_those_that_wait() {
        let mut b = Vec::new();
        // The idle processors, "running" at priority 0.
        process(&mut b, 0, &[(0, 0, 2), (0, 0, 2)], false);
        process(&mut b, 4, &[(8, 16, 2), (12, 12, 5)], false);
        process(&mut b, 700, &[(701, 8, 2), (702, 8, 2), (703, 8, 1)], false);
        // The game: update ready, render waiting, submit running, a storage
        // thread ready below normal, one chosen for a processor, the looker.
        process(&mut b, 900, &[(1, 10, 1), (2, 10, 5), (3, 10, 2), (4, 7, 7), (5, 9, 3), (6, 15, 2)], true);
        let look = count(&b, 900, 6, [1, 2, 3]).unwrap();
        assert_eq!((look.ready, look.ready_normal, look.running), (3, 2, 1));
        assert_eq!((look.others_running, look.others_below), (3, 2), "the two at 8 run while ours at 10 stands ready");
        assert_eq!(look.roles, [At::Ready, At::Waiting, At::Running]);
        assert_eq!(count(&b, 901, 6, [0; 3]), None);
        // Cut off in the middle: no reading past the end.
        assert_eq!(count(&b[..40], 900, 6, [0; 3]), None);
    }

    #[test]
    fn looks_come_late_in_a_frame_and_not_without_end() {
        assert!(!due(29_999, 20_000, 0));
        assert!(due(30_000, 20_000, 0));
        assert!(!due(37_999, 20_000, 1));
        assert!(due(38_000, 20_000, 1));
        assert!(!due(50_000, 45_000, 0), "every frame of this PC takes 45 ms");
        assert!(due(67_500, 45_000, 0));
        assert!(!due(10_000_000, 20_000, MOST_LOOKS));
    }

    #[test]
    fn the_line_gives_means_and_shares() {
        assert_eq!(Sum::NONE.text(), None);
        let one = Look {
            ready: 6,
            ready_normal: 5,
            running: 3,
            others_running: 13,
            others_below: 12,
            roles: [At::Waiting, At::Ready, At::Waiting],
            took_us: 2_000,
            late_us: 300,
        };
        let mut sum = Sum::NONE;
        sum.add(&[one, Look { ready: 4, roles: [At::Running; ROLES], ..one }]);
        sum.add(&[]);
        let text = sum.text().unwrap();
        assert!(text.starts_with("; 2 looks at the PC's threads inside 1 long ones, "), "{text}");
        assert!(text.contains("3.0 threads running and 5.0 ready without a processor (5.0 of normal"), "{text}");
        assert!(text.contains("of all else 13.0 running, 12.0 of them below"), "{text}");
        assert!(text.contains("render thread ready in 50 %, running in 50 %, waiting in 0 %"), "{text}");
        assert!(text.ends_with("a look took 2.0 ms, its thread of the highest priority woke up to 0.3 ms late"), "{text}");
    }

    #[test]
    fn windows_own_programs_are_named_and_others_only_counted() {
        const BASE: usize = 0x10_0000;
        let mut b = Vec::new();
        let mut starts = Vec::new();
        for (id, threads) in [
            (4, &[(8, 16, 2)][..]),
            (700, &[(701, 8, 2), (702, 8, 2)][..]),
            (710, &[(711, 8, 2)][..]),
            (900, &[(1, 10, 1), (2, 10, 2), (6, 15, 2)][..]),
        ] {
            starts.push(b.len());
            process(&mut b, id, threads, id == 900);
        }
        for (start, name) in starts.iter().zip(["System", "someones-program.exe", "svchost.exe"]) {
            let text: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let at = b.len();
            b[start + IMAGE_NAME..start + IMAGE_NAME + 2].copy_from_slice(&(text.len() as u16).to_le_bytes());
            b[start + IMAGE_NAME + 8..start + IMAGE_NAME + 16].copy_from_slice(&((BASE + at) as u64).to_le_bytes());
            b.extend(text);
        }
        let found = who(&b, BASE, 900, 6).unwrap();
        let text = found.to_string();
        assert_eq!(
            text,
            "the processors then: 1 threads of the game running, 1 ready without one; of other programs 2 running, \
             of system 1, of svchost.exe 1"
        );
        assert_eq!(who(&b[..40], BASE, 900, 6), None);
        // The offsets, against the Windows this runs on: this test's own thread is left out.
        assert!(others(&mut vec![0u64; 16]).is_some());
    }

    /// The offsets, against the Windows this runs on.
    #[test]
    fn windows_tells_of_this_process() {
        // SAFETY: a plain query.
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        // (Too small at first: it grows.)
        let mut buffer = vec![0u64; 16];
        let seen = look(&mut buffer, 0, [me, 0, 0]).expect("a look");
        assert_eq!(seen.roles[0], At::Running, "the thread that asks is running");
        assert!(seen.running >= 1);
    }
}
