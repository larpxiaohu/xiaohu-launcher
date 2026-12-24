//! Keyboard key caps or PlayStation symbols in place of the title's Xbox
//! button pictures.
//!
//! The title draws a control's prompt as an icon of one UI movie, picked by
//! an icon number, and has icons for gamepad controls only. [`draw_caps`]
//! redraws that movie: each icon becomes the key that the keyboard's stand-in
//! gamepad binds to the icon's control. [`playstation`] redraws the letters
//! of the buttons as a PlayStation pad's symbols. [`hook`] hands the redrawn
//! movie to the title. The movie is recognised by its structure, and nothing
//! of it is kept here. The title's animated prompts keep their own pictures.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use xiaohu_core::pad::{
    PadControl, VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
    fallback_key,
};
use xiaohu_formats::abc::{AbcBuilder, ClassSpec, Code, MethodSpec, OBJECT_ANCESTRY, SPRITE_ANCESTRY};
use xiaohu_formats::gfx::{
    self, Change, Contour, Depth, Edge, Movie, Placement, Point, ShapeBody, Sprite,
};

#[cfg(windows)]
mod font;
#[cfg(windows)]
mod keyboard;

/// The printable legend for a layout-dependent virtual key captured in F1.
#[cfg(windows)]
pub fn printed_binding(vk: u8) -> Option<String> {
    (vk.is_ascii_uppercase() || vk.is_ascii_digit() || matches!(vk, 0xBA..=0xE2))
        .then(|| keyboard::printed_key(vk, keyboard::active_layout(), &|_| true))
        .flatten()
}

#[cfg(windows)]
pub mod hook;
mod playstation;

/// What the icon movie's button pictures become.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Key caps of the keys the keyboard's stand-in gamepad binds.
    KeyCaps,
    /// A PlayStation pad's symbols, in the title's own button frames.
    PlayStation,
}

/// Active button-prompt look when live switching (`XIAOHU_LIVE_PROMPTS=1`) is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PromptLook {
    Xbox = 0,
    PlayStation = 1,
    KeyCaps = 2,
}

impl PromptLook {
    /// Converts a startup style (`None` = Xbox) into a live [`PromptLook`].
    #[must_use]
    pub const fn from_style(style: Option<Style>) -> Self {
        match style {
            None => Self::Xbox,
            Some(Style::PlayStation) => Self::PlayStation,
            Some(Style::KeyCaps) => Self::KeyCaps,
        }
    }

    /// Converts back to the startup style representation (`None` = Xbox).
    #[must_use]
    pub const fn to_style(self) -> Option<Style> {
        match self {
            Self::Xbox => None,
            Self::PlayStation => Some(Style::PlayStation),
            Self::KeyCaps => Some(Style::KeyCaps),
        }
    }

    /// Marker class name returned by the `getDefinition` probe hook.
    #[must_use]
    pub const fn marker_name(self) -> &'static str {
        LOOK_MARKERS[self as usize]
    }

    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::PlayStation,
            2 => Self::KeyCaps,
            _ => Self::Xbox,
        }
    }
}

/// Probe class name queried by `XhLiveIcon` via `ApplicationDomain.getDefinition`.
#[cfg_attr(
    not(any(windows, test)),
    expect(dead_code, reason = "only the Windows hook intercepts getDefinition")
)]
pub(crate) const LOOK_PROBE: &str = "__xiaohu_prompt_probe";

/// Marker classes defined in the injected live-prompt `DoABC` tag.
pub(crate) const LOOK_MARKERS: [&str; 3] = ["xh_look_xbox", "xh_look_ps", "xh_look_keys"];

#[cfg(test)]
pub(crate) static LIVE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The prompt style chosen at startup: 0 = unset, 1 = Xbox, 2 = KeyCaps, 3 = PlayStation.
static CHOSEN_STYLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// Whether live prompt switching (`XIAOHU_LIVE_PROMPTS=1`) is active.
static LIVE_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Current live prompt look (`PromptLook as u8`), updated from input handlers when live mode is on.
static LIVE_LOOK: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(PromptLook::Xbox as u8);

/// Records the prompt style chosen at startup so other subsystems (such as the
/// in-game settings overlay) can display matching button labels.
pub fn set_chosen_style(style: Option<Style>) {
    let code = match style {
        None => 1,
        Some(Style::KeyCaps) => 2,
        Some(Style::PlayStation) => 3,
    };
    CHOSEN_STYLE.store(code, std::sync::atomic::Ordering::Release);
}

/// Returns whether live device-following button prompts are active.
#[must_use]
pub fn live_mode_active() -> bool {
    LIVE_MODE.load(std::sync::atomic::Ordering::Acquire)
}

/// Enables or disables live prompt tracking.
pub fn set_live_mode(active: bool) {
    LIVE_MODE.store(active, std::sync::atomic::Ordering::Release);
}

/// Returns the active live prompt look.
#[must_use]
pub fn live_look() -> PromptLook {
    PromptLook::from_u8(LIVE_LOOK.load(std::sync::atomic::Ordering::Acquire))
}

/// Sets the active live prompt look unconditionally.
pub fn set_live_look(look: PromptLook) {
    LIVE_LOOK.store(look as u8, std::sync::atomic::Ordering::Release);
}

/// Records keyboard or mouse activity for live prompt switching.
/// No-op unless live prompt mode is active.
pub fn note_kbm_input() {
    if LIVE_MODE.load(std::sync::atomic::Ordering::Relaxed) {
        LIVE_LOOK.store(PromptLook::KeyCaps as u8, std::sync::atomic::Ordering::Release);
    }
}

/// Records gamepad activity (`playstation == true` for DualSense/DualShock) for
/// live prompt switching. No-op unless live prompt mode is active.
pub fn note_pad_input(playstation: bool) {
    if LIVE_MODE.load(std::sync::atomic::Ordering::Relaxed) {
        let look = if playstation {
            PromptLook::PlayStation
        } else {
            PromptLook::Xbox
        };
        LIVE_LOOK.store(look as u8, std::sync::atomic::Ordering::Release);
    }
}

/// Returns the prompt style recorded at startup (`Some(None)` = Xbox,
/// `Some(Some(style))` = KeyCaps or PlayStation, `None` = not yet recorded).
/// When live prompt mode is active, reflects the last-used device's look.
pub fn chosen_style() -> Option<Option<Style>> {
    if live_mode_active() {
        return Some(live_look().to_style());
    }
    match CHOSEN_STYLE.load(std::sync::atomic::Ordering::Acquire) {
        1 => Some(None),
        2 => Some(Some(Style::KeyCaps)),
        3 => Some(Some(Style::PlayStation)),
        _ => None,
    }
}

/// An offset from an image's base to an 8-byte pointer.
#[derive(Debug, Clone, Copy)]
pub struct PointerOffset(pub u32);

/// An offset from an image's base to a function's first instruction.
#[derive(Debug, Clone, Copy)]
pub struct CodeOffset(pub u32);

/// Where a build keeps what the hook needs.
#[derive(Debug, Clone, Copy)]
pub struct HookOffsets {
    /// The pointer through which the UI runtime calls the function that
    /// builds a movie's address from a request.
    pub movie_address_builder: PointerOffset,
    /// The function that assigns C text to a UI runtime string.
    pub string_assign: CodeOffset,
    /// Scaleform `ApplicationDomain.getDefinition` helper detoured when
    /// `XIAOHU_LIVE_PROMPTS=1` is enabled.
    pub class_lookup: CodeOffset,
    /// Expected prologue bytes at `class_lookup`, verified before detouring.
    pub class_lookup_entry: &'static [u8],
}

/// The icon numbers and the gamepad controls each one pictures: the
/// numbers in the class names of the icon movie's sprites (Series 1.0.2.1),
/// matched to the pictures the title's own icons show.
const ICONS: &[(u32, &[PadControl])] = {
    use PadControl as C;
    const LEFT: &[PadControl] = &[
        C::LeftStickUp,
        C::LeftStickLeft,
        C::LeftStickDown,
        C::LeftStickRight,
    ];
    const RIGHT: &[PadControl] = &[
        C::RightStickUp,
        C::RightStickLeft,
        C::RightStickDown,
        C::RightStickRight,
    ];
    const PAD: &[PadControl] = &[C::Up, C::Down, C::Left, C::Right];
    &[
        (4, &[C::Up]),
        (5, &[C::Down]),
        (6, &[C::Left]),
        (7, &[C::Right]),
        (8, PAD),
        (9, PAD),
        (10, &[C::Up, C::Down]),
        (11, &[C::Left, C::Right]),
        (12, &[C::LeftStickUp]),
        (13, &[C::LeftStickDown]),
        (14, &[C::LeftStickLeft]),
        (15, &[C::LeftStickRight]),
        (16, &[C::LeftStick]),
        (17, LEFT),
        (18, &[C::LeftStickUp, C::LeftStickDown]),
        (19, &[C::LeftStickLeft, C::LeftStickRight]),
        (20, LEFT),
        (21, &[C::RightStickUp]),
        (22, &[C::RightStickDown]),
        (23, &[C::RightStickLeft]),
        (24, &[C::RightStickRight]),
        (25, &[C::RightStick]),
        (26, RIGHT),
        (27, &[C::RightStickUp, C::RightStickDown]),
        (28, &[C::RightStickLeft, C::RightStickRight]),
        (29, RIGHT),
        (30, &[C::A]),
        (31, &[C::B]),
        (32, &[C::X]),
        (33, &[C::Y]),
        (34, &[C::LeftShoulder]),
        (35, &[C::LeftTrigger]),
        (36, &[C::RightShoulder]),
        (37, &[C::RightTrigger]),
        (38, &[C::Menu]),
        (39, &[C::View]),
        (58, LEFT),
        (59, RIGHT),
    ]
};

/// A movie with fewer icons than this is not the icon movie.
const FEWEST_ICONS: usize = 20;
/// Controls whose icons the icon movie has besides.
const FACE_BUTTONS: [PadControl; 4] = [PadControl::A, PadControl::B, PadControl::X, PadControl::Y];

/// One icon cell: 64 pixels of 20 twips, the size of the title's own icon
/// pictures (Series 1.0.2.1).
const CELL_TWIPS: i32 = 1280;
/// The cap's distance from the cell's edge and its corner radius.
const CAP_MARGIN_TWIPS: i32 = 50;
const CAP_RADIUS_TWIPS: i32 = 220;
/// The label's distance from the cell's edge.
const LABEL_MARGIN_TWIPS: i32 = 250;
/// The tallest a row of a label is drawn: half the cell, so that a letter
/// and a sign of one key are drawn the same height.
const TALLEST_ROW_TWIPS: f64 = 640.0;
/// The distance between a label's two rows, in ems.
const ROW_EMS: f64 = 1.05;

const WHITE: [u8; 4] = [0xFF; 4];
const BLACK: [u8; 4] = [0, 0, 0, 0xFF];

/// A position in ems, x right; y up from the baseline in a glyph, down from
/// the first row's baseline once placed in a label.
pub(crate) type EmPoint = [f64; 2];

/// A character's outline, outer contours clockwise, and how far the pen
/// moves after it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Glyph {
    pub(crate) contours: Vec<Contour<EmPoint>>,
    pub(crate) advance_ems: f64,
}

/// What a key cap shows for a virtual key; `None` for a key without one.
/// Mouse buttons (virtual keys 1, 2, 4, 5 and 6) and the modifiers are there
/// for the mouse and keyboard bindings ([`use_bound_keys`]); the stand-in
/// pad binds none of them.
fn key_label(virtual_key: u8) -> Option<&'static str> {
    const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const DIGITS: &str = "0123456789";
    Some(match virtual_key {
        0x01 => "LMB",
        0x02 => "RMB",
        0x04 => "MMB",
        0x05 => "M4",
        0x06 => "M5",
        VK_BACK => "\u{232B}",
        VK_TAB => "Tab",
        VK_RETURN => "\u{21B5}",
        0x10 | 0xA0 | 0xA1 => "Shift",
        0x11 | 0xA2 | 0xA3 => "Ctrl",
        0x12 | 0xA4 | 0xA5 => "Alt",
        0x14 => "Caps",
        VK_ESCAPE => "Esc",
        0x20 => "Space",
        0x21 => "PgUp",
        0x22 => "PgDn",
        0x23 => "End",
        0x24 => "Home",
        VK_LEFT => "\u{2190}",
        VK_UP => "\u{2191}",
        VK_RIGHT => "\u{2192}",
        VK_DOWN => "\u{2193}",
        0x2D => "Ins",
        0x2E => "Del",
        0x70 => "F1",
        0x71 => "F2",
        0x72 => "F3",
        0x73 => "F4",
        0x74 => "F5",
        0x75 => "F6",
        0x76 => "F7",
        0x77 => "F8",
        0x78 => "F9",
        0x79 => "F10",
        0x7A => "F11",
        0x7B => "F12",
        b'0'..=b'9' => {
            let at = usize::from(virtual_key - b'0');
            DIGITS.get(at..=at)?
        }
        b'A'..=b'Z' => {
            let at = usize::from(virtual_key - b'A');
            LETTERS.get(at..=at)?
        }
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKey {
    Virtual(u8),
    WheelUp,
    WheelDown,
}

type BoundKeys = Vec<(PadControl, Vec<PromptKey>)>;
struct BindingSource {
    revision: fn() -> u64,
    keys: fn(u64) -> BoundKeys,
}
static BOUND_KEYS: OnceLock<BindingSource> = OnceLock::new();

/// Resolve the input poller's bindings when a movie needs a new set of caps.
pub fn use_bound_keys(revision: fn() -> u64, keys: fn(u64) -> BoundKeys) {
    let _ = BOUND_KEYS.set(BindingSource { revision, keys });
}

#[cfg(test)]
fn input_labels(controls: &[PadControl]) -> Option<Vec<&'static str>> {
    labels_for(None, controls)
}

#[cfg(test)]
fn control_label(
    bound: Option<&[(PadControl, Vec<u8>)]>,
    control: PadControl,
) -> Option<&'static str> {
    match bound {
        Some(bound) => bound
            .iter()
            .find(|(c, _)| *c == control)?
            .1
            .iter()
            .copied()
            .find_map(key_label),
        None => key_label(fallback_key(control)),
    }
}

#[cfg(test)]
fn labels_for(
    bound: Option<&[(PadControl, Vec<u8>)]>,
    controls: &[PadControl],
) -> Option<Vec<&'static str>> {
    controls.iter().map(|&c| control_label(bound, c)).collect()
}

/// Split layout for a multi-control prompt icon so controls render as separate
/// monochrome keycaps instead of concatenating into a single label (such as
/// `XM4` or `TAlt`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MultiLayout<'a> {
    /// Two separated keycaps side by side: left, then right.
    Horizontal2([&'a str; 2]),
    /// Two separated keycaps stacked vertically: top, then bottom.
    Vertical2([&'a str; 2]),
    /// Inverted-T 4-way cluster: `up` centred above `left`, `down`, `right`.
    FourWay {
        up: &'a str,
        left: &'a str,
        down: &'a str,
        right: &'a str,
    },
}

impl<'a> MultiLayout<'a> {
    fn slots(&self) -> Vec<(&'a str, [f64; 4])> {
        match *self {
            Self::Horizontal2([left, right]) => {
                // Spans -110..=1390 (narrower than PlayStation Touchpad's -128..=1408)
                // with a 100-twip centre gap (590..=690).
                vec![
                    (left, [-110.0, 210.0, 590.0, 1070.0]),
                    (right, [690.0, 210.0, 1390.0, 1070.0]),
                ]
            }
            Self::Vertical2([top, bottom]) => {
                // Stacked cleanly inside 20..=1260 with a 96-twip vertical gap (592..=688).
                let slot_box = |text: &str, y0: f64, y1: f64| {
                    let width = match text.chars().count() {
                        0..=1 => 640.0,
                        2 => 860.0,
                        3 => 1020.0,
                        _ => 1180.0,
                    };
                    [640.0 - width / 2.0, y0, 640.0 + width / 2.0, y1]
                };
                vec![
                    (top, slot_box(top, 20.0, 592.0)),
                    (bottom, slot_box(bottom, 688.0, 1260.0)),
                ]
            }
            Self::FourWay {
                up,
                left,
                down,
                right,
            } => {
                // Inverted-T cluster across -140..=1420 (width 1560), vertical 20..=1260.
                const LEFT_EDGE: f64 = -140.0;
                const RIGHT_EDGE: f64 = 1420.0;
                const GAP_X: f64 = 64.0;
                let weight = |text: &str| match text.chars().count() {
                    0..=1 => 1.0,
                    2 => 1.16,
                    _ => 1.30,
                };
                let (wl, wd, wr) = (weight(left), weight(down), weight(right));
                let avail = (RIGHT_EDGE - LEFT_EDGE) - 2.0 * GAP_X;
                let unit = avail / (wl + wd + wr);
                let (bw_l, bw_d, bw_r) = (wl * unit, wd * unit, wr * unit);
                let x_l0 = LEFT_EDGE;
                let x_l1 = x_l0 + bw_l;
                let x_d0 = x_l1 + GAP_X;
                let x_d1 = x_d0 + bw_d;
                let x_r0 = x_d1 + GAP_X;
                let x_r1 = x_r0 + bw_r;
                let up_cx = 0.5 * (x_d0 + x_d1);
                let bw_u = match up.chars().count() {
                    0..=1 => 500.0,
                    2 => 600.0,
                    _ => 720.0,
                };
                vec![
                    (up, [up_cx - bw_u / 2.0, 20.0, up_cx + bw_u / 2.0, 596.0]),
                    (left, [x_l0, 684.0, x_l1, 1260.0]),
                    (down, [x_d0, 684.0, x_d1, 1260.0]),
                    (right, [x_r0, 684.0, x_r1, 1260.0]),
                ]
            }
        }
    }
}

/// Resolves a multi-control prompt (`controls.len() >= 2`) into its split
/// directional layout, mapping both `PAD` (`[Up, Down, Left, Right]`) and
/// stick groups (`[Up, Left, Down, Right]`) onto physical directions.
#[cfg(test)]
fn multi_layout_for(
    bound: Option<&[(PadControl, Vec<u8>)]>,
    controls: &[PadControl],
) -> Option<MultiLayout<'static>> {
    multi_layout(controls, &|c| control_label(bound, c))
}

fn multi_layout<'a>(
    controls: &[PadControl],
    label: &impl Fn(PadControl) -> Option<&'a str>,
) -> Option<MultiLayout<'a>> {
    use PadControl as C;
    match controls {
        [a, b] => {
            let sa = label(*a)?;
            let sb = label(*b)?;
            let vertical = matches!(
                (a, b),
                (C::Up, C::Down)
                    | (C::LeftStickUp, C::LeftStickDown)
                    | (C::RightStickUp, C::RightStickDown)
            );
            Some(if vertical {
                MultiLayout::Vertical2([sa, sb])
            } else {
                MultiLayout::Horizontal2([sa, sb])
            })
        }
        [_, _, _, _] => {
            let (mut up, mut left, mut down, mut right) = (None, None, None, None);
            for &control in controls {
                let text = label(control)?;
                match control {
                    C::Up | C::LeftStickUp | C::RightStickUp => up = Some(text),
                    C::Left | C::LeftStickLeft | C::RightStickLeft => left = Some(text),
                    C::Down | C::LeftStickDown | C::RightStickDown => down = Some(text),
                    C::Right | C::LeftStickRight | C::RightStickRight => right = Some(text),
                    _ => return None,
                }
            }
            Some(MultiLayout::FourWay {
                up: up?,
                left: left?,
                down: down?,
                right: right?,
            })
        }
        _ => None,
    }
}

/// A rounded key cap filling `box_twips = [left, top, right, bottom]`, clockwise.
#[expect(
    clippy::cast_possible_truncation,
    reason = "keycap bounds stay within GFx icon coordinates"
)]
fn cap_in_box([left, top, right, bottom]: [f64; 4]) -> Contour {
    let (low_x, high_x) = (left.round() as i32, right.round() as i32);
    let (low_y, high_y) = (top.round() as i32, bottom.round() as i32);
    let radius = (((high_x - low_x).min(high_y - low_y) as f64) * 0.21)
        .round()
        .max(1.0) as i32;
    let radius = radius
        .min((high_x - low_x) / 2 - 1)
        .min((high_y - low_y) / 2 - 1);
    let point = |x, y| Point { x, y };
    let corner = |cx, cy, x, y| Edge::Curve {
        control: point(cx, cy),
        to: point(x, y),
    };
    Contour {
        start: point(low_x + radius, low_y),
        edges: vec![
            Edge::Line(point(high_x - radius, low_y)),
            corner(high_x, low_y, high_x, low_y + radius),
            Edge::Line(point(high_x, high_y - radius)),
            corner(high_x, high_y, high_x - radius, high_y),
            Edge::Line(point(low_x + radius, high_y)),
            corner(low_x, high_y, low_x, high_y - radius),
            Edge::Line(point(low_x, low_y + radius)),
            corner(low_x, low_y, low_x + radius, low_y),
        ],
    }
}

/// One key's text label fitted and centred inside `box_twips = [left, top, right, bottom]`.
fn label_in_box(
    text: &str,
    glyphs: &HashMap<char, Glyph>,
    [left, top, right, bottom]: [f64; 4],
) -> Option<Vec<Contour>> {
    let mut contours: Vec<Contour<EmPoint>> = Vec::new();
    let mut pen = 0.0;
    for character in text.chars() {
        let glyph = glyphs.get(&character)?;
        let place = |[x, y]: EmPoint| [x + pen, -y];
        contours.extend(glyph.contours.iter().map(|contour| contour.map(place)));
        pen += glyph.advance_ems;
    }
    let (min_x, max_x, min_y, max_y) = contours.iter().flat_map(Contour::points).fold(
        (f64::MAX, f64::MIN, f64::MAX, f64::MIN),
        |(lx, hx, ly, hy), [x, y]| (lx.min(x), hx.max(x), ly.min(y), hy.max(y)),
    );
    let (width, height) = (max_x - min_x, max_y - min_y);
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    let (bw, bh) = (right - left, bottom - top);
    let pad_x = (bw * 0.14).min(bh * 0.18);
    let pad_y = bh * 0.16;
    let room_w = (bw - 2.0 * pad_x).max(1.0);
    let room_h = (bh - 2.0 * pad_y).max(1.0);
    let scale = (room_w / width).min(room_h / height);
    let (cx, cy) = (0.5 * (left + right), 0.5 * (top + bottom));
    let (mx, my) = (0.5 * (min_x + max_x), 0.5 * (min_y + max_y));
    #[expect(
        clippy::cast_possible_truncation,
        reason = "label coordinates stay within GFx icon coordinates"
    )]
    let twips = |[x, y]: EmPoint| Point {
        x: (cx + (x - mx) * scale).round() as i32,
        y: (cy + (y - my) * scale).round() as i32,
    };
    Some(
        contours
            .iter()
            .map(|contour| {
                let mut mapped = contour.map(twips);
                if let Some(last) = mapped.edges.last_mut() {
                    match last {
                        Edge::Line(to) => *to = mapped.start,
                        Edge::Curve { to, .. } => *to = mapped.start,
                    }
                }
                mapped
            })
            .collect(),
    )
}

/// Renders a split multi-control prompt (`Horizontal2`, `Vertical2`, or `FourWay`)
/// into `shapes` (back to front) as monochrome `WHITE` keycaps and `BLACK` glyphs.
/// Returns `None` if fewer than 2 shapes are available or any glyph is missing.
fn render_multi_icon(
    layout: MultiLayout<'_>,
    shapes: &[u16],
    glyphs: &HashMap<char, Glyph>,
) -> Option<Vec<ShapeBody>> {
    let [back, front, ref rest @ ..] = *shapes else {
        return None;
    };
    let slots = layout.slots();
    // Resolve every label up front so a missing glyph leaves the icon untouched.
    let mut caps = Vec::with_capacity(slots.len());
    let mut labels = Vec::new();
    for &(text, rect) in &slots {
        labels.extend(label_in_box(text, glyphs, rect)?);
        caps.push(cap_in_box(rect));
    }
    let mut bodies = Vec::with_capacity(shapes.len());
    bodies.push(gfx::shape(back, WHITE, &caps)?);
    bodies.push(gfx::shape(front, BLACK, &labels)?);
    for &extra in rest {
        bodies.push(gfx::shape(extra, BLACK, &[])?);
    }
    Some(bodies)
}

/// The key cap: a rounded square, clockwise.
fn cap() -> Contour {
    let (low, high) = (CAP_MARGIN_TWIPS, CELL_TWIPS - CAP_MARGIN_TWIPS);
    let (near, far) = (low + CAP_RADIUS_TWIPS, high - CAP_RADIUS_TWIPS);
    let point = |x, y| Point { x, y };
    let corner = |cx, cy, x, y| Edge::Curve {
        control: point(cx, cy),
        to: point(x, y),
    };
    Contour {
        start: point(near, low),
        edges: vec![
            Edge::Line(point(far, low)),
            corner(high, low, high, near),
            Edge::Line(point(high, far)),
            corner(high, high, far, high),
            Edge::Line(point(near, high)),
            corner(low, high, low, far),
            Edge::Line(point(low, near)),
            corner(low, low, near, low),
        ],
    }
}

/// The labels of `keys` placed in the cell, from `glyphs`: in one row, or
/// in two rows of two keys for four. `None` when a character has no glyph.
fn label(keys: &[&str], glyphs: &HashMap<char, Glyph>) -> Option<Vec<Contour>> {
    let rows: Vec<String> = if keys.len() == 4 {
        keys.chunks(2).map(<[&str]>::concat).collect()
    } else {
        vec![keys.concat()]
    };
    // Each row's contours, x from the row's start, y down from the first
    // row's baseline.
    let mut placed: Vec<Vec<Contour<EmPoint>>> = Vec::new();
    let mut down = 0.0;
    for row in rows {
        let mut contours = Vec::new();
        let mut pen = 0.0;
        for character in row.chars() {
            let glyph = glyphs.get(&character)?;
            let place = |[x, y]: EmPoint| [x + pen, down - y];
            contours.extend(glyph.contours.iter().map(|contour| contour.map(place)));
            pen += glyph.advance_ems;
        }
        placed.push(contours);
        down += ROW_EMS;
    }
    let extent = |contours: &[Contour<EmPoint>], axis: usize| {
        contours
            .iter()
            .flat_map(Contour::points)
            .fold((f64::MAX, f64::MIN), |(low, high), point| {
                (low.min(point[axis]), high.max(point[axis]))
            })
    };
    let widths: Vec<(f64, f64)> = placed.iter().map(|row| extent(row, 0)).collect();
    let heights: Vec<(f64, f64)> = placed.iter().map(|row| extent(row, 1)).collect();
    let widest = widths
        .iter()
        .map(|(low, high)| high - low)
        .fold(0.0, f64::max);
    let tallest_row = heights
        .iter()
        .map(|(low, high)| high - low)
        .fold(0.0, f64::max);
    let (top, bottom) = heights
        .iter()
        .fold((f64::MAX, f64::MIN), |(low, high), &(a, b)| {
            (low.min(a), high.max(b))
        });
    if !(widest > 0.0 && tallest_row > 0.0) {
        return None;
    }
    let room = f64::from(CELL_TWIPS - 2 * LABEL_MARGIN_TWIPS);
    let scale = (room / widest)
        .min(room / (bottom - top))
        .min(TALLEST_ROW_TWIPS / tallest_row);
    let middle = f64::from(CELL_TWIPS) / 2.0;
    let mut contours = Vec::new();
    for (row, (low, high)) in placed.iter().zip(&widths) {
        // Inside the cell by construction, so the conversion keeps the value.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a position inside one icon cell"
        )]
        let twips = |[x, y]: EmPoint| Point {
            x: (middle + (x - (low + high) / 2.0) * scale).round() as i32,
            y: (middle + (y - (top + bottom) / 2.0) * scale).round() as i32,
        };
        contours.extend(row.iter().map(|contour| contour.map(twips)));
    }
    Some(contours)
}

/// The icon number a class name ends in, after its last `_`.
fn icon_number(name: &[u8]) -> Option<u32> {
    let digits = name.get(name.iter().rposition(|&byte| byte == b'_')? + 1..)?;
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// The shapes a sprite places, back to front, when it is one still frame of
/// placements; `None` when it changes over time or masks.
fn still_shapes(sprite: &Sprite) -> Option<Vec<u16>> {
    let mut placed: Vec<(Depth, u16)> = sprite
        .placements
        .iter()
        .map(|placement| match placement.change {
            Change::Place(character) if placement.frame == 0 => Some((placement.depth, character)),
            Change::Place(_)
            | Change::Mask(_)
            | Change::Replace(_)
            | Change::Modify
            | Change::Remove
            | Change::Unread => None,
        })
        .collect::<Option<_>>()?;
    placed.sort_unstable();
    if placed.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    Some(placed.into_iter().map(|(_, shape)| shape).collect())
}

/// The controls an icon number pictures.
fn controls(number: u32) -> Option<&'static [PadControl]> {
    ICONS
        .iter()
        .find(|(known, _)| *known == number)
        .map(|(_, controls)| *controls)
}

/// How many times each character is placed, anywhere in a movie. `None`
/// when a placement does not say what it places.
fn uses(sprites: &[Sprite], timeline: &[Placement]) -> Option<HashMap<u16, u32>> {
    let mut uses = HashMap::new();
    let placements = sprites
        .iter()
        .flat_map(|sprite| &sprite.placements)
        .chain(timeline);
    for placement in placements {
        match placement.change {
            Change::Place(character) | Change::Mask(character) | Change::Replace(character) => {
                *uses.entry(character).or_insert(0) += 1;
            }
            Change::Modify | Change::Remove => {}
            Change::Unread => return None,
        }
    }
    Some(uses)
}

/// Why a movie was not redrawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// It is not the icon movie.
    NotIconMovie,
    /// It is the icon movie, but it places something this module cannot read.
    Unreadable,
    /// It is the icon movie, but no icon of it could be drawn: a glyph is
    /// missing, or a shape is drawn elsewhere too.
    NothingDrawn,
}

/// One recognised icon sprite in the icon movie.
pub(crate) struct IconInfo {
    pub(crate) number: u32,
    pub(crate) sprite_id: u16,
    pub(crate) class_name: String,
    pub(crate) shapes: Vec<u16>,
}

/// The icon movie, read: the movie, and each icon that may be drawn anew,
/// with its sprite id, exported class name, and shapes back to front. An icon
/// is left out when a shape of it is drawn elsewhere too, or is not one shape
/// this module writes.
pub(crate) struct Icons<'a> {
    pub(crate) movie: Movie<'a>,
    pub(crate) icons: Vec<IconInfo>,
}

/// Reads `movie` as the icon movie.
pub(crate) fn read_icons(movie: &[u8]) -> Result<Icons<'_>, Refusal> {
    let movie = Movie::parse(movie).ok_or(Refusal::NotIconMovie)?;
    // The class table first: it alone tells most movies apart. The first
    // class of each known number names that icon's sprite.
    let mut numbers = HashSet::new();
    let mut wanted: HashMap<u16, (u32, String)> = HashMap::new();
    for (sprite, name) in movie.classes().ok_or(Refusal::NotIconMovie)? {
        let Some(number) = icon_number(name).filter(|&n| controls(n).is_some()) else {
            continue;
        };
        let Ok(class_name) = std::str::from_utf8(name) else {
            continue;
        };
        if numbers.insert(number) {
            wanted
                .entry(sprite)
                .or_insert_with(|| (number, class_name.to_owned()));
        }
    }
    let has_icon = |button: PadControl| {
        ICONS
            .iter()
            .any(|&(number, controls)| controls == [button] && numbers.contains(&number))
    };
    if numbers.len() < FEWEST_ICONS || !FACE_BUTTONS.into_iter().all(has_icon) {
        return Err(Refusal::NotIconMovie);
    }
    if movie.defines_buttons() {
        return Err(Refusal::Unreadable);
    }
    let sprites = movie.sprites().ok_or(Refusal::Unreadable)?;
    let timeline = movie.timeline().ok_or(Refusal::Unreadable)?;
    let uses = uses(&sprites, &timeline).ok_or(Refusal::Unreadable)?;
    let mut icons: Vec<IconInfo> = sprites
        .iter()
        .filter_map(|sprite| {
            let (number, class_name) = wanted.remove(&sprite.id)?;
            Some(IconInfo {
                number,
                sprite_id: sprite.id,
                class_name,
                shapes: still_shapes(sprite)?,
            })
        })
        .collect();
    if icons.iter().filter(|info| info.shapes.len() >= 2).count() < FEWEST_ICONS {
        return Err(Refusal::NotIconMovie);
    }
    let definitions = movie.shape_counts();
    icons.retain(|info| {
        info.shapes
            .iter()
            .all(|shape| uses.get(shape) == Some(&1) && definitions.get(shape) == Some(&1))
    });
    Ok(Icons { movie, icons })
}

/// `movie` with each known icon drawn as a key cap, labelled with `glyph`'s
/// outlines.
#[cfg_attr(
    not(any(windows, test)),
    expect(dead_code, reason = "only the Windows hook draws key caps")
)]
#[cfg(test)]
pub(crate) fn key_caps(
    movie: &[u8],
    glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Result<Vec<u8>, Refusal> {
    key_caps_with_bound(movie, None, glyph)
}

#[cfg(test)]
fn key_caps_with_bound(
    movie: &[u8],
    bound: Option<&[(PadControl, Vec<u8>)]>,
    glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Result<Vec<u8>, Refusal> {
    draw_caps(movie, &|c| control_label(bound, c), glyph)
}

fn keycap_bodies<'a>(
    parsed: &Icons<'_>,
    label_for: &impl Fn(PadControl) -> Option<&'a str>,
    glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Result<Vec<ShapeBody>, Refusal> {
    let labels = |controls: &[PadControl]| {
        controls
            .iter()
            .copied()
            .map(label_for)
            .collect::<Option<Vec<_>>>()
    };
    let Icons { icons, .. } = parsed;
    // The font is asked for each character once.
    let mut asked = HashSet::new();
    let mut glyphs: HashMap<char, Glyph> = HashMap::new();
    for character in icons
        .iter()
        .filter_map(|info| labels(controls(info.number)?))
        .flatten()
        .flat_map(str::chars)
    {
        if asked.insert(character)
            && let Some(found) = glyph(character)
        {
            glyphs.insert(character, found);
        }
    }
    let mut bodies: Vec<ShapeBody> = Vec::new();
    for info in icons {
        let Some(icon_controls) = controls(info.number) else {
            continue;
        };
        if icon_controls.len() >= 2 {
            if let Some(layout) = multi_layout(icon_controls, label_for)
                && let Some(multi_bodies) = render_multi_icon(layout, &info.shapes, &glyphs)
            {
                bodies.extend(multi_bodies);
            }
            continue;
        }
        // The back shape becomes the cap, the next one the label, and any
        // further ones nothing.
        let [back, front, rest @ ..] = info.shapes.as_slice() else {
            continue;
        };
        let Some(keys) = labels(icon_controls) else {
            continue;
        };
        let Some(label) = label(&keys, &glyphs).and_then(|label| gfx::shape(*front, BLACK, &label))
        else {
            continue;
        };
        // Fill style 0, as the title's own shapes have it: with the cap's
        // colour as style 1, the first screen stayed black in one run.
        bodies.push(gfx::shape(*back, WHITE, &[cap()]).ok_or(Refusal::Unreadable)?);
        bodies.push(label);
        for &shape in rest {
            bodies.push(gfx::shape(shape, BLACK, &[]).ok_or(Refusal::Unreadable)?);
        }
    }
    if bodies.is_empty() {
        return Err(Refusal::NothingDrawn);
    }
    Ok(bodies)
}

fn draw_caps<'a>(
    movie: &[u8],
    label_for: &impl Fn(PadControl) -> Option<&'a str>,
    glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Result<Vec<u8>, Refusal> {
    let parsed = read_icons(movie)?;
    let bodies = keycap_bodies(&parsed, label_for, glyph)?;
    parsed.movie.replace_shapes(&bodies).ok_or(Refusal::Unreadable)
}

/// Output of [`build_live_movie`]: an augmented icon movie holding Xbox
/// originals alongside PlayStation and key-cap alternates plus live AS3
/// wrappers, and the `(original_class, live_wrapper_class)` map for the
/// `getDefinition` hook.
#[cfg_attr(
    not(any(windows, test)),
    expect(dead_code, reason = "only the Windows hook serves live movies")
)]
pub(crate) struct LiveMovie {
    pub(crate) bytes: Vec<u8>,
    pub(crate) redirects: Vec<(String, String)>,
}

/// Allocates fresh SWF character ids that collide with none of `used`.
struct IdPool {
    used: HashSet<u16>,
    next: u16,
}

impl IdPool {
    fn new(used: HashSet<u16>) -> Self {
        let start = used.iter().copied().max().unwrap_or(0).saturating_add(1);
        Self { used, next: start }
    }

    fn alloc(&mut self) -> Option<u16> {
        // Try upward from `next`, wrapping around 1..=65534 if the original movie
        // had high sprite ids (e.g. test fixtures start at 60_000).
        for _ in 0..u16::MAX {
            let candidate = self.next;
            self.next = if self.next >= u16::MAX - 1 {
                1
            } else {
                self.next + 1
            };
            if candidate != 0 && self.used.insert(candidate) {
                return Some(candidate);
            }
        }
        None
    }
}

struct LiveWrapperSpec {
    original_class: String,
    ps_class: Option<String>,
    kb_class: Option<String>,
    live_class: String,
}

/// Builds the ABC bytecode defining the three look marker classes, alternate
/// sprite asset classes, the `XhLiveIcon` base switcher, and one thin subclass
/// per icon.
fn build_live_abc(
    sprite_classes: &[String],
    wrappers: &[LiveWrapperSpec],
) -> Option<Vec<u8>> {
    let mut abc = AbcBuilder::new();

    // 1. Marker classes (extend Object): returned by the getDefinition probe.
    let obj_anc = abc.ancestry(OBJECT_ANCESTRY);
    let obj_super = *obj_anc.last()?;
    let mut marker_qnames = [0u32; 3];
    for (idx, &name) in LOOK_MARKERS.iter().enumerate() {
        let qn = abc.qname("", name);
        marker_qnames[idx] = qn;
        let cinit = abc.add_empty_cinit(1);
        let iinit = abc.add_empty_iinit(1);
        abc.add_class(ClassSpec {
            name: qn,
            super_name: obj_super,
            ancestry: obj_anc.clone(),
            iinit,
            cinit,
            slots: Vec::new(),
            methods: Vec::new(),
        });
    }

    // 2. Alternate sprite asset classes (extend flash.display.Sprite).
    let spr_anc = abc.ancestry(SPRITE_ANCESTRY);
    let spr_super = *spr_anc.last()?;
    let spr_len = u32::try_from(spr_anc.len()).ok()?;
    for class_name in sprite_classes {
        let qn = abc.qname_dotted(class_name);
        let cinit = abc.add_empty_cinit(spr_len);
        let iinit = abc.add_empty_iinit(spr_len);
        abc.add_class(ClassSpec {
            name: qn,
            super_name: spr_super,
            ancestry: spr_anc.clone(),
            iinit,
            cinit,
            slots: Vec::new(),
            methods: Vec::new(),
        });
    }

    // 3. Base `XhLiveIcon extends flash.display.Sprite`.
    let base_name = abc.qname("", "XhLiveIcon");
    let s_cls0 = abc.qname("", "cls0");
    let s_cls1 = abc.qname("", "cls1");
    let s_cls2 = abc.qname("", "cls2");
    let s_c0 = abc.qname("", "c0");
    let s_c1 = abc.qname("", "c1");
    let s_c2 = abc.qname("", "c2");
    let s_active = abc.qname("", "active");
    let s_shown = abc.qname("", "shown");

    let m_sync_name = abc.qname("", "sync");
    let m_added_name = abc.qname("", "onAdded");
    let m_removed_name = abc.qname("", "onRemoved");

    let app_domain = abc.qname("flash.system", "ApplicationDomain");
    let current_domain = abc.qname("", "currentDomain");
    let get_definition = abc.qname("", "getDefinition");
    let add_child = abc.qname("", "addChild");
    let remove_child = abc.qname("", "removeChild");
    let add_listener = abc.qname("", "addEventListener");
    let remove_listener = abc.qname("", "removeEventListener");

    let str_probe = abc.string(LOOK_PROBE);
    let str_added = abc.string("addedToStage");
    let str_removed = abc.string("removedFromStage");
    let str_enter = abc.string("enterFrame");

    // `sync(e)`: probe active look via getDefinition, lazily instantiate child,
    // swap via removeChild/addChild so bounds always match the visible look.
    let sync_method = {
        let mut c = Code::new();
        let check_keys = c.label();
        let check_same = c.label();
        let do_switch = c.label();
        let try_keys = c.label();
        let have_c1 = c.label();
        let have_c2 = c.label();
        let use_xbox = c.label();
        let have_c0 = c.label();
        let apply_target = c.label();
        let replace_child = c.label();
        let do_add = c.label();

        c.getlocal(0).pushscope();
        c.getlex(app_domain)
            .getproperty(current_domain)
            .pushstring(str_probe)
            .callproperty(get_definition, 1)
            .setlocal(2);

        c.pushbyte(0).setlocal(3);

        c.getlocal(2).getlex(marker_qnames[1]).ifstrictne(check_keys);
        c.pushbyte(1).setlocal(3).jump(check_same);

        c.bind(check_keys);
        c.getlocal(2).getlex(marker_qnames[2]).ifstrictne(check_same);
        c.pushbyte(2).setlocal(3);

        c.bind(check_same);
        c.getlocal(3)
            .getlocal(0)
            .getproperty(s_shown)
            .ifstrictne(do_switch);
        c.returnvoid();

        c.bind(do_switch);
        c.getlocal(0).getlocal(3).setproperty(s_shown);

        // PlayStation (1)
        c.getlocal(3).pushbyte(1).ifstrictne(try_keys);
        c.getlocal(0).getproperty(s_cls1).pushnull().ifeq(use_xbox);
        c.getlocal(0).getproperty(s_c1).pushnull().ifne(have_c1);
        c.getlocal(0)
            .getlocal(0)
            .getproperty(s_cls1)
            .construct(0)
            .setproperty(s_c1);
        c.bind(have_c1);
        c.getlocal(0).getproperty(s_c1).setlocal(4).jump(apply_target);

        // KeyCaps (2)
        c.bind(try_keys);
        c.getlocal(3).pushbyte(2).ifstrictne(use_xbox);
        c.getlocal(0).getproperty(s_cls2).pushnull().ifeq(use_xbox);
        c.getlocal(0).getproperty(s_c2).pushnull().ifne(have_c2);
        c.getlocal(0)
            .getlocal(0)
            .getproperty(s_cls2)
            .construct(0)
            .setproperty(s_c2);
        c.bind(have_c2);
        c.getlocal(0).getproperty(s_c2).setlocal(4).jump(apply_target);

        // Xbox (0) or fallback
        c.bind(use_xbox);
        c.getlocal(0).getproperty(s_c0).pushnull().ifne(have_c0);
        c.getlocal(0)
            .getlocal(0)
            .getproperty(s_cls0)
            .construct(0)
            .setproperty(s_c0);
        c.bind(have_c0);
        c.getlocal(0).getproperty(s_c0).setlocal(4);

        c.bind(apply_target);
        c.getlocal(4)
            .getlocal(0)
            .getproperty(s_active)
            .ifstrictne(replace_child);
        c.returnvoid();

        c.bind(replace_child);
        c.getlocal(0).getproperty(s_active).pushnull().ifeq(do_add);
        c.getlocal(0)
            .getlocal(0)
            .getproperty(s_active)
            .callpropvoid(remove_child, 1);

        c.bind(do_add);
        c.getlocal(0).getlocal(4).setproperty(s_active);
        c.getlocal(0).getlocal(4).callpropvoid(add_child, 1);
        c.returnvoid();

        abc.add_method(MethodSpec {
            param_count: 1,
            max_stack: 4,
            local_count: 5,
            init_scope_depth: spr_len + 3,
            max_scope_depth: spr_len + 4,
            code: c.finish()?,
        })
    };

    // `onAdded(e)`: sync immediately and subscribe to enterFrame while on stage.
    let added_method = {
        let mut c = Code::new();
        c.getlocal(0).pushscope();
        c.getlocal(0).pushnull().callpropvoid(m_sync_name, 1);
        c.getlocal(0)
            .pushstring(str_enter)
            .getlocal(0)
            .getproperty(m_sync_name)
            .callpropvoid(add_listener, 2);
        c.returnvoid();
        abc.add_method(MethodSpec {
            param_count: 1,
            max_stack: 4,
            local_count: 2,
            init_scope_depth: spr_len + 3,
            max_scope_depth: spr_len + 4,
            code: c.finish()?,
        })
    };

    // `onRemoved(e)`: unsubscribe from enterFrame so off-stage icons cost nothing.
    let removed_method = {
        let mut c = Code::new();
        c.getlocal(0).pushscope();
        c.getlocal(0)
            .pushstring(str_enter)
            .getlocal(0)
            .getproperty(m_sync_name)
            .callpropvoid(remove_listener, 2);
        c.returnvoid();
        abc.add_method(MethodSpec {
            param_count: 1,
            max_stack: 4,
            local_count: 2,
            init_scope_depth: spr_len + 3,
            max_scope_depth: spr_len + 4,
            code: c.finish()?,
        })
    };

    // `XhLiveIcon(cls0, cls1, cls2)`
    let base_iinit = {
        let mut c = Code::new();
        c.getlocal(0).pushscope();
        c.getlocal(0).constructsuper(0);
        c.getlocal(0).getlocal(1).setproperty(s_cls0);
        c.getlocal(0).getlocal(2).setproperty(s_cls1);
        c.getlocal(0).getlocal(3).setproperty(s_cls2);
        c.getlocal(0).pushnull().setproperty(s_c0);
        c.getlocal(0).pushnull().setproperty(s_c1);
        c.getlocal(0).pushnull().setproperty(s_c2);
        c.getlocal(0).pushnull().setproperty(s_active);
        c.getlocal(0).pushbyte(-1).setproperty(s_shown);
        c.getlocal(0).pushnull().callpropvoid(m_sync_name, 1);
        c.getlocal(0)
            .pushstring(str_added)
            .getlocal(0)
            .getproperty(m_added_name)
            .callpropvoid(add_listener, 2);
        c.getlocal(0)
            .pushstring(str_removed)
            .getlocal(0)
            .getproperty(m_removed_name)
            .callpropvoid(add_listener, 2);
        c.returnvoid();
        abc.add_method(MethodSpec {
            param_count: 3,
            max_stack: 4,
            local_count: 4,
            init_scope_depth: spr_len + 3,
            max_scope_depth: spr_len + 4,
            code: c.finish()?,
        })
    };
    let base_cinit = abc.add_empty_cinit(spr_len);
    abc.add_class(ClassSpec {
        name: base_name,
        super_name: spr_super,
        ancestry: spr_anc.clone(),
        iinit: base_iinit,
        cinit: base_cinit,
        slots: vec![s_cls0, s_cls1, s_cls2, s_c0, s_c1, s_c2, s_active, s_shown],
        methods: vec![
            (m_sync_name, sync_method),
            (m_added_name, added_method),
            (m_removed_name, removed_method),
        ],
    });

    // 4. Per-icon live wrapper subclasses extending `XhLiveIcon`.
    let mut wrap_anc = spr_anc;
    wrap_anc.push(base_name);
    let wrap_len = u32::try_from(wrap_anc.len()).ok()?;
    for w in wrappers {
        let cls_name = abc.qname("", &w.live_class);
        let orig_qn = abc.qname_dotted(&w.original_class);
        let ps_qn = w.ps_class.as_deref().map(|s| abc.qname_dotted(s));
        let kb_qn = w.kb_class.as_deref().map(|s| abc.qname_dotted(s));

        let mut c = Code::new();
        c.getlocal(0).pushscope();
        c.getlocal(0).getlex(orig_qn);
        match ps_qn {
            Some(qn) => {
                c.getlex(qn);
            }
            None => {
                c.pushnull();
            }
        }
        match kb_qn {
            Some(qn) => {
                c.getlex(qn);
            }
            None => {
                c.pushnull();
            }
        }
        c.constructsuper(3).returnvoid();

        let iinit = abc.add_method(MethodSpec {
            param_count: 0,
            max_stack: 4,
            local_count: 1,
            init_scope_depth: wrap_len + 3,
            max_scope_depth: wrap_len + 4,
            code: c.finish()?,
        });
        let cinit = abc.add_empty_cinit(wrap_len);
        abc.add_class(ClassSpec {
            name: cls_name,
            super_name: base_name,
            ancestry: wrap_anc.clone(),
            iinit,
            cinit,
            slots: Vec::new(),
            methods: Vec::new(),
        });
    }

    abc.emit()
}

/// Builds a combined live icon movie that keeps the original Xbox sprites
/// intact, appends cloned PlayStation and KeyCaps sprites + shapes, and injects
/// an AS3 `DoABC` switcher so icons already on stage follow the last-used
/// input device immediately.
#[cfg_attr(
    not(any(windows, test)),
    expect(dead_code, reason = "only the Windows hook builds live icon movies")
)]
pub(crate) fn build_live_movie<'a>(
    movie: &[u8],
    label_for: &impl Fn(PadControl) -> Option<&'a str>,
    glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Result<LiveMovie, Refusal> {
    let parsed = read_icons(movie)?;
    let ps_map: HashMap<u16, ShapeBody> = match playstation::playstation_bodies(&parsed, glyph) {
        Ok(bodies) => bodies.into_iter().map(|b| (b.id(), b)).collect(),
        Err(Refusal::NothingDrawn) => HashMap::new(),
        Err(other) => return Err(other),
    };
    let kb_map: HashMap<u16, ShapeBody> = match keycap_bodies(&parsed, label_for, glyph) {
        Ok(bodies) => bodies.into_iter().map(|b| (b.id(), b)).collect(),
        Err(Refusal::NothingDrawn) => HashMap::new(),
        Err(other) => return Err(other),
    };
    if ps_map.is_empty() && kb_map.is_empty() {
        return Err(Refusal::NothingDrawn);
    }

    let mut ids = IdPool::new(parsed.movie.used_character_ids());
    let mut new_shapes: Vec<ShapeBody> = Vec::new();
    let mut new_sprites: Vec<Vec<u8>> = Vec::new();
    let mut new_symbol_classes: Vec<(u16, String)> = Vec::new();
    let mut sprite_asset_classes: Vec<String> = Vec::new();
    let mut wrappers: Vec<LiveWrapperSpec> = Vec::new();
    let mut redirects: Vec<(String, String)> = Vec::new();

    for info in &parsed.icons {
        let mut clone_variant = |prefix: &str,
                                 map: &HashMap<u16, ShapeBody>|
         -> Result<Option<String>, Refusal> {
            if !info.shapes.iter().any(|s| map.contains_key(s)) {
                return Ok(None);
            }
            let mut remap = HashMap::new();
            for &old_shape in &info.shapes {
                if let Some(body) = map.get(&old_shape) {
                    let new_shape_id = ids.alloc().ok_or(Refusal::Unreadable)?;
                    new_shapes.push(body.with_id(new_shape_id));
                    remap.insert(old_shape, new_shape_id);
                }
            }
            let new_sprite_id = ids.alloc().ok_or(Refusal::Unreadable)?;
            let cloned = parsed
                .movie
                .clone_sprite(info.sprite_id, new_sprite_id, &remap)
                .ok_or(Refusal::Unreadable)?;
            let class_name = format!("{prefix}_{}", info.number);
            new_sprites.push(cloned);
            new_symbol_classes.push((new_sprite_id, class_name.clone()));
            sprite_asset_classes.push(class_name.clone());
            Ok(Some(class_name))
        };

        let ps_class = clone_variant("xh_ps", &ps_map)?;
        let kb_class = clone_variant("xh_kb", &kb_map)?;
        if ps_class.is_none() && kb_class.is_none() {
            continue;
        }
        let live_class = format!("xh_live_{}", info.number);
        redirects.push((info.class_name.clone(), live_class.clone()));
        wrappers.push(LiveWrapperSpec {
            original_class: info.class_name.clone(),
            ps_class,
            kb_class,
            live_class,
        });
    }

    if wrappers.is_empty() {
        return Err(Refusal::NothingDrawn);
    }

    let abc_bytes =
        build_live_abc(&sprite_asset_classes, &wrappers).ok_or(Refusal::Unreadable)?;
    let bytes = parsed
        .movie
        .append_live_assets(
            &new_shapes,
            &new_sprites,
            &new_symbol_classes,
            Some(("xiaohu/live_prompts", &abc_bytes)),
        )
        .ok_or(Refusal::Unreadable)?;

    Ok(LiveMovie { bytes, redirects })
}

/// Hand-built movies for the tests of this module and of [`hook`].
#[cfg(test)]
pub(crate) mod fixtures {
    use super::ICONS;

    pub(crate) const END: u16 = 0;
    pub(crate) const SHOW_FRAME: u16 = 1;
    pub(crate) const PLACE_OBJECT_2: u16 = 26;
    pub(crate) const DEFINE_SHAPE_3: u16 = 32;
    pub(crate) const DEFINE_SPRITE: u16 = 39;
    pub(crate) const PLACE_OBJECT_3: u16 = 70;
    pub(crate) const SYMBOL_CLASS: u16 = 76;

    /// The first sprite id the fixtures give.
    pub(crate) const FIRST_SPRITE: u16 = 60_000;

    pub(crate) fn tag(code: u16, body: &[u8]) -> Vec<u8> {
        let mut bytes = ((code << 6) | 0x3F).to_le_bytes().to_vec();
        bytes.extend(u32::try_from(body.len()).unwrap().to_le_bytes());
        bytes.extend(body);
        bytes
    }

    /// A placement of `shape` at `depth`, with a matrix.
    pub(crate) fn place(depth: u16, shape: u16) -> Vec<u8> {
        let mut body = vec![0b110];
        body.extend(depth.to_le_bytes());
        body.extend(shape.to_le_bytes());
        tag(PLACE_OBJECT_2, &body)
    }

    /// A placement of `shape` at `depth` as a mask over deeper ones.
    pub(crate) fn mask(depth: u16, shape: u16) -> Vec<u8> {
        let mut body = vec![0x46];
        body.extend(depth.to_le_bytes());
        body.extend(shape.to_le_bytes());
        tag(PLACE_OBJECT_2, &body)
    }

    /// The body a hand-built movie gives the shape `id`.
    pub(crate) fn picture(id: u16) -> Vec<u8> {
        [id.to_le_bytes(), [0xAB, 0xCD]].concat()
    }

    /// A movie of `shapes`, then sprites of their own tags, then a class
    /// table naming characters.
    pub(crate) fn movie(
        shapes: &[u16],
        sprites: &[(u16, Vec<Vec<u8>>)],
        classes: &[(u16, String)],
    ) -> Vec<u8> {
        let mut bytes = b"GFX\x0b\0\0\0\0\0\0\x1e\x01\0".to_vec();
        for &shape in shapes {
            bytes.extend(tag(DEFINE_SHAPE_3, &picture(shape)));
        }
        for (id, own) in sprites {
            let mut body = [id.to_le_bytes(), [0, 0]].concat();
            body.extend(own.concat());
            body.extend(tag(END, &[]));
            bytes.extend(tag(DEFINE_SPRITE, &body));
        }
        let mut table = u16::try_from(classes.len()).unwrap().to_le_bytes().to_vec();
        for (id, name) in classes {
            table.extend(id.to_le_bytes());
            table.extend(name.bytes());
            table.push(0);
        }
        bytes.extend(tag(SYMBOL_CLASS, &table));
        bytes.extend(tag(END, &[]));
        let len = u32::try_from(bytes.len()).unwrap().to_le_bytes();
        bytes[4..8].copy_from_slice(&len);
        bytes
    }

    /// Every known icon with three shapes of its own, placed back to
    /// front: 100 times its number, and the two after it.
    pub(crate) fn known_icons() -> Vec<(u32, Vec<u16>)> {
        ICONS
            .iter()
            .map(|&(number, _)| {
                let first = 100 * u16::try_from(number).unwrap();
                (number, vec![first, first + 1, first + 2])
            })
            .collect()
    }

    /// The parts of a movie, for a test to change before it is built.
    pub(crate) struct Parts {
        pub(crate) shapes: Vec<u16>,
        pub(crate) sprites: Vec<(u16, Vec<Vec<u8>>)>,
        pub(crate) classes: Vec<(u16, String)>,
    }

    impl Parts {
        pub(crate) fn movie(&self) -> Vec<u8> {
            movie(&self.shapes, &self.sprites, &self.classes)
        }
    }

    /// The parts of a movie of `icons`, each a sprite placing its shapes at
    /// depths 1, 2 and so on, with a class named for its number.
    pub(crate) fn parts(icons: &[(u32, Vec<u16>)]) -> Parts {
        let mut shapes: Vec<u16> = icons
            .iter()
            .flat_map(|(_, shapes)| shapes.clone())
            .collect();
        shapes.sort_unstable();
        shapes.dedup();
        let sprite = |index: usize| FIRST_SPRITE + u16::try_from(index).unwrap();
        let sprites = icons
            .iter()
            .enumerate()
            .map(|(index, (_, shapes))| {
                let placed = (1..).zip(shapes).map(|(depth, &shape)| place(depth, shape));
                (sprite(index), placed.collect())
            })
            .collect();
        let classes = icons
            .iter()
            .enumerate()
            .map(|(index, (number, _))| (sprite(index), format!("icon_{number}")))
            .collect();
        Parts {
            shapes,
            sprites,
            classes,
        }
    }

    pub(crate) fn icon_movie(icons: &[(u32, Vec<u16>)]) -> Vec<u8> {
        parts(icons).movie()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use xiaohu_core::pad::{PadControl, VK_BACK, VK_RETURN, fallback_key};
    use xiaohu_formats::gfx::{Contour, Edge, Point};

    use super::fixtures::{
        DEFINE_SHAPE_3, PLACE_OBJECT_3, SHOW_FRAME, icon_movie, known_icons, mask, parts, picture,
        place, tag,
    };
    use super::{
        Glyph, ICONS, Refusal, controls, icon_number, input_labels, key_caps, key_label, label,
    };

    #[test]
    fn look_prompts_match_the_stock_controls() {
        use PadControl as C;
        let move_right_stick = [C::RightStickUp, C::RightStickLeft];
        assert_eq!(input_labels(&move_right_stick), Some(vec!["I", "J"]));
        assert_eq!(input_labels(&[C::RightStick]), Some(vec!["H"]));
    }

    /// A square half an em wide on the baseline, clockwise with y up.
    fn square(_: char) -> Option<Glyph> {
        Some(Glyph {
            contours: vec![Contour {
                start: [0.0, 0.0],
                edges: [[0.0, 0.5], [0.5, 0.5], [0.5, 0.0], [0.0, 0.0]]
                    .map(Edge::Line)
                    .to_vec(),
            }],
            advance_ems: 0.6,
        })
    }

    /// A square glyph for each character of `text`.
    fn squares(text: &str) -> HashMap<char, Glyph> {
        text.chars()
            .filter_map(|character| Some((character, square(character)?)))
            .collect()
    }

    /// `movie` with `tag` as its first tag, after its 13-byte header.
    fn with_first_tag(movie: &[u8], tag: &[u8]) -> Vec<u8> {
        let mut bytes = [&movie[..13], tag, &movie[13..]].concat();
        let len = u32::try_from(bytes.len()).unwrap().to_le_bytes();
        bytes[4..8].copy_from_slice(&len);
        bytes
    }

    /// The tags of a fixture movie (all with long headers) after its
    /// 13-byte header: code and body.
    fn fixture_tags(movie: &[u8]) -> Vec<(u16, &[u8])> {
        let mut found = Vec::new();
        let mut at = 13;
        while at < movie.len() {
            let code = u16::from_le_bytes([movie[at], movie[at + 1]]) >> 6;
            let len = u32::from_le_bytes(movie[at + 2..at + 6].try_into().unwrap());
            let end = at + 6 + usize::try_from(len).unwrap();
            found.push((code, &movie[at + 6..end]));
            at = end;
        }
        found
    }

    /// The body of each shape tag of a fixture movie, by the shape's id.
    fn shape_bodies(movie: &[u8]) -> Vec<(u16, &[u8])> {
        fixture_tags(movie)
            .into_iter()
            .filter(|&(code, _)| code == DEFINE_SHAPE_3)
            .map(|(_, body)| (u16::from_le_bytes([body[0], body[1]]), body))
            .collect()
    }

    /// The fill a written shape has, after its id and 7 bytes of bounds.
    fn fill(body: &[u8]) -> &[u8] {
        &body[9..17]
    }

    const WHITE_FILL: [u8; 8] = [1, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0x10];
    const BLACK_FILL: [u8; 8] = [1, 0, 0, 0, 0, 0xFF, 0, 0x10];

    /// Checks that the shapes `redrawn` names were drawn anew and every
    /// other shape kept the fixtures' picture.
    fn redrawn_only(movie: &[u8], redrawn: impl Fn(u16) -> bool) {
        for (id, body) in shape_bodies(movie) {
            assert_eq!(body != picture(id), redrawn(id), "{id}");
        }
    }

    #[test]
    fn every_known_icon_becomes_a_white_cap_under_a_black_label() {
        let mut icons = known_icons();
        // An icon whose number is not a gamepad control keeps its picture.
        icons.push((3, vec![1, 2]));
        let original = icon_movie(&icons);

        let redrawn = key_caps(&original, &square).unwrap();

        let bodies = shape_bodies(&redrawn);
        assert_eq!(bodies.len(), 3 * ICONS.len() + 2);
        for (id, body) in bodies {
            let empty = [
                &id.to_le_bytes()[..],
                &[0x08, 0x00, 1, 0, 0, 0, 0, 0xFF, 0, 0x10, 0x00],
            ]
            .concat();
            match (id < 100, id % 100) {
                (true, _) => assert_eq!(body, picture(id), "{id}"),
                (false, 0) => assert_eq!(fill(body), WHITE_FILL, "{id}"),
                (false, 1) => assert_eq!(fill(body), BLACK_FILL, "{id}"),
                (false, _) => assert_eq!(body, empty, "{id}"),
            }
        }
        assert_eq!(
            redrawn[4..8],
            u32::try_from(redrawn.len()).unwrap().to_le_bytes()
        );
        // Sprites, classes and the end tag are as they were.
        let others = |movie| {
            fixture_tags(movie)
                .into_iter()
                .filter(|&(code, _)| code != DEFINE_SHAPE_3)
                .map(|(code, body)| (code, body.to_vec()))
                .collect::<Vec<_>>()
        };
        assert_eq!(others(&redrawn), others(&original));
    }

    #[test]
    fn a_movie_with_few_known_icons_is_not_the_icon_movie() {
        // 19 known numbers, the face buttons among them.
        let mut icons = known_icons();
        icons.retain(|&(number, _)| number >= 21);
        icons.truncate(19);
        icons.push((3, vec![1, 2]));

        assert_eq!(
            key_caps(&icon_movie(&icons), &square),
            Err(Refusal::NotIconMovie)
        );
        assert_eq!(key_caps(b"GFX", &square), Err(Refusal::NotIconMovie));
    }

    #[test]
    fn a_movie_with_few_icons_of_two_shapes_is_not_the_icon_movie() {
        // Every number is known, but each icon is a single shape.
        let icons: Vec<(u32, Vec<u16>)> = known_icons()
            .into_iter()
            .map(|(number, shapes)| (number, shapes[..1].to_vec()))
            .collect();

        assert_eq!(
            key_caps(&icon_movie(&icons), &square),
            Err(Refusal::NotIconMovie)
        );
    }

    #[test]
    fn a_movie_with_a_button_leaves_its_icons_alone() {
        // A button's records name characters too.
        let button = tag(34, &[1, 0, 0, 0, 0, 0]);
        let movie = with_first_tag(&icon_movie(&known_icons()), &button);

        assert_eq!(key_caps(&movie, &square), Err(Refusal::Unreadable));
    }

    #[test]
    fn a_movie_without_the_face_buttons_is_not_the_icon_movie() {
        let mut icons = known_icons();
        icons.retain(|&(number, _)| number != 33);

        assert_eq!(
            key_caps(&icon_movie(&icons), &square),
            Err(Refusal::NotIconMovie)
        );
    }

    #[test]
    fn a_movie_where_no_icon_can_be_drawn_is_left_alone() {
        assert_eq!(
            key_caps(&icon_movie(&known_icons()), &|_| None),
            Err(Refusal::NothingDrawn)
        );
    }

    #[test]
    fn many_classes_and_sprites_are_looked_up_once_each() {
        // Classes that each named every sprite would take minutes here.
        let mut parts = parts(&known_icons());
        for id in 1..=59_999u16 {
            parts.classes.push((id, "extra_4".to_owned()));
            parts.sprites.push((id, Vec::new()));
        }

        let movie = parts.movie();

        let started = Instant::now();
        let redrawn = key_caps(&movie, &square);

        assert!(redrawn.is_ok());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn an_icon_that_shares_a_shape_with_any_sprite_keeps_its_picture() {
        let mut parts = parts(&known_icons());
        // A sprite with no class draws icon 4's back shape too.
        parts.sprites.push((100, vec![place(1, 400)]));

        let redrawn = key_caps(&parts.movie(), &square).unwrap();

        redrawn_only(&redrawn, |id| id / 100 != 4);
    }

    #[test]
    fn an_icon_placing_something_other_than_a_shape_keeps_its_picture() {
        let mut parts = parts(&known_icons());
        // Icon 4's label is no shape of the movie.
        parts.shapes.retain(|&shape| shape != 401);

        let redrawn = key_caps(&parts.movie(), &square).unwrap();

        redrawn_only(&redrawn, |id| id / 100 != 4);
    }

    #[test]
    fn an_icon_whose_shape_is_defined_twice_keeps_its_picture() {
        let mut parts = parts(&known_icons());
        parts.shapes.push(400);

        let redrawn = key_caps(&parts.movie(), &square).unwrap();

        redrawn_only(&redrawn, |id| id / 100 != 4);
    }

    #[test]
    fn an_icon_with_a_mask_keeps_its_picture() {
        let mut parts = parts(&known_icons());
        parts.sprites[0].1[2] = mask(3, 402);

        let redrawn = key_caps(&parts.movie(), &square).unwrap();

        redrawn_only(&redrawn, |id| id / 100 != 4);
    }

    #[test]
    fn the_back_shape_is_found_by_depth_not_by_tag_order_or_id() {
        let icons = known_icons();
        let mut parts = parts(&icons);
        // Every icon places its shapes in id order, at depths 3, 2 and 1.
        for ((_, own), (_, shapes)) in parts.sprites.iter_mut().zip(&icons) {
            *own = (1..=3)
                .rev()
                .zip(shapes)
                .map(|(depth, &shape)| place(depth, shape))
                .collect();
        }

        let redrawn = key_caps(&parts.movie(), &square).unwrap();

        for (id, body) in shape_bodies(&redrawn) {
            match id % 100 {
                2 => assert_eq!(fill(body), WHITE_FILL, "{id}"),
                1 => assert_eq!(fill(body), BLACK_FILL, "{id}"),
                _ => assert_eq!(body.len(), 13, "{id}"),
            }
        }
    }

    #[test]
    fn an_icon_that_changes_over_frames_keeps_its_picture() {
        let mut parts = parts(&known_icons());
        // Icon 4 places its last shape in a second frame.
        parts.sprites[0].1.insert(2, tag(SHOW_FRAME, &[]));

        let redrawn = key_caps(&parts.movie(), &square).unwrap();

        redrawn_only(&redrawn, |id| id / 100 != 4);
    }

    #[test]
    fn a_placement_that_cannot_be_read_leaves_the_movie_alone() {
        let mut parts = parts(&known_icons());
        parts
            .sprites
            .push((100, vec![tag(PLACE_OBJECT_3, &[0, 0, 1, 0])]));

        assert_eq!(key_caps(&parts.movie(), &square), Err(Refusal::Unreadable));
    }

    #[test]
    fn a_second_icon_with_a_number_keeps_its_picture() {
        let mut icons = known_icons();
        icons.push((30, vec![1, 2]));

        let redrawn = key_caps(&icon_movie(&icons), &square).unwrap();

        redrawn_only(&redrawn, |id| id >= 100);
    }

    #[test]
    fn an_icon_whose_key_has_no_glyph_keeps_its_picture() {
        let no_arrows = |character: char| {
            if ('\u{2190}'..='\u{2193}').contains(&character) {
                None
            } else {
                square(character)
            }
        };

        let redrawn = key_caps(&icon_movie(&known_icons()), &no_arrows).unwrap();

        // Icons 4 to 11 are the direction pad's, on the arrow keys.
        redrawn_only(&redrawn, |id| !(4..=11).contains(&(id / 100)));
    }

    #[test]
    fn the_enter_key_labels_the_a_button_and_backspace_the_b_button() {
        let only = |wanted: char| {
            move |character: char| {
                if character == wanted {
                    square(character)
                } else {
                    None
                }
            }
        };

        let enter = key_caps(&icon_movie(&known_icons()), &only('\u{21B5}')).unwrap();
        let backspace = key_caps(&icon_movie(&known_icons()), &only('\u{232B}')).unwrap();

        redrawn_only(&enter, |id| id / 100 == 30);
        redrawn_only(&backspace, |id| id / 100 == 31);
        assert_eq!(key_label(VK_RETURN), Some("\u{21B5}"));
        assert_eq!(key_label(VK_BACK), Some("\u{232B}"));
        assert_eq!(controls(30), Some(&[PadControl::A][..]));
        assert_eq!(controls(31), Some(&[PadControl::B][..]));
    }

    #[test]
    fn each_character_is_asked_for_once() {
        let asked = Cell::new(0);
        let counting = |character| {
            asked.set(asked.get() + 1);
            square(character)
        };

        key_caps(&icon_movie(&known_icons()), &counting).unwrap();

        // Arrows 4, letters 16, "Esc" and "Tab" 5 more, Enter and Backspace 2.
        assert_eq!(asked.get(), 27);
    }

    #[test]
    fn every_key_of_the_stand_in_pad_has_a_label() {
        for control in ICONS.iter().flat_map(|(_, controls)| controls.iter()) {
            assert!(key_label(fallback_key(*control)).is_some(), "{control:?}");
        }
        assert_eq!(key_label(0x1B), Some("Esc"));
        assert_eq!(key_label(b'Q'), Some("Q"));
        assert_eq!(key_label(0x14), Some("Caps"));
        assert_eq!(key_label(0x70), Some("F1"));
        assert_eq!(key_label(0xFF), None);
    }

    #[test]
    fn bound_keys_name_each_control_by_its_first_key_with_a_label() {
        use super::labels_for;
        let bound = vec![
            (PadControl::A, vec![0x0E, 0x10, 0x0D]),
            (PadControl::RightTrigger, vec![0x01]),
            (PadControl::X, vec![0x20]),
            (PadControl::Y, vec![b'5']),
            (PadControl::RightStickUp, vec![b'I']),
            (PadControl::RightStickDown, vec![b'K']),
            (PadControl::RightStickLeft, vec![b'J']),
            (PadControl::RightStickRight, vec![b'L']),
        ];
        assert_eq!(
            labels_for(Some(&bound), &[PadControl::A]),
            Some(vec!["Shift"])
        );
        assert_eq!(
            labels_for(Some(&bound), &[PadControl::RightTrigger]),
            Some(vec!["LMB"])
        );
        assert_eq!(
            labels_for(Some(&bound), &[PadControl::X, PadControl::Y]),
            Some(vec!["Space", "5"])
        );

        assert_eq!(
            labels_for(
                Some(&bound),
                &[
                    PadControl::RightStickUp,
                    PadControl::RightStickDown,
                    PadControl::RightStickLeft,
                    PadControl::RightStickRight,
                ],
            ),
            Some(vec!["I", "K", "J", "L"]),
        );
        // The stick itself has no keyboard key; keep its gamepad picture.
        assert_eq!(labels_for(Some(&bound), &[PadControl::RightStick]), None);
        // Without bindings, the stand-in pad's keys.
        assert_eq!(labels_for(None, &[PadControl::A]), Some(vec!["\u{21B5}"]));
    }

    fn line(x: i32, y: i32) -> Edge {
        Edge::Line(Point { x, y })
    }

    #[test]
    fn one_character_is_centred_at_the_tallest_size() {
        // Half an em drawn 640 twips tall, around the middle of a 1280-twip
        // cell.
        assert_eq!(
            label(&["A"], &squares("A")),
            Some(vec![Contour {
                start: Point { x: 320, y: 960 },
                edges: vec![
                    line(320, 320),
                    line(960, 320),
                    line(960, 960),
                    line(320, 960)
                ],
            }])
        );
    }

    #[test]
    fn four_keys_are_set_in_two_rows_inside_the_margin() {
        let contours = label(&["A", "B", "C", "D"], &squares("ABCD")).unwrap();

        // 1.55 ems of height fill the 780 twips between the margins.
        let starts: Vec<Point> = contours.iter().map(|contour| contour.start).collect();
        assert_eq!(
            starts,
            [
                Point { x: 363, y: 502 },
                Point { x: 665, y: 502 },
                Point { x: 363, y: 1030 },
                Point { x: 665, y: 1030 },
            ]
        );
        assert_eq!(
            contours[0].edges,
            [
                line(363, 250),
                line(615, 250),
                line(615, 502),
                line(363, 502)
            ]
        );
    }

    #[test]
    fn two_keys_of_four_characters_stay_in_one_row() {
        let contours = label(&["Esc", "\u{21B5}"], &squares("Esc\u{21B5}")).unwrap();

        assert_eq!(contours.len(), 4);
        assert!(
            contours
                .iter()
                .all(|contour| contour.start.y == contours[0].start.y)
        );
    }

    #[test]
    fn a_label_with_a_character_without_a_glyph_is_not_drawn() {
        assert_eq!(label(&["A", "B"], &squares("A")), None);
        assert_eq!(label(&[], &squares("A")), None);
    }

    #[test]
    fn a_class_name_gives_the_number_after_its_last_underscore() {
        assert_eq!(icon_number(b"icon_12"), Some(12));
        assert_eq!(icon_number(b"a_b_7"), Some(7));
        assert_eq!(icon_number(b"7"), None);
        assert_eq!(icon_number(b"icon_"), None);
        assert_eq!(icon_number(b"icon_1a"), None);
        assert_eq!(icon_number(b""), None);
        assert_eq!(icon_number(b"icon_99999999999"), None);
    }
    #[test]
    fn split_multi_control_prompts_separate_horizontal_vertical_and_four_way_keycaps() {
        use xiaohu_formats::gfx::Movie;

        use super::{
            BLACK, MultiLayout, WHITE, key_caps_with_bound, multi_layout_for, render_multi_icon,
        };

        let mut icons = known_icons();
        // Make icon 19 ([LeftStickLeft, LeftStickRight]) a 2-shape sprite to cover 2-shape icons.
        for (number, shapes) in &mut icons {
            if *number == 19 {
                shapes.truncate(2);
            }
        }
        let original = icon_movie(&icons);
        // Bind D-Pad to mixed keyboard + mouse labels (`T`, `X`, `Alt`, `M4`),
        // left stick with `A` + `LMB` on 2-shape icon 19, and right stick to `WASD`.
        let bound = vec![
            (PadControl::Up, vec![b'T']),
            (PadControl::Down, vec![0x12]), // Alt
            (PadControl::Left, vec![b'X']),
            (PadControl::Right, vec![0x05]), // M4
            (PadControl::LeftStickUp, vec![b'W']),
            (PadControl::LeftStickLeft, vec![b'A']),
            (PadControl::LeftStickDown, vec![b'S']),
            (PadControl::LeftStickRight, vec![0x01]), // LMB on 2-shape icon 19
            (PadControl::RightStickUp, vec![b'W']),
            (PadControl::RightStickLeft, vec![b'A']),
            (PadControl::RightStickDown, vec![b'S']),
            (PadControl::RightStickRight, vec![b'D']),
        ];

        // PAD (`[Up, Down, Left, Right]`) maps onto physical inverted-T directions.
        assert_eq!(
            multi_layout_for(Some(&bound), controls(8).unwrap()),
            Some(MultiLayout::FourWay {
                up: "T",
                left: "X",
                down: "Alt",
                right: "M4",
            })
        );
        // Vertical pair (`[Up, Down]`) and horizontal pair (`[Left, Right]`).
        assert_eq!(
            multi_layout_for(Some(&bound), controls(10).unwrap()),
            Some(MultiLayout::Vertical2(["T", "Alt"]))
        );
        assert_eq!(
            multi_layout_for(Some(&bound), controls(11).unwrap()),
            Some(MultiLayout::Horizontal2(["X", "M4"]))
        );
        // Stick group (`[Up, Left, Down, Right]`) also maps to physical directions.
        assert_eq!(
            multi_layout_for(Some(&bound), controls(26).unwrap()),
            Some(MultiLayout::FourWay {
                up: "W",
                left: "A",
                down: "S",
                right: "D",
            })
        );

        let redrawn = key_caps_with_bound(&original, Some(&bound), &square).unwrap();
        let parsed = Movie::parse(&redrawn).unwrap();

        // Icon 11 ([Left=X, Right=M4]): horizontal monochrome keycaps (WHITE + BLACK + empty).
        let lr_w = parsed.shape_look(1100).unwrap();
        let lr_b = parsed.shape_look(1101).unwrap();
        let lr_e = parsed.shape_look(1102).unwrap();
        assert_eq!(lr_w.rgba, Some(WHITE));
        assert_eq!(lr_b.rgba, Some(BLACK));
        assert!(
            lr_w.low.x < 0 && lr_w.high.x > 1280,
            "horizontal pair spans left & right: {lr_w:?}"
        );
        assert_eq!(
            (lr_e.low, lr_e.high),
            (Point { x: 0, y: 0 }, Point { x: 0, y: 0 })
        );

        // Icon 10 ([Up=T, Down=Alt]): vertical monochrome keycaps (WHITE + BLACK + empty).
        let ud_w = parsed.shape_look(1000).unwrap();
        let ud_b = parsed.shape_look(1001).unwrap();
        let ud_e = parsed.shape_look(1002).unwrap();
        assert_eq!(ud_w.rgba, Some(WHITE));
        assert_eq!(ud_b.rgba, Some(BLACK));
        assert!(
            ud_w.low.y < 100 && ud_w.high.y > 1200,
            "vertical pair spans top & bottom: {ud_w:?}"
        );
        assert_eq!(
            (ud_e.low, ud_e.high),
            (Point { x: 0, y: 0 }, Point { x: 0, y: 0 })
        );

        // Icon 8 (4-way D-Pad: T / X Alt M4): inverted-T monochrome keycaps.
        let pad_w = parsed.shape_look(800).unwrap();
        let pad_b = parsed.shape_look(801).unwrap();
        let pad_e = parsed.shape_look(802).unwrap();
        assert_eq!(pad_w.rgba, Some(WHITE));
        assert_eq!(pad_b.rgba, Some(BLACK));
        assert!(
            pad_w.low.x < 0 && pad_w.high.x > 1280,
            "four-way cluster spans left & right: {pad_w:?}"
        );
        assert!(
            pad_w.low.y < 100 && pad_w.high.y > 1200,
            "four-way cluster spans top & bottom: {pad_w:?}"
        );
        assert_eq!(
            (pad_e.low, pad_e.high),
            (Point { x: 0, y: 0 }, Point { x: 0, y: 0 })
        );

        // Icon 26 (4-way Stick: W / A S D): monochrome inverted-T keycaps.
        assert_eq!(parsed.shape_look(2600).unwrap().rgba, Some(WHITE));
        assert_eq!(parsed.shape_look(2601).unwrap().rgba, Some(BLACK));
        let stick_e = parsed.shape_look(2602).unwrap();
        assert_eq!(
            (stick_e.low, stick_e.high),
            (Point { x: 0, y: 0 }, Point { x: 0, y: 0 })
        );

        // Icon 19 (2-shape horizontal A + LMB): monochrome WHITE keycaps + BLACK glyphs.
        let h2_w = parsed.shape_look(1900).unwrap();
        let h2_b = parsed.shape_look(1901).unwrap();
        assert_eq!(h2_w.rgba, Some(WHITE));
        assert_eq!(h2_b.rgba, Some(BLACK));
        assert!(h2_w.low.x < 0 && h2_w.high.x > 1280);

        // Direct check: dual-mouse labels (`RMB` + `LMB`) and missing-glyph handling.
        let dual_mouse = MultiLayout::Horizontal2(["RMB", "LMB"]);
        let glyphs = squares("RLMB");
        assert_eq!(
            render_multi_icon(dual_mouse, &[1, 2, 3], &glyphs)
                .unwrap()
                .len(),
            3
        );
        assert!(render_multi_icon(dual_mouse, &[1, 2], &squares("RLM")).is_none());
        assert!(render_multi_icon(dual_mouse, &[1], &glyphs).is_none());
    }

    #[test]
    fn multi_control_with_unbound_member_keeps_original_picture() {
        use super::key_caps_with_bound;

        // Bind LeftStickUp/Left/Down, leave LeftStickRight unbound: icons 17/19/20/58 keep
        // their original pictures while bound icons (12, 13, 14, 18) still redraw.
        let bound = vec![
            (PadControl::LeftStickUp, vec![b'W']),
            (PadControl::LeftStickLeft, vec![b'A']),
            (PadControl::LeftStickDown, vec![b'S']),
        ];
        let redrawn =
            key_caps_with_bound(&icon_movie(&known_icons()), Some(&bound), &square).unwrap();
        redrawn_only(&redrawn, |id| matches!(id / 100, 12 | 13 | 14 | 18));
    }

    #[test]
    fn live_movie_keeps_xbox_originals_and_adds_alternates_and_abc_redirects() {
        use super::{build_live_movie, control_label};
        use xiaohu_formats::gfx::Movie;

        let original = icon_movie(&known_icons());
        let live = build_live_movie(&original, &|c| control_label(None, c), &square).unwrap();
        let parsed = Movie::parse(&live.bytes).unwrap();

        // Every original shape keeps its exact fixture bytes untouched (Xbox look).
        for (number, shapes) in known_icons() {
            for id in shapes {
                let found = shape_bodies(&live.bytes)
                    .into_iter()
                    .find(|&(sid, _)| sid == id)
                    .unwrap_or_else(|| panic!("original shape {id} of icon {number} kept"));
                assert_eq!(found.1, picture(id));
            }
        }

        // Redirects cover the known icons and map to xh_live_<number>.
        assert_eq!(live.redirects.len(), ICONS.len());
        assert!(
            live.redirects
                .iter()
                .any(|(orig, wrap)| orig == "icon_30" && wrap == "xh_live_30")
        );

        // SymbolClass carries original icon_30 AND cloned xh_kb_30 (and xh_ps_30 when shapes look valid).
        let classes = parsed.classes().unwrap();
        assert!(classes.iter().any(|(_, n)| *n == b"icon_30"));
        assert!(classes.iter().any(|(_, n)| *n == b"xh_kb_30"));

        // DoABC tag (82) is present and carries our probe and marker class names.
        let has_abc = fixture_tags(&live.bytes).into_iter().any(|(code, body)| {
            code == 82
                && body.windows(super::LOOK_PROBE.len()).any(|w| w == super::LOOK_PROBE.as_bytes())
                && body.windows(b"XhLiveIcon".len()).any(|w| w == b"XhLiveIcon")
                && body.windows(b"xh_look_ps".len()).any(|w| w == b"xh_look_ps")
        });
        assert!(has_abc, "live movie must contain DoABC with probe & XhLiveIcon");
    }

    #[test]
    fn live_movie_supports_packaged_class_names_and_rebinding() {
        use super::{build_live_movie, control_label};

        let mut p = parts(&known_icons());
        for (_, name) in &mut p.classes {
            *name = format!("ui.hud.{name}");
        }
        let movie = p.movie();

        let bound_e = vec![(PadControl::B, vec![b'E'])];
        let bound_ctrl = vec![(PadControl::B, vec![0x11])]; // "Ctrl" (4 chars vs 1 char)
        let live_e =
            build_live_movie(&movie, &|c| control_label(Some(&bound_e), c), &square).unwrap();
        let live_ctrl =
            build_live_movie(&movie, &|c| control_label(Some(&bound_ctrl), c), &square).unwrap();

        assert!(
            live_e
                .redirects
                .iter()
                .any(|(orig, wrap)| orig == "ui.hud.icon_31" && wrap == "xh_live_31")
        );
        // Rebinding changes keycap shapes while keeping the redirect map identical.
        assert_eq!(live_e.redirects, live_ctrl.redirects);
        assert_ne!(live_e.bytes, live_ctrl.bytes);
    }

    #[test]
    fn live_look_notifications_only_mutate_when_live_mode_is_active() {
        use super::{
            LIVE_TEST_LOCK, PromptLook, Style, chosen_style, live_look, note_kbm_input,
            note_pad_input, set_chosen_style, set_live_look, set_live_mode,
        };
        let _guard = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_live_mode(false);
        set_chosen_style(Some(Style::PlayStation));
        set_live_look(PromptLook::Xbox);

        note_kbm_input();
        assert_eq!(live_look(), PromptLook::Xbox);
        assert_eq!(chosen_style(), Some(Some(Style::PlayStation)));

        set_live_mode(true);
        note_kbm_input();
        assert_eq!(live_look(), PromptLook::KeyCaps);
        assert_eq!(chosen_style(), Some(Some(Style::KeyCaps)));

        note_pad_input(true);
        assert_eq!(live_look(), PromptLook::PlayStation);
        assert_eq!(chosen_style(), Some(Some(Style::PlayStation)));

        note_pad_input(false);
        assert_eq!(live_look(), PromptLook::Xbox);
        assert_eq!(chosen_style(), Some(None));

        // Reset live mode off for any other test in the binary.
        set_live_mode(false);
    }
}
