//! At the wheel, the handbrake key answers what the game asks for on the screen, build 1.0.2.1 only:
//! on with `XIAOHU_HANDBRAKE_PROMPTS=1` (alias `VICTORY_HANDBRAKE_PROMPTS`), off by itself.
//!
//! **What goes wrong.** With keyboard driving the key that acts on foot (Space, X) is the handbrake
//! (A) at the wheel. A prompt that shows in a car and asks for X (speak to somebody at the window,
//! hand something over) names Space, and Space pulls the handbrake: nothing on the keyboard answers it.
//!
//! **What this does.** The title's prompts are followed as it shows them, and which buttons of the
//! pad they ask for is kept ([`asked_for`]). A press of the handbrake key that begins while a prompt
//! asks for the key's on-foot button sends that button too (`super::mouse`). Without such a prompt
//! the key is the handbrake alone, and a press keeps to its end what it was at its beginning.
//!
//! The title shows its prompts in two passes, those of the moment (`+0x6FAE30`) and, only when
//! something in it has changed, those of its list (`+0xCABD20`); each shown one goes through
//! `+0xB1E6D0` or, over a place in the world, `+0xBB6ED0`. What a pass showed holds until it comes
//! again. Nothing of the title's is changed.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

use xiaohu_loader::callhook::{self, Regs};

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, VIEW, X, Y,
};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "XIAOHU_HANDBRAKE_PROMPTS";
const SWITCH_ALIAS: &str = "VICTORY_HANDBRAKE_PROMPTS";

/// `show(the prompts, whether, the prompt, ..)`.
const SHOW: usize = 0xB1_E6D0;
const SHOW_HEAD: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];
/// The one call of `show_in_world(where, the prompt, whether)`.
const SHOW_IN_WORLD_CALL: usize = 0x6F_C1A1;
const SHOW_IN_WORLD: usize = 0xBB_6ED0;
/// The last call of the pass over the prompts of the moment. It may show one itself, after our
/// look: that one is counted a pass later, or where the list's pass begins.
const MOMENT_LAST_CALL: usize = 0x6F_AE80;
const MOMENT_LAST: usize = 0x6F_BE30;
/// The first and the last call of the pass over the list.
const LIST_FIRST_CALL: usize = 0xCA_BD8E;
const LIST_FIRST: usize = 0x6F_AED0;
const LIST_LAST_CALL: usize = 0xCA_BDE9;
const LIST_LAST: usize = 0x6F_AEC0;

/// The title's controls: how many, where, and which making of them is the present one (a byte).
const CONTROLS: usize = 0xAB7_7BD4;
const CONTROLS_AT: usize = 0xAB7_7BD8;
const CONTROLS_MADE: usize = 0xAB7_A315;
/// The size of one; in it, how many inputs drive it, and where they stand (`u32` each).
const CONTROL_SIZE: u64 = 0x160;
const INPUTS: u64 = 0x1C;
const INPUTS_AT: u64 = 0x20;
const MOST_INPUTS: u32 = 64;

/// In a prompt: its flags (one of [`CAN_BE_ANSWERED`] is set when a press would do something), the
/// controls it asks for (a `u16` number and the byte of the making it is of, in 4 bytes), and how
/// many.
const FLAGS: u64 = 0x30;
const CAN_BE_ANSWERED: u8 = 0x06;
const ASKS: u64 = 0x6C;
const ASKS_FOR: u64 = 0x84;
const MOST_ASKS: i32 = 6;

/// The title's image once everything is in place (0: nothing is followed).
static BASE: AtomicUsize = AtomicUsize::new(0);
/// What the pass that is under way has shown so far.
static SHOWN: AtomicU32 = AtomicU32::new(0);
/// What each pass showed when it last came.
static MOMENT: AtomicU32 = AtomicU32::new(0);
static LIST: AtomicU32 = AtomicU32::new(0);

/// The buttons of the pad that prompts on the screen ask for now; 0 also while nothing is followed.
pub(super) fn asked_for() -> u32 {
    MOMENT.load(Relaxed) | LIST.load(Relaxed)
}

/// The pad's button behind one of the title's inputs. (The triggers, 0x3009 and 0x300C, are no
/// buttons here.)
fn button_of(input: u32) -> u32 {
    match input {
        0x3000 => UP,
        0x3001 => RIGHT,
        0x3002 => DOWN,
        0x3003 => LEFT,
        0x3004 => Y,
        0x3005 => B,
        0x3006 => A,
        0x3007 => X,
        0x3008 => LEFT_SHOULDER,
        0x300A => LEFT_STICK,
        0x300B => RIGHT_SHOULDER,
        0x300D => RIGHT_STICK,
        0x300E => VIEW,
        0x300F => MENU,
        _ => 0,
    }
}

fn can_be_read(at: u64) -> bool {
    at >= 0x1_0000 && at >> 47 == 0 && at & 3 == 0
}

#[derive(Clone, Copy)]
struct Controls {
    at: u64,
    count: u32,
    made: u8,
}

impl Controls {
    /// # Safety
    /// `base` is the title's image.
    unsafe fn of_title(base: usize) -> Self {
        // SAFETY: the title's own numbers, by contract.
        unsafe {
            Self {
                at: ((base + CONTROLS_AT) as *const u64).read_volatile(),
                count: ((base + CONTROLS) as *const u32).read_volatile(),
                made: ((base + CONTROLS_MADE) as *const u8).read_volatile(),
            }
        }
    }

    /// The buttons that drive the control of that number, 0 for one of an older making.
    ///
    /// # Safety
    /// `self` is the title's table, which stands while a prompt is shown.
    unsafe fn buttons(&self, number: u16, made: u8) -> u32 {
        let known = number != 0 && u32::from(number) < self.count && made != 0 && made == self.made;
        if !known || !can_be_read(self.at) {
            return 0;
        }
        let control = self.at + u64::from(number) * CONTROL_SIZE;
        // SAFETY: inside the title's table, by the number; the inputs by their own count.
        unsafe {
            let inputs = ((control + INPUTS) as *const u32).read_unaligned();
            let at = ((control + INPUTS_AT) as *const u64).read_unaligned();
            if inputs > MOST_INPUTS || !can_be_read(at) {
                return 0;
            }
            (0..u64::from(inputs))
                .map(|n| button_of(((at + n * 4) as *const u32).read_unaligned()))
                .fold(0, |all, button| all | button)
        }
    }

    /// The buttons a prompt asks for.
    ///
    /// # Safety
    /// As [`Self::buttons`]; `prompt` is a prompt of the title's, or not to be read at all.
    unsafe fn asked_by(&self, prompt: u64) -> u32 {
        if !can_be_read(prompt) {
            return 0;
        }
        // SAFETY: a prompt the title is about to show, by contract.
        unsafe {
            if ((prompt + FLAGS) as *const u8).read() & CAN_BE_ANSWERED == 0 {
                return 0;
            }
            let count = ((prompt + ASKS_FOR) as *const i32).read_unaligned().clamp(0, MOST_ASKS);
            (0..count as u64)
                .map(|n| {
                    let ask = prompt + ASKS + n * 4;
                    self.buttons((ask as *const u16).read_unaligned(), ((ask + 2) as *const u8).read())
                })
                .fold(0, |all, buttons| all | buttons)
        }
    }
}

fn shown(whether: u64, prompt: u64) {
    let base = BASE.load(Relaxed);
    if base != 0 && whether & 0xFF != 0 {
        // SAFETY: the title's image; the title shows this prompt right after.
        SHOWN.fetch_or(unsafe { Controls::of_title(base).asked_by(prompt) }, Relaxed);
    }
}

unsafe extern "C" fn before_show(regs: *mut Regs) {
    // SAFETY: the registers `callhook` saved.
    let regs = unsafe { &*regs };
    shown(regs.rdx, regs.r8);
}

unsafe extern "C" fn before_show_in_world(regs: *mut Regs) {
    // SAFETY: as above.
    let regs = unsafe { &*regs };
    shown(regs.r8, regs.rdx);
}

unsafe extern "C" fn moment_ends(_: *mut Regs) {
    MOMENT.store(SHOWN.swap(0, Relaxed), Relaxed);
}

/// What was shown since the pass of the moment is not the list's, which may not come again for long.
unsafe extern "C" fn list_begins(_: *mut Regs) {
    MOMENT.fetch_or(SHOWN.swap(0, Relaxed), Relaxed);
}

unsafe extern "C" fn list_ends(_: *mut Regs) {
    LIST.store(SHOWN.swap(0, Relaxed), Relaxed);
}

/// Follows the title's prompts when asked for and the image (BLAKE3 `blake3_hex` at `base`) is the
/// retail build with the code expected at all five places. One line in the log when asked for.
///
/// # Safety
/// `base` is the mapped title image, never unmapped; no title thread runs yet.
pub(crate) unsafe fn install(blake3_hex: &str, base: usize) {
    if xiaohu_core::switch::asked_either(SWITCH, SWITCH_ALIAS) != Some(true) {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!("handbrake prompts: not for this build (1.0.2.1 only), nothing changed");
        return;
    }
    let calls: [(usize, usize, callhook::Before); 4] = [
        (MOMENT_LAST_CALL, MOMENT_LAST, moment_ends),
        (LIST_FIRST_CALL, LIST_FIRST, list_begins),
        (LIST_LAST_CALL, LIST_LAST, list_ends),
        (SHOW_IN_WORLD_CALL, SHOW_IN_WORLD, before_show_in_world),
    ];
    // All of them are looked at before the first is changed: prompts followed by halves would leave
    // one of a car on the screen's books for good.
    // SAFETY: inside the code of the retail image, by its hash.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    let other = calls
        .iter()
        .find(|&&(site, target, _)| !callhook::is_call_to(code(site, 5), base + site, base + target))
        .map(|&(site, ..)| site)
        .or_else(|| (code(SHOW, SHOW_HEAD.len()) != SHOW_HEAD).then_some(SHOW));
    if let Some(at) = other {
        tracing::warn!("handbrake prompts: title+{at:#x} is not the code expected, the key stays the handbrake alone");
        return;
    }
    // SAFETY: whole instructions just compared, none of them run yet.
    let placed = unsafe {
        calls
            .iter()
            .try_for_each(|&(site, target, before)| callhook::redirect_call(base + site, base + target, before))
            .and_then(|()| callhook::hook_entry(base + SHOW, &SHOW_HEAD, before_show))
    };
    match placed {
        Ok(()) => {
            BASE.store(base, Relaxed);
            tracing::info!("handbrake prompts: at the wheel the handbrake key answers a prompt for its on-foot button");
        }
        // (Those already in place find `BASE` 0 and note nothing.)
        Err(e) => tracing::warn!("handbrake prompts: not followed, the key stays the handbrake alone: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MADE: u8 = 7;

    /// The title's table with a control for each of `controls`, from number 1 on.
    struct Table {
        words: Vec<u64>,
        _inputs: Vec<Vec<u32>>,
    }

    impl Table {
        fn new(controls: &[&[u32]]) -> Self {
            let size = CONTROL_SIZE as usize / 8;
            let inputs: Vec<Vec<u32>> = controls.iter().map(|inputs| inputs.to_vec()).collect();
            let mut words = vec![0u64; size * (controls.len() + 1)];
            for (n, inputs) in inputs.iter().enumerate() {
                let control = size * (n + 1);
                words[control + 3] = (inputs.len() as u64) << 32;
                words[control + 4] = inputs.as_ptr() as u64;
            }
            Self { words, _inputs: inputs }
        }

        fn controls(&self) -> Controls {
            Controls {
                at: self.words.as_ptr() as u64,
                count: (self.words.len() as u64 * 8 / CONTROL_SIZE) as u32,
                made: MADE,
            }
        }

        fn asked_by(&self, flags: u8, asks: &[(u16, u8)]) -> u32 {
            let mut prompt = [0u32; 0x90 / 4];
            prompt[FLAGS as usize / 4] = u32::from(flags);
            for (n, &(number, made)) in asks.iter().enumerate() {
                prompt[ASKS as usize / 4 + n] = u32::from(number) | u32::from(made) << 16;
            }
            prompt[ASKS_FOR as usize / 4] = asks.len() as u32;
            // SAFETY: the test's own prompt and table.
            unsafe { self.controls().asked_by(prompt.as_ptr() as u64) }
        }
    }

    #[test]
    fn a_prompt_asks_for_the_buttons_its_controls_are_driven_by() {
        let table = Table::new(&[&[0x1020, 0x3007], &[0x3006], &[0x3009, 0x300B], &[0x1041]]);
        for flags in [2, 4, 6] {
            assert_eq!(table.asked_by(flags, &[(1, MADE)]), X);
        }
        assert_eq!(table.asked_by(2, &[(1, MADE), (2, MADE)]), X | A);
        assert_eq!(table.asked_by(2, &[(3, MADE)]), RIGHT_SHOULDER, "a trigger is no button");
        assert_eq!(table.asked_by(2, &[(4, MADE)]), 0, "a key's alone");
        assert_eq!(table.asked_by(1, &[(1, MADE)]), 0, "greyed out");
        assert_eq!(table.asked_by(2, &[]), 0);
        assert_eq!(table.asked_by(2, &[(1, MADE - 1), (1, 0), (0, MADE), (5, MADE)]), 0, "none of the table's");
        // SAFETY: refused before it is read.
        assert_eq!(unsafe { table.controls().asked_by(0) }, 0);
    }

    #[test]
    fn every_input_is_a_button_of_its_own() {
        let buttons: Vec<u32> = (0x2FF0..0x3020).map(button_of).filter(|&b| b != 0).collect();
        assert_eq!(buttons.len(), 14);
        assert!(buttons.iter().all(|b| b.is_power_of_two()));
        assert_eq!(buttons.iter().fold(0, |all, b| all | b).count_ones(), 14);
    }

    #[test]
    fn each_pass_holds_what_it_showed_until_it_comes_again() {
        let show = |buttons| SHOWN.fetch_or(buttons, Relaxed);
        // SAFETY: none of them reads its registers.
        let run = |pass: callhook::Before| unsafe { pass(std::ptr::null_mut()) };
        assert_eq!(asked_for(), 0);
        show(X);
        assert_eq!(asked_for(), 0, "not in the middle of a pass");
        run(moment_ends);
        assert_eq!(asked_for(), X);
        show(Y); // The last one of the moment, after our look.
        run(list_begins);
        show(B);
        run(list_ends);
        assert_eq!(asked_for(), X | Y | B);
        run(moment_ends);
        assert_eq!(asked_for(), B, "the list has not changed");
        run(list_begins);
        run(list_ends);
        assert_eq!(asked_for(), 0);
    }
}
