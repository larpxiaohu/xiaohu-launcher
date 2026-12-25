//! What Windows does over the game while its window is in front, and should not:
//!
//! - Shift pressed five times (sprinting), the right Shift held down, or Num Lock held down opens the window of
//!   Sticky Keys, Filter Keys or Toggle Keys and takes the game off the screen. The three *shortcuts* are set aside
//!   while the game's window is in front and put back when it is left or the game ends. A feature the player uses
//!   stays on as it is, and the player's saved settings are never written: what a session that was ended from
//!   outside could not put back is mended by the next one, or by signing out (`XIAOHU_ACCESS_KEYS_GUARD=0`: left to
//!   Windows).
//! - The screen saver: a controller is no input to Windows, and `SetThreadExecutionState`, which keeps the display
//!   on (`apps/xiaohu/src/keepawake.rs`), does not stop a screen saver. The window in front is asked first
//!   (`SC_SCREENSAVE`) and says no, under the same switch (`XIAOHU_KEEP_AWAKE=0`: left to Windows).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

/// The largest of the three structures (`FILTERKEYS`), in words: its size, its flags, and what else it has.
const WORDS: usize = 6;
type Settings = [u32; WORDS];

/// `*KF_*ON`: the player uses the feature.
const IN_USE: u32 = 0x1;
/// `*KF_HOTKEYACTIVE`: the shortcut works.
const SHORTCUT: u32 = 0x4;
/// `*KF_CONFIRMHOTKEY`: the shortcut asks before it turns the feature on.
const SHORTCUT_ASKS: u32 = 0x8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Feature {
    Sticky,
    Toggle,
    Filter,
}

const FEATURES: [Feature; 3] = [Feature::Sticky, Feature::Toggle, Feature::Filter];

impl Feature {
    /// The size of its structure.
    fn bytes(self) -> u32 {
        match self {
            Feature::Sticky | Feature::Toggle => 8,
            Feature::Filter => 24,
        }
    }
}

/// The keyboard features of this session of Windows.
trait Keyboard {
    fn read(&self, feature: Feature) -> Option<Settings>;
    fn write(&self, feature: Feature, settings: Settings) -> bool;
    /// The flags the player's profile keeps, which a session starts with.
    fn saved_flags(&self, feature: Feature) -> Option<u32>;
}

fn without_shortcut(mut settings: Settings) -> Settings {
    settings[1] &= !(SHORTCUT | SHORTCUT_ASKS);
    settings
}

/// What is to be put back once the window is left (nothing: the feature is left alone). A session without the
/// shortcut whose saved flags have it, and differ in nothing else, is what a game that was ended from outside left
/// behind: the saved flags are put back then.
fn to_put_back(now: Settings, saved: Option<u32>) -> Option<Settings> {
    if now[1] & IN_USE != 0 {
        return None;
    }
    if now[1] & SHORTCUT != 0 {
        return Some(now);
    }
    let saved = saved.filter(|&flags| flags & SHORTCUT != 0 && flags & !(SHORTCUT | SHORTCUT_ASKS) == now[1])?;
    let mut before = now;
    before[1] = saved;
    Some(before)
}

/// The window in front (0: none of ours) and what is put back once it is left.
struct Front {
    window: usize,
    held: [Option<Settings>; 3],
}

impl Front {
    const fn new() -> Self {
        Self { window: 0, held: [None; 3] }
    }

    /// `window` came to the front. True if a shortcut waits from now on.
    fn came(&mut self, keyboard: &impl Keyboard, window: usize) -> bool {
        self.window = window;
        let mut any = false;
        for (feature, held) in FEATURES.into_iter().zip(&mut self.held) {
            if held.is_some() {
                continue;
            }
            let Some(now) = keyboard.read(feature) else { continue };
            let Some(before) = to_put_back(now, keyboard.saved_flags(feature)) else { continue };
            let quiet = without_shortcut(now);
            if quiet == now || keyboard.write(feature, quiet) {
                *held = Some(before);
                any = true;
            }
        }
        any
    }

    /// `window` was left. Two of our windows may tell of a change between them in either order: only the one that
    /// came last counts.
    fn left(&mut self, keyboard: &impl Keyboard, window: usize) {
        if self.window == window {
            self.put_back(keyboard);
        }
    }

    /// Puts back what was set aside, unless the player changed the feature in the meantime.
    fn put_back(&mut self, keyboard: &impl Keyboard) {
        self.window = 0;
        for (feature, held) in FEATURES.into_iter().zip(&mut self.held) {
            let Some(before) = held.take() else { continue };
            if keyboard.read(feature) == Some(without_shortcut(before)) {
                keyboard.write(feature, before);
            }
        }
    }

    /// [`Front::put_back`] for a panic. True if a window was in front, which has the shortcuts wait again once the
    /// process has outlived it.
    fn rests(&mut self, keyboard: &impl Keyboard) -> bool {
        let in_front = self.window != 0;
        self.put_back(keyboard);
        in_front
    }
}

static FRONT: Mutex<Front> = Mutex::new(Front::new());

/// When the shortcuts are set aside again after a panic, by [`now_ms`]; 0: nothing to do.
static AGAIN_AT: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis() as u64 + 1
}

/// Whether the time `at` ([`AGAIN_AT`]) has come. The clock is read only where something waits for it.
fn again(at: u64, now: impl FnOnce() -> u64) -> bool {
    at != 0 && now() >= at
}

fn guard_keys() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // The unit tests of the window procedures leave the keyboard of the PC they run on alone.
    !cfg!(test)
        && *ON.get_or_init(|| {
            xiaohu_core::switch::asked_either("XIAOHU_ACCESS_KEYS_GUARD", "VICTORY_ACCESS_KEYS_GUARD").unwrap_or(true)
        })
}

fn refuse_screen_saver() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::asked_either("XIAOHU_KEEP_AWAKE", "VICTORY_KEEP_AWAKE").unwrap_or(true))
}

/// [`FRONT`] if nobody has it: the end of the process waits for no lock.
fn front_now() -> Option<MutexGuard<'static, Front>> {
    match FRONT.try_lock() {
        Ok(front) => Some(front),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Puts the shortcuts back before the process ends, a crash included: waits for nobody.
pub(crate) fn ends() {
    AGAIN_AT.store(0, Ordering::Relaxed);
    if let Some(mut front) = front_now() {
        front.put_back(&host::Windows);
    }
}

/// [`ends`] for a panic, which the process may outlive: the shortcuts are back at once, in case it does not, and
/// `rest` later the first message of the window in front has them wait again. (Nothing else would before the
/// player leaves the window and comes back.)
pub(crate) fn rests(rest: Duration) {
    if front_now().is_some_and(|mut front| front.rests(&host::Windows)) {
        AGAIN_AT.store(now_ms() + rest.as_millis() as u64, Ordering::Relaxed);
    }
}

pub(crate) use host::{made, message};

/// What a message says about the window that got it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Says {
    Came,
    Left,
    ScreenSaver,
    Nothing,
}

fn says(message: u32, wparam: usize) -> Says {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    /// Not in `windows-sys`.
    const SC_SCREENSAVE: usize = 0xF140;
    match message {
        // The high word: the window is minimized, whatever the low one says.
        wm::WM_ACTIVATE if wparam & 0xFFFF != 0 && (wparam >> 16) & 0xFFFF == 0 => Says::Came,
        wm::WM_ACTIVATE | wm::WM_NCDESTROY => Says::Left,
        wm::WM_SETFOCUS => Says::Came,
        wm::WM_SYSCOMMAND if wparam & 0xFFF0 == SC_SCREENSAVE => Says::ScreenSaver,
        _ => Says::Nothing,
    }
}

mod host {
    use super::{
        AGAIN_AT, FRONT, Feature, Keyboard, Says, Settings, again, guard_keys, now_ms, refuse_screen_saver, says,
    };
    use std::sync::Once;
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    use windows_sys::core::w;

    pub(super) struct Windows;

    impl Keyboard for Windows {
        fn read(&self, feature: Feature) -> Option<Settings> {
            let ask = match feature {
                Feature::Sticky => wm::SPI_GETSTICKYKEYS,
                Feature::Toggle => wm::SPI_GETTOGGLEKEYS,
                Feature::Filter => wm::SPI_GETFILTERKEYS,
            };
            let mut settings: Settings = [0; super::WORDS];
            settings[0] = feature.bytes();
            // SAFETY: the structure is words only, its first one is its size, and the buffer has the largest one's.
            let done = unsafe { wm::SystemParametersInfoW(ask, feature.bytes(), settings.as_mut_ptr().cast(), 0) };
            (done != 0).then_some(settings)
        }

        fn write(&self, feature: Feature, mut settings: Settings) -> bool {
            let set = match feature {
                Feature::Sticky => wm::SPI_SETSTICKYKEYS,
                Feature::Toggle => wm::SPI_SETTOGGLEKEYS,
                Feature::Filter => wm::SPI_SETFILTERKEYS,
            };
            // SAFETY: as in `read`; the last 0: for this session of Windows only, nothing is saved.
            unsafe { wm::SystemParametersInfoW(set, feature.bytes(), settings.as_mut_ptr().cast(), 0) != 0 }
        }

        fn saved_flags(&self, feature: Feature) -> Option<u32> {
            let key = match feature {
                Feature::Sticky => w!("Control Panel\\Accessibility\\StickyKeys"),
                Feature::Toggle => w!("Control Panel\\Accessibility\\ToggleKeys"),
                Feature::Filter => w!("Control Panel\\Accessibility\\Keyboard Response"),
            };
            let mut text = [0u16; 16];
            let mut bytes = std::mem::size_of_val(&text) as u32;
            // SAFETY: writes at most `bytes` bytes, a terminating zero included.
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key,
                    w!("Flags"),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    text.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            if status != 0 {
                return None;
            }
            let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
            String::from_utf16_lossy(&text[..end]).trim().parse().ok()
        }
    }

    /// True if `hwnd` is in the window in front.
    fn came(hwnd: HWND) -> bool {
        // The focus may go to a child: what is left later is the window around it. A thread behind another
        // program may give a window of its own the focus too: that one is not in front.
        // SAFETY: plain questions about windows.
        let (root, front) = unsafe { (wm::GetAncestor(hwnd, wm::GA_ROOT), wm::GetForegroundWindow()) };
        if root.is_null() || root != front {
            return false;
        }
        let any = FRONT.lock().unwrap_or_else(|e| e.into_inner()).came(&Windows, root as usize);
        static SAID: Once = Once::new();
        if any {
            SAID.call_once(|| {
                tracing::info!(
                    "keyboard: Windows' shortcuts for Sticky Keys (Shift five times), Filter Keys and Toggle Keys \
                     wait while the game's window is in front (XIAOHU_ACCESS_KEYS_GUARD=0: left to Windows)"
                );
            });
        }
        true
    }

    /// For a window just made: one made in front had its first messages before we saw any.
    pub(crate) fn made(hwnd: HWND) {
        if guard_keys() && !hwnd.is_null() {
            came(hwnd);
        }
    }

    /// Looks at a message of one of the game's windows. True if it goes no further.
    pub(crate) fn message(hwnd: HWND, message: u32, wparam: usize) -> bool {
        if again(AGAIN_AT.load(Ordering::Relaxed), now_ms) && guard_keys() && came(hwnd) {
            AGAIN_AT.store(0, Ordering::Relaxed);
        }
        match says(message, wparam) {
            Says::ScreenSaver if refuse_screen_saver() => {
                static SAID: Once = Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        "keep-awake: Windows wanted to start its screen saver over the game: refused \
                         (XIAOHU_KEEP_AWAKE=0: left to Windows)"
                    );
                });
                return true;
            }
            Says::Came if guard_keys() => {
                came(hwnd);
            }
            Says::Left if guard_keys() => {
                FRONT.lock().unwrap_or_else(|e| e.into_inner()).left(&Windows, hwnd as usize);
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Windows 11 as it is installed: all three shortcuts work, none of the features is on.
    const NEW: [u32; 3] = [510, 62, 126];
    const QUIET: [u32; 3] = [498, 50, 114];

    struct Pc {
        now: RefCell<[Settings; 3]>,
        saved: [u32; 3],
        writes: Cell<u32>,
        refuses: bool,
    }

    fn a_pc(flags: [u32; 3], saved: [u32; 3]) -> Pc {
        let now = [
            [8, flags[0], 0, 0, 0, 0],
            [8, flags[1], 0, 0, 0, 0],
            [24, flags[2], 1000, 1000, 500, 0],
        ];
        Pc { now: RefCell::new(now), saved, writes: Cell::new(0), refuses: false }
    }

    impl Pc {
        fn flags(&self) -> [u32; 3] {
            self.now.borrow().map(|s| s[1])
        }
    }

    impl Keyboard for Pc {
        fn read(&self, feature: Feature) -> Option<Settings> {
            Some(self.now.borrow()[feature as usize])
        }
        fn write(&self, feature: Feature, settings: Settings) -> bool {
            if self.refuses {
                return false;
            }
            self.writes.set(self.writes.get() + 1);
            self.now.borrow_mut()[feature as usize] = settings;
            true
        }
        fn saved_flags(&self, feature: Feature) -> Option<u32> {
            Some(self.saved[feature as usize])
        }
    }

    #[test]
    fn the_shortcuts_wait_in_front_and_are_back_behind() {
        let (pc, mut front) = (a_pc(NEW, NEW), Front::new());
        let before = *pc.now.borrow();
        assert!(front.came(&pc, 1));
        assert_eq!(pc.flags(), QUIET);
        assert_eq!(pc.now.borrow()[2][2..], before[2][2..], "the times of Filter Keys stay");
        assert!(!front.came(&pc, 1), "told twice: activated, then given the focus");
        front.left(&pc, 1);
        assert_eq!(*pc.now.borrow(), before);
        front.left(&pc, 1);
        front.put_back(&pc);
        assert_eq!(pc.writes.get(), 6);
    }

    #[test]
    fn a_feature_in_use_and_a_shortcut_turned_off_stay_as_they_are() {
        let flags = [510 | IN_USE, 50, 126 | IN_USE];
        let (pc, mut front) = (a_pc(flags, flags), Front::new());
        assert!(!front.came(&pc, 1));
        front.left(&pc, 1);
        assert_eq!((pc.flags(), pc.writes.get()), (flags, 0));
    }

    #[test]
    fn what_the_player_changes_meanwhile_stays() {
        let (pc, mut front) = (a_pc(NEW, NEW), Front::new());
        front.came(&pc, 1);
        pc.now.borrow_mut()[0][1] = QUIET[0] | IN_USE;
        front.left(&pc, 1);
        assert_eq!(pc.flags(), [QUIET[0] | IN_USE, NEW[1], NEW[2]]);
    }

    #[test]
    fn a_change_between_two_of_our_windows_may_be_told_in_either_order() {
        let (pc, mut front) = (a_pc(NEW, NEW), Front::new());
        front.came(&pc, 1);
        front.came(&pc, 2);
        front.left(&pc, 1);
        assert_eq!(pc.flags(), QUIET, "window 2 is in front");
        front.left(&pc, 2);
        assert_eq!(pc.flags(), NEW);
    }

    #[test]
    fn what_a_killed_session_left_behind_is_mended_by_the_next() {
        let (pc, mut front) = (a_pc(QUIET, NEW), Front::new());
        front.came(&pc, 1);
        assert_eq!((pc.flags(), pc.writes.get()), (QUIET, 0));
        front.left(&pc, 1);
        assert_eq!(pc.flags(), NEW);
        let now = [8, QUIET[0], 0, 0, 0, 0];
        assert_eq!(to_put_back(now, Some(NEW[0] & !0x10)), None, "more than the shortcut differs: not ours");
        assert_eq!(to_put_back(now, None), None);
    }

    #[test]
    fn after_a_panic_that_was_caught_the_shortcuts_wait_again() {
        let (pc, mut front) = (a_pc(NEW, NEW), Front::new());
        front.came(&pc, 1);
        assert!(front.rests(&pc), "a window is in front");
        assert_eq!(pc.flags(), NEW, "back at once: the process may end here");
        assert!(!front.rests(&pc), "a second panic meanwhile leaves the time of the first");
        // The rest is over: any message of the window will do.
        assert!(front.came(&pc, 1));
        assert_eq!(pc.flags(), QUIET);
        front.left(&pc, 1);
        assert_eq!(pc.flags(), NEW);
        assert!(!front.rests(&pc), "none of ours in front");

        assert!(!again(0, || panic!("the clock is not asked for at every message")));
        assert!(!again(1_000, || 999));
        assert!(again(1_000, || 1_000));
    }

    #[test]
    fn a_refusal_of_windows_holds_nothing() {
        let (mut pc, mut front) = (a_pc(NEW, NEW), Front::new());
        pc.refuses = true;
        assert!(!front.came(&pc, 1));
        assert_eq!(front.held, [None; 3]);
    }

    #[test]
    fn the_messages_that_count() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;
        assert_eq!(says(wm::WM_ACTIVATE, 1), Says::Came);
        assert_eq!(says(wm::WM_ACTIVATE, 2), Says::Came, "by a click");
        assert_eq!(says(wm::WM_ACTIVATE, 0), Says::Left);
        assert_eq!(says(wm::WM_ACTIVATE, 0x1_0001), Says::Left, "minimized");
        assert_eq!(says(wm::WM_SETFOCUS, 0), Says::Came);
        assert_eq!(says(wm::WM_NCDESTROY, 0), Says::Left);
        assert_eq!(says(wm::WM_SYSCOMMAND, 0xF140), Says::ScreenSaver);
        assert_eq!(says(wm::WM_SYSCOMMAND, 0xF141), Says::ScreenSaver, "the low four bits are Windows' own");
        assert_eq!(says(wm::WM_SYSCOMMAND, wm::SC_CLOSE as usize), Says::Nothing);
        assert_eq!(says(wm::WM_KEYDOWN, 0x10), Says::Nothing);
    }

    #[test]
    fn windows_answers_for_all_three_with_the_sizes_asked() {
        for feature in FEATURES {
            let settings = host::Windows.read(feature).expect("an answer");
            assert_eq!(settings[0], feature.bytes(), "{feature:?}");
        }
    }
}
