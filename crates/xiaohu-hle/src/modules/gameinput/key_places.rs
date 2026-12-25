//! The default keys lie where they do on a US keyboard, whatever the layout
//! prints on them: Z/Q/S/D to walk on AZERTY, and the aim key left of X on
//! QWERTZ.
//!
//! The presets name their letters as a US keyboard has them, and Windows
//! reports the letter the layout prints. Controls that hold a preset's letters
//! say so with a line of their own ([`KEY`]), and only their letters are
//! turned into the ones at the same places ([`here`]). A file without the line,
//! which every file saved up to now is, means its letters as they are written.
//! The first key the player binds writes the letters out and takes the line
//! away.
//!
//! Only for a layout that has the same letters in another order. On one that
//! moves other keys among them (Dvorak) the letters stay as they are written.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use xiaohu_core::pad::{LETTER_POSITIONS, letter_in_layout};

/// The line in the controls file, `letters = place`, and what stands behind it
/// for who opens the file.
pub(super) const KEY: &str = "letters";
const PLACE: &str = "place";
const PLACE_LINE: &str = "place  # letters below mean the places on a US keyboard; without this line they are as written";

/// `XIAOHU_KEY_PLACES` (alias `VICTORY_KEY_PLACES`, default on).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_KEY_PLACES", "VICTORY_KEY_PLACES")
            .unwrap_or(true);
        tracing::info!(
            on,
            "keys: a preset's letters are read by their place on the keyboard (XIAOHU_KEY_PLACES)"
        );
        on
    })
}

/// Marks controls that hold a preset's letters.
pub(super) fn mark(raw_text: &mut String, entries: &mut HashMap<String, String>) {
    if on() {
        entries.insert(KEY.to_owned(), PLACE.to_owned());
        *raw_text = super::mouse::upsert_ini_key(raw_text, KEY, &[], PLACE_LINE);
    }
}

/// Whether the controls carry the line.
pub(super) fn marked(entries: &HashMap<String, String>) -> bool {
    entries
        .get(KEY)
        .is_some_and(|v| v.eq_ignore_ascii_case(PLACE))
}

/// Whether the letters of these controls are read by their place.
pub(super) fn by_place(entries: &HashMap<String, String>) -> bool {
    marked(entries) && on()
}

/// For each letter of the US layout, the one at its place.
type Letters = [u8; 26];

const US: Letters = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// The letters of the layout in use, as last looked up.
static LETTERS: Mutex<Letters> = Mutex::new(US);

/// The key at the place where a US keyboard has `vk`.
pub(super) fn here(vk: u8) -> u8 {
    #[cfg(test)]
    let letters = tests::LETTERS.get();
    #[cfg(not(test))]
    let letters = *LETTERS.lock().unwrap_or_else(PoisonError::into_inner);
    match vk {
        b'A'..=b'Z' => letters[usize::from(vk - b'A')],
        _ => vk,
    }
}

/// [`here`] for the keyboard's stand-in pad, whose letters are fixed.
pub(super) fn stand_in(vk: u8) -> u8 {
    if on() { here(vk) } else { vk }
}

/// Looks the layout up again; whether its letters are others than before.
pub(super) fn look_up() -> bool {
    let letters = of_layout(scan_to_key());
    let mut last = LETTERS.lock().unwrap_or_else(PoisonError::into_inner);
    let other = *last != letters;
    *last = letters;
    other
}

/// The letters of a layout (its scan code to virtual key), if it has the
/// presets' letters in another order; else those of the US layout.
fn of_layout(scan_to_vk: impl Fn(u32) -> u32) -> Letters {
    let mut letters = US;
    let (mut ours, mut theirs) = (0u32, 0u32);
    for (_, letter) in LETTER_POSITIONS {
        let at_its_place = letter_in_layout(letter, &scan_to_vk);
        letters[usize::from(letter - b'A')] = at_its_place;
        ours |= 1 << (letter - b'A');
        theirs |= 1 << (at_its_place - b'A');
    }
    if ours == theirs { letters } else { US }
}

/// The layout of the title's window while it is in front, else this thread's,
/// which is the player's default. Each thread has its own, and only the one of
/// the window in front follows the player's switching.
fn layout() -> usize {
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let mut process = 0;
    // SAFETY: plain queries; without a window in front the process stays 0, and
    // the thread 0 is this one.
    unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
        GetKeyboardLayout(if process == GetCurrentProcessId() {
            thread
        } else {
            0
        }) as usize
    }
}

fn scan_to_key() -> impl Fn(u32) -> u32 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK, MapVirtualKeyExW};
    let layout = layout();
    // SAFETY: a plain query of a layout the system gave.
    move |scan| unsafe { MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK, layout as _) }
}

/// The layout for [`scan_code`]: the one the title's window has now, not the one
/// this thread began with. That one with the switch off.
pub(super) fn scan_layout() -> usize {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
    // SAFETY: a plain query; 0 is the calling thread.
    if on() {
        layout()
    } else {
        unsafe { GetKeyboardLayout(0) as usize }
    }
}

/// The scan code of `vk` (0xE0xx when extended) on `layout`.
pub(super) fn scan_code(vk: u8, layout: usize) -> u32 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyExW};
    // SAFETY: a plain query of a layout the system gave.
    unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC_EX, layout as _) }
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! {
        /// The layout's letters on this thread.
        pub(in super::super) static LETTERS: Cell<Letters> = const { Cell::new(US) };
    }

    /// A layout that differs from the US one in these places only.
    fn with(moved: &'static [(u32, u8)]) -> impl Fn(u32) -> u32 {
        move |scan| {
            moved
                .iter()
                .chain(&LETTER_POSITIONS)
                .find(|(at, _)| *at == scan)
                .map_or(0, |&(_, vk)| u32::from(vk))
        }
    }

    pub(in super::super) fn azerty() -> Letters {
        of_layout(with(&[
            (0x10, b'A'),
            (0x11, b'Z'),
            (0x1E, b'Q'),
            (0x2C, b'W'),
        ]))
    }

    pub(in super::super) fn qwertz() -> Letters {
        of_layout(with(&[(0x15, b'Z'), (0x2C, b'Y')]))
    }

    #[test]
    fn a_layout_that_swaps_the_letters_gives_the_ones_at_the_same_places() {
        LETTERS.set(azerty());
        assert_eq!(b"WASDQZXCEFRM".map(here), *b"ZQSDAWXCEFRM");
        LETTERS.set(qwertz());
        assert_eq!(b"WASDQZXCEFRY".map(here), *b"WASDQYXCEFRZ");
        // Keys that are no letters stay.
        assert_eq!([0x01, 0x20, 0xBA, b'1'].map(here), [0x01, 0x20, 0xBA, b'1']);
        LETTERS.set(US);
    }

    #[test]
    fn a_us_layout_and_one_that_moves_other_keys_change_nothing() {
        assert_eq!(of_layout(with(&[])), US);
        // Dvorak: punctuation where Q and W are, P where R is.
        assert_eq!(
            of_layout(with(&[
                (0x10, 0xDE),
                (0x11, 0xBC),
                (0x13, b'P'),
                (0x1F, b'O')
            ])),
            US
        );
        // A layout that names nothing.
        assert_eq!(of_layout(|_| 0), US);
    }
}
