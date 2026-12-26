//! Xiaohu Modern Glass Overlay Renderer.
//!
//! Draws panels over the presented frame:
//! - The Xiaohu settings menu (`Place::Middle`, `xiaohu_hle::settings`) rendered
//!   as a translucent obsidian + warm amber glass panel with subpixel SDF
//!   rounded corners, geometric Xiaohu V-wing emblem, glowing emerald/slate
//!   toggle switches, and hardware alpha-blending (`OverlayBlitter`, lazily
//!   initialized ONLY when the settings menu is opened).
//! - The sleek compact 1 Hz corner FPS + FG pill or full performance panel
//!   (`Place::Corner`, [`perf`]), copied directly with `CopyTextureRegion`
//!   (zero barriers, zero shaders, `0.000 ms` GPU overhead while menu is closed).
//! - Pipeline compilation progress (`Place::Top`, `crate::pipeline`).
//!
//! When no panel is shown, present reads one atomic flag (`SHOWN`) and does
//! nothing; nothing runs on recording threads.

mod font;
mod menu_ui;
pub mod perf;

pub use menu_ui::{
    MenuIcon, MenuRow, MenuView, PageTab, RowControl, SidebarTab, SliderHit, render_menu_rgba, render_notice_rgba,
    slider_hit, slider_part,
};

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The colour of a span of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Heading,
    Text,
    Dim,
    /// A value as it stands (Xiaohu warm amber-gold).
    Value,
    /// A value fixed elsewhere (by the environment) or warning.
    Fixed,
    /// "Takes effect at once" / active live badge (glowing emerald).
    Now,
    /// "Takes effect at the next start" / advisory note (warm gold).
    Later,
    /// A colour of its own (e.g., performance panel memory pools).
    Rgb([u8; 3]),
}

/// What a row is, which sets its height and its glass styling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Band {
    Plain,
    /// The panel's title row (Xiaohu V-wing emblem + `XIAOHU // SETTINGS`).
    Title,
    /// Category section header with warm amber accent bar and hairline underline.
    Section,
    /// The row the cursor is on (rounded glowing amber gradient highlight card).
    Selected,
    /// A setting row with a real SDF glowing emerald/slate toggle switch at
    /// `toggle_col`, rendered with an amber highlight card when `selected`.
    Toggle { selected: bool, on: bool, toggle_col: u16 },
    /// Compact Xiaohu 1 Hz corner FPS + FG glass pill (obsidian gradient +
    /// glowing warm amber left accent bar + hairline borders).
    Pill,
    /// Rounded bottom description / live-status notice card.
    Notice { amber: bool },
    /// Bottom keybind footer bar with subtle top divider.
    Footer,
    /// A thin row with a subtle hairline divider across.
    Rule,
    /// A bar graph across the row, oldest bar first, newest against the right
    /// margin: each bar's height (255 = full row) and colour. Spans ignored.
    Bars(Vec<(u8, Tone)>),
    /// A row of two lines' height whose first span is drawn at twice the size;
    /// the other spans stand on its baseline.
    Head,
    /// A thin bar across the row, `thick` pixels high before scaling, a pixel
    /// below the row's top: dim track, coloured segments from the left
    /// (length in 65,535ths of the track), and an optional light mark at `mark`.
    Meter { parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8 },
}

/// Text at a column of the panel's grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub column: u16,
    pub text: String,
    pub tone: Tone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub band: Band,
    pub spans: Vec<Span>,
}

/// A panel: rows of spans on a grid `columns` characters wide (what is past
/// the edge is clipped).
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub columns: u16,
    pub rows: Vec<Row>,
}

/// A place a panel is drawn at, each with a slot of its own:
/// - `Middle`: settings menu ([`show`]) — translucent obsidian glass via blitter
/// - `Corner`: 1 Hz FPS pill or F9 perf panel ([`show_in_corner`])
/// - `Top`: pipeline compilation progress ([`show_at_top`])
/// - `Notice`: timed non-interactive toast notice ([`show_notice`])
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Middle = 0,
    Corner = 1,
    Top = 2,
    Notice = 3,
}

const PLACES: [Place; 4] = [Place::Middle, Place::Corner, Place::Top, Place::Notice];

#[derive(Clone)]
enum Content {
    Grid(Panel),
    Menu(MenuView),
    Notice(String),
}

struct Slot {
    shown: AtomicBool,
    content: Mutex<Option<(u64, Content)>>,
}

static SLOTS: [Slot; 4] = [const { Slot { shown: AtomicBool::new(false), content: Mutex::new(None) } }; 4];
/// Expiry instant for the timed [`Place::Notice`] banner, if any.
static NOTICE_DEADLINE: Mutex<Option<Instant>> = Mutex::new(None);
/// Whether any panel shows: the one thing present reads while none does.
static SHOWN: AtomicBool = AtomicBool::new(false);
static CHANGING: Mutex<()> = Mutex::new(());
static NUMBER: AtomicU64 = AtomicU64::new(0);

fn put_content(place: Place, content: Content) {
    let slot = &SLOTS[place as usize];
    let number = NUMBER.fetch_add(1, Ordering::Relaxed) + 1;
    *slot.content.lock().unwrap_or_else(|e| e.into_inner()) = Some((number, content));
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    slot.shown.store(true, Ordering::Release);
    SHOWN.store(true, Ordering::Release);
}

fn put(place: Place, panel: Panel) {
    put_content(place, Content::Grid(panel));
}

fn take_away(place: Place) {
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    SLOTS[place as usize].shown.store(false, Ordering::Release);
    SHOWN.store(SLOTS.iter().any(|s| s.shown.load(Ordering::Acquire)), Ordering::Release);
}

/// Shows `panel` in the middle from the next present on, in place of the one
/// shown there.
pub fn show(panel: Panel) {
    put(Place::Middle, panel);
}

/// Shows the structured Xiaohu glass settings menu (`MenuView`) in the middle
/// from the next present on, rendered with proportional typography & SDF icons.
pub fn show_menu(view: MenuView) {
    put_content(Place::Middle, Content::Menu(view));
}

/// Where the settings menu lay in the last picture it was in: its left and top
/// edge, width and height, as parts of the back buffer.
static MENU_AT: Mutex<Option<[f32; 4]>> = Mutex::new(None);

/// The point of the menu's panel under `at`, `[x, y]` as parts of the window's
/// client area, which the back buffer fills. In the units the panel is laid out
/// in ([`slider_hit`]); outside the panel too. `None`: no menu was shown yet.
pub fn menu_point(at: [f32; 2]) -> Option<[f32; 2]> {
    let menu = (*MENU_AT.lock().unwrap_or_else(|e| e.into_inner()))?;
    Some(menu_ui::panel_point(menu, at))
}

/// Shows no panel in the middle from the next present on.
pub fn hide() {
    take_away(Place::Middle);
}

/// Shows `panel` in the top left corner from the next present on.
pub(crate) fn show_in_corner(panel: Panel) {
    put(Place::Corner, panel);
}

/// Shows no panel in the corner from the next present on.
pub(crate) fn hide_corner() {
    take_away(Place::Corner);
}

/// Shows `panel` in the middle of the top from the next present on.
pub(crate) fn show_at_top(panel: Panel) {
    put(Place::Top, panel);
}

/// Shows no panel at the top from the next present on.
pub(crate) fn hide_top() {
    take_away(Place::Top);
}

/// Shows a short non-interactive on-screen notice banner for `duration` using
/// the obsidian + warm-amber pill overlay path (no dialog, no pause, no input).
pub fn show_notice(text: impl Into<String>, duration: Duration) {
    *NOTICE_DEADLINE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + duration);
    put_content(Place::Notice, Content::Notice(text.into()));
}

/// Hides the active timed on-screen notice immediately.
pub fn hide_notice() {
    *NOTICE_DEADLINE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    take_away(Place::Notice);
}

/// Whether any panel is currently shown.
pub(crate) fn shown() -> bool {
    SHOWN.load(Ordering::Acquire)
}

/// `XIAOHU_MENU_TEXT_FIT` (alias `VICTORY_MENU_TEXT_FIT`, default on): the F1
/// menu's descriptions and the notices break beside Chinese characters too,
/// and a description too long for two lines is set in three or four of
/// smaller letters. Off: broken at spaces only, two lines, the rest cut off.
fn menu_text_fit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_with_alias(
        &ON,
        "XIAOHU_MENU_TEXT_FIT",
        "VICTORY_MENU_TEXT_FIT",
        "menu descriptions are broken into lines that show them whole",
    )
}

/// `XIAOHU_MENU_WHOLE_ALPHA` (alias `VICTORY_MENU_WHOLE_ALPHA`, default on):
/// with a 10-bit back buffer the menu is blended from a texture that has
/// eight bits of alpha or more ([`Texel::glass`]). Off: from one of the back
/// buffer's format, whose two bits know four opacities.
fn menu_whole_alpha() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_with_alias(
        &ON,
        "XIAOHU_MENU_WHOLE_ALPHA",
        "VICTORY_MENU_WHOLE_ALPHA",
        "menu blended with its whole alpha on 10-bit back buffers",
    )
}

pub(crate) fn middle_shown() -> bool {
    SLOTS[Place::Middle as usize].shown.load(Ordering::Acquire)
}

/// A cell of the grid before scaling: 12 x 18 logical pixels.
const CELL_W: u32 = 12;
const GLYPH_H: u32 = 18;
/// Row heights before scaling, and panel margin.
const ROW_H: u32 = 26;
const TITLE_H: u32 = 42;
const SECTION_H: u32 = 24;
const PILL_H: u32 = 30;
const NOTICE_H: u32 = 24;
const FOOTER_H: u32 = 30;
const RULE_H: u32 = 10;
const MARGIN: u32 = 22;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    scale: f32,
    margin: u32,
    row: u32,
    /// True for translucent obsidian glass with rounded corners & golden bloom (`Place::Middle`).
    glass: bool,
    /// True for compact 1 Hz corner FPS + FG pill (full-bleed obsidian + amber left accent).
    pill: bool,
    /// Outer margin reserved for golden outer halo when `glass == true`.
    halo_pad: u32,
}

impl Look {
    fn menu(scale: u32) -> Look {
        Look {
            scale: scale as f32,
            margin: MARGIN,
            row: ROW_H,
            glass: true,
            pill: false,
            halo_pad: 10,
        }
    }

    fn corner(scale: f32, pill: bool) -> Look {
        if pill {
            Look {
                scale,
                margin: 12,
                row: PILL_H,
                glass: false,
                pill: true,
                halo_pad: 0,
            }
        } else {
            Look {
                scale,
                margin: 14,
                row: 22,
                glass: false,
                pill: false,
                halo_pad: 0,
            }
        }
    }

    fn px(&self, v: u32) -> u32 {
        (v as f32 * self.scale).round() as u32
    }
}

// Xiaohu Obsidian + Warm Amber Glass Palette.
const BACKGROUND: [u8; 4] = [14, 18, 26, 255];
const BORDER_SLATE: [u8; 4] = [62, 74, 96, 235];
const RULE_COL: [u8; 4] = [56, 66, 86, 175];
const AMBER_RULE: [u8; 4] = [126, 92, 42, 185];
const MARK: [u8; 4] = [252, 214, 112, 255];

fn tone(t: Tone) -> [u8; 3] {
    match t {
        Tone::Heading => [252, 254, 255],
        Tone::Text => [224, 232, 244],
        Tone::Dim => [146, 158, 180],
        Tone::Value => [255, 204, 72],
        Tone::Fixed => [248, 162, 58],
        Tone::Now => [72, 228, 134],
        Tone::Later => [246, 188, 72],
        Tone::Rgb(colour) => colour,
    }
}

fn is_bold_tone(t: Tone, band: &Band) -> bool {
    matches!(t, Tone::Heading | Tone::Value | Tone::Now)
        || matches!(band, Band::Title | Band::Section | Band::Selected | Band::Pill | Band::Head)
        || matches!(band, Band::Toggle { selected: true, .. })
}

fn row_height(band: &Band, look: &Look) -> u32 {
    match band {
        Band::Title => TITLE_H,
        Band::Section => SECTION_H,
        Band::Pill => PILL_H,
        Band::Notice { .. } => NOTICE_H,
        Band::Footer => FOOTER_H,
        Band::Rule => RULE_H,
        Band::Bars(_) | Band::Head => 2 * look.row,
        Band::Meter { thick, .. } => u32::from(*thick) + 3,
        Band::Plain | Band::Selected | Band::Toggle { .. } => look.row,
    }
}

fn top(panel: &Panel, look: &Look) -> u32 {
    if look.pill {
        0
    } else if panel.rows.first().is_some_and(|r| r.band == Band::Title) {
        look.halo_pad + 4
    } else {
        look.halo_pad + look.margin
    }
}

fn size(panel: &Panel, look: &Look) -> (u32, u32) {
    if look.pill {
        // Left amber bar (4) + left/right padding + text columns.
        let width = 4 + 2 * look.margin + u32::from(panel.columns) * CELL_W;
        let height = panel.rows.iter().map(|r| row_height(&r.band, look)).sum::<u32>().max(PILL_H);
        return (width, height);
    }
    let width = 2 * (look.halo_pad + look.margin) + u32::from(panel.columns) * CELL_W;
    let bottom_pad = if panel.rows.last().is_some_and(|r| r.band == Band::Footer) {
        look.halo_pad + 6
    } else {
        look.halo_pad + look.margin
    };
    let height = top(panel, look)
        + bottom_pad
        + panel.rows.iter().map(|r| row_height(&r.band, look)).sum::<u32>();
    (width, height)
}

/// Largest whole scale at which the menu's panel fits the output; 0 if it does not fit at 1.
fn scale(panel: &Panel, width: u32, height: u32) -> u32 {
    let (w, h) = size(panel, &Look::menu(1));
    let mut s = (height / 1080).max(1);
    while s > 0 && (w * s > width || h * s > height) {
        s -= 1;
    }
    s
}

/// A panel drawn: `width` x `height` pixels, straight RGBA, rows top to bottom.
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<[u8; 4]>,
    /// True when the picture contains transparent corners / translucent glass
    /// meant to be alpha-blended onto the live back buffer.
    pub(crate) alpha_blend: bool,
}

// ---------------------------------------------------------------------------
// SDF Glass Canvas Primitives (ported cleanly from Xiaohu v2.3.1 glass UI)
// ---------------------------------------------------------------------------

#[inline]
pub(super) fn sd_round_rect(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn sd_triangle(px: f32, py: f32, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    let e0 = (p1.0 - p0.0, p1.1 - p0.1);
    let e1 = (p2.0 - p1.0, p2.1 - p1.1);
    let e2 = (p0.0 - p2.0, p0.1 - p2.1);
    let v0 = (px - p0.0, py - p0.1);
    let v1 = (px - p1.0, py - p1.1);
    let v2 = (px - p2.0, py - p2.1);
    let clamp01 = |t: f32| t.clamp(0.0, 1.0);
    let t0 = clamp01((v0.0 * e0.0 + v0.1 * e0.1) / (e0.0 * e0.0 + e0.1 * e0.1).max(1e-6));
    let t1 = clamp01((v1.0 * e1.0 + v1.1 * e1.1) / (e1.0 * e1.0 + e1.1 * e1.1).max(1e-6));
    let t2 = clamp01((v2.0 * e2.0 + v2.1 * e2.1) / (e2.0 * e2.0 + e2.1 * e2.1).max(1e-6));
    let pq0 = (v0.0 - e0.0 * t0, v0.1 - e0.1 * t0);
    let pq1 = (v1.0 - e1.0 * t1, v1.1 - e1.1 * t1);
    let pq2 = (v2.0 - e2.0 * t2, v2.1 - e2.1 * t2);
    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = (pq0.0 * pq0.0 + pq0.1 * pq0.1, s * (v0.0 * e0.1 - v0.1 * e0.0));
    let d1 = (pq1.0 * pq1.0 + pq1.1 * pq1.1, s * (v1.0 * e1.1 - v1.1 * e1.0));
    let d2 = (pq2.0 * pq2.0 + pq2.1 * pq2.1, s * (v2.0 * e2.1 - v2.1 * e2.0));
    let d_sq = d0.0.min(d1.0).min(d2.0);
    let d_s = d0.1.min(d1.1).min(d2.1);
    -d_sq.sqrt() * d_s.signum()
}

#[inline]
pub(super) fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

#[inline]
fn lerp_rgba(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    [
        lerp_u8(a[0], b[0], t),
        lerp_u8(a[1], b[1], t),
        lerp_u8(a[2], b[2], t),
        lerp_u8(a[3], b[3], t),
    ]
}

pub(super) struct Canvas<'a> {
    pub(super) pixels: &'a mut [[u8; 4]],
    pub(super) width: i32,
    pub(super) height: i32,
}

impl<'a> Canvas<'a> {
    #[inline]
    pub(super) fn blend_px(&mut self, x: i32, y: i32, src: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height || src[3] == 0 {
            return;
        }
        let idx = (y * self.width + x) as usize;
        let dst = self.pixels[idx];
        let sa = u32::from(src[3]);
        if sa == 255 || dst[3] == 0 {
            self.pixels[idx] = src;
            return;
        }
        let da = u32::from(dst[3]);
        if da == 255 {
            let inv = 255 - sa;
            self.pixels[idx] = [
                ((u32::from(src[0]) * sa + u32::from(dst[0]) * inv + 127) / 255) as u8,
                ((u32::from(src[1]) * sa + u32::from(dst[1]) * inv + 127) / 255) as u8,
                ((u32::from(src[2]) * sa + u32::from(dst[2]) * inv + 127) / 255) as u8,
                255,
            ];
            return;
        }
        let da_rem = (da * (255 - sa) + 127) / 255;
        let out_a = sa + da_rem;
        if out_a == 0 {
            return;
        }
        let half = out_a / 2;
        self.pixels[idx] = [
            ((u32::from(src[0]) * sa + u32::from(dst[0]) * da_rem + half) / out_a) as u8,
            ((u32::from(src[1]) * sa + u32::from(dst[1]) * da_rem + half) / out_a) as u8,
            ((u32::from(src[2]) * sa + u32::from(dst[2]) * da_rem + half) / out_a) as u8,
            out_a.min(255) as u8,
        ];
    }

    #[inline]
    pub(super) fn blend_cov(&mut self, x: i32, y: i32, col: [u8; 4], cov: f32) {
        if cov <= 0.002 {
            return;
        }
        let a = (f32::from(col[3]) * cov.clamp(0.0, 1.0)).round() as u8;
        if a > 0 {
            self.blend_px(x, y, [col[0], col[1], col[2], a]);
        }
    }

    pub(super) fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: [u8; 4]) {
        let x0 = x0.clamp(0, self.width);
        let x1 = x1.clamp(0, self.width);
        let y0 = y0.clamp(0, self.height);
        let y1 = y1.clamp(0, self.height);
        if x0 >= x1 || y0 >= y1 || col[3] == 0 {
            return;
        }
        if col[3] == 255 {
            for y in y0..y1 {
                let row = (y * self.width) as usize;
                self.pixels[row + x0 as usize..row + x1 as usize].fill(col);
            }
            return;
        }
        for y in y0..y1 {
            for x in x0..x1 {
                self.blend_px(x, y, col);
            }
        }
    }

    pub(super) fn round_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        fill: [u8; 4],
        border_w: f32,
        border_col: [u8; 4],
    ) {
        let (w, h) = (x1 - x0, y1 - y0);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
        let (cx, cy, hx, hy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5, w * 0.5, h * 0.5);
        let ix0 = (x0 - 1.0).floor().max(0.0) as i32;
        let iy0 = (y0 - 1.0).floor().max(0.0) as i32;
        let ix1 = (x1 + 1.0).ceil().min(self.width as f32) as i32;
        let iy1 = (y1 + 1.0).ceil().min(self.height as f32) as i32;
        let inset = r.max(border_w) + 2.0;
        let (core_x0, core_x1) = ((x0 + inset).ceil() as i32, (x1 - inset).floor() as i32);
        let (core_y0, core_y1) = ((y0 + inset).ceil() as i32, (y1 - inset).floor() as i32);
        let has_core = core_x0 < core_x1 && core_y0 < core_y1;

        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let in_core_y = has_core && y >= core_y0 && y < core_y1;
            let mut x = ix0;
            while x < ix1 {
                if in_core_y && x == core_x0 {
                    if fill[3] > 0 {
                        self.fill_rect(core_x0, y, core_x1, y + 1, fill);
                    }
                    x = core_x1;
                    continue;
                }
                let px = x as f32 + 0.5;
                let d = sd_round_rect(px, py, cx, cy, hx, hy, r);
                if d < 0.5 {
                    let c_out = (0.5 - d).clamp(0.0, 1.0);
                    if border_w > 0.0 && border_col[3] > 0 {
                        let c_in = (0.5 - (d + border_w)).clamp(0.0, 1.0);
                        if fill[3] > 0 && c_in > 0.002 {
                            self.blend_cov(x, y, fill, c_in);
                        }
                        let c_bd = (c_out - c_in).max(0.0);
                        if c_bd > 0.002 {
                            self.blend_cov(x, y, border_col, c_bd);
                        }
                    } else if fill[3] > 0 {
                        self.blend_cov(x, y, fill, c_out);
                    }
                }
                x += 1;
            }
        }
    }

    pub(super) fn round_rect_hgrad(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        left_fill: [u8; 4],
        right_fill: [u8; 4],
        border_w: f32,
        border_col: [u8; 4],
    ) {
        let (w, h) = (x1 - x0, y1 - y0);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
        let (cx, cy, hx, hy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5, w * 0.5, h * 0.5);
        let ix0 = (x0 - 1.0).floor().max(0.0) as i32;
        let iy0 = (y0 - 1.0).floor().max(0.0) as i32;
        let ix1 = (x1 + 1.0).ceil().min(self.width as f32) as i32;
        let iy1 = (y1 + 1.0).ceil().min(self.height as f32) as i32;
        let inset = r.max(border_w) + 2.0;
        let (core_x0, core_x1) = ((x0 + inset).ceil() as i32, (x1 - inset).floor() as i32);
        let (core_y0, core_y1) = ((y0 + inset).ceil() as i32, (y1 - inset).floor() as i32);
        let has_core = core_x0 < core_x1 && core_y0 < core_y1;

        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let in_core_y = has_core && y >= core_y0 && y < core_y1;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let t = ((px - x0) / w).clamp(0.0, 1.0);
                let fill = lerp_rgba(left_fill, right_fill, t);
                if in_core_y && x >= core_x0 && x < core_x1 {
                    self.blend_px(x, y, fill);
                    continue;
                }
                let d = sd_round_rect(px, py, cx, cy, hx, hy, r);
                if d < 0.5 {
                    let c_out = (0.5 - d).clamp(0.0, 1.0);
                    if border_w > 0.0 && border_col[3] > 0 {
                        let c_in = (0.5 - (d + border_w)).clamp(0.0, 1.0);
                        if c_in > 0.002 {
                            self.blend_cov(x, y, fill, c_in);
                        }
                        let c_bd = (c_out - c_in).max(0.0);
                        if c_bd > 0.002 {
                            self.blend_cov(x, y, border_col, c_bd);
                        }
                    } else {
                        self.blend_cov(x, y, fill, c_out);
                    }
                }
            }
        }
    }

    pub(super) fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, col: [u8; 4]) {
        let ix0 = (cx - r - 1.0).floor().max(0.0) as i32;
        let iy0 = (cy - r - 1.0).floor().max(0.0) as i32;
        let ix1 = (cx + r + 1.0).ceil().min(self.width as f32) as i32;
        let iy1 = (cy + r + 1.0).ceil().min(self.height as f32) as i32;
        for y in iy0..iy1 {
            let dy = (y as f32 + 0.5) - cy;
            for x in ix0..ix1 {
                let dx = (x as f32 + 0.5) - cx;
                let d = (dx * dx + dy * dy).sqrt() - r;
                if d < 0.5 {
                    self.blend_cov(x, y, col, 0.5 - d);
                }
            }
        }
    }

    pub(super) fn glow_dot(&mut self, cx: f32, cy: f32, r: f32, halo: f32, col: [u8; 4]) {
        let pad = r + halo + 1.0;
        let ix0 = (cx - pad).floor().max(0.0) as i32;
        let iy0 = (cy - pad).floor().max(0.0) as i32;
        let ix1 = (cx + pad).ceil().min(self.width as f32) as i32;
        let iy1 = (cy + pad).ceil().min(self.height as f32) as i32;
        for y in iy0..iy1 {
            let dy = (y as f32 + 0.5) - cy;
            for x in ix0..ix1 {
                let dx = (x as f32 + 0.5) - cx;
                let d = (dx * dx + dy * dy).sqrt() - r;
                if d < 0.5 {
                    self.blend_cov(x, y, col, 0.5 - d);
                } else if d < halo {
                    let t = (1.0 - d / halo).clamp(0.0, 1.0);
                    let a = (t * t * 110.0).round() as u8;
                    if a > 0 {
                        self.blend_px(x, y, [col[0], col[1], col[2], a]);
                    }
                }
            }
        }
    }

    fn fill_triangle(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), col: [u8; 4]) {
        let ix0 = (p0.0.min(p1.0).min(p2.0) - 1.5).floor().max(0.0) as i32;
        let iy0 = (p0.1.min(p1.1).min(p2.1) - 1.5).floor().max(0.0) as i32;
        let ix1 = (p0.0.max(p1.0).max(p2.0) + 1.5).ceil().min(self.width as f32) as i32;
        let iy1 = (p0.1.max(p1.1).max(p2.1) + 1.5).ceil().min(self.height as f32) as i32;
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let d = sd_triangle(px, py, p0, p1, p2);
                if d < 0.5 {
                    self.blend_cov(x, y, col, 0.5 - d);
                }
            }
        }
    }

    /// Xiaohu translucent obsidian glass panel: soft golden outer halo,
    /// obsidian charcoal glass (`alpha ~234`) with warm Xiaohu top/emblem/bottom
    /// ambient glow, and metallic brushed-gold rim border.
    fn draw_obsidian_glass_panel(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, s: f32) {
        let (w, h) = (x1 - x0, y1 - y0);
        let (cx, cy, hx, hy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5, w * 0.5, h * 0.5);
        let border_w = (1.6 * s).max(1.0);
        let halo_r = (8.5 * s).max(4.0);

        let ix0 = (x0 - halo_r - 1.0).floor().max(0.0) as i32;
        let iy0 = (y0 - halo_r - 1.0).floor().max(0.0) as i32;
        let ix1 = (x1 + halo_r + 1.0).ceil().min(self.width as f32) as i32;
        let iy1 = (y1 + halo_r + 1.0).ceil().min(self.height as f32) as i32;

        let inset = r + border_w + 2.0;
        let (core_x0, core_x1) = ((x0 + inset).ceil() as i32, (x1 - inset).floor() as i32);
        let (core_y0, core_y1) = ((y0 + inset).ceil() as i32, (y1 - inset).floor() as i32);

        let panel_fill = |px: f32, py: f32| -> [u8; 4] {
            let nx = ((px - x0) / w).clamp(0.0, 1.0);
            let ny = ((py - y0) / h).clamp(0.0, 1.0);
            let top_glow =
                (1.0 - (ny * 5.5).min(1.0)).powi(2) * (0.45 + 0.55 * (1.0 - ((nx - 0.30).abs() * 2.2).min(1.0)));
            let emb_dx = (nx - 0.08) * 3.8;
            let emb_dy = (ny - 0.05) * 6.0;
            let emb_glow = (1.0 - (emb_dx * emb_dx + emb_dy * emb_dy).min(1.0)).powi(2) * 0.65;
            let bot_glow = ((ny - 0.84) / 0.16).clamp(0.0, 1.0).powi(2) * 0.30;
            let warm = (top_glow + emb_glow + bot_glow).min(1.0);
            [
                (13.0 + warm * 24.0 + (1.0 - ny) * 3.0).min(255.0) as u8,
                (17.0 + warm * 15.0 + (1.0 - ny) * 3.0).min(255.0) as u8,
                (25.0 + warm * 4.0 + (1.0 - ny) * 4.0).min(255.0) as u8,
                234,
            ]
        };

        let border_color = |px: f32, py: f32| -> [u8; 4] {
            let nx = ((px - x0) / w).clamp(0.0, 1.0);
            let ny = ((py - y0) / h).clamp(0.0, 1.0);
            let top_edge = (1.0 - (ny * 8.0).min(1.0)).powi(2);
            let bot_edge = ((ny - 0.88) / 0.12).clamp(0.0, 1.0).powi(2);
            let top_spec = top_edge * (1.0 - ((nx - 0.50).abs() * 2.1).min(1.0)).powi(2);
            let shine = (top_edge * 0.72 + bot_edge * 0.52 + top_spec * 0.45).clamp(0.0, 1.0);
            [
                lerp_u8(172, 255, shine),
                lerp_u8(126, 214, shine),
                lerp_u8(62, 122, shine),
                lerp_u8(182, 248, shine),
            ]
        };

        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let ny = ((py - y0) / h).clamp(0.0, 1.0);
            let in_core_y = y >= core_y0 && y < core_y1;
            let row = (y * self.width) as usize;
            if in_core_y && ny > 0.22 && ny < 0.84 {
                let lift = (1.0 - ny) * 3.0;
                let flat = [(13.0 + lift) as u8, (17.0 + lift) as u8, (25.0 + (1.0 - ny) * 4.0) as u8, 234];
                let mut x = ix0;
                while x < ix1 {
                    if x == core_x0 && core_x0 < core_x1 {
                        self.pixels[row + core_x0 as usize..row + core_x1 as usize].fill(flat);
                        x = core_x1;
                        continue;
                    }
                    let px = x as f32 + 0.5;
                    let d = sd_round_rect(px, py, cx, cy, hx, hy, r);
                    if d <= halo_r {
                        if d > 0.5 {
                            let t = (1.0 - d / halo_r).clamp(0.0, 1.0);
                            let a = (t * t * 20.0).round() as u8;
                            if a > 0 {
                                self.blend_px(x, y, [248, 174, 52, a]);
                            }
                        } else {
                            let c_out = (0.5 - d).clamp(0.0, 1.0);
                            let c_in = (0.5 - (d + border_w)).clamp(0.0, 1.0);
                            if c_in > 0.002 {
                                self.blend_cov(x, y, flat, c_in);
                            }
                            let c_bd = (c_out - c_in).max(0.0);
                            if c_bd > 0.002 {
                                self.blend_cov(x, y, border_color(px, py), c_bd);
                            }
                        }
                    }
                    x += 1;
                }
                continue;
            }
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                if in_core_y && x >= core_x0 && x < core_x1 {
                    self.pixels[row + x as usize] = panel_fill(px, py);
                    continue;
                }
                let d = sd_round_rect(px, py, cx, cy, hx, hy, r);
                if d > halo_r {
                    continue;
                }
                if d > 0.5 {
                    let t = (1.0 - d / halo_r).clamp(0.0, 1.0);
                    let nx = ((px - x0) / w).clamp(0.0, 1.0);
                    let boost = if ny < 0.10 {
                        0.85 + 0.70 * (1.0 - ((nx - 0.50).abs() * 2.1).min(1.0)).powi(2)
                    } else if ny > 0.90 {
                        0.75 + 0.45 * (1.0 - ((nx - 0.50).abs() * 2.0).min(1.0))
                    } else {
                        0.45
                    };
                    let a = (t * t * 48.0 * boost).round().clamp(0.0, 88.0) as u8;
                    if a > 0 {
                        self.blend_px(x, y, [252, 184, 62, a]);
                    }
                    continue;
                }
                let c_out = (0.5 - d).clamp(0.0, 1.0);
                let c_in = (0.5 - (d + border_w)).clamp(0.0, 1.0);
                let fill = panel_fill(px, py);
                if c_in > 0.002 {
                    self.blend_cov(x, y, fill, c_in);
                }
                let c_bd = (c_out - c_in).max(0.0);
                if c_bd > 0.002 {
                    self.blend_cov(x, y, border_color(px, py), c_bd);
                }
            }
        }
    }

    /// Geometric Xiaohu V-wing amber emblem for the header bar.
    pub(super) fn draw_xiaohu_emblem(&mut self, cx: f32, cy: f32, s: f32) {
        self.glow_dot(cx, cy, 3.5 * s, 16.0 * s, [248, 174, 36, 92]);
        let gold_hi = [255, 218, 104, 255];
        let gold_mid = [250, 176, 34, 255];
        let gold_deep = [234, 138, 18, 255];

        let apex_l = (cx - 2.0 * s, cy + 7.6 * s);
        let apex_r = (cx + 2.0 * s, cy + 7.6 * s);
        let notch = (cx, cy + 1.6 * s);

        let l_out = (cx - 11.5 * s, cy - 6.8 * s);
        let l_in = (cx - 5.6 * s, cy - 6.8 * s);
        self.fill_triangle(l_out, l_in, notch, gold_mid);
        self.fill_triangle(l_out, notch, apex_l, gold_deep);
        self.fill_triangle(apex_l, notch, apex_r, gold_mid);

        let r_out = (cx + 11.5 * s, cy - 6.8 * s);
        let r_in = (cx + 5.6 * s, cy - 6.8 * s);
        self.fill_triangle(r_out, r_in, notch, gold_hi);
        self.fill_triangle(r_out, notch, apex_r, gold_mid);

        self.fill_triangle(
            (cx - 2.8 * s, cy - 6.8 * s),
            (cx + 2.8 * s, cy - 6.8 * s),
            (cx, cy - 2.8 * s),
            gold_hi,
        );
    }

    /// Glowing emerald (ON) or obsidian slate (OFF) rounded toggle switch.
    fn draw_toggle_switch(&mut self, x0: f32, cy: f32, s: f32, on: bool) {
        let w = 34.0 * s;
        let h = 16.0 * s;
        let r = h * 0.5;
        let y0 = cy - r;
        let y1 = cy + r;
        let x1 = x0 + w;

        if on {
            self.round_rect(
                x0 - 2.0 * s,
                y0 - 2.0 * s,
                x1 + 2.0 * s,
                y1 + 2.0 * s,
                r + 2.0 * s,
                [34, 212, 102, 52],
                0.0,
                [0; 4],
            );
            self.round_rect_hgrad(
                x0,
                y0,
                x1,
                y1,
                r,
                [24, 178, 84, 255],
                [52, 228, 118, 255],
                (1.1 * s).max(1.0),
                [112, 248, 162, 225],
            );
            let knob_x = x1 - r;
            self.fill_circle(knob_x, cy + 0.6 * s, r - 2.2 * s, [12, 48, 24, 115]);
            self.fill_circle(knob_x, cy, r - 2.4 * s, [252, 254, 255, 255]);
        } else {
            self.round_rect(
                x0,
                y0,
                x1,
                y1,
                r,
                [24, 30, 42, 245],
                (1.1 * s).max(1.0),
                [84, 96, 118, 220],
            );
            let knob_x = x0 + r;
            self.fill_circle(knob_x, cy + 0.6 * s, r - 2.2 * s, [8, 10, 16, 125]);
            self.fill_circle(knob_x, cy, r - 2.5 * s, [176, 188, 208, 255]);
        }
    }

    /// Full-bleed Xiaohu corner obsidian + warm amber pill backdrop (zero black
    /// corners under `CopyTextureRegion`, `0.000 ms` GPU cost when menu is closed).
    pub(super) fn draw_pill_backdrop(&mut self, s: f32) {
        let (pw, ph) = (self.width, self.height);
        let border = (1.0 * s).round().max(1.0) as i32;
        let bar_w = (4.0 * s).round().max(2.0) as i32;

        for y in 0..ph {
            let t = y as f32 / ph.max(1) as f32;
            let col = lerp_rgba([20, 25, 36, 255], [11, 15, 23, 255], t);
            self.fill_rect(0, y, pw, y + 1, col);
        }
        // Subtle warm amber top-left inner sheen beside the amber bar.
        let sheen_w = (44.0 * s).round() as i32;
        for x in bar_w..(bar_w + sheen_w).min(pw) {
            let t = 1.0 - (x - bar_w) as f32 / sheen_w.max(1) as f32;
            let a = (t * t * 38.0).round() as u8;
            if a > 0 {
                self.fill_rect(x, 0, x + 1, ph, [245, 168, 36, a]);
            }
        }
        // Hairline borders + amber top sheen.
        self.fill_rect(bar_w, 0, pw, border, BORDER_SLATE);
        let top_sheen = (54.0 * s).round() as i32;
        for x in bar_w..(bar_w + top_sheen).min(pw) {
            let t = 1.0 - (x - bar_w) as f32 / top_sheen.max(1) as f32;
            let a = (t * 175.0).round() as u8;
            if a > 0 {
                self.fill_rect(x, 0, x + 1, border, [252, 188, 56, a]);
            }
        }
        self.fill_rect(bar_w, ph - border, pw, ph, BORDER_SLATE);
        self.fill_rect(pw - border, 0, pw, ph, [72, 84, 108, 240]);
        // Glowing warm amber left bar.
        for y in 0..ph {
            let t = y as f32 / ph.max(1) as f32;
            let bar_col = lerp_rgba([255, 200, 68, 255], [238, 150, 14, 255], t);
            self.fill_rect(0, y, bar_w, y + 1, bar_col);
        }
    }

    /// Full-bleed obsidian + amber corner/top telemetry card backdrop.
    fn draw_card_backdrop(&mut self, s: f32) {
        let (pw, ph) = (self.width, self.height);
        let border = (1.0 * s).round().max(1.0) as i32;
        let bar_w = (3.0 * s).round().max(2.0) as i32;
        for y in 0..ph {
            let t = y as f32 / ph.max(1) as f32;
            let col = lerp_rgba([18, 22, 32, 255], [11, 14, 21, 255], t);
            self.fill_rect(0, y, pw, y + 1, col);
        }
        self.fill_rect(0, 0, pw, border, [186, 134, 52, 230]);
        self.fill_rect(0, ph - border, pw, ph, BORDER_SLATE);
        self.fill_rect(pw - border, 0, pw, ph, BORDER_SLATE);
        for y in 0..ph {
            let t = y as f32 / ph.max(1) as f32;
            let bar_col = lerp_rgba([255, 198, 66, 255], [226, 142, 22, 255], t);
            self.fill_rect(0, y, bar_w, y + 1, bar_col);
        }
    }
}

/// Draws `panel` using Xiaohu's obsidian + amber glass styling.
fn raster(panel: &Panel, look: Look) -> Picture {
    let (w, h) = size(panel, &look);
    let px = |v: u32| look.px(v);
    let (width, height) = (px(w).max(1), px(h).max(1));
    let one = px(1).max(1) as i32;
    let init = if look.glass { [0, 0, 0, 0] } else { BACKGROUND };
    let mut pixels = vec![init; (width * height) as usize];
    let mut c = Canvas {
        pixels: &mut pixels,
        width: width as i32,
        height: height as i32,
    };

    if look.glass {
        let pad = px(look.halo_pad) as f32;
        c.draw_obsidian_glass_panel(
            pad,
            pad,
            width as f32 - pad,
            height as f32 - pad,
            13.0 * look.scale,
            look.scale,
        );
    } else if look.pill {
        c.draw_pill_backdrop(look.scale);
    } else {
        c.draw_card_backdrop(look.scale);
    }

    let content_x0 = look.halo_pad + look.margin + if look.pill { 4 } else { 0 };
    let inner_l = px(look.halo_pad + 2) as i32;
    let inner_r = width as i32 - px(look.halo_pad + 2) as i32;

    let mut y = top(panel, &look);
    // Deferred text draws: (column, top_logical, big, text, rgb, bold, x_offset_px)
    let mut texts: Vec<(u32, u32, u32, &str, [u8; 3], bool, i32)> = Vec::new();

    for row in &panel.rows {
        let rh = row_height(&row.band, &look);
        let (y0, y1) = (px(y) as i32, px(y + rh) as i32);
        let rcy = (y0 + y1) as f32 * 0.5;
        let mut title_x_shift = 0i32;

        match &row.band {
            Band::Title => {
                // Header hairline separator + Xiaohu geometric V-wing emblem on the left.
                c.fill_rect(inner_l + px(8) as i32, y1 - one, inner_r - px(8) as i32, y1, [74, 86, 110, 175]);
                let emb_cx = px(look.halo_pad + look.margin) as f32 + 12.0 * look.scale;
                c.draw_xiaohu_emblem(emb_cx, rcy, look.scale);
                title_x_shift = (24.0 * look.scale).round() as i32;
            }
            Band::Section => {
                let lx = px(content_x0) as i32;
                let rx = width as i32 - px(look.halo_pad + look.margin) as i32;
                let bar_w = (3.0 * look.scale).round().max(2.0) as i32;
                c.fill_rect(lx, y0 + px(5) as i32, lx + bar_w, y1 - px(5) as i32, [248, 178, 46, 255]);
                c.fill_rect(lx, y1 - one, rx, y1, AMBER_RULE);
            }
            Band::Selected => {
                let lx = px(look.halo_pad + look.margin / 2) as f32;
                let rx = width as f32 - px(look.halo_pad + look.margin / 2) as f32;
                c.round_rect_hgrad(
                    lx,
                    (y0 + one) as f32,
                    rx,
                    (y1 - one) as f32,
                    6.5 * look.scale,
                    [62, 45, 22, 238],
                    [34, 28, 22, 226],
                    (1.35 * look.scale).max(1.0),
                    [248, 174, 44, 255],
                );
            }
            Band::Toggle { selected, on, toggle_col } => {
                if *selected {
                    let lx = px(look.halo_pad + look.margin / 2) as f32;
                    let rx = width as f32 - px(look.halo_pad + look.margin / 2) as f32;
                    c.round_rect_hgrad(
                        lx,
                        (y0 + one) as f32,
                        rx,
                        (y1 - one) as f32,
                        6.5 * look.scale,
                        [62, 45, 22, 238],
                        [34, 28, 22, 226],
                        (1.35 * look.scale).max(1.0),
                        [248, 174, 44, 255],
                    );
                }
                let tx = px(content_x0 + u32::from(*toggle_col) * CELL_W) as f32;
                c.draw_toggle_switch(tx, rcy, look.scale, *on);
            }
            Band::Pill => {
                // Vertical separator before `FG:` if present.
                for span in &row.spans {
                    if span.text.starts_with("FG:") && span.column >= 2 {
                        let sep_x = px(content_x0 + u32::from(span.column) * CELL_W - CELL_W / 2) as i32;
                        let pad = px(6) as i32;
                        c.fill_rect(sep_x, y0 + pad, sep_x + one, (y1 - pad).max(y0 + pad + 1), [76, 90, 114, 215]);
                    }
                }
            }
            Band::Notice { amber } => {
                let lx = px(look.halo_pad + look.margin / 2) as f32;
                let rx = width as f32 - px(look.halo_pad + look.margin / 2) as f32;
                let (fill, border) = if *amber {
                    ([46, 34, 16, 215], [220, 158, 48, 210])
                } else {
                    ([18, 25, 38, 210], [66, 82, 110, 185])
                };
                c.round_rect(
                    lx,
                    (y0 + one) as f32,
                    rx,
                    (y1 - one) as f32,
                    5.5 * look.scale,
                    fill,
                    (1.0 * look.scale).max(1.0),
                    border,
                );
            }
            Band::Footer => {
                let lx = px(look.halo_pad + look.margin) as i32;
                let rx = width as i32 - px(look.halo_pad + look.margin) as i32;
                c.fill_rect(lx, y0, rx, y0 + one, [58, 68, 88, 165]);
            }
            Band::Rule => {
                let line = px(y + rh / 2) as i32;
                let lx = px(look.halo_pad + look.margin) as i32;
                let rx = width as i32 - px(look.halo_pad + look.margin) as i32;
                c.fill_rect(lx, line, rx, line + one, RULE_COL);
            }
            Band::Bars(bars) => {
                let (left, right) = (content_x0, w - look.halo_pad - look.margin);
                let base = y + rh - 1;
                c.fill_rect(px(left) as i32, px(base) as i32, px(right) as i32, y1, RULE_COL);
                let shown = bars.len().min(((right - left) / 3) as usize);
                let mut x = right - shown as u32 * 3;
                for &(tall, tone_of) in &bars[bars.len() - shown..] {
                    let bar = (u32::from(tall) * (rh - 2) / 255).max(u32::from(tall > 0));
                    let rgb = tone(tone_of);
                    c.fill_rect(
                        px(x) as i32,
                        px(base - bar) as i32,
                        px(x + 2) as i32,
                        px(base) as i32,
                        [rgb[0], rgb[1], rgb[2], 255],
                    );
                    x += 3;
                }
                y += rh;
                continue;
            }
            Band::Meter { parts, mark, thick } => {
                let (left, right) = (px(content_x0) as i32, px(w - look.halo_pad - look.margin) as i32);
                let (mtop, mbot) = (px(y + 1) as i32, px(y + 1 + u32::from(*thick)) as i32);
                let mbot = mbot.max(mtop + 1);
                c.fill_rect(left, mtop, right, mbot, RULE_COL);
                let span_w = (right - left).max(1) as u64;
                let along = |at: u64| left + (at * span_w / u64::from(u16::MAX)) as i32;
                let mut at = 0u64;
                for &(len, colour) in parts {
                    let next = (at + u64::from(len)).min(u64::from(u16::MAX));
                    c.fill_rect(along(at), mtop, along(next), mbot, [colour[0], colour[1], colour[2], 255]);
                    at = next;
                }
                if let Some(mark) = mark {
                    let x = along(u64::from(*mark)).min(right - one);
                    c.fill_rect(x, y0, x + one, y1, MARK);
                }
                y += rh;
                continue;
            }
            Band::Plain | Band::Head => {}
        }

        let head = row.band == Band::Head;
        let first = y + rh.saturating_sub(GLYPH_H * if head { 2 } else { 1 }) / 2;
        for (n, span) in row.spans.iter().enumerate() {
            let (big, at) = match (head, n) {
                (true, 0) => (2, first),
                (true, _) => (1, first + 14),
                (false, _) => (1, first),
            };
            let shift = if matches!(row.band, Band::Title) && n == 0 {
                title_x_shift
            } else {
                0
            };
            let bold = is_bold_tone(span.tone, &row.band);
            texts.push((u32::from(span.column), at, big, span.text.as_str(), tone(span.tone), bold, shift));
        }
        y += rh;
    }

    let is_zh_tw = xiaohu_core::i18n::language() == "zh-TW";
    for (column, top_y, big, text, colour, bold, x_shift) in texts {
        let mut col = column;
        for ch in text.chars() {
            let cw = xiaohu_core::i18n::char_width(ch) as u32 * big;
            if col + cw > u32::from(panel.columns) {
                break;
            }
            if ch == ' ' {
                col += cw;
                continue;
            }
            let left = content_x0 + col * CELL_W;
            let x0 = (px(left) as i32 + x_shift).max(0) as u32;
            let y0 = px(top_y);
            let cell_w_px = px(cw * CELL_W).max(1);
            let cell_h_px = px(GLYPH_H * big).max(1);

            let mask = if ch.is_ascii() {
                font::rasterize_ascii(ch, cell_w_px, cell_h_px, bold)
            } else {
                font::rasterize_unicode(ch, cell_w_px, cell_h_px, is_zh_tw)
            };

            if let Some(mask) = mask {
                let x1 = (x0 + cell_w_px).min(width);
                let y1 = (y0 + cell_h_px).min(height);
                for py in y0..y1 {
                    let my = (py - y0) as usize;
                    for px_i in x0..x1 {
                        let mx = (px_i - x0) as usize;
                        let alpha = mask[my * cell_w_px as usize + mx];
                        if alpha > 0 {
                            c.blend_px(px_i as i32, py as i32, [colour[0], colour[1], colour[2], alpha]);
                        }
                    }
                }
            } else if ch.is_ascii() {
                // Fallback to built-in Scale2x bitmap font when GDI is unavailable.
                let glyph = font::glyph(ch);
                let g_left = left + big;
                let k = look.scale * big as f32;
                let gx0 = (px(g_left) as i32 + x_shift).max(0) as u32;
                let gx1 = ((px(g_left + glyph[0].len() as u32 * big) as i32 + x_shift).max(0) as u32).min(width);
                let gy1 = px(top_y + GLYPH_H * big).min(height);
                raster_bitmap_glyph(&mut c, &glyph, gx0, gx1, y0, gy1, k, colour);
            }
            col += cw;
        }
    }

    Picture {
        width,
        height,
        pixels,
        alpha_blend: look.glass,
    }
}

/// Rasterises one 10x18 bitmap fallback glyph onto `c` over `[gx0, gx1) x [y0, gy1)`.
///
/// Each row of the glyph covers the same source columns. Compute their bounds
/// once, in strips so even a large heading needs no heap space, and copy solid
/// (`cover == 1.0`) pixels directly.
fn raster_bitmap_glyph(
    c: &mut Canvas<'_>,
    glyph: &[[bool; 10]; 18],
    gx0: u32,
    gx1: u32,
    y0: u32,
    gy1: u32,
    k: f32,
    colour: [u8; 3],
) {
    const STRIP: usize = 16;
    let width = c.width.max(0) as u32;
    let height = c.height.max(0) as u32;
    let gx1 = gx1.min(width);
    let gy1 = gy1.min(height);
    let solid = [colour[0], colour[1], colour[2], 255];
    for strip_left in (gx0..gx1).step_by(STRIP) {
        let mut columns = [(0.0f32, 0.0f32, 0usize, 0usize); STRIP];
        let strip_end = (strip_left + STRIP as u32).min(gx1);
        for (px_i, bounds) in (strip_left..strip_end).zip(&mut columns) {
            let (u0, u1) = ((px_i - gx0) as f32 / k, (px_i + 1 - gx0) as f32 / k);
            *bounds = (u0, u1, u0 as usize, glyph[0].len().min(u1.ceil() as usize));
        }
        let count = (strip_end - strip_left) as usize;
        for py in y0..gy1 {
            let (v0, v1) = ((py - y0) as f32 / k, (py + 1 - y0) as f32 / k);
            for (dx, &(u0, u1, from, to)) in columns[..count].iter().enumerate() {
                let mut cover = 0.0f32;
                for gy in (v0 as usize)..glyph.len().min(v1.ceil() as usize) {
                    let tall = v1.min(gy as f32 + 1.0) - v0.max(gy as f32);
                    for gx in from..to {
                        if glyph[gy][gx] {
                            cover += tall * (u1.min(gx as f32 + 1.0) - u0.max(gx as f32));
                        }
                    }
                }
                let cover = (cover / ((u1 - u0) * (v1 - v0))).clamp(0.0, 1.0);
                if cover == 1.0 {
                    let px_i = strip_left + dx as u32;
                    c.pixels[(py * width + px_i) as usize] = solid;
                } else if cover > 0.0 {
                    let px_i = strip_left + dx as u32;
                    c.blend_cov(px_i as i32, py as i32, solid, cover);
                }
            }
        }
    }
}

/// How a texel of a back buffer, or of the texture the menu is blended from, is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Texel {
    Rgba8,
    Bgra8,
    Rgb10a2,
    /// As `Rgb10a2` on an HDR10 swap chain: PQ codes in BT.2020 primaries, white at the
    /// interface's paper white ([`PqColours`]).
    Pq10,
    /// The codes of `Pq10` in 16 bits a channel, with the whole alpha: only a
    /// texture the menu is blended from ([`Texel::glass`]).
    Pq16,
    /// Four half floats; the colours are made linear.
    Rgba16f,
}

impl Texel {
    pub(crate) fn bytes(self) -> usize {
        if matches!(self, Texel::Rgba16f | Texel::Pq16) { 8 } else { 4 }
    }

    /// How the texture is laid out that the menu is blended from onto a back
    /// buffer of this layout. Two bits of alpha make its shadow (1 to 92 of
    /// 255) a dark box a third opaque, and its glass (238) two thirds.
    fn glass(self, whole_alpha: bool) -> Texel {
        match self {
            Texel::Rgb10a2 if whole_alpha => Texel::Rgba8,
            Texel::Pq10 if whole_alpha => Texel::Pq16,
            same => same,
        }
    }
}

/// An f32 in [0, 1] as an IEEE half (normal values and zero only).
fn half(v: f32) -> u16 {
    if v <= 0.0 {
        return 0;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    if exp <= 0 {
        return 0;
    }
    ((exp as u16) << 10) | ((bits >> 13) & 0x3FF) as u16
}

/// Our 8-bit SDR colours as HDR10 codes, by the numbers `crate::planes` lays the title's
/// interface over an HDR10 picture with: gamma 2.2, BT.709 to BT.2020, white at
/// `XIAOHU_HDR_PAPER_WHITE`. The 8-bit values written as they are would be read as PQ:
/// white as 10,000 nits (so as bright as the screen goes) and mid grey as 93.
struct PqColours {
    linear: [f32; 256],
    /// The 10-bit code of a linear value `v` (1.0 = paper white) at `sqrt(v) * 4095`.
    code: Vec<u32>,
}

impl PqColours {
    const STEPS: usize = 4096;

    fn new(paper_white: f32) -> Self {
        Self {
            linear: std::array::from_fn(|i| (i as f32 / 255.0).powf(2.2)),
            code: (0..Self::STEPS)
                .map(|i| {
                    let root = i as f32 / (Self::STEPS - 1) as f32;
                    (crate::hdrshot::nits_to_pq(root * root * paper_white) * 1023.0).round() as u32
                })
                .collect(),
        }
    }

    fn rgb(&self, [r, g, b]: [u8; 3]) -> [u32; 3] {
        let [r, g, b] = [r, g, b].map(|v| self.linear[v as usize]);
        [
            0.627_403_9 * r + 0.329_283 * g + 0.043_313_1 * b,
            0.069_097_3 * r + 0.919_540_4 * g + 0.011_362_3 * b,
            0.016_391_4 * r + 0.088_013_3 * g + 0.895_595_3 * b,
        ]
        .map(|v| self.code[((v.clamp(0.0, 1.0).sqrt() * (Self::STEPS - 1) as f32).round() as usize).min(Self::STEPS - 1)])
    }
}

/// Writes `picture` into `to`, rows `pitch` bytes apart, as `texel`s.
/// When `opaque_fallback` is true, straight-alpha pixels are composited onto
/// deep obsidian `[14, 18, 26]` with alpha 255 so `CopyTextureRegion` produces
/// a clean opaque panel if hardware alpha blending is unavailable.
///
/// # Safety
/// `to` must be writable for `pitch * picture.height` bytes, and `pitch`
/// at least `picture.width * texel.bytes()`.
pub(crate) unsafe fn encode(picture: &Picture, texel: Texel, to: *mut u8, pitch: usize, opaque_fallback: bool) {
    // Each input channel is a byte. Convert its 256 possible values only once.
    static LINEAR: std::sync::LazyLock<[u16; 256]> = std::sync::LazyLock::new(|| {
        std::array::from_fn(|i| {
            let c = i as f32 / 255.0;
            half(if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) })
        })
    });
    static ALPHA: std::sync::LazyLock<[u16; 256]> =
        std::sync::LazyLock::new(|| std::array::from_fn(|i| half(i as f32 / 255.0)));
    static PQ: std::sync::LazyLock<PqColours> =
        std::sync::LazyLock::new(|| PqColours::new(crate::hdr::paper_white()));
    for y in 0..picture.height as usize {
        let row = &picture.pixels[y * picture.width as usize..(y + 1) * picture.width as usize];
        // SAFETY: inside the caller's rows.
        let out = unsafe { to.add(y * pitch) };
        for (x, &[mut r, mut g, mut b, mut a]) in row.iter().enumerate() {
            if opaque_fallback && a < 255 {
                let sa = u32::from(a);
                let inv = 255 - sa;
                r = ((u32::from(r) * sa + 14 * inv + 127) / 255) as u8;
                g = ((u32::from(g) * sa + 18 * inv + 127) / 255) as u8;
                b = ((u32::from(b) * sa + 26 * inv + 127) / 255) as u8;
                a = 255;
            }
            // SAFETY: as above; `x` is below the width.
            unsafe {
                match texel {
                    Texel::Rgba8 => out.add(4 * x).cast::<[u8; 4]>().write_unaligned([r, g, b, a]),
                    Texel::Bgra8 => out.add(4 * x).cast::<[u8; 4]>().write_unaligned([b, g, r, a]),
                    Texel::Rgb10a2 | Texel::Pq10 => {
                        let [r, g, b] = if texel == Texel::Pq10 {
                            PQ.rgb([r, g, b])
                        } else {
                            [r, g, b].map(|v| u32::from(v) * 1023 / 255)
                        };
                        let a2: u32 = if a == 0 {
                            0
                        } else if a < 96 {
                            1
                        } else if a < 245 {
                            2
                        } else {
                            3
                        };
                        let v = r | (g << 10) | (b << 20) | (a2 << 30);
                        out.add(4 * x).cast::<u32>().write_unaligned(v);
                    }
                    Texel::Pq16 => {
                        // Code / 1023 as 65535ths: the blend writes the same code again.
                        let [r, g, b] = PQ.rgb([r, g, b]).map(|v| ((v * 65535 + 511) / 1023) as u16);
                        out.add(8 * x).cast::<[u16; 4]>().write_unaligned([r, g, b, u16::from(a) * 257]);
                    }
                    Texel::Rgba16f => {
                        let linear = &*LINEAR;
                        let alpha = &*ALPHA;
                        let v = [
                            linear[r as usize],
                            linear[g as usize],
                            linear[b as usize],
                            alpha[a as usize],
                        ];
                        out.add(8 * x).cast::<[u16; 4]>().write_unaligned(v);
                    }
                }
            }
        }
    }
}

fn picture(
    place: Place,
    drawn: u64,
    draw: impl FnOnce(&Content) -> Option<(Picture, u32)>,
) -> Option<(u64, Option<(Picture, u32)>)> {
    let (number, content) = {
        let slot = SLOTS[place as usize].content.lock().unwrap_or_else(|e| e.into_inner());
        let (number, content) = slot.as_ref()?;
        if *number == drawn {
            return None;
        }
        (*number, content.clone())
    };
    // A new panel that could not be drawn supersedes the last one too.
    Some((number, draw(&content)))
}

fn squeeze(picture: Picture, fx: f32, fy: f32) -> Picture {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let nw = ((w as f32 * fx).round() as usize).clamp(1, w.max(1));
    let nh = ((h as f32 * fy).round() as usize).clamp(1, h.max(1));
    if nw == w && nh == h {
        return picture;
    }
    /// Flat packed area-filter taps along one axis: `ranges[i] = (start, end)`
    /// into `taps`, avoiding `to` separate `Vec` heap allocations per squeeze.
    fn weights(from: usize, to: usize) -> (Vec<(u32, u32)>, Vec<(u32, f32)>) {
        let step = from as f32 / to as f32;
        let mut ranges = Vec::with_capacity(to);
        let mut taps = Vec::with_capacity(to * 3);
        for i in 0..to {
            let start = taps.len() as u32;
            let (a, b) = (i as f32 * step, (i + 1) as f32 * step);
            let j0 = a.floor() as usize;
            let j1 = (b.ceil() as usize).min(from);
            for j in j0..j1 {
                let wt = ((j + 1) as f32).min(b) - (j as f32).max(a);
                if wt > 0.0 {
                    taps.push((j as u32, wt / step));
                }
            }
            ranges.push((start, taps.len() as u32));
        }
        (ranges, taps)
    }
    /// Resamples `N`-channel pixels from `w x h` to `nw x nh`, skipping any
    /// identity axis and using row-major sequential accumulation for cache locality.
    fn resample<const N: usize>(from: &[[u8; N]], (w, h): (usize, usize), (nw, nh): (usize, usize)) -> Vec<[u8; N]> {
        if nw == w {
            // Vertical-only resize: row-major sequential accumulation directly from `from`.
            let (yr, yt) = weights(h, nh);
            let mut pixels = vec![[0u8; N]; nw * nh];
            let mut row_acc = vec![[0f32; N]; nw];
            for (y, &(s, e)) in yr.iter().enumerate() {
                row_acc.fill([0f32; N]);
                for &(j, wt) in &yt[s as usize..e as usize] {
                    let src_row = &from[j as usize * nw..(j as usize + 1) * nw];
                    for (acc, p) in row_acc.iter_mut().zip(src_row.iter()) {
                        for n in 0..N {
                            acc[n] += f32::from(p[n]) * wt;
                        }
                    }
                }
                let dst_row = &mut pixels[y * nw..(y + 1) * nw];
                for (dst, acc) in dst_row.iter_mut().zip(row_acc.iter()) {
                    *dst = acc.map(|v| v.round().clamp(0.0, 255.0) as u8);
                }
            }
            return pixels;
        }
        let (xr, xt) = weights(w, nw);
        if nh == h {
            // Horizontal-only resize: write directly to output u8 pixels.
            let mut pixels = vec![[0u8; N]; nw * nh];
            for y in 0..h {
                let src_row = &from[y * w..(y + 1) * w];
                let dst_row = &mut pixels[y * nw..(y + 1) * nw];
                for (dst, &(s, e)) in dst_row.iter_mut().zip(xr.iter()) {
                    let mut sum = [0f32; N];
                    for &(j, wt) in &xt[s as usize..e as usize] {
                        let p = src_row[j as usize];
                        for n in 0..N {
                            sum[n] += f32::from(p[n]) * wt;
                        }
                    }
                    *dst = sum.map(|v| v.round().clamp(0.0, 255.0) as u8);
                }
            }
            return pixels;
        }
        // Both axes resize: horizontal into `across`, then row-major sequential vertical pass.
        let (yr, yt) = weights(h, nh);
        let mut across = vec![[0f32; N]; nw * h];
        for y in 0..h {
            let src_row = &from[y * w..(y + 1) * w];
            let mid_row = &mut across[y * nw..(y + 1) * nw];
            for (mid, &(s, e)) in mid_row.iter_mut().zip(xr.iter()) {
                let mut sum = [0f32; N];
                for &(j, wt) in &xt[s as usize..e as usize] {
                    let p = src_row[j as usize];
                    for n in 0..N {
                        sum[n] += f32::from(p[n]) * wt;
                    }
                }
                *mid = sum;
            }
        }
        let mut pixels = vec![[0u8; N]; nw * nh];
        let mut row_acc = vec![[0f32; N]; nw];
        for (y, &(s, e)) in yr.iter().enumerate() {
            row_acc.fill([0f32; N]);
            for &(j, wt) in &yt[s as usize..e as usize] {
                let mid_row = &across[j as usize * nw..(j as usize + 1) * nw];
                for (acc, p) in row_acc.iter_mut().zip(mid_row.iter()) {
                    for n in 0..N {
                        acc[n] += p[n] * wt;
                    }
                }
            }
            let dst_row = &mut pixels[y * nw..(y + 1) * nw];
            for (dst, acc) in dst_row.iter_mut().zip(row_acc.iter()) {
                *dst = acc.map(|v| v.round().clamp(0.0, 255.0) as u8);
            }
        }
        pixels
    }
    let pixels = resample(&picture.pixels, (w, h), (nw, nh));
    Picture {
        width: nw as u32,
        height: nh as u32,
        pixels,
        alpha_blend: picture.alpha_blend,
    }
}

fn squeeze_of(width: u32, height: u32) -> (u32, u32) {
    match crate::planes::aspect_viewport([width, height]) {
        Some(vp) if width > 0 && height > 0 => (
            ((vp.Width / width as f32) * 4096.0).round().clamp(256.0, 4096.0) as u32,
            ((vp.Height / height as f32) * 4096.0).round().clamp(256.0, 4096.0) as u32,
        ),
        _ => (4096, 4096),
    }
}

pub(crate) use copy::record;

/// D3D12 presentation of drawn panels:
/// - `Place::Corner` & `Place::Top`: direct `CopyTextureRegion` (`0.000 ms`, zero shaders/barriers).
/// - `Place::Middle` (F1/F10 settings menu): lazy hardware alpha-blending (`OverlayBlitter`)
///   for true translucent obsidian glass, subpixel rounded corners, and golden outer bloom.
mod copy {
    use std::sync::{Arc, Mutex};

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::{
        Band, Content, Look, PLACES, Place, SLOTS, Texel, encode, menu_ui, picture, raster, scale, size, squeeze,
        squeeze_of,
    };

    const BLIT_HLSL: &str = r#"
#define RS "DescriptorTable(SRV(t0, numDescriptors=1), visibility=SHADER_VISIBILITY_PIXEL), RootConstants(num32BitConstants=2, b0, visibility=SHADER_VISIBILITY_PIXEL)"
Texture2D<float4> hud : register(t0);
cbuffer Params : register(b0) { float2 origin; };
struct V { float4 pos : SV_Position; };
[RootSignature(RS)]
V vs(uint id : SV_VertexID) {
    V v;
    float2 uv = float2((id << 1) & 2, id & 2);
    v.pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return v;
}
[RootSignature(RS)]
float4 ps(V v) : SV_Target {
    int2 p = int2(v.pos.xy - origin);
    return hud.Load(int3(p, 0));
}
"#;

    /// What every blend onto back buffers of one format is made with.
    struct GlassPipeline {
        root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        /// The back buffer's format.
        format: DXGI_FORMAT,
    }

    /// A texture the menu is blended from, and a descriptor heap with its view
    /// alone: no view is written that a list in the air may read.
    struct GlassTexture {
        tex: ID3D12Resource,
        heap: ID3D12DescriptorHeap,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    }

    /// Everything a recorded blend uses. A command list holds no reference to
    /// any of it, so [`Held`] does until the card has run the list.
    #[allow(dead_code)]
    struct Glass {
        pipeline: Arc<GlassPipeline>,
        texture: Arc<GlassTexture>,
    }

    struct Blitter {
        pipeline: Arc<GlassPipeline>,
        /// The texture, and whether a list has filled it.
        texture: Option<(Arc<GlassTexture>, bool)>,
    }

    impl Blitter {
        fn new(device: &ID3D12Device, format: DXGI_FORMAT) -> windows::core::Result<Self> {
            use windows::core::s;
            let vs = crate::host::compile(BLIT_HLSL, s!("vs"), s!("vs_5_1"))?;
            let ps = crate::host::compile(BLIT_HLSL, s!("ps"), s!("ps_5_1"))?;
            let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            };
            let root = crate::root_sig_fallback::create_root_signature_or_text(device, &ps, BLIT_HLSL)?;
            // SAFETY: live D3D12 device, root signature, and valid compiled shader blobs.
            unsafe {
                let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    VS: code(&vs),
                    PS: code(&ps),
                    SampleMask: u32::MAX,
                    RasterizerState: D3D12_RASTERIZER_DESC {
                        FillMode: D3D12_FILL_MODE_SOLID,
                        CullMode: D3D12_CULL_MODE_NONE,
                        ..Default::default()
                    },
                    PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                    NumRenderTargets: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    ..Default::default()
                };
                desc.RTVFormats[0] = format;
                let rt = &mut desc.BlendState.RenderTarget[0];
                rt.BlendEnable = true.into();
                rt.SrcBlend = D3D12_BLEND_SRC_ALPHA;
                rt.DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
                rt.BlendOp = D3D12_BLEND_OP_ADD;
                rt.SrcBlendAlpha = D3D12_BLEND_ONE;
                rt.DestBlendAlpha = D3D12_BLEND_INV_SRC_ALPHA;
                rt.BlendOpAlpha = D3D12_BLEND_OP_ADD;
                rt.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
                let _igc = crate::intelgen::igc_lock();
                let pso: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc)?;
                crate::host::name(&pso, || "layer: the menu's picture".to_owned());
                Ok(Self { pipeline: Arc::new(GlassPipeline { root, pso, format }), texture: None })
            }
        }

        /// The texture for a picture of this size and format, and whether a
        /// list has filled it. Another size or format gets a new one.
        fn texture(
            &mut self,
            device: &ID3D12Device,
            width: u32,
            height: u32,
            format: DXGI_FORMAT,
        ) -> windows::core::Result<(Arc<GlassTexture>, bool)> {
            if let Some((texture, filled)) = &self.texture
                && (texture.width, texture.height, texture.format) == (width, height, format)
            {
                return Ok((texture.clone(), *filled));
            }
            let mut tex: Option<ID3D12Resource> = None;
            // SAFETY: live device creating a standard 2D texture for overlay
            // blending, and a heap of one descriptor for its view.
            let (tex, heap) = unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(width),
                        Height: height,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut tex,
                )?;
                let tex = tex.ok_or_else(windows::core::Error::empty)?;
                let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;
                let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(Some(&tex), Some(&view), heap.GetCPUDescriptorHandleForHeapStart());
                (tex, heap)
            };
            let texture = Arc::new(GlassTexture { tex, heap, width, height, format });
            self.texture = Some((texture.clone(), false));
            Ok((texture, false))
        }

        #[allow(clippy::too_many_arguments)]
        fn draw(
            &mut self,
            host: &crate::host::Host,
            list: &ID3D12GraphicsCommandList,
            back: &ID3D12Resource,
            upload: &ID3D12Resource,
            footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            x: u32,
            y: u32,
            need_upload: bool,
        ) -> Option<Glass> {
            let f = footprint.Footprint;
            let (texture, was_used) = self
                .texture(&host.device, f.Width, f.Height, f.Format)
                .inspect_err(|e| tracing::warn!(?e, "overlay: no texture for the glass menu, using opaque copy fallback"))
                .ok()?;
            let (tex, pipeline) = (&texture.tex, &self.pipeline);
            // SAFETY: open command list; `back` arrives & leaves in COPY_DEST.
            unsafe {
                if need_upload || !was_used {
                    let before = if was_used {
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
                    } else {
                        D3D12_RESOURCE_STATE_COMMON
                    };
                    list.ResourceBarrier(&[crate::host::transition(
                        tex,
                        before,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                    let src = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(upload),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
                    };
                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(tex),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                    list.ResourceBarrier(&[crate::host::transition(
                        tex,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    )]);
                    if let Some((_, filled)) = self.texture.as_mut() {
                        *filled = true;
                    }
                }

                list.ResourceBarrier(&[crate::host::transition(
                    back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                )]);
                let rtv = host.rtv(0, Some(back), None);
                list.OMSetRenderTargets(1, Some(&rtv), false, None);
                list.SetDescriptorHeaps(&[Some(texture.heap.clone())]);
                list.SetGraphicsRootSignature(&pipeline.root);
                list.SetPipelineState(&pipeline.pso);
                list.SetGraphicsRootDescriptorTable(0, texture.heap.GetGPUDescriptorHandleForHeapStart());
                list.SetGraphicsRoot32BitConstant(1, (x as f32).to_bits(), 0);
                list.SetGraphicsRoot32BitConstant(1, (y as f32).to_bits(), 1);
                list.IASetPrimitiveTopology(
                    windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
                );
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: x as f32,
                    TopLeftY: y as f32,
                    Width: f.Width as f32,
                    Height: f.Height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                    left: x as i32,
                    top: y as i32,
                    right: (x + f.Width) as i32,
                    bottom: (y + f.Height) as i32,
                }]);
                list.DrawInstanced(3, 1, 0, 0);
                list.ResourceBarrier(&[crate::host::transition(
                    back,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
            }
            Some(Glass { pipeline: pipeline.clone(), texture })
        }
    }

    /// Resolves the overlay placement rectangle `(x, y, w, h)` inside a
    /// backbuffer of size `(width, height)`: when cover mode centres a smaller
    /// picture inside a monitor-sized backbuffer, overlays and the F1 menu stay
    /// inside that centred picture rectangle rather than spilling into the
    /// surrounding black bars.
    pub(super) fn overlay_bounds(
        width: u32,
        height: u32,
        picture_vp: Option<D3D12_VIEWPORT>,
    ) -> (u32, u32, u32, u32) {
        let Some(vp) = picture_vp else {
            return (0, 0, width, height);
        };
        if vp.Width <= 0.0 || vp.Height <= 0.0 || width == 0 || height == 0 {
            return (0, 0, width, height);
        }
        let bx = (vp.TopLeftX.round().max(0.0) as u32).min(width);
        let by = (vp.TopLeftY.round().max(0.0) as u32).min(height);
        let bw = (vp.Width.round().max(0.0) as u32).min(width.saturating_sub(bx));
        let bh = (vp.Height.round().max(0.0) as u32).min(height.saturating_sub(by));
        if bw == 0 || bh == 0 {
            return (0, 0, width, height);
        }
        (bx, by, bw, bh)
    }

    /// A reusable upload buffer with its persistent CPU mapping.
    /// Safe to overwrite only when `Arc::strong_count == 1` (no in-flight
    /// command list on either the main queue or the frame-gen queue holds it).
    struct UploadSlot {
        resource: ID3D12Resource,
        data: *mut u8,
        capacity: u64,
    }
    // SAFETY: D3D12 resources and persistent upload mappings are free-threaded;
    // writes happen exclusively under `DRAWN` lock when `strong_count == 1`.
    unsafe impl Send for UploadSlot {}
    unsafe impl Sync for UploadSlot {}

    /// Token returned to callers (`host.rs`, `dlssfg.rs`) so their retire
    /// queues keep alive what the recorded panel uses until the GPU has
    /// finished with it: the upload buffer, and for the menu the pipeline, its
    /// root signature, the texture and the descriptor heap.
    #[allow(dead_code)]
    pub(crate) struct Held(Arc<UploadSlot>, Option<Glass>);

    /// What a panel is drawn for: the back buffer's size and format, the
    /// squeeze, the picture's rectangle in it, and the texel.
    type Output = (u32, u32, i32, (u32, u32), (u32, u32, u32, u32), Texel);

    struct Drawn {
        output: Output,
        buffer: Option<(Arc<UploadSlot>, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
        pool: Vec<Arc<UploadSlot>>,
        number: u64,
        uploaded_number: u64,
        alpha_blend: bool,
        blitter: Option<Blitter>,
        /// The back buffer format no blitter could be made or used for.
        blitter_failed: Option<DXGI_FORMAT>,
        inset: u32,
    }

    /// Pops an idle pooled slot (`Arc::strong_count == 1`) whose capacity fits
    /// `[need, max(2 * need, 64 KiB)]`, evicting idle entries outside that
    /// range so a resize cannot wedge a full pool, while leaving in-flight
    /// entries (`strong_count > 1`) intact until their GPU retirement
    /// completes. Returns `None` when a fresh upload buffer must be allocated.
    pub(super) fn pop_reusable_slot<T>(
        pool: &mut Vec<Arc<T>>,
        need: u64,
        capacity_of: impl Fn(&T) -> u64,
    ) -> Option<Arc<T>> {
        let max_fit = need.saturating_mul(2).max(64 * 1024);
        let mut picked: Option<Arc<T>> = None;
        let mut i = 0;
        while i < pool.len() {
            if Arc::strong_count(&pool[i]) == 1 {
                let cap = capacity_of(&pool[i]);
                if cap > max_fit || cap < need {
                    pool.swap_remove(i);
                    continue;
                }
                if picked.is_none() {
                    picked = Some(pool.swap_remove(i));
                    continue;
                }
            }
            i += 1;
        }
        picked
    }

    /// The place's state for `output`: as it was if it was drawn for the same,
    /// else with the panel to draw again.
    ///
    /// The blitter stays. It depends on the format alone, and while a window
    /// is resized every frame is another output: made anew, its two shaders
    /// were compiled on the presenting thread for each of them.
    fn drawn_for(drawn: &mut Option<Drawn>, output: Output) -> &mut Drawn {
        let d = drawn.get_or_insert_with(|| Drawn {
            output,
            buffer: None,
            pool: Vec::new(),
            number: 0,
            uploaded_number: 0,
            alpha_blend: false,
            blitter: None,
            blitter_failed: None,
            inset: 0,
        });
        if d.output != output {
            d.output = output;
            d.draw_again();
        }
        d
    }

    impl Drawn {
        /// Forgets the drawn panel, so that the next frame draws it again. Its
        /// upload buffer goes to the pool; a list in the air still holds it.
        fn draw_again(&mut self) {
            if let Some((old, _)) = self.buffer.take() {
                self.pool.push(old);
            }
            self.number = 0;
            self.uploaded_number = 0;
            self.alpha_blend = false;
            self.inset = 0;
        }

        /// Whether there is a blitter for back buffers of `format`, made here if not.
        fn blitter_ready(&mut self, device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
            if self.blitter_failed == Some(format) {
                return false;
            }
            if self.blitter.as_ref().is_some_and(|b| b.pipeline.format == format) {
                return true;
            }
            match Blitter::new(device, format) {
                Ok(blitter) => {
                    self.blitter = Some(blitter);
                    true
                }
                Err(e) => {
                    tracing::warn!(?e, "overlay: glass alpha-blitter unavailable, using opaque copy fallback");
                    self.blitter_failed = Some(format);
                    false
                }
            }
        }

        /// Acquires an upload slot of at least `need` bytes, reusing an idle
        /// pooled slot when available instead of calling `CreateCommittedResource`.
        fn take_slot(&mut self, host: &crate::host::Host, need: u64) -> Option<Arc<UploadSlot>> {
            if let Some((old, _)) = self.buffer.take() {
                self.pool.push(old);
            }
            let reused = pop_reusable_slot(&mut self.pool, need, |s| s.capacity);
            if self.pool.len() > 4 {
                self.pool.truncate(4);
            }
            if let Some(slot) = reused {
                return Some(slot);
            }
            let (resource, data) = host.upload_buffer(crate::hostmem::Pool::Upload, need)?;
            Some(Arc::new(UploadSlot { resource, data, capacity: need }))
        }
    }

    const CORNER_INSET: u32 = 16;

    fn corner_scale(back_height: u32) -> f32 {
        const AT_96_DPI: f32 = 0.75;
        let (dpi, client_height) = crate::host::shown_dpi().unwrap_or((96, back_height));
        let stretch = if client_height > 0 { back_height as f32 / client_height as f32 } else { 1.0 };
        ((dpi as f32 / 96.0 * AT_96_DPI * stretch * 8.0).round() / 8.0).clamp(0.5, 4.0)
    }

    /// Keep the usual eighth steps and minimum scale. Check the panel and
    /// insets as they will be rounded separately when the picture is placed.
    fn fit_corner(mut look: Look, (w, h): (u32, u32), inset: u32, (bw, bh): (u32, u32)) -> Option<(Look, u32)> {
        while look.scale >= 0.5 {
            let pad = look.px(inset);
            if look.px(w) + 2 * pad <= bw && look.px(h) + 2 * pad <= bh {
                return Some((look, pad));
            }
            look.scale -= 0.125;
        }
        None
    }

    static DRAWN: [Mutex<Option<Drawn>>; 4] = [const { Mutex::new(None) }; 4];

    pub(super) fn texel(format: DXGI_FORMAT, hdr10: bool) -> Option<Texel> {
        Some(match format {
            DXGI_FORMAT_R10G10B10A2_UNORM if hdr10 => Texel::Pq10,
            DXGI_FORMAT_R8G8B8A8_UNORM => Texel::Rgba8,
            DXGI_FORMAT_B8G8R8A8_UNORM => Texel::Bgra8,
            DXGI_FORMAT_R10G10B10A2_UNORM => Texel::Rgb10a2,
            DXGI_FORMAT_R16G16B16A16_FLOAT => Texel::Rgba16f,
            _ => return None,
        })
    }

    /// The layout and format of the texture the menu is blended from onto a
    /// back buffer of `texel` and `format`.
    fn glass_layout(texel: Texel, format: DXGI_FORMAT, whole_alpha: bool) -> (Texel, DXGI_FORMAT) {
        let glass = texel.glass(whole_alpha);
        let format = match glass {
            same if same == texel => format,
            Texel::Pq16 => DXGI_FORMAT_R16G16B16A16_UNORM,
            _ => DXGI_FORMAT_R8G8B8A8_UNORM,
        };
        (glass, format)
    }

    pub(crate) fn record(
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
    ) -> Option<Vec<Held>> {
        let texel = texel(format, crate::hdr::hdr_active())?;
        let mut buffers = Vec::new();
        let mut occupied: Vec<(u32, u32, u32, u32)> = Vec::new();
        for &place in &PLACES {
            if !SLOTS[place as usize].shown.load(std::sync::atomic::Ordering::Acquire) {
                continue;
            }
            if place == Place::Notice {
                let expired = super::NOTICE_DEADLINE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some_and(|until| std::time::Instant::now() >= until);
                if expired {
                    super::hide_notice();
                    continue;
                }
            }
            if let Some((resources, rect)) =
                record_one(host, list, back, format, texel, width, height, place, &occupied)
            {
                if matches!(place, Place::Corner | Place::Top) {
                    occupied.push(rect);
                }
                buffers.push(resources);
            }
        }
        (!buffers.is_empty()).then_some(buffers)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_one(
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        texel: Texel,
        width: u32,
        height: u32,
        place: Place,
        occupied: &[(u32, u32, u32, u32)],
    ) -> Option<(Held, (u32, u32, u32, u32))> {
        let mut drawn = DRAWN[place as usize].lock().unwrap_or_else(|e| e.into_inner());
        let sq = squeeze_of(width, height);
        let bounds = overlay_bounds(width, height, crate::planes::picture_viewport([width, height]));
        let (bx, by, bw, bh) = bounds;
        let output = (width, height, format.0, sq, bounds, texel);
        let d = drawn_for(&mut drawn, output);

        let (fx, fy) = (sq.0 as f32 / 4096.0, sq.1 as f32 / 4096.0);
        let draw = |content: &Content| {
            let (picture, inset) = match (place, content) {
                (Place::Middle, Content::Menu(view)) => (menu_ui::raster_menu(view, bw, bh), 0),
                (Place::Middle, Content::Grid(panel)) => {
                    let s = scale(panel, bw, bh);
                    (s > 0).then_some(())?;
                    (raster(panel, Look::menu(s)), 0)
                }
                (Place::Corner | Place::Top, Content::Grid(panel)) => {
                    let is_pill = panel.rows.iter().any(|r| matches!(r.band, Band::Pill));
                    let look = Look::corner(corner_scale(height), is_pill);
                    let (w, h) = size(panel, &look);
                    let inset_logical = if is_pill { 12 } else { CORNER_INSET };
                    let (look, inset) = fit_corner(look, (w, h), inset_logical, (bw, bh))?;
                    (raster(panel, look), inset)
                }
                (Place::Notice, Content::Notice(text)) => {
                    let pic = menu_ui::raster_notice(text, bw, bh);
                    let inset = (14.0 * menu_ui::menu_scale(bw, bh)).round().max(8.0) as u32;
                    (pic.width + 2 * inset <= bw && pic.height + 2 * inset <= bh).then_some(())?;
                    (pic, inset)
                }
                _ => return None,
            };
            Some((squeeze(picture, fx, fy), inset))
        };

        if let Some((number, result)) = picture(place, d.number, draw) {
            let Some((picture, inset)) = result else {
                d.draw_again();
                d.number = number;
                return None;
            };
            // Lazily initialize alpha-blitter ONLY for Place::Middle (settings menu).
            let use_blitter = picture.alpha_blend && d.blitter_ready(&host.device, format);
            let (texel, format) = if use_blitter {
                glass_layout(texel, format, super::menu_whole_alpha())
            } else {
                (texel, format)
            };

            let pitch = (picture.width as u64 * texel.bytes() as u64)
                .next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT));
            let slot = d.take_slot(host, pitch * u64::from(picture.height))?;
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: picture.width,
                    Height: picture.height,
                    Depth: 1,
                    RowPitch: pitch as u32,
                },
            };
            // SAFETY: exclusively owned upload buffer sized `pitch * height`, unused yet.
            unsafe { encode(&picture, texel, slot.data, pitch as usize, !use_blitter) };
            d.buffer = Some((slot, footprint));
            d.number = number;
            d.alpha_blend = use_blitter;
            d.inset = inset;
        }

        let (buffer, footprint) = d.buffer.as_ref()?;
        let f = footprint.Footprint;
        let inset = d.inset;
        if f.Width + inset > bw || f.Height + inset > bh {
            return None;
        }
        let (x, y) = match place {
            Place::Middle => (bx + (bw - f.Width) / 2, by + (bh - f.Height) / 2),
            Place::Corner => (bx + inset, by + inset),
            Place::Top => (bx + (bw - f.Width) / 2, by + inset),
            Place::Notice => {
                let x = bx + (bw - f.Width) / 2;
                let gap = inset.max(8);
                let mut y = by + inset;
                for &(ox, oy, ow, oh) in occupied {
                    if ox < x + f.Width + gap && ox + ow + gap > x {
                        y = y.max(oy + oh + gap);
                    }
                }
                let y = y.min(by + bh.saturating_sub(f.Height + inset));
                (x, y)
            }
        };
        let rect = (x, y, f.Width, f.Height);
        if place == Place::Middle {
            let part = |v: u32, of: u32| v as f32 / of.max(1) as f32;
            let at = [part(x, width), part(y, height), part(f.Width, width), part(f.Height, height)];
            *super::MENU_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
        }

        if d.alpha_blend {
            let need_upload = d.uploaded_number != d.number;
            let upload_buf = buffer.resource.clone();
            let fp = *footprint;
            let glass =
                d.blitter.as_mut().and_then(|b| b.draw(host, list, back, &upload_buf, &fp, x, y, need_upload));
            let Some(glass) = glass else {
                // What is in the buffer is meant for the blend, not for a
                // copy: from the next frame on it is drawn for one.
                d.blitter_failed = Some(format);
                d.draw_again();
                return None;
            };
            d.uploaded_number = d.number;
            return Some((Held(buffer.clone(), Some(glass)), rect));
        }

        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&buffer.resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(back) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: open list; back buffer is COPY_DEST and holds the footprint at (x, y).
        unsafe { list.CopyTextureRegion(&to, x, y, 0, &from, None) };
        Some((Held(buffer.clone(), None), rect))
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Weak;

        use super::super::Picture;
        use super::*;

        #[test]
        fn a_low_memory_warning_fits_the_same_output_as_the_last_readings() {
            let look = Look::corner(1.125, false);
            let fit = |w, h| fit_corner(look, (w, h), CORNER_INSET, (1280, 720));
            assert_eq!(fit(500, 583), Some((look, 18)));
            let (smaller, inset) = fit(500, 583 + 68).unwrap();
            assert_eq!((smaller.scale, inset), (1.0, 16));
            assert!(smaller.px(651) + 2 * inset <= 720);
            assert_eq!(fit(1200, 583).unwrap().0.scale, 1.0);
            assert!(fit(500, 1500).is_none());
        }

        fn warp_device() -> Option<ID3D12Device> {
            use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
            use windows::Win32::Graphics::Dxgi::{
                CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
            };
            let mut device: Option<ID3D12Device> = None;
            // SAFETY: plain WARP D3D12 device creation for unit tests.
            unsafe {
                let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
                let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().ok()?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
            }
            device
        }

        #[test]
        fn a_resize_keeps_the_blitter_and_a_list_in_the_air_what_it_reads() {
            const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
            const OTHER: DXGI_FORMAT = DXGI_FORMAT_R10G10B10A2_UNORM;
            // Declared first: the device's objects go before the lock does.
            let _warp_lock = crate::warp_test_lock();
            let Some(device) = warp_device() else {
                return;
            };
            let output = |squeeze: u32, format: DXGI_FORMAT| -> Output {
                (1920, 1080, format.0, (4096, squeeze), (0, 0, 1920, 1080), Texel::Rgba8)
            };
            let mut drawn: Option<Drawn> = None;

            // A frame with the menu, its list sent and not yet run.
            let d = drawn_for(&mut drawn, output(4096, FORMAT));
            assert!(d.blitter_ready(&device, FORMAT));
            (d.number, d.uploaded_number) = (7, 7);
            let blitter = d.blitter.as_mut().expect("made above");
            let (texture, filled) = blitter.texture(&device, 64, 32, FORMAT).expect("texture");
            assert!(!filled);
            let pipeline = Arc::downgrade(&blitter.pipeline);
            let read: Weak<GlassTexture> = Arc::downgrade(&texture);
            let upload =
                Arc::new(UploadSlot { resource: texture.tex.clone(), data: std::ptr::null_mut(), capacity: 0 });
            let held = Held(upload, Some(Glass { pipeline: blitter.pipeline.clone(), texture }));

            // The same output changes nothing.
            assert_eq!(drawn_for(&mut drawn, output(4096, FORMAT)).number, 7);

            // The window's shape changes: the panel is drawn again, with the same pipeline.
            let d = drawn_for(&mut drawn, output(4000, FORMAT));
            assert_eq!((d.number, d.uploaded_number), (0, 0));
            assert!(d.blitter_ready(&device, FORMAT));
            let blitter = d.blitter.as_mut().expect("kept");
            assert!(std::ptr::eq(Arc::as_ptr(&blitter.pipeline), pipeline.as_ptr()), "not made anew");
            let (next, filled) = blitter.texture(&device, 64, 31, FORMAT).expect("texture");
            assert!(!filled && !std::ptr::eq(Arc::as_ptr(&next), read.as_ptr()));
            assert!(read.upgrade().is_some(), "the list in the air reads the first texture through its own heap");

            // Another format takes another pipeline; the list in the air still has its own.
            let d = drawn_for(&mut drawn, output(4000, OTHER));
            assert!(d.blitter_ready(&device, OTHER));
            assert!(pipeline.upgrade().is_some());

            // The card has run it.
            drop(held);
            assert!(pipeline.upgrade().is_none() && read.upgrade().is_none());
        }

        #[test]
        fn a_format_that_made_no_blitter_is_not_tried_at_every_size() {
            let mut drawn: Option<Drawn> = None;
            let output = |width: u32| -> Output { (width, 1080, 0, (4096, 4096), (0, 0, width, 1080), Texel::Rgba8) };
            drawn_for(&mut drawn, output(1920)).blitter_failed = Some(DXGI_FORMAT_R8G8B8A8_UNORM);
            assert_eq!(drawn_for(&mut drawn, output(1900)).blitter_failed, Some(DXGI_FORMAT_R8G8B8A8_UNORM));
        }

        #[test]
        fn the_menu_keeps_its_alpha_and_colours_on_ten_bit_back_buffers() {
            const TEN: DXGI_FORMAT = DXGI_FORMAT_R10G10B10A2_UNORM;
            assert_eq!(glass_layout(Texel::Rgb10a2, TEN, true), (Texel::Rgba8, DXGI_FORMAT_R8G8B8A8_UNORM));
            assert_eq!(glass_layout(Texel::Pq10, TEN, true), (Texel::Pq16, DXGI_FORMAT_R16G16B16A16_UNORM));
            for (texel, format) in [
                (Texel::Rgba8, DXGI_FORMAT_R8G8B8A8_UNORM),
                (Texel::Bgra8, DXGI_FORMAT_B8G8R8A8_UNORM),
                (Texel::Rgba16f, DXGI_FORMAT_R16G16B16A16_FLOAT),
            ] {
                assert_eq!(glass_layout(texel, format, true), (texel, format));
            }
            assert_eq!(glass_layout(Texel::Pq10, TEN, false), (Texel::Pq10, TEN));

            let picture = Picture {
                width: 256,
                height: 1,
                pixels: (0..=255u8).map(|a| [a, 255 - a, a.wrapping_mul(7), a]).collect(),
                alpha_blend: true,
            };
            let encoded = |texel: Texel| {
                let mut out = vec![0u8; 256 * texel.bytes()];
                // SAFETY: one row of 256 texels, as long as `out`.
                unsafe { encode(&picture, texel, out.as_mut_ptr(), out.len(), false) };
                out
            };
            let back = encoded(Texel::Pq10);
            let (hdr, sdr) = (encoded(Texel::Pq16), encoded(Texel::Rgba8));
            for (a, code) in back.chunks_exact(4).enumerate() {
                let code = u32::from_le_bytes([code[0], code[1], code[2], code[3]]);
                let wide: Vec<u32> = hdr[8 * a..8 * a + 8]
                    .chunks_exact(2)
                    .map(|c| u32::from(u16::from_le_bytes([c[0], c[1]])))
                    .collect();
                assert_eq!(wide[3], a as u32 * 257, "all 256 opacities");
                assert_eq!(u32::from(sdr[4 * a + 3]), a as u32);
                for (channel, &wide) in wide[..3].iter().enumerate() {
                    let shown = (wide as f32 / 65535.0 * 1023.0).round() as u32;
                    assert_eq!(shown, (code >> (10 * channel)) & 1023, "the code a copy would show");
                }
            }
        }
    }
}

#[cfg(test)]
mod overlay_bounds_tests {
    use super::copy::overlay_bounds;

    #[test]
    fn an_hdr10_picture_gets_our_panels_at_paper_white_not_at_10000_nits() {
        use super::Texel;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM};
        // Only the swap chain that shows HDR10 is read as PQ: 10 bits of SDR stay as they were.
        assert_eq!(super::copy::texel(DXGI_FORMAT_R10G10B10A2_UNORM, true), Some(Texel::Pq10));
        assert_eq!(super::copy::texel(DXGI_FORMAT_R10G10B10A2_UNORM, false), Some(Texel::Rgb10a2));
        assert_eq!(super::copy::texel(DXGI_FORMAT_R8G8B8A8_UNORM, true), Some(Texel::Rgba8));

        let nits = |code: u32| crate::hdrshot::pq_to_nits(code as f32 / 1023.0);
        for paper in [80.0f32, 150.0, 300.0] {
            let pq = super::PqColours::new(paper);
            assert_eq!(pq.rgb([0; 3]), [0; 3]);
            for grey in [32u8, 64, 128, 200, 255] {
                let [r, g, b] = pq.rgb([grey; 3]);
                let want = paper * (f32::from(grey) / 255.0).powf(2.2);
                assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1, "a grey stays grey: {r} {g} {b}");
                assert!((nits(g) - want).abs() <= want * 0.02 + 0.01, "{grey} at {paper}: {} for {want}", nits(g));
            }
            // A pure BT.709 red is not a pure BT.2020 one.
            let [r, g, b] = pq.rgb([255, 0, 0]);
            assert!(r > g && g > b && b > 0);
            assert!((nits(r) - paper * 0.6274).abs() <= paper * 0.02);
        }
    }
    #[test]
    fn overlay_bounds_uses_centred_picture_rect_when_cover_active() {
        assert_eq!(overlay_bounds(2560, 1440, None), (0, 0, 2560, 1440));
        let vp = crate::planes::centred_viewport_for([3440, 1440], [2560, 1440]);
        assert_eq!(overlay_bounds(3440, 1440, vp), (440, 0, 2560, 1440));
        let vp2 = crate::planes::centred_viewport_for([3440, 1440], [1920, 1080]);
        assert_eq!(overlay_bounds(3440, 1440, vp2), (760, 180, 1920, 1080));
    }
    #[test]
    fn bitmap_glyph_strip_bounds_match_reference_pixels() {
        let colour = [235u8, 200, 90];
        for bg in [[18u8, 22, 30, 255], [18, 22, 30, 140], [0, 0, 0, 0]] {
            for k in [0.75f32, 1.0, 1.125, 2.25, 3.0] {
                for ch in "W8Q@M".chars() {
                    let glyph = super::font::glyph(ch);
                    let w = (glyph[0].len() as f32 * k).round().max(1.0) as u32 + 4;
                    let h = (glyph.len() as f32 * k).round().max(1.0) as u32 + 4;
                    let (gx0, y0) = (2u32, 2u32);
                    let gx1 = (gx0 + (glyph[0].len() as f32 * k).round() as u32).min(w);
                    let gy1 = (y0 + (glyph.len() as f32 * k).round() as u32).min(h);

                    let mut actual = vec![bg; (w * h) as usize];
                    let mut c_act = super::Canvas {
                        pixels: &mut actual,
                        width: w as i32,
                        height: h as i32,
                    };
                    super::raster_bitmap_glyph(&mut c_act, &glyph, gx0, gx1, y0, gy1, k, colour);

                    let mut expected = vec![bg; (w * h) as usize];
                    let mut c_exp = super::Canvas {
                        pixels: &mut expected,
                        width: w as i32,
                        height: h as i32,
                    };
                    for py in y0..gy1 {
                        let (v0, v1) = ((py - y0) as f32 / k, (py + 1 - y0) as f32 / k);
                        for px_i in gx0..gx1 {
                            let (u0, u1) = ((px_i - gx0) as f32 / k, (px_i + 1 - gx0) as f32 / k);
                            let mut cover = 0.0f32;
                            for gy in (v0 as usize)..glyph.len().min(v1.ceil() as usize) {
                                let tall = v1.min(gy as f32 + 1.0) - v0.max(gy as f32);
                                for gx in (u0 as usize)..glyph[gy].len().min(u1.ceil() as usize) {
                                    if glyph[gy][gx] {
                                        cover += tall * (u1.min(gx as f32 + 1.0) - u0.max(gx as f32));
                                    }
                                }
                            }
                            let cover = (cover / ((u1 - u0) * (v1 - v0))).clamp(0.0, 1.0);
                            if cover > 0.0 {
                                c_exp.blend_cov(
                                    px_i as i32,
                                    py as i32,
                                    [colour[0], colour[1], colour[2], 255],
                                    cover,
                                );
                            }
                        }
                    }

                    assert_eq!(actual, expected, "pixel mismatch for '{ch}' at {k}x on bg {bg:?}");
                }
            }
        }
    }

    #[test]
    fn enlarged_bitmap_glyph_keeps_every_column_across_strip_boundary() {
        let bg = [18u8, 22, 30, 255];
        let colour = [245u8, 245, 245];
        for ch in "W8Q@M".chars() {
            let glyph = super::font::glyph(ch);
            let draw = |scale: u32| {
                let w = glyph[0].len() as u32 * scale;
                let h = glyph.len() as u32 * scale;
                let mut pixels = vec![bg; (w * h) as usize];
                let mut c = super::Canvas {
                    pixels: &mut pixels,
                    width: w as i32,
                    height: h as i32,
                };
                super::raster_bitmap_glyph(&mut c, &glyph, 0, w, 0, h, scale as f32, colour);
                (w, h, pixels)
            };
            let (sw, sh, small) = draw(1);
            assert!(small.iter().any(|&p| p != bg), "glyph '{ch}' must draw pixels");
            // At 3x a ten-column glyph (30 px) crosses the 16-px strip boundary and ends partway through the next.
            let (lw, lh, large) = draw(3);
            assert_eq!((lw, lh), (3 * sw, 3 * sh));
            for (y, line) in large.chunks_exact(lw as usize).enumerate() {
                for (x, pixel) in line.iter().enumerate() {
                    assert_eq!(*pixel, small[y / 3 * sw as usize + x / 3], "'{ch}' at {x}, {y}");
                }
            }
        }
    }

    #[test]
    fn squeeze_fast_paths_match_reference_box_filter() {
        let (w, h) = (37u32, 23u32);
        let rgba: Vec<[u8; 4]> = (0..(w * h) as usize)
            .map(|i| [(i * 13 % 256) as u8, (i * 37 % 256) as u8, (i * 71 % 256) as u8, (i * 19 % 256) as u8])
            .collect();
        for (fx, fy) in [(0.75f32, 1.0f32), (1.0, 0.75), (0.73, 0.81), (1.0, 1.0)] {
            let pic = super::Picture { width: w, height: h, pixels: rgba.clone(), alpha_blend: true };
            let out = super::squeeze(pic, fx, fy);
            assert!(out.alpha_blend);
            let nw = ((w as f32 * fx).round() as usize).clamp(1, w as usize);
            let nh = ((h as f32 * fy).round() as usize).clamp(1, h as usize);
            assert_eq!((out.width as usize, out.height as usize), (nw, nh));
            let out_rgba = out.pixels.as_slice();
            assert_eq!(out_rgba.len(), nw * nh);
            // Reference 2D box area mean.
            let sx = w as f32 / nw as f32;
            let sy = h as f32 / nh as f32;
            for y in 0..nh {
                let (ya, yb) = (y as f32 * sy, (y + 1) as f32 * sy);
                for x in 0..nw {
                    let (xa, xb) = (x as f32 * sx, (x + 1) as f32 * sx);
                    let mut acc = [0f32; 4];
                    for iy in (ya.floor() as usize)..(yb.ceil() as usize).min(h as usize) {
                        let wy = ((iy + 1) as f32).min(yb) - (iy as f32).max(ya);
                        for ix in (xa.floor() as usize)..(xb.ceil() as usize).min(w as usize) {
                            let wx = ((ix + 1) as f32).min(xb) - (ix as f32).max(xa);
                            let p = rgba[iy * w as usize + ix];
                            for n in 0..4 {
                                acc[n] += f32::from(p[n]) * wx * wy / (sx * sy);
                            }
                        }
                    }
                    let got = out_rgba[y * nw + x];
                    for n in 0..4 {
                        let exp = acc[n].round().clamp(0.0, 255.0) as u8;
                        assert!(got[n].abs_diff(exp) <= 1, "mismatch at ({x},{y}) ch {n}: got {}, exp {exp}", got[n]);
                    }
                }
            }
        }
    }
    #[test]
    fn upload_pool_distinguishes_cold_allocations_from_steady_state_reuse() {
        use std::collections::VecDeque;
        use std::sync::Arc;

        struct MockSlot {
            capacity: u64,
        }

        let need = 512 * 1024u64;
        let mut current: Option<Arc<MockSlot>> = None;
        let mut pool: Vec<Arc<MockSlot>> = Vec::new();
        // Simulate a 2-frame in-flight GPU queue holding `Held(Arc<_>)` tokens
        // (slot retired after 2 subsequent presents, so 3 cold slots cover
        // 2 in-flight frames + 1 newly prepared frame).
        let mut in_flight: VecDeque<Arc<MockSlot>> = VecDeque::new();
        let mut cold_allocs = 0usize;
        let mut steady_allocs = 0usize;

        for refresh in 0..100usize {
            if let Some(old) = current.take()
                && pool.len() < 4
            {
                pool.push(old);
            }
            let slot = match super::copy::pop_reusable_slot(&mut pool, need, |s| s.capacity) {
                Some(reused) => reused,
                None => {
                    if refresh < 3 {
                        cold_allocs += 1;
                    } else {
                        steady_allocs += 1;
                    }
                    Arc::new(MockSlot { capacity: need })
                }
            };
            in_flight.push_back(slot.clone());
            current = Some(slot);
            if in_flight.len() > 2 {
                in_flight.pop_front();
            }
        }
        assert_eq!(cold_allocs, 3, "cold pool needs 3 slots while 2 previous frames remain in flight");
        assert_eq!(steady_allocs, 0, "steady-state refreshes must incur zero new allocations");
    }

    #[test]
    fn upload_pool_evicts_idle_oversized_and_undersized_slots_across_resizes() {
        use std::sync::Arc;
        struct MockSlot {
            capacity: u64,
        }
        let acquire = |pool: &mut Vec<Arc<MockSlot>>, current: &mut Option<Arc<MockSlot>>, need: u64| -> (Arc<MockSlot>, bool) {
            if let Some(old) = current.take() {
                pool.push(old);
            }
            let reused = super::copy::pop_reusable_slot(pool, need, |s| s.capacity);
            if pool.len() > 4 {
                pool.truncate(4);
            }
            match reused {
                Some(slot) => (slot, false),
                None => (Arc::new(MockSlot { capacity: need }), true),
            }
        };

        // Case 1: pool full of 4 idle oversized slots, then `need` shrinks.
        let large = 1024 * 1024u64;
        let small = 16 * 1024u64;
        let mut pool: Vec<Arc<MockSlot>> = (0..4).map(|_| Arc::new(MockSlot { capacity: large })).collect();
        let mut current: Option<Arc<MockSlot>> = Some(Arc::new(MockSlot { capacity: large }));
        let mut first_allocs = 0usize;
        let mut steady_allocs = 0usize;
        for refresh in 0..20usize {
            let (slot, allocated) = acquire(&mut pool, &mut current, small);
            if refresh == 0 {
                first_allocs += usize::from(allocated);
                assert!(pool.is_empty(), "all idle oversized slots must be evicted on shrink");
            } else {
                steady_allocs += usize::from(allocated);
            }
            current = Some(slot);
        }
        assert_eq!(first_allocs, 1, "shrinking below oversized pool allocates one small slot");
        assert_eq!(steady_allocs, 0, "subsequent refreshes reuse the small slot with zero allocations");

        // Case 2: mix of in-flight (strong_count > 1) and idle oversized slots on shrink.
        let in_flight_a = Arc::new(MockSlot { capacity: large });
        let in_flight_b = Arc::new(MockSlot { capacity: large });
        let mut held = vec![in_flight_a.clone(), in_flight_b.clone()];
        let mut pool = vec![
            in_flight_a,
            Arc::new(MockSlot { capacity: large }),
            in_flight_b,
            Arc::new(MockSlot { capacity: large }),
        ];
        let mut current: Option<Arc<MockSlot>> = None;
        let (slot, allocated) = acquire(&mut pool, &mut current, small);
        assert!(allocated);
        assert_eq!(pool.len(), 2, "in-flight oversized entries must remain until GPU retirement");
        assert!(pool.iter().all(|s| Arc::strong_count(s) > 1));
        current = Some(slot);

        // Once the in-flight oversized entries retire, the next refresh evicts them and reuses `small`.
        held.clear();
        let (reused, allocated) = acquire(&mut pool, &mut current, small);
        assert!(!allocated, "idle small slot must be reused");
        assert_eq!(reused.capacity, small);
        assert!(pool.is_empty(), "retired oversized slots must be evicted once strong_count == 1");

        // Case 3: pool full of 4 idle undersized slots, then `need` grows.
        let mut pool: Vec<Arc<MockSlot>> = (0..4).map(|_| Arc::new(MockSlot { capacity: small })).collect();
        let mut current: Option<Arc<MockSlot>> = Some(Arc::new(MockSlot { capacity: small }));
        let (slot, allocated) = acquire(&mut pool, &mut current, large);
        assert!(allocated);
        assert!(pool.is_empty(), "idle undersized slots must be evicted on growth");
        current = Some(slot);
        let (_, allocated_next) = acquire(&mut pool, &mut current, large);
        assert!(!allocated_next, "steady-state refresh after growth must reuse without allocating");
    }

    #[test]
    #[ignore = "microbenchmark: run in --release with -- --ignored --nocapture"]
    fn bench_squeeze_old_vs_new() {
        fn old_squeeze_rgba(from: &[[u8; 4]], (w, h): (usize, usize), (nw, nh): (usize, usize)) -> Vec<[u8; 4]> {
            fn weights(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
                let step = from as f32 / to as f32;
                (0..to)
                    .map(|i| {
                        let (a, b) = (i as f32 * step, (i + 1) as f32 * step);
                        (a.floor() as usize..(b.ceil() as usize).min(from))
                            .filter_map(|j| {
                                let w = ((j + 1) as f32).min(b) - (j as f32).max(a);
                                (w > 0.0).then_some((j, w / step))
                            })
                            .collect()
                    })
                    .collect()
            }
            let (xs, ys) = (weights(w, nw), weights(h, nh));
            let mut across = vec![[0f32; 4]; nw * h];
            for y in 0..h {
                for (x, taps) in xs.iter().enumerate() {
                    let mut sum = [0f32; 4];
                    for &(j, wt) in taps {
                        let p = from[y * w + j];
                        for n in 0..4 {
                            sum[n] += f32::from(p[n]) * wt;
                        }
                    }
                    across[y * nw + x] = sum;
                }
            }
            let mut pixels = vec![[0u8; 4]; nw * nh];
            for (y, taps) in ys.iter().enumerate() {
                for x in 0..nw {
                    let mut sum = [0f32; 4];
                    for &(j, wt) in taps {
                        let p = across[j * nw + x];
                        for n in 0..4 {
                            sum[n] += p[n] * wt;
                        }
                    }
                    pixels[y * nw + x] = sum.map(|v| v.round().clamp(0.0, 255.0) as u8);
                }
            }
            pixels
        }

        let (w, h) = (640u32, 480u32);
        let rgba: Vec<[u8; 4]> = (0..(w * h) as usize)
            .map(|i| [(i * 13 % 256) as u8, (i * 37 % 256) as u8, (i * 71 % 256) as u8, (i * 19 % 256) as u8])
            .collect();
        let iters = 200usize;
        for (label, fx, fy) in [
            ("2D 640x480 -> 480x360", 0.75f32, 0.75f32),
            ("X-only 640x480 -> 480x480", 0.75f32, 1.0f32),
            ("Y-only 640x480 -> 640x360", 1.0f32, 0.75f32),
        ] {
            let nw = ((w as f32 * fx).round() as usize).clamp(1, w as usize);
            let nh = ((h as f32 * fy).round() as usize).clamp(1, h as usize);
            let old_inputs: Vec<Vec<[u8; 4]>> = (0..iters).map(|_| rgba.clone()).collect();
            let t0 = std::time::Instant::now();
            for buf in old_inputs {
                let out = old_squeeze_rgba(std::hint::black_box(&buf), (w as usize, h as usize), (nw, nh));
                std::hint::black_box(out[0]);
            }
            let old_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

            let new_inputs: Vec<super::Picture> = (0..iters)
                .map(|_| super::Picture { width: w, height: h, pixels: rgba.clone(), alpha_blend: true })
                .collect();
            let t1 = std::time::Instant::now();
            for pic in new_inputs {
                let out = super::squeeze(std::hint::black_box(pic), fx, fy);
                std::hint::black_box(out.pixels.as_slice()[0]);
            }
            let new_us = t1.elapsed().as_secs_f64() * 1e6 / iters as f64;
            eprintln!("{label}: old={old_us:7.1} us, new={new_us:7.1} us ({:.2}x)", old_us / new_us);
        }
    }

    #[test]
    fn float_overlay_preserves_every_channel_value_and_row_padding() {
        // The original per-channel transfer, evaluated directly for each sample.
        let reference = |v: u8| {
            let c = f32::from(v) / 255.0;
            super::half(if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) })
        };
        let picture = super::Picture {
            width: 128,
            height: 2,
            pixels: (0..=255u8)
                .map(|v| [v, !v, v.rotate_left(3), v.wrapping_mul(7)])
                .collect(),
            alpha_blend: true,
        };
        let pitch = 128 * 8 + 7;
        let mut actual = vec![0xa5; 1 + pitch * 2];
        let mut expected = actual.clone();
        for (i, &[r, g, b, a]) in picture.pixels.iter().enumerate() {
            let at = 1 + (i / 128) * pitch + (i % 128) * 8;
            let words = [
                reference(r),
                reference(g),
                reference(b),
                super::half(f32::from(a) / 255.0),
            ];
            for (k, word) in words.into_iter().enumerate() {
                expected[at + k * 2..at + k * 2 + 2].copy_from_slice(&word.to_le_bytes());
            }
        }
        // SAFETY: the deliberately unaligned destination has two full pitches of writable space.
        unsafe { super::encode(&picture, super::Texel::Rgba16f, actual.as_mut_ptr().add(1), pitch, false) };
        assert_eq!(actual, expected);
    }

    /// `cargo test --release -p xiaohu-gpu --lib bench_overlay_fp16 -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark"]
    fn bench_overlay_fp16() {
        use std::hint::black_box;
        let picture = super::Picture {
            width: 288,
            height: 192,
            pixels: (0..288 * 192)
                .map(|i| [i as u8, (i / 5) as u8, (i / 29) as u8, 255])
                .collect(),
            alpha_blend: false,
        };
        let pitch = picture.width as usize * super::Texel::Rgba16f.bytes();
        let mut output = vec![0; pitch * picture.height as usize];
        let mut encode = || {
            // SAFETY: output holds every row at eight bytes per pixel.
            unsafe {
                super::encode(
                    black_box(&picture),
                    super::Texel::Rgba16f,
                    output.as_mut_ptr(),
                    pitch,
                    false,
                )
            };
            black_box(&output);
        };
        encode();
        let start = std::time::Instant::now();
        for _ in 0..64 {
            encode();
        }
        println!("288 x 192 FP16 overlay in {:?} per encode", start.elapsed() / 64);
    }
}
