//! The settings menu (F1): what its box shows, as the menu's own state says it, and what of it lies under the mouse. How it looks is in [`super::draw`].

use std::sync::Mutex;

use super::draw::{self, Geo, ROWS};
use crate::panels::brand::{self, canvas::MenuIcon};

/// What a value is, for its colour (Xiaohu Native's `value_colour`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// On, shown, a frame-generation factor.
    On,
    /// Off, none, the default left as it is.
    Off,
    /// A choice of the picture's size, console or preset.
    Choice,
    /// Anything else.
    Plain,
}

/// A tag beside a row's value: good, a warning,
/// bad, a fact or quiet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Good,
    Warn,
    Bad,
    Info,
    Quiet,
}

/// Beside the values: what the game runs at now (a big figure, a line under it, and how full
/// the card's memory is, with its line).
#[derive(Clone, Debug, PartialEq)]
pub struct Live {
    pub title: String,
    pub figure: String,
    pub line: String,
    pub memory: Option<f32>,
    /// What the game needs of it leaves hardly any room.
    pub memory_full: bool,
    pub memory_line: String,
}

/// Beside the values: the rows changed that wait for a restart, and how to restart.
#[derive(Clone, Debug, PartialEq)]
pub struct Waiting {
    pub title: String,
    pub rows: Vec<String>,
    pub how: String,
}

/// A line of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuRow {
    /// A section's name over its rows.
    Heading(String),
    /// A setting: its name, its value and the value's tone, a switch when it is off or on
    /// (`toggle`), its place among its values (from 1) otherwise; `pending`: changed, taking
    /// effect at the next start (a `*` after its name, as Xiaohu Native marks a changed row); `dim`:
    /// it does nothing as the rest stand, or is fixed elsewhere.
    Setting {
        label: String,
        value: String,
        tone: Tone,
        toggle: Option<bool>,
        place: Option<(usize, usize)>,
        pending: bool,
        dim: bool,
        /// Tags between the name and the value (untested, restart, a key used twice...).
        tags: Vec<(String, Mark)>,
        /// How it is drawn: as any setting, or as a button.
        kind: RowKind,
        /// The sign before its name.
        icon: MenuIcon,
    },
}

/// How a [`MenuRow::Setting`] is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowKind {
    #[default]
    Plain,
    /// Done rather than set: its value is a button.
    Action,
    /// A number on a bar under its value.
    Slider(Knob),
}

/// What a row of the first page has beside its name and under it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Front {
    /// The technical word, small beside the name.
    pub tech: String,
    /// What one gains and what one gives up, in one sentence.
    pub says: String,
    /// It belongs to the row above it: lower, and set in.
    pub under: bool,
}

/// How many marks a bar has.
pub const MARKS: usize = 6;

/// Where a bar's knob and its marks are, from 0 at its left end to `u16::MAX`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Knob {
    pub at: u16,
    pub marks: [u16; MARKS],
}

/// A place on the action bar under the list. The triggers on the left ([`ActionBar::menus`],
/// by index) open a menu upward; the right group is the design's fixed one: the zip link,
/// CLOSE, and the save button's main part act at once, its chevron opens a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarSpot {
    Menu(usize),
    Zip,
    Close,
    Save,
    /// The save button's chevron: its menu (restart, close the game).
    SaveMore,
}

impl BarSpot {
    /// The places of a bar with `menus` triggers, left to right: the order Left and Right
    /// move in.
    pub fn order(menus: usize) -> Vec<BarSpot> {
        (0..menus).map(BarSpot::Menu).chain([BarSpot::Zip, BarSpot::Close, BarSpot::Save, BarSpot::SaveMore]).collect()
    }

    /// Whether it opens a menu rather than acting.
    pub fn opens_menu(self) -> bool {
        matches!(self, BarSpot::Menu(_) | BarSpot::SaveMore)
    }
}

/// A trigger on the bar's left: its label in bold, after an optional plain prefix (the
/// profile trigger's "PROFILE" before the name playing).
#[derive(Clone, Debug, PartialEq)]
pub struct Trigger {
    pub prefix: Option<String>,
    pub label: String,
}

/// How an entry of a bar menu is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryLook {
    Plain,
    /// Amber: it undoes the player's choices.
    Warn,
    /// A profile: the dot marks the one playing.
    Radio(bool),
    /// Lined up with the profiles' names under them (ADD PROFILE).
    UnderRadios,
}

/// A line of a bar menu.
#[derive(Clone, Debug, PartialEq)]
pub enum BarLine {
    /// An entry: its label, a hint at its right (may be empty) and its look.
    Entry { label: String, hint: String, look: EntryLook },
    Divider,
}

/// The menu open over the list, from the bar place `from`.
#[derive(Clone, Debug, PartialEq)]
pub struct BarMenu {
    pub from: BarSpot,
    pub header: Option<String>,
    pub lines: Vec<BarLine>,
    /// Which of `lines` has the keyboard's (or the mouse's) focus.
    pub focus: Option<usize>,
    /// The panel's least width in units (wider when an entry needs it).
    pub min_width: f32,
}

/// The action bar under the list: its labels, the place with the focus, the menu open.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionBar {
    /// The triggers on the left, in order ([`BarSpot::Menu`] indexes them).
    pub menus: Vec<Trigger>,
    pub zip: String,
    pub close: String,
    pub save: String,
    pub focus: Option<BarSpot>,
    pub open: Option<BarMenu>,
    /// The Save data menu among [`ActionBar::menus`]: a button of the simple footer too.
    pub save_data: Option<usize>,
}

/// The reset question over the box: its title, its text, and the two answers.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub title: String,
    pub text: String,
    pub yes: String,
    pub no: String,
}

/// Before a note that warns: it stands in orange, before the help.
pub const WARNS: &str = "!\t";
/// Before a heading that is no section's name but a line of its own, as wide as the list ([`WARNS`]: the same in orange).
pub const SAYS: &str = "i\t";

/// What the box shows.
#[allow(dead_code, reason = "some of it was for another look")]
#[derive(Clone, Debug, PartialEq)]
pub struct MenuView {
    /// The key or pad button the foot's Tools link names (T, View, Create).
    pub tools_key: &'static str,
    /// What that key does there: Tools (T), or Expert mode (a pad's View).
    pub tools_label: &'static str,
    /// That changes are saved by themselves; what the key for the picture alone does; the button that opens the tools; and how the box closes.
    pub autosave: String,
    pub hold: String,
    pub more: String,
    pub close: String,
    pub scale:u32,
    pub phase:u8,
    pub preview:bool,
    pub graph:Vec<[f32;3]>,
    pub compact:bool,
    /// The box as a column down the left edge (F1 > Display and info > Menu > Menu layout):
    /// narrow and the output's full height, the description under the list.
    pub dock: bool,
    /// The column against the right edge instead.
    pub dock_right: bool,
    pub shortcut: Option<Hit>,
    pub expert: bool,
    pub expert_label: String,
    pub optimize_label: String,
    pub presets: Option<(usize, Vec<String>)>,
    pub title: String,
    /// How the box closes and what the keys do, right of the title.
    pub hint: String,
    /// The key that closes it.
    pub close_key: String,
    pub tabs: Vec<String>,
    /// The sign on each tab.
    pub tab_icons: Vec<MenuIcon>,
    pub tab: usize,
    /// The tab under the mouse, lit as a desktop tab is on hover.
    pub hover_tab: Option<usize>,
    /// The list's first row as the menu left it (none: from the picked row), and whether the
    /// picked row may be off it (the wheel scrolled the page, not the selection).
    pub top: Option<(usize, bool)>,
    pub rows: Vec<MenuRow>,
    /// Which of `rows` is picked.
    pub picked: usize,
    /// Beside the list: the row picked, what it does, the values it takes (each with whether
    /// it is the current one), and notes (a note's part after a tab is plain help).
    pub about_title: String,
    pub about: String,
    pub values: Vec<(String, bool)>,
    /// The value the cursor is on while one is chosen from the list (Enter opened it).
    pub choosing: Option<usize>,
    pub notes: Vec<String>,
    /// The note at the foot (what a change did, or that a restart is wanted).
    pub note: String,
    /// The build, as the F3 panel names it.
    pub build: String,
    pub question: Option<Question>,
    /// How much of the box's ground the game shows through, in percent.
    pub see: u8,
    /// The text's own scale (1 the reference).
    pub text: f32,
    /// On the first page, one for each of `rows`; else empty.
    pub front: Vec<Front>,
    /// A line on each of `values` while one is chosen (or none), and the one marked as the best, with the mark's word.
    pub explain: Vec<String>,
    pub best: Option<(usize, String)>,
    /// The QUICK tab: its first `quick` settings drawn as cards, three a line, over the list.
    pub quick: usize,
    /// The search box right of the title: the words typed (none: closed, `search_hint` shown).
    pub search: Option<String>,
    pub search_hint: String,
    /// Under the values beside the list.
    pub live: Option<Live>,
    pub waiting: Option<Waiting>,
    /// The keys in the boxes at either end of the tabs ("Q" and "E", "LB" and "RB", "L1" and
    /// "R1": the device last used).
    pub prev_key: String,
    pub next_key: String,
    /// The picked QUICK card is taken: its value shows its arrows (left and right change it).
    pub editing: bool,
    /// The action bar under the list (none: the list runs to the foot).
    pub bar: Option<ActionBar>,
}

/// The column's rows when the box last painted was the column (0: the middle box).
static DOCK_ROWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The first row shown of `total` so that `at` shows, with a row of context under it when
/// there is one, `shown` rows at once.
fn first_shown(at: usize, total: usize, shown: usize) -> usize {
    if total <= shown {
        0
    } else {
        (at + 2).saturating_sub(shown).min(total - shown)
    }
}

/// The list's first row: where the menu left it while the picked row is on it (hovering a
/// row, or the wheel, never moves the list), else the least move that shows the picked row.
pub fn list_top(top: Option<(usize, bool)>, at: Option<usize>, total: usize, shown: usize) -> usize {
    let most = total.saturating_sub(shown);
    // The bar has the focus (no row picked): the list stays where it is.
    let Some(at) = at else { return top.map_or(0, |(t, _)| t.min(most)) };
    match top {
        None => first_shown(at, total, shown),
        Some((t, free)) => {
            let t = t.min(most);
            if free || (at >= t && at < t + shown) {
                t
            } else if at < t {
                at
            } else {
                first_shown(at, total, shown)
            }
        }
    }
}

/// How many list rows a box shows.
pub fn rows_shown(_has_bar: bool) -> usize {
    match DOCK_ROWS.load(std::sync::atomic::Ordering::Relaxed) {
        0 => ROWS,
        rows => rows,
    }
}

/// The list as last painted: its tab, first row, rows in all and rows shown.
pub fn painted_list() -> Option<(usize, usize, usize, usize)> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|h| h.list)
}

/// What lies under a point of the box (a click): a tab, a row of [`MenuView::rows`] (and
/// whether on its arrow that steps back), an answer to the reset question, a place on the
/// action bar, an entry (of [`BarMenu::lines`]) of the menu open, or anything else while a
/// menu is open (which only closes it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    More,
    Optimize,
    Expert,
    Search,
    Preset(usize),
    Tab(usize),
    /// A row: `back` on its left arrow, `tag` on the tags before its value.
    Row { row: usize, back: bool, tag: bool },
    /// The bar of a row, and where on it (0 to `u16::MAX`).
    Slide { row: usize, at: u16 },
    Answer(bool),
    /// A value of the list that is open over the rows (Enter opened it).
    Value(usize),
    Bar(BarSpot),
    Entry(usize),
    OffMenu,
}

/// Where the parts of the box last painted are, in pixels of the output, and the output's
/// size: what a click is tested against ([`hit_at`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Hits {
    output: (u32, u32),
    /// The box's place in the output (its upper left corner), as the overlay puts a picture
    /// in the middle.
    at: (u32, u32),
    pub(super) shortcuts: Vec<(Hit, [u32; 4])>,
    pub(super) tabs: Vec<(usize, [u32; 4])>,
    /// Each row: its rect, its left arrow's span and its tags' span (x, from the box's left).
    pub(super) rows: Vec<(usize, [u32; 4], Option<(u32, u32)>, Option<(u32, u32)>)>,
    /// The rows with a bar: where a press takes it, and the bar itself from its left end to its right one (x, from the box's left).
    pub(super) slides: Vec<(usize, [u32; 4], [u32; 2])>,
    pub(super) answers: Vec<(bool, [u32; 4])>,
    /// The values of the list that is open over the rows, and the box they are in.
    pub(super) values: Vec<(usize, [u32; 4])>,
    pub(super) values_box: Option<[u32; 4]>,
    /// The list: its tab, first row, rows in all and rows shown ([`painted_list`]).
    pub(super) list: (usize, usize, usize, usize),
    /// The action bar's places, the open menu's entries (by line) and the menu's panel.
    pub(super) bar: Vec<(BarSpot, [u32; 4])>,
    pub(super) entries: Vec<(usize, [u32; 4])>,
    pub(super) menu: Option<[u32; 4]>,
}

static LAST: Mutex<Option<Hits>> = Mutex::new(None);

/// Keeps `hits` as the places clicks are tested against ([`hit_at`]).
fn keep_places(hits: Hits) {
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(hits);
}

fn inside(r: [u32; 4], (x, y): (u32, u32)) -> bool {
    x >= r[0] && x < r[2] && y >= r[1] && y < r[3]
}

/// The size of the output the menu was last painted for: what the mouse's place in the window
/// is scaled to. None before the first painting.
pub fn painted_output() -> Option<(u32, u32)> {
    LAST.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|h| h.output)
}

/// What of the box last painted lies at `(x, y)` in the output's pixels.
pub fn hit_at(point: (u32, u32)) -> Option<Hit> {
    LAST.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .hit(point)
}

/// Where a bar from `from` to `to` is under `x`.
fn along(x: u32, [from, to]: [u32; 2]) -> u16 {
    let part = (x as f32 - from as f32) / to.saturating_sub(from).max(1) as f32;
    (part.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16
}

/// Where the list's bar (it has one) is under `x` of the output, for a mouse that holds it and may be above or below it.
pub fn slide_under(x: u32) -> Option<u16> {
    let last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let hits = last.as_ref()?;
    hits.slides.first().map(|(.., bar)| along(x.saturating_sub(hits.at.0), *bar))
}

impl Hits {
    fn hit(&self, (x, y): (u32, u32)) -> Option<Hit> {
        let h = self;
        let Some(at) = x.checked_sub(h.at.0).zip(y.checked_sub(h.at.1)) else {
            return h.menu.map(|_| Hit::OffMenu);
        };
        if let Some((yes, _)) = h.answers.iter().find(|(_, r)| inside(*r, at)) {
            return Some(Hit::Answer(*yes));
        }
        if !h.answers.is_empty() {
            // The question takes every click while it stands.
            return None;
        }
        // The values lie over the rows: a click on them is not one on the row behind.
        if h.values_box.is_some_and(|all| inside(all, at)) {
            return h.values.iter().find(|(_, r)| inside(*r, at)).map(|(n, _)| Hit::Value(*n));
        }
        // An open menu sits over the list and takes its clicks first; its trigger still
        // answers (a second click closes it, another trigger's opens that one instead), and
        // anywhere else only closes it.
        if let Some(menu) = h.menu {
            if let Some((line, _)) = h.entries.iter().find(|(_, r)| inside(*r, at)) {
                return Some(Hit::Entry(*line));
            }
            if inside(menu, at) {
                return None;
            }
            // The simple footer's triggers answer like the bar's.
            if let Some((hit, _)) = h.shortcuts.iter().find(|(hit, r)| matches!(hit, Hit::Bar(_)) && inside(*r, at)) {
                return Some(*hit);
            }
            return Some(h.bar.iter().find(|(_, r)| inside(*r, at)).map_or(Hit::OffMenu, |(spot, _)| Hit::Bar(*spot)));
        }
        if let Some((hit, _)) = h.shortcuts.iter().find(|(_, r)| inside(*r, at)) {
            return Some(*hit);
        }
        if let Some((spot, _)) = h.bar.iter().find(|(_, r)| inside(*r, at)) {
            return Some(Hit::Bar(*spot));
        }
        if let Some((tab, _)) = h.tabs.iter().find(|(_, r)| inside(*r, at)) {
            return Some(Hit::Tab(*tab));
        }
        if let Some((row, _, bar)) = h.slides.iter().find(|(_, r, _)| inside(*r, at)) {
            return Some(Hit::Slide { row: *row, at: along(at.0, *bar) });
        }
        let (row, _, back, tag) = h.rows.iter().find(|(_, r, _, _)| inside(*r, at))?;
        Some(Hit::Row {
            row: *row,
            back: back.is_some_and(|(l, r)| at.0 >= l && at.0 < r),
            tag: tag.is_some_and(|(l, r)| at.0 >= l && at.0 < r),
        })
    }
}

/// Forgets where the box was (it is closed): no click lands on it.
pub fn forget() {
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The menu painted for an output `width` x `height` as the overlay takes a painted picture: its size and RGBA pixels; none if it does not fit.
/// Where its parts are is kept for clicks ([`hit_at`]).
pub fn paint(v: &MenuView, width: u32, height: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let side = if !v.dock { 0 } else if v.dock_right { 2 } else { 1 };
    super::MENU_DOCK.store(side, std::sync::atomic::Ordering::Relaxed);
    let (k, g) = laid(v, width, height)?;
    DOCK_ROWS.store(if v.dock { g.rows } else { 0 }, std::sync::atomic::Ordering::Relaxed);
    let (picture, mut hits) = draw::render(v, k, &g);
    // Where the overlay puts it: the menu's place (the middle unless moved, `super::middle_at`).
    hits.output = (width, height);
    hits.at = super::middle_at((picture.width, picture.height), (width, height));
    keep_places(hits);
    Some((picture.width, picture.height, picture.pixels))
}

/// Whether the menu can be painted for an output `width` x `height` (`look::show` asks at 1280x720 before it shows the menu).
pub fn fits(v: &MenuView, width: u32, height: u32) -> bool {
    laid(v, width, height).is_some()
}

/// The texels a unit, and where the parts are: as large as Classic's times what the player wants, and never larger than the picture.
fn laid(v: &MenuView, width: u32, height: u32) -> Option<(f32, Geo)> {
    if width < 320 || height < 200 {
        return None;
    }
    let usual = brand::menu_scale(width, height) * v.scale.clamp(25, 400) as f32 / 100.0;
    let [w, h] = [width, height].map(|n| n as f32);
    if v.dock {
        // (As high as the picture; not wider than half of it, and high enough for all of its parts.)
        let least = Geo::docked(0.0).size();
        let k = usual.min(w / 2.0 / least[0]).min(h / least[1]);
        return Some((k, Geo::docked(h / k)));
    }
    let g = Geo::boxed();
    let [across, down] = g.size();
    Some((usual.min(w / across).min(h / down), g))
}

#[cfg(test)]
mod slide_tests {
    use super::*;

    #[test]
    fn a_click_on_an_open_list_of_values_is_not_one_on_the_row_behind_it() {
        let mut hits = Hits {
            rows: vec![(4, [0, 0, 500, 30], None, None), (5, [0, 30, 500, 60], None, None)],
            values: vec![(0, [300, 35, 490, 59])],
            values_box: Some([300, 30, 490, 64]),
            ..Hits::default()
        };
        assert_eq!(hits.hit((400, 40)), Some(Hit::Value(0)));
        assert_eq!(hits.hit((400, 31)), None, "its edge is no value, and no row");
        let behind = Some(Hit::Row { row: 5, back: false, tag: false });
        assert_eq!(hits.hit((100, 40)), behind, "beside it the rows are there");
        hits.values.clear();
        hits.values_box = None;
        assert_eq!(hits.hit((400, 40)), behind);
    }

    #[test]
    fn a_press_on_a_bar_says_where_and_beside_it_the_row() {
        let hits = Hits {
            at: (100, 50),
            rows: vec![(4, [10, 20, 500, 50], None, None)],
            slides: vec![(4, [300, 25, 490, 45], [310, 480])],
            ..Hits::default()
        };
        assert_eq!(hits.hit((200, 80)), Some(Hit::Row { row: 4, back: false, tag: false }));
        // (The box is 100 to the right: its left end, its middle, its right end and past it.)
        let at = |x| hits.hit((x, 80));
        assert_eq!([410, 580, 589].map(at), [0, u16::MAX, u16::MAX].map(|at| Some(Hit::Slide { row: 4, at })));
        assert!(matches!(at(495), Some(Hit::Slide { at, .. }) if at.abs_diff(u16::MAX / 2) < 200));
    }
}
