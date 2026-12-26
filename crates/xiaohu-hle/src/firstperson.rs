//! The title's first-person view (`xiaohu_game::hooks::FirstPerson`), by two
//! ways: the settings' `first_person`, its row of the menu, or F7; and, with
//! `XIAOHU_VIEW_MENU`, the title's own camera controls.
//!
//! The title's own test for that view is true when its view mode is 2; its
//! camera selector then picks the first-person camera. While the option is
//! on, the mode is kept at 2 from the selector's entry ([`selecting`]),
//! which runs on the title's camera thread; switched off, the value found
//! there is put back. A short black cut, as when the title changes view.
//! The hook: `apps/xiaohu` `hooks.rs` `first_person`.
//!
//! The title's camera controls (D-pad down) have an entry for the same view,
//! with its text and its effect, but the title never offers it, and the
//! entry's condition always ends in a no. `XIAOHU_VIEW_MENU=entry` offers it as
//! the title offers the distance control beside it, and makes the no a yes
//! ([`offered`]); the title does the rest, and goes on refusing the view where
//! it has none. `order` also puts first person into the control that changes
//! the distance, between the last distance and the first; so does `entry` where
//! the game's data has no such control ([`entry_missing`]).
//!
//! The two ways never hold against each other: who picks third person in the
//! title's controls while the option holds first person switches the option
//! off ([`left`]), and F7 leaves a first person picked there ([`toggled`]).
//! First person is never written into a save file ([`saving`]): the game
//! without this layer has no control to leave it.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use xiaohu_game::hooks::ViewFields;

const THIRD_PERSON: u32 = 0;
const FIRST_PERSON: u32 = 2;

/// The answer of the entry's condition where nothing speaks against it but
/// that the title does not offer first person.
const NOT_OFFERED: u32 = 0x198;
const OFFERED: u32 = 1;

/// The title's names (hashes) of the controls: first person on and off, and
/// the two that change the distance. The first of these steps both ways and is
/// refused (0x363, title+0x36CA710) where there are fewer than two distances
/// to choose from, so always in first person; the second only steps on and is
/// not.
pub const CONTROL_FIRST_PERSON: u32 = 0x5596_A781;
pub const CONTROLS_DISTANCE: [u32; 2] = [0xBD4A_4D8D, 0xB363_75C2];

/// The option `view_menu` (`XIAOHU_VIEW_MENU`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMenu {
    Off = 0,
    /// The title's own entry is offered.
    Entry = 1,
    /// And first person is one of the distance control's steps.
    Order = 2,
}

/// The option's value for a word of `XIAOHU_VIEW_MENU` or of the settings file.
pub fn view_menu_value(word: &str) -> Option<f64> {
    match word.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some(0.0),
        "1" | "on" | "true" | "yes" | "entry" => Some(1.0),
        "2" | "order" => Some(2.0),
        _ => None,
    }
}

fn view_menu_of(value: Option<f64>) -> ViewMenu {
    match value {
        Some(v) if (v - 1.0).abs() < 0.25 => ViewMenu::Entry,
        Some(v) if (v - 2.0).abs() < 0.25 => ViewMenu::Order,
        _ => ViewMenu::Off,
    }
}

static VIEW_MENU: AtomicU8 = AtomicU8::new(0);

/// The option's value at the start (`crate::settings`).
pub fn ask_view_menu(value: Option<f64>) {
    VIEW_MENU.store(view_menu_of(value) as u8, Ordering::Release);
}

/// What the option asks for; off unless set.
pub fn view_menu() -> ViewMenu {
    view_menu_of(Some(f64::from(VIEW_MENU.load(Ordering::Acquire))))
}

/// What the player chose, by either way.
struct Choice {
    /// The option (F7, its row).
    on: AtomicBool,
    /// The mode is ours, and what the title's was.
    held: AtomicBool,
    saved: AtomicU32,
    /// First person was picked in the title's controls.
    picked: AtomicBool,
    /// The mode was first person when the camera was last selected.
    seen: AtomicBool,
    /// Third person is wanted; done where the camera is selected.
    leave: AtomicBool,
    /// The option was on and third person was picked in the title's controls:
    /// the option's row and file are to follow.
    left: AtomicBool,
}

static CHOICE: Choice = Choice::new();

/// The option's value (`crate::settings`).
pub fn set(on: bool) {
    CHOICE.set(on);
}

pub fn on() -> bool {
    CHOICE.on()
}

/// First person is what the player sees: held by the option, or picked in the
/// title's controls and not refused just now.
pub fn in_view() -> bool {
    CHOICE.in_view()
}

/// What F7 makes of the option; `None` where it only leaves the first person
/// picked in the title's controls, which is not the option's.
pub fn toggled() -> Option<bool> {
    CHOICE.toggled()
}

/// Once after the player left the option's first person in the title's
/// controls: the option is to be switched off where it is kept.
pub fn left() -> bool {
    CHOICE.left.swap(false, Ordering::AcqRel)
}

/// At the entry of the title's camera selector: the view mode is made first
/// person while the option is on, and the title's own again once it is off.
///
/// # Safety
/// `view` is the title's view object with the fields of `fields`, readable and
/// writable, on the thread that selects the camera.
pub unsafe fn selecting(view: *mut u8, fields: &ViewFields) {
    CHOICE.selecting(View { at: view, fields });
}

/// The answer to give for `answer`, the one of the title's condition for the
/// first-person entry of its camera controls. Only its constant no is
/// changed; every reason of the moment stays.
pub fn offered(answer: u32) -> u32 {
    static LAST: AtomicU32 = AtomicU32::new(0);
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    if LAST.swap(answer, Ordering::Relaxed) != answer && LOGGED.fetch_add(1, Ordering::Relaxed) < 24 {
        if answer == NOT_OFFERED {
            tracing::info!("view menu: the title asked for its first-person entry; its no ({answer:#x}) is now a yes");
        } else {
            tracing::info!("view menu: the title's first-person entry is not offered just now (reason {answer:#x})");
        }
    }
    if answer == NOT_OFFERED { OFFERED } else { answer }
}

static ENTRY_MISSING: AtomicBool = AtomicBool::new(false);

/// The game's data has the distance controls but none for first person: the
/// entry cannot show, so first person becomes a step of the distance control.
pub fn entry_missing() {
    if !ENTRY_MISSING.swap(true, Ordering::AcqRel) {
        if DISTANCE_LEAVES.load(Ordering::Acquire) {
            tracing::warn!(
                "view menu: the game's data has no first-person control; first person is the step after the last distance instead"
            );
        } else {
            tracing::warn!(
                "view menu: the game's data has no first-person control and no distance control that works in first person; the menu stays as it is, F7 is there"
            );
        }
    }
}

static DISTANCE_LEAVES: AtomicBool = AtomicBool::new(false);

/// The game's data has the distance control that is not refused in first person
/// (the second of [`CONTROLS_DISTANCE`]). Without it nobody could step out of
/// first person again, so nobody is stepped into it.
pub fn distance_leaves() {
    DISTANCE_LEAVES.store(true, Ordering::Release);
}

/// Whether first person is a step of the distance control.
fn is_a_step(menu: ViewMenu, entry_missing: bool, distance_leaves: bool) -> bool {
    distance_leaves && (menu == ViewMenu::Order || entry_missing)
}

/// The view object before the title's update of it.
#[derive(Debug, Clone, Copy)]
pub struct Before {
    mode: u32,
    step: u32,
}

/// Before the title's update of its view object for the frame.
///
/// # Safety
/// As [`selecting`], on the title's update thread.
pub unsafe fn before_update(view: *mut u8, fields: &ViewFields) -> Before {
    let view = View { at: view, fields };
    Before { mode: view.mode(), step: view.step() }
}

/// After that update: what the player did in the title's camera controls.
///
/// # Safety
/// As [`before_update`], right after the update; `controls` is null or the
/// title's controls.
pub unsafe fn after_update(view: *mut u8, fields: &ViewFields, before: Before, controls: *const u8) {
    let view = View { at: view, fields };
    let used = if view.flag(fields.pressed) {
        // SAFETY: the title found a view control in this list in the update just done.
        unsafe { used(controls) }
    } else {
        None
    };
    let order = is_a_step(
        view_menu(),
        ENTRY_MISSING.load(Ordering::Acquire),
        DISTANCE_LEAVES.load(Ordering::Acquire),
    );
    CHOICE.follow(view, before, used, order);
}

/// After the title filled the view's block of a save file: a first person of
/// ours is written as the third person the title alone would have there.
///
/// # Safety
/// `prefers_third` is the block's flag.
pub unsafe fn saving(prefers_third: *mut u8) {
    if CHOICE.is_ours() {
        // SAFETY: by contract.
        unsafe { prefers_third.write(1) };
    }
}

/// The title's view object.
#[derive(Clone, Copy)]
struct View<'a> {
    at: *mut u8,
    fields: &'a ViewFields,
}

impl View<'_> {
    fn number(self, offset: usize) -> u32 {
        // SAFETY: `at` is the live object, by the contract of the functions that make a `View`.
        unsafe { self.at.add(offset).cast::<u32>().read_unaligned() }
    }

    fn put_number(self, offset: usize, value: u32) {
        // SAFETY: as in `number`.
        unsafe { self.at.add(offset).cast::<u32>().write_unaligned(value) }
    }

    fn flag(self, offset: usize) -> bool {
        // SAFETY: as in `number`.
        unsafe { self.at.add(offset).read() != 0 }
    }

    fn put_flag(self, offset: usize, value: bool) {
        // SAFETY: as in `number`.
        unsafe { self.at.add(offset).write(u8::from(value)) }
    }

    fn mode(self) -> u32 {
        self.number(self.fields.mode)
    }

    fn refused(self) -> bool {
        self.fields.refused.iter().any(|&at| self.flag(at))
    }

    /// Where the distance control stands: 0 to 2, 3 for the cinematic camera.
    fn step(self) -> u32 {
        if self.flag(self.fields.cinematic) { 3 } else { self.number(self.fields.distance) }
    }
}

impl Choice {
    const fn new() -> Self {
        Self {
            on: AtomicBool::new(false),
            held: AtomicBool::new(false),
            saved: AtomicU32::new(THIRD_PERSON),
            picked: AtomicBool::new(false),
            seen: AtomicBool::new(false),
            leave: AtomicBool::new(false),
            left: AtomicBool::new(false),
        }
    }

    fn set(&self, on: bool) {
        if self.on.swap(on, Ordering::AcqRel) && !on {
            self.leave.store(true, Ordering::Release);
        }
    }

    fn on(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    fn picked(&self) -> bool {
        self.picked.load(Ordering::Acquire)
    }

    fn is_ours(&self) -> bool {
        self.on() || self.picked()
    }

    fn in_view(&self) -> bool {
        self.on() || (self.picked() && self.seen.load(Ordering::Acquire))
    }

    fn toggled(&self) -> Option<bool> {
        if self.on() {
            Some(false)
        } else if self.picked() {
            self.leave.store(true, Ordering::Release);
            None
        } else {
            Some(true)
        }
    }

    /// Out of first person for good: also not back by itself, where the title
    /// refused it for a while.
    fn end(&self, view: View, to: u32) {
        let now = view.mode();
        if now == FIRST_PERSON {
            view.put_number(view.fields.mode_before, now);
            view.put_number(view.fields.mode, to);
        }
        view.put_flag(view.fields.again, false);
        view.put_flag(view.fields.prefers_third, true);
        self.picked.store(false, Ordering::Release);
    }

    fn selecting(&self, view: View) {
        if self.on() {
            self.leave.store(false, Ordering::Release);
            let now = view.mode();
            if now != FIRST_PERSON {
                if !self.held.swap(true, Ordering::Relaxed) {
                    self.saved.store(now, Ordering::Relaxed);
                }
                view.put_number(view.fields.mode, FIRST_PERSON);
            }
        } else {
            let held = self.held.swap(false, Ordering::Relaxed);
            if self.leave.swap(false, Ordering::AcqRel) || held {
                self.end(view, if held { self.saved.load(Ordering::Relaxed) } else { THIRD_PERSON });
            }
        }
        self.seen.store(view.mode() == FIRST_PERSON, Ordering::Release);
    }

    fn follow(&self, view: View, before: Before, used: Option<Used>, order: bool) {
        let was_first = before.mode == FIRST_PERSON;
        let leaves = match used {
            Some(Used::FirstPerson) => was_first,
            Some(Used::Distance { .. }) => order && was_first && self.is_ours(),
            None => false,
        };
        if leaves {
            if self.on.swap(false, Ordering::AcqRel) {
                self.held.store(false, Ordering::Relaxed);
                self.left.store(true, Ordering::Release);
            }
            self.end(view, THIRD_PERSON);
            tracing::info!("view menu: third person, picked in the title's camera controls");
            return;
        }
        if self.on() {
            return;
        }
        let mode = view.mode();
        match used {
            Some(Used::FirstPerson) if mode == FIRST_PERSON => {
                self.picked.store(true, Ordering::Release);
                tracing::info!("view menu: first person, picked in the title's camera controls");
            }
            Some(Used::Distance { back })
                if order
                    && !was_first
                    && mode == THIRD_PERSON
                    && !view.refused()
                    && !view.flag(view.fields.forced) =>
            {
                let step = view.step();
                // Past the last distance and round to the first (or the other way).
                if (back && step > before.step) || (!back && step < before.step) {
                    // The title's own way back to first person, in its next update.
                    view.put_flag(view.fields.again, true);
                    self.picked.store(true, Ordering::Release);
                    tracing::info!("view menu: first person, the step after the last distance");
                }
            }
            _ => {}
        }
        // Gone for another reason: a loaded save, a script.
        if mode != FIRST_PERSON && !view.flag(view.fields.again) && !view.flag(view.fields.forced) {
            self.picked.store(false, Ordering::Release);
        }
    }
}

/// The control the player used, of those the view object acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Used {
    FirstPerson,
    /// The next distance, or the one before.
    Distance { back: bool },
}

/// In the title's controls: the list of the ones used in this frame (a count
/// and pointers), and in each its name and, in the first distance control
/// alone, which way it steps (the title's own reading: title+0x4224870).
const USED_COUNT: usize = 0xE94;
const USED_LIST: usize = 0xE98;
const CONTROL_NAME: usize = 0x24;
const CONTROL_WAY: usize = 0x9A0;
/// More than a frame ever has: a count above it is not that list.
const USED_MOST: u32 = 256;

/// # Safety
/// `controls` is null or the title's controls, in the frame and on the thread
/// in which the title's update of the view object read the same list.
unsafe fn used(controls: *const u8) -> Option<Used> {
    if controls.is_null() {
        return None;
    }
    // SAFETY: by contract, as the title reads them.
    unsafe {
        let count = controls.add(USED_COUNT).cast::<u32>().read_unaligned();
        let list = controls.add(USED_LIST).cast::<*const *const u8>().read_unaligned();
        if count > USED_MOST || list.is_null() {
            return None;
        }
        let mut found = None;
        for i in 0..count as usize {
            let control = list.add(i).read_unaligned();
            if control.is_null() {
                continue;
            }
            let name = control.add(CONTROL_NAME).cast::<u32>().read_unaligned();
            if name == CONTROL_FIRST_PERSON {
                return Some(Used::FirstPerson);
            }
            if found.is_none() && CONTROLS_DISTANCE.contains(&name) {
                // The second one has no such field; it steps on.
                let back = name == CONTROLS_DISTANCE[0] && control.add(CONTROL_WAY).read() == 0;
                found = Some(Used::Distance { back });
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELDS: ViewFields = ViewFields {
        mode: 0x98,
        mode_before: 0x9C,
        distance: 0xAC,
        refused: [0xD3, 0xDE],
        again: 0xD4,
        forced: 0xD6,
        prefers_third: 0xD8,
        cinematic: 0xD9,
        pressed: 0xDF,
    };

    /// A view object and a player of the test's own.
    struct Title {
        bytes: Vec<u8>,
        choice: Choice,
    }

    impl Title {
        fn new() -> Self {
            let mut title = Self { bytes: vec![0; 0x100], choice: Choice::new() };
            title.view().put_flag(FIELDS.prefers_third, true);
            title
        }

        fn view(&mut self) -> View<'static> {
            View { at: self.bytes.as_mut_ptr(), fields: &FIELDS }
        }

        fn select(&mut self) -> u32 {
            let view = self.view();
            self.choice.selecting(view);
            view.mode()
        }

        /// The title's update, as read in its code, for the parts used here.
        fn update(&mut self, used: Option<Used>, order: bool) {
            let v = self.view();
            let before = Before { mode: v.mode(), step: v.step() };
            let refused = v.refused();
            let change = |to: u32| {
                v.put_number(FIELDS.mode_before, v.mode());
                v.put_number(FIELDS.mode, to);
            };
            match used {
                Some(Used::FirstPerson) if v.mode() != THIRD_PERSON => change(THIRD_PERSON),
                Some(Used::FirstPerson) if !refused => change(FIRST_PERSON),
                Some(Used::Distance { back }) if v.mode() == THIRD_PERSON => {
                    let now = v.number(FIELDS.distance);
                    v.put_number(FIELDS.distance, if back { (now + 2) % 3 } else { (now + 1) % 3 });
                    v.put_flag(FIELDS.again, false);
                }
                _ => {}
            }
            if used.is_some() {
                v.put_flag(FIELDS.prefers_third, v.mode() == THIRD_PERSON);
            }
            if refused {
                if v.mode() == FIRST_PERSON {
                    change(THIRD_PERSON);
                    v.put_flag(FIELDS.again, used.is_none());
                } else {
                    v.put_flag(FIELDS.again, false);
                }
            } else if v.flag(FIELDS.again) {
                if v.mode() == THIRD_PERSON {
                    change(FIRST_PERSON);
                }
                v.put_flag(FIELDS.again, false);
            }
            self.choice.follow(v, before, used, order);
        }
    }

    #[test]
    fn holds_first_person_and_gives_the_titles_mode_back() {
        let mut t = Title::new();
        t.view().put_number(FIELDS.mode, 1);
        assert_eq!(t.select(), 1);
        t.choice.set(true);
        assert_eq!(t.select(), FIRST_PERSON);
        // Held: a second look does not take 2 for the title's mode.
        assert_eq!(t.select(), FIRST_PERSON);
        t.choice.set(false);
        assert_eq!(t.select(), 1);
        assert_eq!(t.select(), 1);
    }

    #[test]
    fn only_the_constant_no_becomes_a_yes() {
        assert_eq!(offered(0x198), 1);
        for reason in [1, 0x1AA, 0x1AB, 0x1AC, 0x1AD, 0x1B4, 0x363] {
            assert_eq!(offered(reason), reason);
        }
    }

    #[test]
    fn the_words_of_the_switch() {
        let of = |word| view_menu_of(view_menu_value(word));
        assert_eq!(view_menu_of(None), ViewMenu::Off);
        assert_eq!(of("0"), ViewMenu::Off);
        assert_eq!(of("On "), ViewMenu::Entry);
        assert_eq!(of("entry"), ViewMenu::Entry);
        assert_eq!(of("order"), ViewMenu::Order);
        assert_eq!(view_menu_value("sometimes"), None);
    }

    #[test]
    fn picked_in_the_title_and_left_there() {
        let mut t = Title::new();
        t.update(Some(Used::FirstPerson), false);
        assert_eq!(t.select(), FIRST_PERSON);
        assert!(t.choice.in_view() && !t.choice.on());
        // A save made now says what the title alone would say.
        assert!(t.choice.is_ours());
        t.update(Some(Used::FirstPerson), false);
        assert_eq!(t.select(), THIRD_PERSON);
        assert!(!t.choice.in_view() && !t.choice.is_ours());
        assert!(!t.choice.left.load(Ordering::Relaxed));
        assert!(t.view().flag(FIELDS.prefers_third));
    }

    #[test]
    fn f7_leaves_what_was_picked_in_the_title() {
        let mut t = Title::new();
        t.update(Some(Used::FirstPerson), false);
        t.select();
        assert_eq!(t.choice.toggled(), None);
        assert_eq!(t.select(), THIRD_PERSON);
        t.update(None, false);
        assert_eq!(t.select(), THIRD_PERSON);
        assert_eq!(t.choice.toggled(), Some(true));
    }

    #[test]
    fn the_options_row_leaves_what_was_picked_in_the_title() {
        let mut t = Title::new();
        t.update(Some(Used::FirstPerson), false);
        t.choice.set(true);
        assert_eq!(t.select(), FIRST_PERSON);
        t.choice.set(false);
        assert_eq!(t.select(), THIRD_PERSON);
    }

    #[test]
    fn third_person_in_the_title_switches_the_option_off() {
        for refused in [false, true] {
            let mut t = Title::new();
            t.view().put_flag(FIELDS.refused[0], refused);
            t.choice.set(true);
            assert_eq!(t.select(), FIRST_PERSON);
            t.update(Some(Used::FirstPerson), false);
            assert_eq!(t.select(), THIRD_PERSON);
            assert!(!t.choice.on() && t.choice.left.load(Ordering::Relaxed));
            t.update(None, false);
            assert_eq!(t.select(), THIRD_PERSON);
        }
    }

    #[test]
    fn the_option_holds_where_the_title_refuses_and_leaves_nothing_behind() {
        let mut t = Title::new();
        t.choice.set(true);
        t.select();
        t.view().put_flag(FIELDS.refused[1], true);
        t.update(None, false);
        assert_eq!(t.select(), FIRST_PERSON);
        t.update(None, false);
        t.choice.set(false);
        assert_eq!(t.select(), THIRD_PERSON);
        // No longer refused: the title must not go back to first person by itself.
        t.view().put_flag(FIELDS.refused[1], false);
        t.update(None, false);
        assert_eq!(t.select(), THIRD_PERSON);
    }

    #[test]
    fn a_picked_first_person_comes_back_after_a_refusal() {
        let mut t = Title::new();
        t.update(Some(Used::FirstPerson), false);
        t.view().put_flag(FIELDS.refused[0], true);
        t.update(None, false);
        assert_eq!(t.select(), THIRD_PERSON);
        assert!(!t.choice.in_view() && t.choice.is_ours());
        t.view().put_flag(FIELDS.refused[0], false);
        t.update(None, false);
        assert_eq!(t.select(), FIRST_PERSON);
        assert!(t.choice.in_view());
    }

    #[test]
    fn first_person_is_a_step_after_the_last_distance() {
        for back in [false, true] {
            let mut t = Title::new();
            let mut seen = Vec::new();
            for _ in 0..8 {
                t.update(Some(Used::Distance { back }), true);
                t.update(None, true);
                let mode = t.select();
                seen.push(if mode == FIRST_PERSON { 9 } else { t.view().number(FIELDS.distance) });
            }
            let wanted = if back { [9, 2, 1, 0, 9, 2, 1, 0] } else { [1, 2, 9, 0, 1, 2, 9, 0] };
            assert_eq!(seen, wanted, "back {back}");
        }
        // Without `order` the control changes the distance alone.
        let mut t = Title::new();
        for _ in 0..4 {
            t.update(Some(Used::Distance { back: false }), false);
            t.update(None, false);
            assert_eq!(t.select(), THIRD_PERSON);
        }
    }

    #[test]
    fn no_step_into_first_person_without_a_step_out() {
        assert!(is_a_step(ViewMenu::Order, false, true));
        assert!(is_a_step(ViewMenu::Entry, true, true));
        assert!(!is_a_step(ViewMenu::Entry, false, true));
        assert!(!is_a_step(ViewMenu::Order, true, false));
    }

    #[test]
    fn reads_the_controls_used() {
        let control = |name: u32, way: u8| {
            let mut c = vec![0u8; CONTROL_WAY + 1];
            c[CONTROL_NAME..CONTROL_NAME + 4].copy_from_slice(&name.to_le_bytes());
            c[CONTROL_WAY] = way;
            c
        };
        let read = |controls: &[Vec<u8>]| {
            let list: Vec<*const u8> = controls.iter().map(|c| c.as_ptr()).collect();
            let mut all = vec![0u8; USED_LIST + 8];
            all[USED_COUNT..USED_COUNT + 4].copy_from_slice(&(list.len() as u32).to_le_bytes());
            all[USED_LIST..].copy_from_slice(&(list.as_ptr() as usize).to_le_bytes());
            // SAFETY: laid out as the title's, by the test.
            unsafe { used(all.as_ptr()) }
        };
        assert_eq!(read(&[control(7, 0)]), None);
        assert_eq!(
            read(&[control(7, 0), control(CONTROLS_DISTANCE[1], 1)]),
            Some(Used::Distance { back: false })
        );
        assert_eq!(read(&[control(CONTROLS_DISTANCE[0], 0)]), Some(Used::Distance { back: true }));
        // The other distance control steps on, whatever lies behind it.
        assert_eq!(read(&[control(CONTROLS_DISTANCE[1], 0)]), Some(Used::Distance { back: false }));
        assert_eq!(
            read(&[control(CONTROLS_DISTANCE[0], 1), control(CONTROL_FIRST_PERSON, 0)]),
            Some(Used::FirstPerson)
        );
        // SAFETY: null is allowed.
        assert_eq!(unsafe { used(std::ptr::null()) }, None);
    }
}
