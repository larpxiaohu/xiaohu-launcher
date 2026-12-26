//! The picture's brightness keeps its way while the phone in the game is opened and closed, build
//! 1.0.2.1 only: on with `XIAOHU_PHONE_LIGHT=1` (alias `VICTORY_PHONE_LIGHT`), off by itself.
//!
//! **What goes wrong.** A script gives the picture another look by a native that sets a "modifier"
//! (`+0x3C23680`) and takes it away by another (`+0x3C35F40`). Both also ask for the brightness to
//! start anew for three frames (`[+0x7659800]`, counted down at `+0x5553232`): what the eye had got
//! used to is forgotten. That is right for a cut to another place. The phone is opened and closed in
//! the same place, and there it can show as a flash or a dip, most of all while the eye still gets
//! used to a dark or a bright place.
//!
//! **What this does.** Both natives do all they did, but the phone's own look ([`PHONE`]) does not
//! ask for the start anew, neither when it comes onto a picture without one nor when it goes. Every
//! other look asks as before, and a start anew that something else asked for goes on.
//!
//! That [`PHONE`] is the phone's is another project's finding (CREDITS.md); the title has no names.
//! The first looks a run sets are said in the log, with what became of them.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "XIAOHU_PHONE_LIGHT";
const SWITCH_ALIAS: &str = "VICTORY_PHONE_LIGHT";

/// The phone's look, as a script names it.
const PHONE: u32 = 0x89FC_4A95;
/// No look is set.
const NONE: i32 = -1;
/// So many frames the title starts the brightness anew.
const ANEW: u32 = 3;
/// So many looks are said in the log.
const SAID: u32 = 24;

const SET: usize = 0x3C2_3680;
#[rustfmt::skip]
const SET_CODE: [u8; 48] = [
    0x48, 0x83, 0xEC, 0x28,                                     // sub rsp, 28h
    0x89, 0xCA,                                                 // mov edx, ecx
    0x48, 0x8D, 0x0D, 0x33, 0x32, 0xF2, 0x06,                   // lea rcx, [the looks]
    0xE8, 0xAE, 0xE9, 0xA5, 0xFC,                               // call the look-up
    0x89, 0x05, 0x6C, 0x84, 0xF2, 0x06,                         // mov [the look], eax
    0xC7, 0x05, 0x6A, 0x84, 0xF2, 0x06, 0xFF, 0xFF, 0xFF, 0xFF, // mov [the next look], -1
    0xB9, 0x03, 0x00, 0x00, 0x00,                               // mov ecx, 3
    0x48, 0x83, 0xC4, 0x28,                                     // add rsp, 28h
    0xE9, 0x40, 0xA2, 0xF5, 0x01,                               // jmp to the asking
];
/// Of it, the whole instructions the jump to ours is written over.
const SET_HEAD: usize = 6;

const CLEAR: usize = 0x3C3_5F40;
#[rustfmt::skip]
const CLEAR_CODE: [u8; 44] = [
    0x48, 0xB8, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x80, 0x3F, // mov rax, (-1, 1.0)
    0xB9, 0x03, 0x00, 0x00, 0x00,                               // mov ecx, 3
    0x48, 0x89, 0x05, 0xAE, 0x5B, 0xF1, 0x06,                   // mov [the look and its strength], rax
    0xC7, 0x05, 0xAC, 0x5B, 0xF1, 0x06, 0xFF, 0xFF, 0xFF, 0xFF, // mov [the next look], -1
    0xC6, 0x05, 0xB1, 0x5B, 0xF1, 0x06, 0x00,                   // mov byte [on the way to it], 0
    0xE9, 0x84, 0x79, 0xF4, 0x01,                               // jmp to the asking
];
const CLEAR_HEAD: usize = 10;

/// `look_up(the looks, name) -> its place among them, or -1`. Only reads.
const LOOK_UP: usize = 0x68_2040;
const LOOK_UP_CODE: [u8; 13] = [0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE, 0xE8, 0xD3, 0x2C, 0xE1, 0xFF];
/// `mov [the frames], ecx; ret`.
const ASK: usize = 0x5B7_D8F0;
const ASK_CODE: [u8; 7] = [0x89, 0x0D, 0x0A, 0xBF, 0xAD, 0x01, 0xC3];

const LOOKS: usize = 0xAB4_68C0;
const LOOK: usize = 0xAB4_BB04;
const NEXT_LOOK: usize = 0xAB4_BB0C;
const ON_THE_WAY: usize = 0xAB4_BB18;
const FRAMES: usize = 0x765_9800;

type LookUp = extern "system" fn(usize, u32) -> i32;

/// The title's own numbers, by their addresses.
#[derive(Clone, Copy)]
struct Title {
    /// The look (an `i32`) and, behind it, its strength (an `f32`).
    look: *mut [u32; 2],
    next_look: *mut i32,
    on_the_way: *mut u8,
    frames: *mut u32,
}

// SAFETY: addresses in the title's image, which stays for the run. Both natives write there holding
// the title's own lock, as they always did.
unsafe impl Send for Title {}
// SAFETY: as above.
unsafe impl Sync for Title {}

impl Title {
    /// The look `name` comes, which stands at `to` ([`NONE`]: the title knows none of the name);
    /// `phone` is where the phone's stands. Whether the brightness keeps its way.
    ///
    /// # Safety
    /// The addresses are the title's, or a test's.
    unsafe fn set(&self, name: u32, to: i32, phone: i32) -> bool {
        // SAFETY: by contract; what the title's function did, in its order.
        unsafe {
            let was = self.look.cast::<i32>().read_volatile();
            self.look.cast::<i32>().write_volatile(to);
            self.next_look.write_volatile(NONE);
            let keeps = name == PHONE && to != NONE && (was == NONE || was == phone);
            if !keeps {
                self.frames.write_volatile(ANEW);
            }
            keeps
        }
    }

    /// The look goes. Whether the brightness keeps its way.
    ///
    /// # Safety
    /// As [`Self::set`].
    unsafe fn clear(&self, phone: i32) -> bool {
        // SAFETY: by contract; what the title's function did, in its order.
        unsafe {
            let was = self.look.cast::<i32>().read_volatile();
            // One write, as the title's: nobody may see the one without the other.
            let none = u64::from(1f32.to_bits()) << 32 | u64::from(NONE as u32);
            self.look.cast::<u64>().write_unaligned(none);
            self.next_look.write_volatile(NONE);
            self.on_the_way.write_volatile(0);
            let keeps = was != NONE && was == phone;
            if !keeps {
                self.frames.write_volatile(ANEW);
            }
            keeps
        }
    }
}

static TITLE: OnceLock<(Title, usize)> = OnceLock::new();
static LOOKS_SAID: AtomicU32 = AtomicU32::new(0);

fn place_of(base: usize, name: u32) -> i32 {
    // SAFETY: the look-up's code was compared at the start; it reads the title's table alone.
    let look_up = unsafe { std::mem::transmute::<usize, LookUp>(base + LOOK_UP) };
    look_up(base + LOOKS, name)
}

extern "system" fn set(name: u32) {
    let Some(&(title, base)) = TITLE.get() else { return };
    let to = place_of(base, name);
    let phone = if name == PHONE { to } else { NONE };
    // SAFETY: the title's own addresses, on the thread and under the lock the title calls this with.
    let keeps = unsafe { title.set(name, to, phone) };
    say(Some(name), keeps);
}

extern "system" fn clear() {
    let Some(&(title, base)) = TITLE.get() else { return };
    // SAFETY: as in `set`.
    let had_one = unsafe { title.look.cast::<i32>().read_volatile() } != NONE;
    let phone = if had_one { place_of(base, PHONE) } else { NONE };
    // SAFETY: as in `set`.
    let keeps = unsafe { title.clear(phone) };
    if had_one {
        say(None, keeps);
    }
}

fn say(name: Option<u32>, keeps: bool) {
    if LOOKS_SAID.load(Ordering::Relaxed) >= SAID || LOOKS_SAID.fetch_add(1, Ordering::Relaxed) >= SAID {
        return;
    }
    let brightness = if keeps { "keeps its way" } else { "starts anew" };
    match name {
        Some(name) => tracing::info!(
            look = format_args!("{name:#010x}"),
            brightness,
            "phone light: a script gave the picture another look"
        ),
        None => tracing::info!(brightness, "phone light: a script took the picture's look away"),
    }
}

/// Puts both natives' bodies in place when asked for and the image (BLAKE3 `blake3_hex` at `base`)
/// is the retail build with the code expected. One line in the log either way.
///
/// # Safety
/// `base` is the mapped title image, never unmapped; no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if xiaohu_core::switch::asked_either(SWITCH, SWITCH_ALIAS) != Some(true) {
        tracing::debug!("phone light: off ({SWITCH}), the title's own");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!("phone light: not for this build (1.0.2.1 only), nothing changed");
        return;
    }
    let is = |rva: usize, code: &[u8]| {
        // SAFETY: inside the code of the retail image, by its hash.
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) == code }
    };
    if let Some(at) = other_code(is) {
        tracing::warn!("phone light: title+{at:#x} is not the code expected, nothing changed");
        return;
    }
    let title = Title {
        look: (base + LOOK) as *mut [u32; 2],
        next_look: (base + NEXT_LOOK) as *mut i32,
        on_the_way: (base + ON_THE_WAY) as *mut u8,
        frames: (base + FRAMES) as *mut u32,
    };
    let _ = TITLE.set((title, base));
    // SAFETY: both functions were just compared whole; `set` and `clear` have their signatures and
    // do all they did but for the one asking.
    let placed = unsafe {
        xiaohu_loader::replace(base + SET, &SET_CODE[..SET_HEAD], set as *const () as usize).and_then(|()| {
            xiaohu_loader::replace(base + CLEAR, &CLEAR_CODE[..CLEAR_HEAD], clear as *const () as usize)
        })
    };
    match placed {
        Ok(()) => tracing::info!("phone light: the brightness keeps its way while the phone is opened and closed"),
        // (The first alone is whole in itself: the phone's coming keeps it, its going does not.)
        Err(e) => tracing::warn!("phone light: not wholly in place: {e}"),
    }
}

/// The first place that is not the title's code as we know it.
fn other_code(is: impl Fn(usize, &[u8]) -> bool) -> Option<usize> {
    [(SET, &SET_CODE[..]), (CLEAR, &CLEAR_CODE[..]), (LOOK_UP, &LOOK_UP_CODE[..]), (ASK, &ASK_CODE[..])]
        .into_iter()
        .find_map(|(rva, code)| (!is(rva, code)).then_some(rva))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONES: i32 = 42;

    struct Numbers {
        look: [u32; 2],
        next_look: i32,
        on_the_way: u8,
        frames: u32,
    }

    /// What `run` leaves of numbers of the test's own, and what it said.
    fn after(look: i32, frames: u32, run: impl Fn(&Title) -> bool) -> (bool, Numbers) {
        let mut n =
            Numbers { look: [look as u32, 0.5f32.to_bits()], next_look: 5, on_the_way: 1, frames };
        let title = Title {
            look: &raw mut n.look,
            next_look: &raw mut n.next_look,
            on_the_way: &raw mut n.on_the_way,
            frames: &raw mut n.frames,
        };
        let keeps = run(&title);
        (keeps, n)
    }

    fn set(was: i32, frames: u32, name: u32, to: i32, phone: i32) -> (bool, Numbers) {
        // SAFETY: the test's own numbers.
        after(was, frames, |t| unsafe { t.set(name, to, phone) })
    }

    fn clear(was: i32, frames: u32, phone: i32) -> (bool, Numbers) {
        // SAFETY: the test's own numbers.
        after(was, frames, |t| unsafe { t.clear(phone) })
    }

    #[test]
    fn the_phone_comes_and_goes_without_a_start_anew() {
        for frames in 0..=ANEW {
            let (keeps, n) = set(NONE, frames, PHONE, PHONES, PHONES);
            assert!(keeps);
            assert_eq!((n.look[0] as i32, n.next_look, n.frames), (PHONES, NONE, frames));
            assert_eq!((f32::from_bits(n.look[1]), n.on_the_way), (0.5, 1), "not this native's");
            let (keeps, n) = clear(PHONES, frames, PHONES);
            assert!(keeps);
            assert_eq!((n.look[0] as i32, n.next_look, n.on_the_way, n.frames), (NONE, NONE, 0, frames));
            assert_eq!(f32::from_bits(n.look[1]), 1.0);
        }
    }

    #[test]
    fn every_other_look_starts_the_brightness_anew() {
        let anew = |(keeps, n): (bool, Numbers)| !keeps && n.frames == ANEW;
        assert!(anew(set(NONE, 0, 1, 7, NONE)));
        assert!(anew(set(NONE, 0, PHONE, NONE, NONE)), "the title does not know the phone's");
        assert!(anew(set(7, 0, PHONE, PHONES, PHONES)), "the phone's in the place of another");
        assert!(anew(clear(7, 0, PHONES)));
        assert!(anew(clear(7, 0, NONE)));
        assert!(anew(clear(NONE, 0, NONE)), "nothing was set");
    }

    #[test]
    fn the_code_names_the_numbers_we_write() {
        let aims = |rva: usize, code: &[u8], at: usize, end: usize| {
            (rva + end).wrapping_add_signed(i32::from_le_bytes(code[at..at + 4].try_into().unwrap()) as isize)
        };
        assert_eq!(aims(SET, &SET_CODE, 9, 13), LOOKS);
        assert_eq!(aims(SET, &SET_CODE, 14, 18), LOOK_UP);
        assert_eq!(aims(SET, &SET_CODE, 20, 24), LOOK);
        assert_eq!(aims(SET, &SET_CODE, 26, 34), NEXT_LOOK);
        assert_eq!(aims(SET, &SET_CODE, 44, 48), ASK);
        assert_eq!(aims(CLEAR, &CLEAR_CODE, 18, 22), LOOK);
        assert_eq!(aims(CLEAR, &CLEAR_CODE, 24, 32), NEXT_LOOK);
        assert_eq!(aims(CLEAR, &CLEAR_CODE, 34, 39), ON_THE_WAY);
        assert_eq!(aims(CLEAR, &CLEAR_CODE, 40, 44), ASK);
        assert_eq!(aims(ASK, &ASK_CODE, 2, 6), FRAMES);
        assert_eq!(SET_CODE[35], ANEW as u8);
        assert_eq!(CLEAR_CODE[11], ANEW as u8);
    }

    #[test]
    fn other_code_anywhere_is_left_alone() {
        assert_eq!(other_code(|_, _| true), None);
        for at in [SET, CLEAR, LOOK_UP, ASK] {
            assert_eq!(other_code(|rva, _| rva != at), Some(at));
        }
    }
}
