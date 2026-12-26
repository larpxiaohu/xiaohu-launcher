//! The save's wait for memory, counted in time (build 1.0.2.1 only).
//!
//! Before a save or a load the title asks its streaming for a buffer, and
//! looks once a frame whether the memory is there. It gives up after 100
//! frames: the console's 3.3 s at 30 frames a second, but 1.7 s at 60, 0.8 s
//! at 120 and 0.4 s at 240, and then says that it could not save. A streaming
//! pool that is full needs the same time to make room at every frame rate.
//!
//! With `XIAOHU_SAVE_WAIT` (on; `0` leaves the title alone) a request is given
//! up only when its frames have passed and also the time they take on the
//! console. So nothing is ever given up earlier than by the title, and at 30
//! frames a second or below nothing changes.
//!
//! The title's own words stay as they are: `+0x1420e90` writes the frame at
//! which a request is over behind its handle, 0 for none, and `+0x25967d0`
//! compares. 26 places ask; the four with an end (`+0x2627d60`, `+0x2899550`,
//! `+0x289b5c0`, `+0x289cb10`) are the save module's. The time is kept here,
//! beside the handle's address and its frame: a handle that was moved or
//! asked anew is not mistaken for it, and goes by the title's frames alone.
//! The clock is Windows' and not the title's game timer, which can stand
//! still in a menu, where a player saves: a wait by it might never end.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "XIAOHU_SAVE_WAIT";
const SWITCH_ALIAS: &str = "VICTORY_SAVE_WAIT";

/// `request(handle, bytes, kind, category, frames)`.
const REQUEST: usize = 0x142_0E90;
// push r15, r14, rsi.
const REQUEST_ENTRY: [u8; 5] = [0x41, 0x57, 0x41, 0x56, 0x56];
/// In it: the end is the frame count and `frames`, or 0, at handle+4.
const REQUEST_END: (usize, [u8; 16]) = (
    0x142_0EEB,
    [0x8B, 0x05, 0x53, 0xE0, 0x79, 0x09, 0x01, 0xE8, 0x85, 0xED, 0x0F, 0x44, 0xC5, 0x89, 0x46, 0x04],
);
/// `given_up(handle) -> bool`: over, and the memory is not there; then the
/// handle is let go.
const GIVEN_UP: usize = 0x259_67D0;
// push rsi; sub rsp, 20h.
const GIVEN_UP_ENTRY: [u8; 5] = [0x56, 0x48, 0x83, 0xEC, 0x20];
/// In it: the frame count against handle+4, not above is not over.
const GIVEN_UP_TEST: (usize, [u8; 11]) =
    (0x259_67E7, [0x8B, 0x05, 0x57, 0x87, 0x62, 0x08, 0x3B, 0x46, 0x04, 0x76, 0x0C]);
/// The title's count of frames, `u32`.
const FRAMES: usize = 0xABB_EF44;
/// The rate the title's numbers of frames are made for.
const CONSOLE_FPS: u64 = 30;

/// The time `frames` take on the console.
fn console_ms(frames: u32) -> u64 {
    u64::from(frames) * 1000 / CONSOLE_FPS
}

/// A request with an end.
struct Wait {
    handle: usize,
    /// The word at handle+4 as the title wrote it: the last frame.
    last: u32,
    asked: Instant,
    /// How long the console waits.
    least: Duration,
    /// It was said that the title would have given up.
    said: bool,
}

/// What to do about a request the title asks about.
#[derive(Debug, PartialEq)]
enum Verdict {
    /// Not one of ours, or its time is over too: as the title has it.
    Title,
    /// Not yet. With the time waited where the title would give up now, once.
    Wait(Option<Duration>),
}

/// The save module has four such handles, one after another as a rule.
const MOST: usize = 16;

struct Waits(Vec<Wait>);

impl Waits {
    fn asked(&mut self, handle: usize, last: u32, frames: u32, now: Instant) {
        self.0.retain(|w| w.handle != handle);
        if last == 0 || frames == 0 {
            return;
        }
        if self.0.len() >= MOST {
            self.0.remove(0);
        }
        let least = Duration::from_millis(console_ms(frames));
        self.0.push(Wait { handle, last, asked: now, least, said: false });
    }

    /// `frame` is the title's count now, compared as the title compares.
    fn verdict(&mut self, handle: usize, last: u32, frame: u32, now: Instant) -> Verdict {
        let Some(wait) = self.0.iter_mut().find(|w| w.handle == handle && w.last == last) else {
            return Verdict::Title;
        };
        let waited = now.saturating_duration_since(wait.asked);
        if waited >= wait.least {
            return Verdict::Title;
        }
        let first = frame > last && !wait.said;
        wait.said |= first;
        Verdict::Wait(first.then_some(waited))
    }

    /// The title gave the request up: how long it had waited.
    fn over(&mut self, handle: usize, last: u32, now: Instant) -> Option<Duration> {
        let at = self.0.iter().position(|w| w.handle == handle && w.last == last)?;
        Some(now.saturating_duration_since(self.0.swap_remove(at).asked))
    }
}

static WAITS: Mutex<Waits> = Mutex::new(Waits(Vec::new()));
static BASE: AtomicUsize = AtomicUsize::new(0);
/// The functions as they were.
static OWN_REQUEST: AtomicUsize = AtomicUsize::new(0);
static OWN_GIVEN_UP: AtomicUsize = AtomicUsize::new(0);

type Request = extern "system" fn(*mut u32, u64, u32, u32, u32);
type GivenUp = extern "system" fn(*mut u32) -> u8;

/// In place of `request`: the function, then its time is noted.
extern "system" fn request(handle: *mut u32, bytes: u64, kind: u32, category: u32, frames: u32) {
    // SAFETY: the function as it was, with its arguments.
    let original: Request = unsafe { std::mem::transmute(OWN_REQUEST.load(Ordering::Acquire)) };
    original(handle, bytes, kind, category, frames);
    if frames == 0 {
        return;
    }
    // SAFETY: the function has just written this word of the caller's handle.
    let last = unsafe { handle.add(1).read() };
    WAITS.lock().unwrap_or_else(PoisonError::into_inner).asked(handle as usize, last, frames, Instant::now());
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!(
            bytes,
            frames,
            at_least_ms = console_ms(frames),
            "save wait: the title asked for a save's memory (said once)"
        );
    }
}

/// In place of `given_up`: not before the console's time is over too.
extern "system" fn given_up(handle: *mut u32) -> u8 {
    // SAFETY: the function as it was, with its argument.
    let original: GivenUp = unsafe { std::mem::transmute(OWN_GIVEN_UP.load(Ordering::Acquire)) };
    // SAFETY: the caller's handle; the function reads this word first.
    let last = unsafe { handle.add(1).read() };
    if last == 0 {
        return original(handle);
    }
    // SAFETY: an aligned global of the mapped image.
    let frame = unsafe { (BASE.load(Relaxed).wrapping_add(FRAMES) as *const u32).read_volatile() };
    let verdict =
        WAITS.lock().unwrap_or_else(PoisonError::into_inner).verdict(handle as usize, last, frame, Instant::now());
    if let Verdict::Wait(first) = verdict {
        if let Some(waited) = first {
            tracing::info!(
                waited_ms = waited.as_millis() as u64,
                "save wait: the memory for a save is not there yet; by its count of frames the title would have \
                 given up now, it goes on waiting ({SWITCH}=0: gives up)"
            );
        }
        return 0;
    }
    let answer = original(handle);
    if answer != 0 {
        let waited = WAITS.lock().unwrap_or_else(PoisonError::into_inner).over(handle as usize, last, Instant::now());
        tracing::warn!(
            waited_ms = waited.map(|w| w.as_millis() as u64),
            "save wait: the title gave up waiting for a save's memory; this save or load fails"
        );
    }
    answer
}

/// Whether the two functions count as described.
///
/// # Safety
/// `base` is the mapped image of the build above.
unsafe fn known(base: usize) -> bool {
    let same = |at: usize, code: &[u8]| {
        // SAFETY: mapped code of the image, by contract.
        unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) == code }
    };
    same(REQUEST, &REQUEST_ENTRY)
        && same(REQUEST_END.0, &REQUEST_END.1)
        && same(GIVEN_UP, &GIVEN_UP_ENTRY)
        && same(GIVEN_UP_TEST.0, &GIVEN_UP_TEST.1)
}

/// Has the save's wait counted in time (build 1.0.2.1 only).
///
/// # Safety
/// `base` must be the mapped title image before any title thread executes.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if xiaohu_core::switch::asked_either(SWITCH, SWITCH_ALIAS) == Some(false) {
        tracing::info!("save wait: counted in frames, as the title has it ({SWITCH}=0)");
        return;
    }
    // SAFETY: the caller's image, read only after its build is known.
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) || !unsafe { known(base) } {
        tracing::warn!("save wait: this build's code is not the known one; counted in frames, as the title has it");
        return;
    }
    BASE.store(base, Relaxed);
    // SAFETY: both functions' first bytes, compared again before anything is
    // written; whole instructions no branch enters; no title thread runs yet.
    // One without the other changes nothing: no time noted, or none asked for.
    let placed = unsafe {
        xiaohu_loader::detour(base + REQUEST, &REQUEST_ENTRY, &[], request as *const () as usize, &OWN_REQUEST)
            .and_then(|()| {
                let hook = given_up as *const () as usize;
                xiaohu_loader::detour(base + GIVEN_UP, &GIVEN_UP_ENTRY, &[], hook, &OWN_GIVEN_UP)
            })
    };
    match placed {
        Ok(()) => tracing::info!("save wait: counted in time, at least as long as on the console ({SWITCH})"),
        Err(e) => tracing::warn!("save wait: counted in frames, as the title has it: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HANDLE: usize = 0x1000;
    const ASKED: u32 = 100;

    fn none() -> Waits {
        Waits(Vec::new())
    }

    /// Asks at frame 5,000, then looks once a frame; the ms after which the
    /// request is given up.
    fn gives_up_after(fps: u32) -> u64 {
        let zero = Instant::now();
        let mut waits = none();
        let last = 5_000 + ASKED;
        waits.asked(HANDLE, last, ASKED, zero);
        (1..100_000u32)
            .find_map(|n| {
                let ms = u64::from(n) * 1000 / u64::from(fps);
                let now = zero + Duration::from_millis(ms);
                let title = waits.verdict(HANDLE, last, 5_000 + n, now) == Verdict::Title;
                (title && 5_000 + n > last).then_some(ms)
            })
            .expect("given up at last")
    }

    #[test]
    fn a_save_waits_as_long_as_on_the_console_at_every_frame_rate() {
        for fps in [31, 47, 60, 90, 120, 240, 1000] {
            let ms = gives_up_after(fps);
            assert!((3333..=3334 + 1000 / u64::from(fps)).contains(&ms), "{fps}: {ms}");
        }
    }

    #[test]
    fn it_is_never_shorter_than_the_titles_own_count() {
        for fps in [5, 15, 24, 30] {
            assert_eq!(gives_up_after(fps), 101 * 1000 / u64::from(fps), "{fps}");
        }
    }

    #[test]
    fn after_a_standstill_the_titles_count_decides() {
        // The PC slept: the time is over at the next frame, the count is not.
        let zero = Instant::now();
        let mut waits = none();
        waits.asked(HANDLE, 200, ASKED, zero);
        assert_eq!(waits.verdict(HANDLE, 200, 101, zero + Duration::from_secs(3600)), Verdict::Title);
    }

    #[test]
    fn what_was_not_noted_is_the_titles() {
        let zero = Instant::now();
        let mut waits = none();
        assert_eq!(waits.verdict(HANDLE, 200, 300, zero), Verdict::Title);
        // No end: nothing to note.
        waits.asked(HANDLE, 0, 0, zero);
        assert!(waits.0.is_empty());
        waits.asked(HANDLE, 200, ASKED, zero);
        // Another handle, and the same place with another end.
        assert_eq!(waits.verdict(HANDLE + 8, 200, 300, zero), Verdict::Title);
        assert_eq!(waits.verdict(HANDLE, 201, 300, zero), Verdict::Title);
        assert_eq!(waits.verdict(HANDLE, 200, 150, zero), Verdict::Wait(None));
    }

    #[test]
    fn asking_anew_starts_anew_and_the_table_stays_small() {
        let zero = Instant::now();
        let late = zero + Duration::from_secs(3);
        let mut waits = none();
        waits.asked(HANDLE, 200, ASKED, zero);
        waits.asked(HANDLE, 900, ASKED, late);
        assert_eq!(waits.0.len(), 1);
        let two = Duration::from_secs(2);
        assert_eq!(waits.verdict(HANDLE, 900, 901, late + two), Verdict::Wait(Some(two)));
        for n in 0..100 {
            waits.asked(n * 8, 200, ASKED, zero);
        }
        assert_eq!(waits.0.len(), MOST);
    }

    #[test]
    fn going_on_is_said_once_and_the_end_is_measured() {
        let zero = Instant::now();
        let ms = |n| zero + Duration::from_millis(n);
        let mut waits = none();
        waits.asked(HANDLE, 200, ASKED, zero);
        assert_eq!(waits.verdict(HANDLE, 200, 200, ms(400)), Verdict::Wait(None));
        assert_eq!(waits.verdict(HANDLE, 200, 201, ms(420)), Verdict::Wait(Some(Duration::from_millis(420))));
        assert_eq!(waits.verdict(HANDLE, 200, 202, ms(424)), Verdict::Wait(None));
        assert_eq!(waits.verdict(HANDLE, 200, 999, ms(3333)), Verdict::Title);
        assert_eq!(waits.over(HANDLE, 200, ms(3340)), Some(Duration::from_millis(3340)));
        assert_eq!(waits.over(HANDLE, 200, ms(3340)), None);
    }

    #[test]
    fn the_checked_code_reads_the_count_of_frames() {
        for (at, code) in [(REQUEST_END.0, &REQUEST_END.1[..6]), (GIVEN_UP_TEST.0, &GIVEN_UP_TEST.1[..6])] {
            let away = i32::from_le_bytes([code[2], code[3], code[4], code[5]]);
            assert_eq!((at + 6).wrapping_add_signed(away as isize), FRAMES);
        }
    }

    /// The two hooks over stand-ins for the title's functions.
    #[test]
    fn the_hooks_keep_the_titles_arguments_and_answers() {
        extern "system" fn asks(handle: *mut u32, bytes: u64, kind: u32, category: u32, frames: u32) {
            assert_eq!((bytes, kind, category), (0x1_0000_0010, 1, 0x29));
            // SAFETY: the test's own handle.
            unsafe { handle.cast::<[u32; 2]>().write([7, if frames == 0 { 0 } else { 5_000 + frames }]) };
        }
        extern "system" fn over(handle: *mut u32) -> u8 {
            // SAFETY: as above.
            unsafe { handle.cast::<[u32; 2]>().write([0, 0]) };
            1
        }
        // The title's count of frames, far past the request's.
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(90_000);
        BASE.store((COUNT.as_ptr() as usize).wrapping_sub(FRAMES), Relaxed);
        OWN_REQUEST.store(asks as *const () as usize, Ordering::Release);
        OWN_GIVEN_UP.store(over as *const () as usize, Ordering::Release);
        let mut handle = [9u32, 9];
        let at = handle.as_mut_ptr();
        // SAFETY: the test's own handle.
        let now = || unsafe { at.cast::<[u32; 2]>().read() };
        request(at, 0x1_0000_0010, 1, 0x29, ASKED);
        assert_eq!(now(), [7, 5_100]);
        // Past the frames, not past the time: the handle is kept.
        assert_eq!(given_up(at), 0);
        assert_eq!(now(), [7, 5_100]);
        // The time is over too: the title's own function decides.
        for wait in &mut WAITS.lock().unwrap().0 {
            wait.least = Duration::ZERO;
        }
        assert_eq!(given_up(at), 1);
        assert_eq!(now(), [0, 0]);
        assert!(WAITS.lock().unwrap().0.is_empty());
        // A request without an end is not noted, and asked of the title.
        request(at, 0x1_0000_0010, 1, 0x29, 0);
        assert!(WAITS.lock().unwrap().0.is_empty());
        assert_eq!(given_up(at), 1);
    }
}
