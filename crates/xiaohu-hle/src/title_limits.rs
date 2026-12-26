//! Limits the title puts on the work of one frame, made for the console's
//! frame rates (build 1.0.2.1 only).
//!
//! **Timed calls** (`XIAOHU_TIMED_CALLS_SHARE`, off). Parts of the game ask to
//! be called again after so many milliseconds. Each group of them keeps the
//! calls in a heap by the time they are due, and a frame (`+0x29d0e50`) makes
//! those that are due, the oldest first, up to a number: 3, for one group 4.
//! `+0x234420` gives that number, and half of it (rounded up) from 60 frames a
//! second, 0.7 of it at exactly 40, all of it at any other rate, and no end
//! to it in a load. The console knows 30, 40 and 60. Uncapped the title is told
//! 59, which falls among "any other": the full number in every frame, 300 calls
//! a second at 100 frames where the console makes 90 to 120.
//!
//! The right number for a frame is the full one for each 30th of a second it
//! lasts, rounded up ([`share`]): never fewer calls a second than the console
//! makes at 30, whatever the frame rate, and never none. Nothing can be left
//! for good: the oldest call is always the next one, and the title makes a
//! call that is over 750 ms late on top of the number.
//!
//! Off, because the number is right and the gain is not known: it is one or
//! two short calls a group, in frames in which more are due than allowed.
//!
//! **Sound commands** (`XIAOHU_SOUND_AGE`, 3 = the title's). A frame writes
//! what it wants of the sound into one of two slots, and the mixer
//! (`+0x43a6b40`) reads a slot no earlier than three of its mixes after the
//! frame's stamp. The frame after the next needs the slot again: where two
//! frames are shorter than that, it waits. The console never gets there. 1 or
//! 2 lets the mixer read sooner. Off, because the wait has not been measured
//! and sounds may begin less evenly.
//!
//! **Counts** (`XIAOHU_TITLE_LIMIT_COUNTS`, off; changes nothing). Every 5 s
//! a line that says how often a limit of the title's cut work short, for the
//! question whether they matter on a PC at all:
//! - the physics solver (`+0x4baef60`) stops refining a step after 2 ms (a
//!   share of them for each part of a divided step) and four rounds at least;
//!   a step that took long also eases the bodies' constraints for the next
//!   (`+0x4f28930`, up to three times). Counted are the steps, those out of
//!   time before they had settled (one that was at its last round anyway is
//!   among them), those with eased constraints, and the longest;
//! - two streaming loops stop after 500 us of a frame with work left, except
//!   in a load: the one over the wanted pieces of a list (`+0x2287dc0`) and
//!   the one that sets up what was loaded (`+0x227c000`);
//! - the timed calls above: groups asked, groups with more calls due than
//!   they may make, and groups whose oldest is over 750 ms late;
//! - the sound commands of a frame lie in one of two slots, and a frame waits
//!   (`+0x3a80b0`) until the mixer has read the one it needs: how many frames
//!   asked, how many waited over 100 us, all of it together and the longest.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::time::{Duration, Instant};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// `number(group) -> u32`: how many timed calls a group makes in this frame.
const NUMBER: usize = 0x23_4420;
// push rsi; sub rsp, 20h.
const NUMBER_ENTRY: [u8; 5] = [0x56, 0x48, 0x83, 0xEC, 0x20];
/// Its answer in a load: no end to it.
const NO_END: u32 = u32::MAX;
/// In a group: the full number.
const GROUP_FULL: usize = 0x40;
/// The interval of the title's frame-rate setting in microseconds, `u32`.
const INTERVAL_US: usize = 0x98F_84AC;
/// The timer the calls go by, without slow motion: milliseconds `u32` at +0,
/// frames `u32` at +4, the last step in seconds `f32` at +0xC.
const CALLS_TIMER: usize = 0xA94_3768;
const TIMER_FRAMES: usize = 4;
const TIMER_STEP: usize = 0xC;
/// 40 frames a second: from here on up the title's own number is right.
const CONSOLE_INTERVAL_US: u32 = 25_000;
/// The frame rate the full number is made for.
const FULL_AT: f32 = 30.0;

/// The number of timed calls for a frame of `step` seconds: what of `full`
/// belongs to its length, never over the title's `own` number and never none.
/// The title's own where the console has the rate (`interval_us`) or the
/// frame's length is no length.
fn share(own: u32, full: u32, interval_us: u32, step: f32) -> u32 {
    if own == NO_END || interval_us >= CONSOLE_INTERVAL_US || step.is_nan() || step <= 0.0 {
        return own;
    }
    own.min(((full as f32 * step * FULL_AT).ceil() as u32).max(1))
}

/// In a group: its heap, in it the number of calls and where they are, 24
/// bytes each, the first at 1 with the time it is due (`u32` ms) at +0.
const GROUP_HEAP: usize = 0x20;
const HEAP_CALLS: usize = 4;
const HEAP_ITEMS: usize = 8;
const CALL_SIZE: usize = 24;
/// The title makes a call this late in any case.
const LATE_MS: u32 = 750;

/// How many of `calls` in a heap (`due(i)`: when call `i`, from 1, is due)
/// are due at `now`; stops counting above `enough`, which is 30 at most.
fn due_calls(calls: usize, enough: usize, now: u32, due: impl Fn(usize) -> u32) -> usize {
    let enough = enough.min(30);
    // Only calls under a due one can be due: two for each found.
    let mut open = [0usize; 64];
    let (mut waiting, mut found) = (0, 0);
    if calls > 0 {
        (open[0], waiting) = (1, 1);
    }
    while waiting > 0 && found <= enough {
        waiting -= 1;
        let i = open[waiting];
        if due(i) >= now {
            continue;
        }
        found += 1;
        for below in [2 * i, 2 * i + 1] {
            if below <= calls && waiting < open.len() {
                open[waiting] = below;
                waiting += 1;
            }
        }
    }
    found
}

/// What is counted, in the order of [`COUNTS`].
#[derive(Clone, Copy)]
enum Count {
    PhysicsSteps,
    PhysicsCut,
    PhysicsEased,
    ListsCut,
    LoadsCut,
    Groups,
    GroupsFull,
    GroupsLate,
    SoundSlots,
    SoundWaits,
    SoundUs,
}
static COUNTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
/// The longest physics step, in microseconds.
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
/// The longest wait for a slot for sound commands, in microseconds.
static SOUND_LONGEST_US: AtomicU64 = AtomicU64::new(0);

fn count(what: Count) {
    COUNTS[what as usize].fetch_add(1, Relaxed);
}

/// `wait(client)`: until the slot the client writes next has been read. The
/// frame's one way to it is a jump at the end of a function.
const SOUND_WAIT: usize = 0x3A_80B0;
const SOUND_WAIT_JUMP: (usize, [u8; 5]) = (0x3A_80A0, [0xE9, 0x0B, 0x00, 0x00, 0x00]);
/// Below this it is the asking and not a wait.
const SOUND_WAIT_US: u64 = 100;

/// In place of the jump: the wait, with its time taken.
extern "system" fn sound_wait(client: u32) {
    // SAFETY: the function the jump went to, of this image, with its argument.
    let original: extern "system" fn(u32) = unsafe { std::mem::transmute(BASE.load(Relaxed) + SOUND_WAIT) };
    let from = Instant::now();
    original(client);
    let us = from.elapsed().as_micros() as u64;
    count(Count::SoundSlots);
    if us > SOUND_WAIT_US {
        count(Count::SoundWaits);
    }
    COUNTS[Count::SoundUs as usize].fetch_add(us, Relaxed);
    SOUND_LONGEST_US.fetch_max(us, Relaxed);
}

/// `end(owner, step, ms)` at the end of a physics step, and its one call.
const STEP_END: usize = 0x4F2_8930;
const STEP_END_CALL: (usize, [u8; 5]) = (0x4BA_ED0E, [0xE8, 0x1D, 0x9C, 0x37, 0x00]);
/// In a step: how much its constraints are eased, `f32`, 1 = not.
const STEP_EASED: usize = 8;
/// In the solver's round: r9b, "out of time" and four rounds done, and r10b,
/// "settled", are ready: and r9b, dl; and r10b, cl. Flags are set anew behind.
const ROUND_DONE: (usize, [u8; 6]) = (0x4BA_F509, [0x41, 0x20, 0xD1, 0x41, 0x20, 0xCA]);

/// Conditional jumps that a streaming loop with work left takes, or does not
/// take, once its time is up: where, the code, whether taken, the count.
const TIME_UP: [(usize, [u8; 6], bool, Count); 3] = [
    // ja: over 500 us before the next piece.
    (0x228_7E96, [0x0F, 0x87, 0x74, 0x06, 0x00, 0x00], true, Count::ListsCut),
    // je: over before the first of a set.
    (0x227_C2A9, [0x0F, 0x84, 0x41, 0x02, 0x00, 0x00], true, Count::LoadsCut),
    // jne back to the loop: not taken with more to do.
    (0x227_C4EA, [0x0F, 0x85, 0xD0, 0xFD, 0xFF, 0xFF], false, Count::LoadsCut),
];

/// `push rax; mov rax, counter; lock inc qword [rax]; pop rax`.
fn add_one(counter: usize) -> Vec<u8> {
    let mut code = vec![0x50, 0x48, 0xB8];
    code.extend_from_slice(&(counter as u64).to_le_bytes());
    code.extend_from_slice(&[0xF0, 0x48, 0xFF, 0x00, 0x58]);
    code
}

/// The conditional jump `code` (`0F 8x rel32`) of `at`, wherever it stands,
/// that adds one to `counter` on the way `taken` says. Keeps registers and
/// flags.
fn counting_jump(code: [u8; 6], at: usize, counter: usize, taken: bool) -> Vec<u8> {
    let next = at + code.len();
    let away = i32::from_le_bytes([code[2], code[3], code[4], code[5]]);
    let way = |to: usize, counted: bool| {
        let mut way = Vec::new();
        if counted {
            // pushfq; ...; popfq.
            way.push(0x9C);
            way.extend(add_one(counter));
            way.push(0x9D);
        }
        // jmp [rip+0], followed by the address.
        way.extend_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
        way.extend_from_slice(&(to as u64).to_le_bytes());
        way
    };
    let on = way(next, !taken);
    // The same condition with a short jump over the way straight on.
    let mut stub = vec![0x70 | (code[1] & 0x0F), on.len() as u8];
    stub.extend(on);
    stub.extend(way(next.wrapping_add_signed(away as isize), taken));
    stub
}

/// [`ROUND_DONE`], and one to `counter` if the time is up and the step has
/// not settled.
fn counting_round(counter: usize) -> Vec<u8> {
    let add = add_one(counter);
    let mut stub = ROUND_DONE.1.to_vec();
    // test r9b, r9b; jz end; test r10b, r10b; jnz end.
    stub.extend_from_slice(&[0x45, 0x84, 0xC9, 0x74, add.len() as u8 + 5]);
    stub.extend_from_slice(&[0x45, 0x84, 0xD2, 0x75, add.len() as u8]);
    stub.extend(add);
    stub.push(0xC3);
    stub
}

/// In place of the call at the end of a physics step.
extern "system" fn step_end(owner: usize, step: usize, ms: f32) {
    // SAFETY: the function the call named, of this image, with its arguments.
    let original: extern "system" fn(usize, usize, f32) = unsafe { std::mem::transmute(BASE.load(Relaxed) + STEP_END) };
    original(owner, step, ms);
    // SAFETY: the step the function has just worked on, its caller's.
    let eased = unsafe { ((step + STEP_EASED) as *const f32).read() };
    count(Count::PhysicsSteps);
    if eased > 1.0 {
        count(Count::PhysicsEased);
    }
    LONGEST_US.fetch_max((ms * 1000.0) as u64, Relaxed);
}

/// In the mixer, once for each slot: add ecx, 3; cmp eax, ecx; jb: the
/// slot's stamp and the age against the number of mixes done.
const SOUND_AGE: [usize; 2] = [0x43A_6BE6, 0x43A_6C9F];
const SOUND_AGE_CODE: [u8; 7] = [0x83, 0xC1, SOUND_AGE_TITLE, 0x39, 0xC8, 0x72, 0x75];
const SOUND_AGE_TITLE: u8 = 3;

/// The age asked for, `None` for the title's.
fn sound_age(value: Option<&std::ffi::OsStr>) -> Option<u8> {
    xiaohu_core::switch::number_in::<u8>("XIAOHU_SOUND_AGE", value).filter(|age| (1..SOUND_AGE_TITLE).contains(age))
}

/// Has the mixer read a frame's sound commands after `age` mixes.
///
/// # Safety
/// As [`install`], and the image is of the build above.
unsafe fn place_sound_age(base: usize, age: u8) {
    let mut code = SOUND_AGE_CODE;
    code[2] = age;
    // SAFETY: mapped code of this build, compared for both slots before either
    // is written: two ages would let the later frame's commands go first.
    let known = SOUND_AGE.iter().all(|at| unsafe {
        std::slice::from_raw_parts((base + at) as *const u8, SOUND_AGE_CODE.len()) == SOUND_AGE_CODE
    });
    // SAFETY: one byte of an instruction each, compared; no title thread runs.
    let placed = |at: &usize| unsafe { xiaohu_loader::patch(base + at, &SOUND_AGE_CODE, &code) };
    match known.then(|| SOUND_AGE.iter().try_for_each(placed)) {
        Some(Ok(())) => tracing::info!(age, "title limits: the mixer reads a frame's sound commands sooner (XIAOHU_SOUND_AGE)"),
        Some(Err(e)) => tracing::warn!("title limits: XIAOHU_SOUND_AGE not placed: {e}"),
        None => tracing::warn!("title limits: XIAOHU_SOUND_AGE left out: unexpected code"),
    }
}

/// Counts for a group that may make `number` timed calls now.
///
/// # Safety
/// `group` is the group the title asks for, on the thread that is about to
/// make its calls.
unsafe fn count_group(base: usize, group: usize, number: u32) {
    // SAFETY: by contract; the same reads the title makes next.
    let (calls, items, now) = unsafe {
        let heap = ((group + GROUP_HEAP) as *const usize).read();
        (
            ((heap + HEAP_CALLS) as *const u32).read() as usize,
            ((heap + HEAP_ITEMS) as *const usize).read(),
            ((base + CALLS_TIMER) as *const u32).read_volatile(),
        )
    };
    // SAFETY: `i` is one of the heap's calls.
    let due = |i: usize| unsafe { ((items + i * CALL_SIZE) as *const u32).read() };
    count(Count::Groups);
    if due_calls(calls, number as usize, now, due) > number as usize {
        count(Count::GroupsFull);
    }
    if calls > 0 && due(1).wrapping_add(LATE_MS) < now {
        count(Count::GroupsLate);
    }
}

/// Places the counters. Each alone: one that does not fit leaves the others.
///
/// # Safety
/// As [`install`], and the image is of the build above.
unsafe fn place_counters(base: usize) {
    let told = |at: usize, placed: Result<(), xiaohu_loader::DetourError>| {
        if let Err(e) = placed {
            tracing::warn!("title limits: not counted at title+{at:#x}: {e}");
        }
    };
    let counter = |what: Count| &raw const COUNTS[what as usize] as usize;
    // SAFETY: direct calls and whole instructions of this build, compared
    // before anything is written; no branch enters them but at their first;
    // the stubs do what they replace and keep every register the code behind
    // needs; no title thread runs yet.
    unsafe {
        let (at, code) = STEP_END_CALL;
        told(at, xiaohu_loader::call_site(base + at, &code, step_end as *const () as usize));
        let (at, code) = SOUND_WAIT_JUMP;
        told(at, xiaohu_loader::jmp_site(base + at, &code, sound_wait as *const () as usize));
        let (at, code) = ROUND_DONE;
        told(at, xiaohu_loader::call_stub(base + at, &code, &counting_round(counter(Count::PhysicsCut))));
        for (at, code, taken, what) in TIME_UP {
            let stub = counting_jump(code, base + at, counter(what), taken);
            told(at, xiaohu_loader::call_stub_sized(base + at, &code, &stub, true));
        }
    }
}

/// Says every 5 s what was counted.
fn tell() {
    let mut before = 0u32;
    loop {
        std::thread::sleep(Duration::from_secs(5));
        // SAFETY: the timer's count of frames, an aligned global of the image.
        let frames = unsafe { ((BASE.load(Relaxed) + CALLS_TIMER + TIMER_FRAMES) as *const u32).read_volatile() };
        let of = |what: Count| COUNTS[what as usize].swap(0, Relaxed);
        tracing::info!(
            frames = frames.wrapping_sub(std::mem::replace(&mut before, frames)),
            physics_steps = of(Count::PhysicsSteps),
            physics_cut = of(Count::PhysicsCut),
            physics_eased = of(Count::PhysicsEased),
            physics_longest_us = LONGEST_US.swap(0, Relaxed),
            stream_lists_cut = of(Count::ListsCut),
            stream_loads_cut = of(Count::LoadsCut),
            call_groups = of(Count::Groups),
            call_groups_full = of(Count::GroupsFull),
            call_groups_late = of(Count::GroupsLate),
            sound_slots = of(Count::SoundSlots),
            sound_waits = of(Count::SoundWaits),
            sound_wait_us = of(Count::SoundUs),
            sound_wait_longest_us = SOUND_LONGEST_US.swap(0, Relaxed),
            "title limits: 5 s; what was cut short by the title's own limits on a frame (XIAOHU_TITLE_LIMIT_COUNTS)"
        );
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
/// The function as it was.
static OWN_NUMBER: AtomicUsize = AtomicUsize::new(0);
/// What the switches ask for, set before the hook is placed.
static SHARES: AtomicBool = AtomicBool::new(false);
static COUNTING: AtomicBool = AtomicBool::new(false);

/// In place of `number(group)`.
extern "system" fn number(group: usize) -> u32 {
    // SAFETY: the function as it was, with its one argument.
    let original: extern "system" fn(usize) -> u32 = unsafe { std::mem::transmute(OWN_NUMBER.load(Ordering::Acquire)) };
    let own = original(group);
    if own == NO_END {
        return own;
    }
    let base = BASE.load(Relaxed);
    // SAFETY: the group the function has just read the same number of, and two
    // aligned globals of the mapped image, written before the calls are made.
    let (full, interval_us, step) = unsafe {
        (
            ((group + GROUP_FULL) as *const u32).read(),
            ((base + INTERVAL_US) as *const u32).read_volatile(),
            ((base + CALLS_TIMER + TIMER_STEP) as *const f32).read_volatile(),
        )
    };
    let number = if SHARES.load(Relaxed) { share(own, full, interval_us, step) } else { own };
    if COUNTING.load(Relaxed) {
        // SAFETY: the title is about to make this group's calls on this thread.
        unsafe { count_group(base, group, number) };
    }
    number
}

/// Places what the switches ask for (build 1.0.2.1 only).
///
/// # Safety
/// `base` must be the mapped title image before any title thread executes.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    let shares = xiaohu_core::switch::on_either("XIAOHU_TIMED_CALLS_SHARE", "VICTORY_TIMED_CALLS_SHARE");
    let counting = xiaohu_core::switch::on_either("XIAOHU_TITLE_LIMIT_COUNTS", "VICTORY_TITLE_LIMIT_COUNTS");
    let sound_age = sound_age(std::env::var_os("XIAOHU_SOUND_AGE").as_deref());
    if !shares && !counting && sound_age.is_none() {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::warn!(
            "title limits: XIAOHU_TIMED_CALLS_SHARE / XIAOHU_TITLE_LIMIT_COUNTS / XIAOHU_SOUND_AGE left out: not for this              game build (1.0.2.1 only)"
        );
        return;
    }
    BASE.store(base, Relaxed);
    SHARES.store(shares, Relaxed);
    COUNTING.store(counting, Relaxed);
    if let Some(age) = sound_age {
        // SAFETY: the caller's image, of the build checked above.
        unsafe { place_sound_age(base, age) };
    }
    if !shares && !counting {
        return;
    }
    // SAFETY: the function's first bytes, compared before anything is written;
    // no branch enters them, and no title thread runs yet.
    match unsafe { xiaohu_loader::detour(base + NUMBER, &NUMBER_ENTRY, &[], number as *const () as usize, &OWN_NUMBER) } {
        Ok(()) if shares => {
            tracing::info!("title limits: the timed calls of a frame go by its length (XIAOHU_TIMED_CALLS_SHARE=1)");
        }
        Ok(()) => {}
        Err(e) => tracing::warn!("title limits: title+{NUMBER:#x} not placed: {e}"),
    }
    if !counting {
        return;
    }
    // SAFETY: the caller's image, of the build checked above.
    unsafe { place_counters(base) };
    if let Err(e) = std::thread::Builder::new().name("xiaohu-limits".to_owned()).spawn(tell) {
        tracing::warn!("title limits: thread not started: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's own number (`+0x234490`).
    fn own(full: u32, interval_us: u32) -> u32 {
        let rate = (1e6 / interval_us as f32) as i32;
        let part = match rate {
            60.. => 0.5,
            40 => 0.7,
            _ => 1.0,
        };
        (full as f32 * part).ceil() as u32
    }

    const UNCAPPED_US: u32 = 16_949;

    #[test]
    fn uncapped_the_title_gives_the_full_number_to_every_frame() {
        assert_eq!(own(3, UNCAPPED_US), 3);
        assert_eq!((own(3, 33_333), own(3, 25_000), own(3, 16_666)), (3, 3, 2));
        assert_eq!((own(4, 33_333), own(4, 25_000), own(4, 16_666)), (4, 3, 2));
    }

    #[test]
    fn a_second_never_gets_fewer_calls_than_on_the_console_and_no_frame_none() {
        for full in [1, 3, 4] {
            for fps in [31, 45, 47, 60, 75, 90, 100, 144, 240, 1000] {
                let n = share(own(full, UNCAPPED_US), full, UNCAPPED_US, 1.0 / fps as f32);
                assert!(n >= 1 && n <= full, "{full} at {fps}: {n}");
                assert!(n * fps >= full * 30, "{full} at {fps}: {n}");
            }
        }
        let at = |fps: f32| share(3, 3, UNCAPPED_US, 1.0 / fps);
        assert_eq!((at(47.0), at(75.0), at(100.0), at(144.0)), (2, 2, 1, 1));
    }

    #[test]
    fn a_long_frame_gets_the_full_number_and_no_more() {
        assert_eq!(share(3, 3, UNCAPPED_US, 1.0 / 20.0), 3);
        assert_eq!(share(4, 4, UNCAPPED_US, 1.0 / 15.0), 4);
    }

    #[test]
    fn the_consoles_rates_keep_the_titles_number() {
        for (full, us) in [(3, 33_333), (4, 33_333), (3, 25_000), (4, 25_000)] {
            for step in [0.008, 0.0249, 0.033, 0.05] {
                assert_eq!(share(own(full, us), full, us, step), own(full, us));
            }
        }
        // At 60, a frame that took longer gets no more than the title gives.
        assert_eq!(share(own(3, 16_666), 3, 16_666, 0.03), 2);
        // Told 60 and drawing 120: one a frame, still 120 a second.
        assert_eq!(share(own(3, 16_666), 3, 16_666, 1.0 / 120.0), 1);
    }

    #[test]
    fn due_calls_are_found_from_the_top_of_the_heap() {
        // A heap by time: [1] is the first due.
        let heap = [0, 10, 20, 12, 30, 21, 13, 90];
        let brute = |now: u32| heap[1..].iter().filter(|t| **t < now).count();
        for now in 0..100 {
            assert_eq!(due_calls(7, 30, now, |i| heap[i]), brute(now), "{now}");
            // Never counts on past what is asked for.
            assert_eq!(due_calls(7, 3, now, |i| heap[i]), brute(now).min(4), "{now}");
        }
        assert_eq!(due_calls(0, 3, 100, |_| panic!("nothing to look at")), 0);
        // All of many are due: neither endless nor out of bounds.
        assert_eq!(due_calls(5000, usize::MAX, 1, |i| u32::from(i > 5000)), 31);
    }

    #[test]
    fn only_a_shorter_sound_age_is_taken() {
        let read = |v: &str| sound_age(Some(std::ffi::OsStr::new(v)));
        assert_eq!((read("1"), read("2")), (Some(1), Some(2)));
        for own in ["", "0", "3", "4", "300", "-1", "soon"] {
            assert_eq!(read(own), None, "{own:?}");
        }
        assert_eq!(sound_age(None), None);
    }

    #[test]
    fn the_counted_calls_name_the_functions_meant() {
        let (at, call) = STEP_END_CALL;
        let away = i32::from_le_bytes([call[1], call[2], call[3], call[4]]);
        assert_eq!((at + 5).wrapping_add_signed(away as isize), STEP_END);
        let (at, jump) = SOUND_WAIT_JUMP;
        let away = i32::from_le_bytes([jump[1], jump[2], jump[3], jump[4]]);
        assert_eq!((jump[0], (at + 5).wrapping_add_signed(away as isize)), (0xE9, SOUND_WAIT));
        let goals = TIME_UP.map(|(at, code, ..)| {
            assert!(code[0] == 0x0F && code[1] & 0xF0 == 0x80);
            (at + 6).wrapping_add_signed(i32::from_le_bytes([code[2], code[3], code[4], code[5]]) as isize)
        });
        assert_eq!(goals, [0x228_8510, 0x227_C4F0, 0x227_C2C0]);
    }

    /// Runs `code` in a page of its own, patched by `patch` first.
    #[cfg(target_arch = "x86_64")]
    fn with_page(code: &[u8], patch: impl FnOnce(usize), run: impl FnOnce(usize)) {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: a fresh private page, written before it runs.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast(), code.len());
            patch(page as usize);
            run(page as usize);
            assert_ne!(VirtualFree(page, 0, MEM_RELEASE), 0);
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_counted_jump_goes_where_it_went_and_counts_one_way() {
        // cmp ecx, edx; ja +6; mov eax, 1; ret; mov eax, 2; ret.
        let code = [
            0x39, 0xD1, 0x0F, 0x87, 6, 0, 0, 0, 0xB8, 1, 0, 0, 0, 0xC3, 0xB8, 2, 0, 0, 0, 0xC3,
        ];
        for taken in [true, false] {
            let counter = AtomicU64::new(0);
            let jump: [u8; 6] = code[2..8].try_into().unwrap();
            with_page(
                &code,
                |page| {
                    let stub = counting_jump(jump, page + 2, counter.as_ptr() as usize, taken);
                    // SAFETY: whole instructions of our page, which nothing runs yet.
                    unsafe { xiaohu_loader::call_stub_sized(page + 2, &jump, &stub, true) }.unwrap();
                },
                |page| {
                    // SAFETY: the code above, `fn(ecx, edx) -> eax`.
                    let over: extern "system" fn(u32, u32) -> u32 = unsafe { std::mem::transmute(page) };
                    assert_eq!([over(5, 3), over(3, 5), over(4, 4), over(9, 0), over(0, 1)], [2, 1, 1, 2, 1]);
                },
            );
            assert_eq!(counter.load(Relaxed), if taken { 2 } else { 3 });
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_counted_round_leaves_the_solvers_answers_and_counts_time_without_settling() {
        // fn(cl: small enough, dl: rounds, r8b: time over, r9b: free to settle):
        // mov r10b, r9b; mov r9b, r8b; <the two ands>;
        // movzx eax, r9b; movzx ecx, r10b; shl ecx, 1; or eax, ecx; ret.
        let mut code = vec![0x45, 0x88, 0xCA, 0x45, 0x88, 0xC1];
        code.extend_from_slice(&ROUND_DONE.1);
        code.extend_from_slice(&[
            0x41, 0x0F, 0xB6, 0xC1, 0x41, 0x0F, 0xB6, 0xCA, 0xD1, 0xE1, 0x09, 0xC8, 0xC3,
        ]);
        let counter = AtomicU64::new(0);
        with_page(
            &code,
            |page| {
                let stub = counting_round(counter.as_ptr() as usize);
                // SAFETY: whole instructions of our page, which nothing runs yet.
                unsafe { xiaohu_loader::call_stub(page + 6, &ROUND_DONE.1, &stub) }.unwrap();
            },
            |page| {
                // SAFETY: the code above.
                let round: extern "system" fn(u32, u32, u32, u32) -> u32 = unsafe { std::mem::transmute(page) };
                let mut cut = 0;
                for bits in 0..16u32 {
                    let [small, rounds, over, free] = [0, 1, 2, 3].map(|b| bits >> b & 1);
                    let (time_up, settled) = (over & rounds, free & small);
                    assert_eq!(round(small, rounds, over, free), time_up | settled << 1, "{bits:04b}");
                    cut += u64::from(time_up == 1 && settled == 0);
                    assert_eq!(counter.load(Relaxed), cut, "{bits:04b}");
                }
                assert!(cut > 0);
            },
        );
    }

    #[test]
    fn a_load_and_a_step_that_is_none_change_nothing() {
        assert_eq!(share(NO_END, 3, UNCAPPED_US, 0.01), NO_END);
        for step in [0.0, -1.0, f32::NAN] {
            assert_eq!(share(3, 3, UNCAPPED_US, step), 3);
        }
        assert_eq!(share(0, 0, UNCAPPED_US, 0.01), 0, "a group without calls");
    }
}
