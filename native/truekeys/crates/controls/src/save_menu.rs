//! The list of saved games with the mouse and the arrow keys (`save_menu = on` in `truekeys.ini`; off by itself).
//!
//! The list lies over a player who still has the usual pad and shows neither of the flags of the game's other screens, so the controls stay those of
//! [foot]: W and S move, Space takes, left Ctrl goes back, and the arrows, the wheel and the mouse's buttons do nothing there. It is known only by marks
//! of its own (`save_menu_screens`), never by which actions are switched on: many screens and minigames share those.
//!
//! While it is open the other keys become the four that work ([`hand_over`]), with all those do on foot: one press or notch is one row, as with W and S.

use alloc::vec::Vec;

use crate::config::{ScreenMarks, WHEEL_DOWN, WHEEL_UP};

/// The player's controls and in them the stacks of input contexts, as in `xiaohu-native-input`'s `signs.rs`.
pub const CONTROLS: usize = 0x0AB7_78D0;
const STACKS: usize = 0x0F44;
const STACK: usize = 0x0F6C;
const STACK_BYTES: usize = 0x60;
const TABLE: usize = 0x27D8;
const RECORD_BYTES: usize = 0x98;
const RECORD_HASH: usize = 0x84;

/// The contexts on top of their stacks, in order. `read` copies bytes from an address, or says that it cannot.
pub fn contexts(controls: usize, read: impl Fn(usize, &mut [u8]) -> bool) -> Vec<u32> {
    let u16_at = |at: usize| {
        let mut b = [0; 2];
        read(at, &mut b).then(|| u16::from_le_bytes(b))
    };
    let u32_at = |at: usize| {
        let mut b = [0; 4];
        read(at, &mut b).then(|| u32::from_le_bytes(b))
    };
    let u64_at = |at: usize| {
        let mut b = [0; 8];
        read(at, &mut b).then(|| u64::from_le_bytes(b) as usize)
    };
    let mut found = Vec::new();
    let (Some(stacks), Some(table)) = (u32_at(controls + STACKS), u64_at(controls + TABLE)) else { return found };
    for n in 0..(stacks as usize).min(64) {
        let stack = controls + STACK + n * STACK_BYTES;
        let (Some(count), Some(entries)) = (u32_at(stack), u64_at(stack + 4)) else { continue };
        if !(1..=1024).contains(&count) {
            continue;
        }
        let Some(index) = u16_at(entries.wrapping_add((count as usize - 1) * 16)).filter(|&i| i != u16::MAX) else { continue };
        if let Some(hash) = u32_at(table.wrapping_add(usize::from(index) * RECORD_BYTES + RECORD_HASH)).filter(|&h| h != 0) {
            found.push(hash);
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// Whether one of the screens is up: every mark it names must show.
pub fn open(screens: &[ScreenMarks], contexts: &[u32], widgets: &[(u32, usize)], hud: impl Fn(u32) -> bool) -> bool {
    screens.iter().any(|s| {
        *s != ScreenMarks::default()
            && (s.context == 0 || contexts.contains(&s.context))
            && (s.widget == 0 || widgets.iter().any(|&(id, _)| id == s.widget))
            && (s.hud == 0 || hud(s.hud))
    })
}

/// The keys that work in the list, where the player's file has them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    pub up: Option<u16>,
    pub down: Option<u16>,
    pub accept: Option<u16>,
    pub back: Option<u16>,
}

impl Keys {
    fn of(&self, code: u16) -> Option<u16> {
        match code {
            0x26 | WHEEL_UP => self.up,
            0x28 | WHEEL_DOWN => self.down,
            0x0D | 0x01 => self.accept,
            0x1B | 0x08 | 0x02 => self.back,
            _ => None,
        }
    }
}

/// A key the list has something else for than play has, or that works in both and must not carry over from one to the other.
fn doubles(code: u16, keys: &Keys) -> bool {
    matches!(code, 0x26 | 0x28 | WHEEL_UP | WHEEL_DOWN | 0x0D | 0x01 | 0x1B | 0x08 | 0x02)
        || [keys.accept, keys.back].contains(&Some(code))
}

/// The list came or went: what is held then was pressed for what was there before, and counts again once let go. (Else the Enter that opened the list
/// would take its first row, and the click that closed it would fire a gun.)
#[derive(Clone, Debug, Default)]
pub struct Shut(Vec<u16>);

impl Shut {
    pub fn step(&mut self, changed: bool, held: &mut Vec<u16>, keys: &Keys) {
        self.0.retain(|c| held.contains(c));
        if changed {
            self.0 = held.iter().copied().filter(|&c| doubles(c, keys)).collect();
        }
        held.retain(|c| !self.0.contains(c));
    }
}

/// Puts the keys that work in place of the others in `held`, and gives those the game must be told are down (nobody's finger is on them).
pub fn hand_over(held: &mut Vec<u16>, keys: &Keys) -> Vec<u16> {
    let mut press = Vec::new();
    held.retain(|&code| match keys.of(code) {
        Some(key) => {
            if !press.contains(&key) {
                press.push(key);
            }
            false
        }
        None => true,
    });
    // Up and down together: neither.
    if let (Some(up), Some(down)) = (keys.up, keys.down) {
        if press.contains(&up) && press.contains(&down) {
            press.retain(|&key| key != up && key != down);
        }
    }
    for &key in &press {
        if !held.contains(&key) {
            held.push(key);
        }
    }
    press
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use alloc::vec;

    const KEYS: Keys = Keys { up: Some(0x57), down: Some(0x53), accept: Some(0x20), back: Some(0xA2) };

    #[test]
    fn only_the_top_of_each_stack_is_read() {
        let mut memory: BTreeMap<usize, u8> = BTreeMap::new();
        let mut put = |at: usize, bytes: &[u8]| {
            for (i, &b) in bytes.iter().enumerate() {
                memory.insert(at + i, b);
            }
        };
        let (controls, table) = (0x10_0000usize, 0x20_0000usize);
        put(controls + STACKS, &3u32.to_le_bytes());
        put(controls + TABLE, &(table as u64).to_le_bytes());
        // Two contexts, one that is none, and a stack with nothing in it.
        for (n, count, entries) in [(0usize, 2u32, 0x30_0000u64), (1, 1, 0x31_0000), (2, 0, 0x32_0000)] {
            put(controls + STACK + n * STACK_BYTES, &count.to_le_bytes());
            put(controls + STACK + n * STACK_BYTES + 4, &entries.to_le_bytes());
        }
        put(0x30_0000, &0u16.to_le_bytes());
        put(0x30_0010, &1u16.to_le_bytes());
        put(0x31_0000, &u16::MAX.to_le_bytes());
        put(table + RECORD_HASH, &0xAAAA_AAAAu32.to_le_bytes());
        put(table + RECORD_BYTES + RECORD_HASH, &0x1111_1111u32.to_le_bytes());
        let read = |at: usize, out: &mut [u8]| {
            for (i, b) in out.iter_mut().enumerate() {
                let Some(&v) = memory.get(&(at + i)) else { return false };
                *b = v;
            }
            true
        };
        assert_eq!(contexts(controls, read), vec![0x1111_1111]);
        assert!(contexts(controls, |_: usize, _: &mut [u8]| false).is_empty());
    }

    #[test]
    fn every_mark_of_a_screen_must_show() {
        let screens = [ScreenMarks { context: 5, hud: 0, widget: 7 }, ScreenMarks { context: 0, hud: 9, widget: 0 }];
        assert!(open(&screens, &[4, 5], &[(7, 0)], |_| false));
        assert!(!open(&screens, &[4, 5], &[(8, 0)], |_| false));
        assert!(open(&screens, &[], &[], |hud| hud == 9));
        assert!(!open(&[], &[5], &[(7, 0)], |_| true));
        assert!(!open(&[ScreenMarks::default()], &[5], &[(7, 0)], |_| true));
    }

    #[test]
    fn the_other_keys_become_the_four_that_work() {
        for (code, key) in [(0x26, 0x57), (WHEEL_UP, 0x57), (0x28, 0x53), (WHEEL_DOWN, 0x53), (0x0D, 0x20), (0x01, 0x20), (0x1B, 0xA2), (0x02, 0xA2)] {
            let mut held = vec![code];
            assert_eq!(hand_over(&mut held, &KEYS), vec![key]);
            assert_eq!(held, vec![key]);
        }
        // Those four themselves are left alone, and a wheel notch on top of one is not a second press.
        let mut held = vec![0x57, WHEEL_UP, 0x10];
        assert_eq!(hand_over(&mut held, &KEYS), vec![0x57]);
        assert_eq!(held, vec![0x57, 0x10]);
        let mut held = vec![0x26, 0x28];
        assert!(hand_over(&mut held, &KEYS).is_empty() && held.is_empty());
        // A key the file has nowhere: the press stays what it was.
        let mut held = vec![0x26];
        assert!(hand_over(&mut held, &Keys::default()).is_empty());
        assert_eq!(held, vec![0x26]);
    }

    #[test]
    fn a_key_held_as_the_list_opens_or_closes_waits_until_it_is_let_go() {
        let mut shut = Shut::default();
        // Enter and Space are down as the list opens; W may stay.
        let mut held = vec![0x0D, 0x20, 0x57];
        shut.step(true, &mut held, &KEYS);
        assert_eq!(held, vec![0x57]);
        let mut held = vec![0x0D];
        shut.step(false, &mut held, &KEYS);
        assert!(held.is_empty());
        // Enter was held all the time; Space was let go and counts again.
        let mut held = vec![0x0D, 0x20];
        shut.step(false, &mut held, &KEYS);
        assert_eq!(held, vec![0x20]);
        shut.step(false, &mut Vec::new(), &KEYS);
        let mut held = vec![0x0D];
        shut.step(false, &mut held, &KEYS);
        assert_eq!(held, vec![0x0D]);
    }

    #[test]
    fn without_a_mark_nothing_changes_for_any_key_it_touches() {
        // Every key hand_over or Shut can touch (arrows, wheel, mouse buttons, Enter, Esc, Backspace, plus W/S/Space/LCtrl).
        let all_touched = [0x26, 0x28, WHEEL_UP, WHEEL_DOWN, 0x0D, 0x01, 0x1B, 0x08, 0x02, 0x57, 0x53, 0x20, 0xA2];
        let (on_without_mark, notes) = crate::config::Config::parse("[options]\nsave_menu = on\n");
        assert!(notes.is_empty() && on_without_mark.save_menu && on_without_mark.save_menu_screens == crate::config::SAVE_SCREENS);
        let mark_sets: &[&[ScreenMarks]] = &[crate::config::SAVE_SCREENS, &on_without_mark.save_menu_screens, &[ScreenMarks::default()]];
        for screens in mark_sets {
            let mut shut = Shut::default();
            let mut was_open = false;
            // Single key at a time, then all touched keys held at once, even when every context/widget/HUD reports active.
            let mut cases: Vec<Vec<u16>> = all_touched.iter().map(|&c| vec![c]).collect();
            cases.push(all_touched.to_vec());
            for input in cases {
                let is_open = open(screens, &[0x4418_DF2D, 0x0C80_CAC7], &[(0x1234_5678, 0)], |_| true);
                assert!(!is_open);
                let mut held = input.clone();
                shut.step(is_open != was_open, &mut held, &KEYS);
                let press = if is_open { hand_over(&mut held, &KEYS) } else { Vec::new() };
                was_open = is_open;
                assert_eq!(held, input);
                assert!(press.is_empty());
            }
        }
    }
}
