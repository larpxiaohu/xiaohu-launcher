//! Xiaohu Modern Glass Settings Menu Renderer (`MenuView`).
//!
//! Renders the structured F1/F10 settings overlay into an alpha-blended RGBA
//! [`Picture`] using proportional Windows GDI typography (`Segoe UI` with
//! automatic CJK fallback) and subpixel-antialiased SDF vector icons, glass
//! cards, glowing emerald/slate toggle switches, dropdown pills, and keycaps.

use super::font::{self, TextRun, Weight};
use super::{Canvas, Picture, lerp_u8, sd_round_rect};

/// Crisp vector icon drawn via subpixel-antialiased SDF primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuIcon {
    Monitor,
    Eye,
    Cube,
    Spark,
    Sun,
    Layers,
    Bolt,
    StarGear,
    Gauge,
    Wave,
    Fullscreen,
    FpsBadge,
    Bars,
    Globe,
    Mouse,
    Keyboard,
    Gamepad,
    KeyList,
    Restart,
    Power,
    Reset,
    Export,
    Import,
    Close,
}

/// One page tab in the top navigation bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageTab {
    pub icon: MenuIcon,
    pub label: String,
    pub active: bool,
}

/// One category section indicator in the left sidebar (used only on pages that
/// have sections, e.g. Page 0; empty on other pages so rows take the full width).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarTab {
    pub icon: MenuIcon,
    pub line1: String,
    pub line2: Option<String>,
    pub active: bool,
}

/// Right-hand widget rendered for a selectable row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowControl {
    /// Wide rounded dropdown box (`Default ⌄` when unselected, `< Balanced >` when selected).
    Choice {
        value: String,
        live: bool,
        amber_dot: bool,
        /// Highlighted tag shown beside the saved value when a restart-only setting differs
        /// from the value in effect in this run (e.g. `"(restart to apply)"`).
        pending_tag: Option<String>,
    },
    /// Glowing emerald (ON) or recessed slate (OFF) toggle switch aligned to the control column.
    Toggle {
        on: bool,
        state_label: String,
        live: bool,
        amber_dot: bool,
        /// Highlighted tag shown beside the saved value when a restart-only setting differs
        /// from the value in effect in this run (e.g. `"(restart to apply)"`).
        pending_tag: Option<String>,
    },
    /// A bar to drag along, its number beside it. Places on the bar are in
    /// 65,535ths of it from the left.
    Slider {
        value: String,
        live: bool,
        amber_dot: bool,
        at: u16,
        marks: Vec<u16>,
    },
    /// Wide amber-framed action button (`Enter Opens`, `Enter Applies`, `Press Again`, etc.).
    Action {
        badge: String,
        confirming: bool,
    },
}

/// One visible row in the right scrollable settings list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuRow {
    Section {
        icon: MenuIcon,
        title: String,
    },
    Item {
        icon: MenuIcon,
        label: String,
        /// Steady marker indicating this option only takes effect after a restart.
        restart_only: bool,
        selected: bool,
        control: RowControl,
    },
}

/// Complete structured snapshot of the Xiaohu F1/F10 settings menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuView {
    pub brand: String,
    pub title: String,
    pub close_keys: String,
    pub close_label: String,
    pub page_badge: Option<String>,
    /// Session and total playtime, drawn left of the close pill (`None`: not shown).
    pub playtime: Option<String>,
    /// Top page navigation tabs (empty on sub-screens like Controls / Import).
    pub page_tabs: Vec<PageTab>,
    /// Previous-page button label shown at the left end of the top tab bar (`LB`, `L1`, `PgUp`).
    pub prev_page_hint: Option<String>,
    /// Next-page button label shown at the right end of the top tab bar (`RB`, `R1`, `PgDn`).
    pub next_page_hint: Option<String>,
    /// Optional secondary next-page keycap (`Tab` on keyboard).
    pub next_page_alt_hint: Option<String>,
    pub current_index: usize,
    pub total_items: usize,
    /// Optional left section sidebar (kept on Page 0 which has 5 sections; empty on Pages 1 & 2
    /// and sub-screens so rows get the full panel width).
    pub tabs: Vec<SidebarTab>,
    pub rows: Vec<MenuRow>,
    pub scroll_top: usize,
    pub visible_rows: usize,
    pub total_rows: usize,
    pub info_text: String,
    pub info_amber: bool,
    pub footer_move: (String, String),
    pub footer_change: (String, String),
    /// Optional page-switch hint in the footer (`(keys, label)` e.g. `("LB / RB", "PAGE")`).
    pub footer_page: Option<(String, String)>,
    /// Optional jump-to-Save-&-Restart shortcut hint in the footer: `(keycap, label, highlight_amber)`.
    pub footer_restart: Option<(String, String, bool)>,
    pub footer_apply: (String, String, String),
    pub footer_close: (String, String),
    /// Optional one-line legend at the page foot (e.g. `"* takes effect after a restart"`).
    pub restart_legend: Option<String>,
}

// Logical inner canvas matches the ~1.356 aspect ratio of the target design.
const PANEL_W: f32 = 1120.0;
const PANEL_H: f32 = 826.0;
const HALO_PAD: f32 = 10.0;
const TOTAL_W: f32 = PANEL_W + 2.0 * HALO_PAD;
const TOTAL_H: f32 = PANEL_H + 2.0 * HALO_PAD;

// Vertical bands (relative to panel top-left).
const HEADER_H: f32 = 54.0;
const TABBAR_Y0: f32 = HEADER_H;
const TABBAR_Y1: f32 = 98.0;
const STATUS_Y1_WITH_TABS: f32 = 124.0;
const SUBBAR_Y1_NO_TABS: f32 = 92.0;
const BODY_Y1: f32 = 700.0;
const INFO_Y0: f32 = 706.0;
const INFO_Y1: f32 = 764.0;
const FOOTER_CY: f32 = 797.0;
const FOOTER_CY_WITH_LEGEND: f32 = 784.0;
const LEGEND_CY: f32 = 811.0;

// Horizontal columns (relative to panel top-left).
const SIDEBAR_W: f32 = 182.0;
const ROW_CARD_X0_SIDEBAR: f32 = 198.0;
const ROW_ICON_CX_SIDEBAR: f32 = 216.0;
const ROW_LABEL_X_SIDEBAR: f32 = 234.0;
const CTRL_X0_SIDEBAR: f32 = 716.0;
const ROW_CARD_X0_FULL: f32 = 16.0;
const ROW_ICON_CX_FULL: f32 = 34.0;
const ROW_LABEL_X_FULL: f32 = 52.0;
const CTRL_X0_FULL: f32 = 716.0;
const ROW_CARD_X1: f32 = 1092.0;
const CTRL_X1: f32 = 1086.0;
const SCROLL_X0: f32 = 1110.0;
const SCROLL_W: f32 = 3.5;

// The bar of a slider, between the two chevrons of its box.
const SLIDER_X0: f32 = CTRL_X0_FULL + 28.0;
const SLIDER_X1: f32 = CTRL_X1 - 28.0;

/// What a press of the mouse on a slider's box met.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SliderHit {
    /// The chevron at the left (`false`) or the right end.
    Step { right: bool },
    /// The bar, at this part of it.
    Bar(f32),
}

/// The part of a slider's bar at `x` of the panel; under 0 and over 1 beside it.
pub fn slider_part(x: f32) -> f32 {
    (x - SLIDER_X0) / (SLIDER_X1 - SLIDER_X0)
}

/// The slider of `view` under the point `[x, y]` of the panel: which of
/// [`MenuView::rows`] it is, and what of it.
pub fn slider_hit(view: &MenuView, [x, y]: [f32; 2]) -> Option<(usize, SliderHit)> {
    // The knob at an end of the bar reaches past it by its radius.
    const PAST: f32 = 8.0;
    if !(CTRL_X0_FULL..=CTRL_X1).contains(&x) {
        return None;
    }
    let slot = row_bands(view).position(|(y0, h)| (y0..y0 + h).contains(&y))?;
    let MenuRow::Item { control: RowControl::Slider { .. }, .. } = view.rows.get(slot)? else {
        return None;
    };
    let hit = if x < SLIDER_X0 - PAST {
        SliderHit::Step { right: false }
    } else if x > SLIDER_X1 + PAST {
        SliderHit::Step { right: true }
    } else {
        SliderHit::Bar(slider_part(x))
    };
    Some((slot, hit))
}

/// The point of the panel at `[x, y]`, where the picture of the menu lies at
/// `[left, top, width, height]`, all as parts of one area.
pub(super) fn panel_point([left, top, width, height]: [f32; 4], [x, y]: [f32; 2]) -> [f32; 2] {
    [
        (x - left) / width.max(f32::EPSILON) * TOTAL_W - HALO_PAD,
        (y - top) / height.max(f32::EPSILON) * TOTAL_H - HALO_PAD,
    ]
}

/// The bottom of the status strip: on pages with tabs above it, and without.
fn status_bottom(view: &MenuView) -> f32 {
    if view.page_tabs.is_empty() { SUBBAR_Y1_NO_TABS } else { STATUS_Y1_WITH_TABS }
}

/// The upper edge and the height of each row of the list that has room.
fn row_bands(view: &MenuView) -> impl Iterator<Item = (f32, f32)> {
    let (section_h, item_h) = if view.page_tabs.is_empty() { (28.0f32, 30.8f32) } else { (26.5f32, 29.5f32) };
    let mut y = status_bottom(view) + 5.0;
    view.rows.iter().map_while(move |row| {
        let h = match row {
            MenuRow::Section { .. } => section_h,
            MenuRow::Item { .. } => item_h,
        };
        let at = y;
        y += h;
        (y <= BODY_Y1 - 2.0).then_some((at, h))
    })
}

/// Computes the native raster scale factor for a target back buffer `(width, height)`.
pub(super) fn menu_scale(back_w: u32, back_h: u32) -> f32 {
    if back_w == 0 || back_h == 0 {
        return 1.0;
    }
    let base = if back_h <= 800 {
        (back_h as f32 * 0.90) / TOTAL_H
    } else {
        back_h as f32 / 1080.0
    };
    let max_fit = ((back_w as f32 * 0.94) / TOTAL_W).min((back_h as f32 * 0.94) / TOTAL_H);
    base.min(max_fit).clamp(0.45, 3.0)
}

/// Rasterises `view` natively at the scaled resolution suitable for `(back_w, back_h)`.
pub(super) fn raster_menu(view: &MenuView, back_w: u32, back_h: u32) -> Picture {
    let s = menu_scale(back_w, back_h);
    raster_menu_at_scale(view, s)
}

/// Rasterises `view` at an explicit logical-to-pixel scale `s` (`1.0` = `1140 x 846`).
pub(super) fn raster_menu_at_scale(view: &MenuView, s: f32) -> Picture {
    let width = (TOTAL_W * s).round().max(1.0) as u32;
    let height = (TOTAL_H * s).round().max(1.0) as u32;
    let mut pixels = vec![[0u8; 4]; (width * height) as usize];
    let mut c = Canvas {
        pixels: &mut pixels,
        width: width as i32,
        height: height as i32,
    };

    let traditional_cjk = xiaohu_core::i18n::language() == "zh-TW";
    let ox = HALO_PAD * s;
    let oy = HALO_PAD * s;
    let px = |v: f32| ox + v * s;
    let py = |v: f32| oy + v * s;
    let sc = |v: f32| v * s;
    let fpx = |v: f32| (v * s).round().max(8.0) as u32;
    let one = s.round().max(1.0) as i32;

    // 1. Translucent obsidian-navy glass shell + subtle warm top rim + soft outer shadow.
    draw_menu_shell(&mut c, ox, oy, ox + PANEL_W * s, oy + PANEL_H * s, 11.0 * s, s);

    // 2. Top Header Bar (`y = 0..58`).
    let header_cy = py(HEADER_H * 0.5);
    c.draw_xiaohu_emblem(px(27.0), header_cy, s * 0.96);

    let title_h = fpx(20.5);
    let extra_1 = (1.0 * s).round() as i32;
    let mut hx = px(48.0).round() as i32;
    hx += draw_text_centered_y(
        &mut c,
        hx,
        header_cy,
        &view.brand,
        title_h,
        Weight::Bold,
        extra_1,
        traditional_cjk,
        [242, 191, 74],
        None,
    );
    hx += sc(8.0).round() as i32;
    hx += draw_text_centered_y(
        &mut c,
        hx,
        header_cy,
        "//",
        title_h,
        Weight::Regular,
        0,
        traditional_cjk,
        [108, 118, 140],
        None,
    );
    hx += sc(8.0).round() as i32;
    draw_text_centered_y(
        &mut c,
        hx,
        header_cy,
        &view.title,
        title_h,
        Weight::Regular,
        extra_1,
        traditional_cjk,
        [236, 241, 249],
        Some(px(890.0).round() as i32),
    );

    // Top-right close pill: `[ F1 / ESC / B   CLOSE ]`.
    let pill_h_px = fpx(12.5);
    let (ck_w, _) = font::measure_proportional(&view.close_keys, pill_h_px, Weight::SemiBold, 0, traditional_cjk);
    let (cl_w, _) = font::measure_proportional(&view.close_label, pill_h_px, Weight::Regular, 0, traditional_cjk);
    let pill_gap = sc(9.0).round() as u32;
    let pill_pad_x = sc(12.0).round() as u32;
    let pill_w = (ck_w + pill_gap + cl_w + pill_pad_x * 2) as f32;
    let pill_x1 = px(1104.0);
    let pill_x0 = pill_x1 - pill_w;
    let pill_y0 = header_cy - sc(14.5);
    let pill_y1 = header_cy + sc(14.5);
    c.round_rect(
        pill_x0,
        pill_y0,
        pill_x1,
        pill_y1,
        sc(5.5),
        [22, 26, 39, 232],
        sc(1.0).max(1.0),
        [56, 66, 88, 220],
    );
    let tx = (pill_x0 + pill_pad_x as f32).round() as i32;
    draw_text_centered_y(
        &mut c,
        tx,
        header_cy,
        &view.close_keys,
        pill_h_px,
        Weight::SemiBold,
        0,
        traditional_cjk,
        [236, 242, 250],
        None,
    );
    draw_text_centered_y(
        &mut c,
        tx + ck_w as i32 + pill_gap as i32,
        header_cy,
        &view.close_label,
        pill_h_px,
        Weight::Regular,
        0,
        traditional_cjk,
        [152, 162, 184],
        None,
    );
    // Session and total playtime, dim, ending a gap left of the pill.
    if let Some(line) = view.playtime.as_deref() {
        let (w, _) = font::measure_proportional(line, pill_h_px, Weight::Regular, 0, traditional_cjk);
        let x = (pill_x0 - sc(14.0) - w as f32).round() as i32;
        draw_text_centered_y(
            &mut c,
            x,
            header_cy,
            line,
            pill_h_px,
            Weight::Regular,
            0,
            traditional_cjk,
            [152, 162, 184],
            Some((pill_x0 - sc(14.0)).round() as i32),
        );
    }

    // Header bottom divider.
    c.fill_rect(
        px(1.0).round() as i32,
        py(HEADER_H).round() as i32,
        px(PANEL_W - 1.0).round() as i32,
        py(HEADER_H).round() as i32 + one,
        [52, 60, 80, 175],
    );

    let has_page_tabs = !view.page_tabs.is_empty();

    // 3. Top Page Tab Bar (`y = 54..98`, shown on main settings pages).
    if has_page_tabs {
        draw_top_tab_bar(&mut c, view, ox, oy, s, one, traditional_cjk);
    }

    // 4. Status Strip (`y = 98..124` below tab bar, or `y = 54..92` on sub-screens).
    let status_y0 = if has_page_tabs { TABBAR_Y1 } else { HEADER_H };
    let status_y1 = status_bottom(view);
    let sub_cy = py((status_y0 + status_y1) * 0.5);
    let sub_font = fpx(if has_page_tabs { 11.5 } else { 12.0 });
    let mut sx = px(16.0).round() as i32;
    sx += draw_text_centered_y(
        &mut c,
        sx,
        sub_cy,
        "CHANGES AUTO-SAVE",
        sub_font,
        Weight::SemiBold,
        0,
        traditional_cjk,
        [158, 168, 190],
        None,
    );
    sx += sc(8.0).round() as i32;
    draw_mini_switch(&mut c, sx as f32, sub_cy, s * 0.92);
    sx += sc(31.0).round() as i32;
    // Vertical hairline separator.
    let sep_h = sc(12.0).round() as i32;
    c.fill_rect(
        sx,
        sub_cy.round() as i32 - sep_h / 2,
        sx + one,
        sub_cy.round() as i32 + sep_h / 2,
        [72, 84, 110, 190],
    );
    sx += sc(12.0).round() as i32;
    // Glowing emerald dot + LIVE = INSTANT.
    c.glow_dot(sx as f32 + sc(3.2), sub_cy, sc(3.0), sc(5.0), [44, 214, 125, 255]);
    sx += sc(11.0).round() as i32;
    sx += draw_text_centered_y(
        &mut c,
        sx,
        sub_cy,
        "LIVE",
        sub_font,
        Weight::Bold,
        0,
        traditional_cjk,
        [56, 220, 136],
        None,
    );
    sx += sc(5.0).round() as i32;
    draw_text_centered_y(
        &mut c,
        sx,
        sub_cy,
        "= INSTANT",
        sub_font,
        Weight::SemiBold,
        0,
        traditional_cjk,
        [158, 168, 190],
        None,
    );

    // Right side of status strip: zero-padded counter `01 / 23` (+ optional badge on sub-screens).
    let counter_str = format!(
        "{:02} / {:02}",
        view.current_index.max(1),
        view.total_items.max(1)
    );
    let cnt_font = fpx(13.0);
    let (cnt_w, _) = font::measure_proportional(&counter_str, cnt_font, Weight::SemiBold, 0, traditional_cjk);
    let cnt_x = px(1104.0).round() as i32 - cnt_w as i32;
    draw_text_centered_y(
        &mut c,
        cnt_x,
        sub_cy,
        &counter_str,
        cnt_font,
        Weight::SemiBold,
        0,
        traditional_cjk,
        [236, 184, 68],
        None,
    );
    if !has_page_tabs
        && let Some(badge) = &view.page_badge
    {
        let bf = fpx(11.5);
        let (bw, _) = font::measure_proportional(badge, bf, Weight::SemiBold, 0, traditional_cjk);
        let bx1 = cnt_x as f32 - sc(12.0);
        let bx0 = bx1 - bw as f32 - sc(16.0);
        c.round_rect(
            bx0,
            sub_cy - sc(10.0),
            bx1,
            sub_cy + sc(10.0),
            sc(4.5),
            [36, 30, 18, 220],
            sc(1.0).max(1.0),
            [176, 132, 52, 200],
        );
        draw_text_centered_y(
            &mut c,
            (bx0 + sc(8.0)).round() as i32,
            sub_cy,
            badge,
            bf,
            Weight::SemiBold,
            0,
            traditional_cjk,
            [240, 194, 82],
            None,
        );
    }

    // Subtle divider below the status strip.
    c.fill_rect(
        px(1.0).round() as i32,
        py(status_y1).round() as i32,
        px(PANEL_W - 1.0).round() as i32,
        py(status_y1).round() as i32 + one,
        [44, 52, 70, 145],
    );

    // 5. Optional Left Section Sidebar (`x = 0..182`, shown only when `view.tabs` is non-empty).
    let has_sidebar = !view.tabs.is_empty();
    let (row_card_x0, row_icon_cx, row_label_x, ctrl_x0) = if has_sidebar {
        (ROW_CARD_X0_SIDEBAR, ROW_ICON_CX_SIDEBAR, ROW_LABEL_X_SIDEBAR, CTRL_X0_SIDEBAR)
    } else {
        (ROW_CARD_X0_FULL, ROW_ICON_CX_FULL, ROW_LABEL_X_FULL, CTRL_X0_FULL)
    };

    if has_sidebar {
        let div_x = px(SIDEBAR_W).round() as i32;
        c.fill_rect(
            div_x,
            py(status_y1).round() as i32,
            div_x + one,
            py(BODY_Y1).round() as i32,
            [46, 54, 72, 165],
        );

        let tab_font = fpx(13.5);
        let mut tab_y = status_y1 + 14.0;
        for tab in &view.tabs {
            let tab_h = if tab.line2.is_some() { 48.0 } else { 40.0 };
            let cy = py(tab_y + tab_h * 0.5);
            if tab.active {
                c.round_rect_hgrad(
                    px(10.0),
                    py(tab_y),
                    px(SIDEBAR_W - 10.0),
                    py(tab_y + tab_h),
                    sc(5.5),
                    [62, 46, 18, 118],
                    [36, 28, 16, 92],
                    sc(1.0).max(1.0),
                    [168, 126, 48, 185],
                );
                // Left amber accent bar distinguishes section-rail from the top page tabs.
                c.round_rect(
                    px(10.0),
                    py(tab_y + 6.0),
                    px(13.0),
                    py(tab_y + tab_h - 6.0),
                    sc(1.5),
                    [242, 188, 66, 250],
                    0.0,
                    [0; 4],
                );
            }
            let icon_col = if tab.active {
                [238, 186, 66, 255]
            } else {
                [132, 144, 168, 225]
            };
            draw_icon(&mut c, tab.icon, px(28.0), cy, sc(6.5), s, icon_col);

            let text_col = if tab.active {
                [246, 228, 184]
            } else {
                [172, 184, 206]
            };
            let weight = if tab.active { Weight::SemiBold } else { Weight::Regular };
            let tx = px(44.0).round() as i32;
            let max_tx = px(SIDEBAR_W - 14.0).round() as i32;
            if let Some(line2) = &tab.line2 {
                draw_text_centered_y(&mut c, tx, cy - sc(8.0), &tab.line1, tab_font, weight, 0, traditional_cjk, text_col, Some(max_tx));
                draw_text_centered_y(&mut c, tx, cy + sc(8.0), line2, tab_font, weight, 0, traditional_cjk, text_col, Some(max_tx));
            } else {
                draw_text_centered_y(&mut c, tx, cy, &tab.line1, tab_font, weight, 0, traditional_cjk, text_col, Some(max_tx));
            }
            tab_y += tab_h + 8.0;
        }
    }

    // 6. Settings List (`y = status_y1 + 4 .. BODY_Y1 - 4`).
    let sec_font = fpx(12.2);
    let label_font = fpx(14.2);
    let val_font = fpx(13.5);
    let live_font = fpx(11.6);

    for (idx, (row, (ry, rh))) in view.rows.iter().zip(row_bands(view)).enumerate() {
        let rcy = py(ry + rh * 0.5);

        match row {
            MenuRow::Section { icon, title } => {
                draw_icon(&mut c, *icon, px(row_icon_cx), rcy, sc(6.3), s, [230, 172, 54, 255]);
                draw_text_centered_y(
                    &mut c,
                    px(row_label_x).round() as i32,
                    rcy,
                    title,
                    sec_font,
                    Weight::Bold,
                    0,
                    traditional_cjk,
                    [232, 176, 62],
                    Some(px(ROW_CARD_X1).round() as i32),
                );
            }
            MenuRow::Item {
                icon,
                label,
                restart_only,
                selected,
                control,
            } => {
                // Subtle separator hairline below unselected items (skip if next row is selected or section).
                let next_needs_clean_edge = view.rows.get(idx + 1).is_some_and(|next| {
                    matches!(next, MenuRow::Section { .. } | MenuRow::Item { selected: true, .. })
                });
                if !*selected && !next_needs_clean_edge && idx + 1 < view.rows.len() {
                    let ly = py(ry + rh).round() as i32;
                    c.fill_rect(
                        px(row_card_x0 + 4.0).round() as i32,
                        ly,
                        px(ROW_CARD_X1 - 4.0).round() as i32,
                        ly + one,
                        [44, 52, 70, 68],
                    );
                }

                // Selected row amber glass highlight card.
                if *selected {
                    c.round_rect_hgrad(
                        px(row_card_x0),
                        py(ry + 1.0),
                        px(ROW_CARD_X1),
                        py(ry + rh - 1.0),
                        sc(6.0),
                        [86, 61, 18, 134],
                        [56, 41, 15, 118],
                        sc(1.15).max(1.0),
                        [214, 158, 56, 245],
                    );
                }

                let icon_col = if *selected {
                    [246, 198, 78, 255]
                } else {
                    [138, 150, 174, 230]
                };
                draw_icon(&mut c, *icon, px(row_icon_cx), rcy, sc(6.3), s, icon_col);

                let label_col = if *selected {
                    [248, 206, 94]
                } else {
                    [222, 229, 240]
                };
                let label_x = px(row_label_x).round() as i32;
                // A slider's number stands left of its box, at the end of the label's room.
                let label_end = match control {
                    RowControl::Slider { value, live, amber_dot, .. } => {
                        let right = px(ctrl_x0 - 12.0);
                        draw_slider_value(&mut c, value, *live, *amber_dot, *selected, right, rcy, s, traditional_cjk)
                    }
                    _ => px(ctrl_x0),
                };
                let label_max_x = (label_end - sc(14.0)).round() as i32;
                if *restart_only {
                    let (star_w, _) = font::measure_proportional(" *", label_font, Weight::Bold, 0, traditional_cjk);
                    let text_max = (label_max_x - star_w as i32).max(label_x + 8);
                    let drawn_w = draw_text_centered_y(
                        &mut c,
                        label_x,
                        rcy,
                        label,
                        label_font,
                        if *selected { Weight::SemiBold } else { Weight::Regular },
                        0,
                        traditional_cjk,
                        label_col,
                        Some(text_max),
                    );
                    let star_col = if *selected { [255, 212, 92] } else { [244, 188, 66] };
                    draw_text_centered_y(
                        &mut c,
                        label_x + drawn_w,
                        rcy,
                        " *",
                        label_font,
                        Weight::Bold,
                        0,
                        traditional_cjk,
                        star_col,
                        Some(label_max_x),
                    );
                } else {
                    draw_text_centered_y(
                        &mut c,
                        label_x,
                        rcy,
                        label,
                        label_font,
                        if *selected { Weight::SemiBold } else { Weight::Regular },
                        0,
                        traditional_cjk,
                        label_col,
                        Some(label_max_x),
                    );
                }

                // Right-hand control widget.
                let cx0 = px(ctrl_x0);
                let cx1 = px(CTRL_X1);
                let pill_y0 = rcy - sc(10.5);
                let pill_y1 = rcy + sc(10.5);

                match control {
                    RowControl::Choice {
                        value,
                        live,
                        amber_dot,
                        pending_tag,
                    } => {
                        if *selected {
                            c.round_rect(
                                cx0,
                                pill_y0,
                                cx1,
                                pill_y1,
                                sc(4.5),
                                [17, 21, 31, 220],
                                sc(1.1).max(1.0),
                                [230, 176, 62, 248],
                            );
                            draw_chevron_left(&mut c, cx0 + sc(12.0), rcy, sc(4.2), s, [238, 186, 68, 255]);
                            draw_chevron_right(&mut c, cx1 - sc(12.0), rcy, sc(4.2), s, [238, 186, 68, 255]);

                            let left_limit = cx0 + sc(24.0);
                            let mut right_limit = cx1 - sc(24.0);
                            if let Some(tag) = pending_tag {
                                let avail = (right_limit - left_limit).max(16.0);
                                let (vw, _) = font::measure_proportional(value, val_font, Weight::SemiBold, 0, traditional_cjk);
                                let tag_w = draw_pending_tag_right(
                                    &mut c,
                                    tag,
                                    right_limit,
                                    rcy,
                                    avail,
                                    vw as f32,
                                    s,
                                    traditional_cjk,
                                );
                                right_limit -= tag_w + sc(6.0);
                            } else if *live {
                                let (lw, _) = font::measure_proportional("(Live)", live_font, Weight::Regular, 0, traditional_cjk);
                                let lx = (right_limit - lw as f32).round() as i32;
                                draw_text_centered_y(
                                    &mut c,
                                    lx,
                                    rcy,
                                    "(Live)",
                                    live_font,
                                    Weight::Regular,
                                    0,
                                    traditional_cjk,
                                    [56, 216, 134],
                                    None,
                                );
                                right_limit = lx as f32 - sc(6.0);
                            } else if *amber_dot {
                                c.fill_circle(right_limit - sc(4.0), rcy, sc(2.6), [236, 176, 56, 255]);
                                right_limit -= sc(12.0);
                            }

                            let (vw, _) = font::measure_proportional(value, val_font, Weight::SemiBold, 0, traditional_cjk);
                            let value_x = if pending_tag.is_some() {
                                left_limit
                            } else {
                                ((cx0 + cx1) * 0.5 - vw as f32 * 0.5)
                                    .clamp(left_limit, (right_limit - vw as f32).max(left_limit))
                            };
                            draw_text_centered_y(
                                &mut c,
                                value_x.round() as i32,
                                rcy,
                                value,
                                val_font,
                                Weight::SemiBold,
                                0,
                                traditional_cjk,
                                [248, 206, 92],
                                Some(right_limit.round() as i32),
                            );
                        } else {
                            c.round_rect(
                                cx0,
                                pill_y0,
                                cx1,
                                pill_y1,
                                sc(4.5),
                                [14, 18, 28, 218],
                                sc(1.0).max(1.0),
                                [44, 52, 72, 220],
                            );
                            draw_chevron_down(&mut c, cx1 - sc(12.0), rcy, sc(3.8), s, [204, 154, 58, 235]);

                            let left_limit = cx0 + sc(12.0);
                            let mut right_limit = cx1 - sc(24.0);
                            if let Some(tag) = pending_tag {
                                let avail = (right_limit - left_limit).max(16.0);
                                let (vw, _) = font::measure_proportional(value, val_font, Weight::Regular, 0, traditional_cjk);
                                let tag_w = draw_pending_tag_right(
                                    &mut c,
                                    tag,
                                    right_limit,
                                    rcy,
                                    avail,
                                    vw as f32,
                                    s,
                                    traditional_cjk,
                                );
                                right_limit -= tag_w + sc(6.0);
                            } else if *live {
                                let (lw, _) = font::measure_proportional("(Live)", live_font, Weight::Regular, 0, traditional_cjk);
                                let lx = (right_limit - lw as f32).round() as i32;
                                draw_text_centered_y(
                                    &mut c,
                                    lx,
                                    rcy,
                                    "(Live)",
                                    live_font,
                                    Weight::Regular,
                                    0,
                                    traditional_cjk,
                                    [54, 214, 132],
                                    None,
                                );
                                right_limit = lx as f32 - sc(8.0);
                            } else if *amber_dot {
                                c.fill_circle(right_limit - sc(3.0), rcy, sc(2.6), [236, 176, 56, 240]);
                                right_limit -= sc(12.0);
                            }

                            draw_text_centered_y(
                                &mut c,
                                left_limit.round() as i32,
                                rcy,
                                value,
                                val_font,
                                Weight::Regular,
                                0,
                                traditional_cjk,
                                [222, 228, 238],
                                Some(right_limit.round() as i32),
                            );
                        }
                    }
                    RowControl::Toggle {
                        on,
                        state_label,
                        live,
                        amber_dot,
                        pending_tag,
                    } => {
                        draw_menu_toggle(&mut c, cx0, rcy, s, *on);
                        let mut tx = (cx0 + sc(44.0)).round() as i32;
                        let st_col = if *on { [62, 224, 138] } else { [170, 180, 198] };
                        let st_w = if *on { Weight::SemiBold } else { Weight::Regular };
                        tx += draw_text_centered_y(
                            &mut c,
                            tx,
                            rcy,
                            state_label,
                            val_font,
                            st_w,
                            0,
                            traditional_cjk,
                            st_col,
                            Some(cx1.round() as i32),
                        );
                        if let Some(tag) = pending_tag {
                            let tag_x0 = tx as f32 + sc(8.0);
                            let avail = (cx1 - tag_x0).max(16.0);
                            draw_pending_tag_left(&mut c, tag, tag_x0, rcy, avail, s, traditional_cjk);
                        } else if *live {
                            tx += sc(6.0).round() as i32;
                            draw_text_centered_y(
                                &mut c,
                                tx,
                                rcy,
                                "(Live)",
                                live_font,
                                Weight::Regular,
                                0,
                                traditional_cjk,
                                [54, 214, 132],
                                Some(cx1.round() as i32),
                            );
                        } else if *amber_dot {
                            c.fill_circle(tx as f32 + sc(9.0), rcy, sc(2.6), [236, 176, 56, 240]);
                        }
                    }
                    RowControl::Slider { at, marks, .. } => {
                        c.round_rect(
                            cx0,
                            pill_y0,
                            cx1,
                            pill_y1,
                            sc(4.5),
                            if *selected { [17, 21, 31, 220] } else { [14, 18, 28, 218] },
                            sc(if *selected { 1.1 } else { 1.0 }).max(1.0),
                            if *selected { [230, 176, 62, 248] } else { [44, 52, 72, 220] },
                        );
                        let chevron = if *selected { [238, 186, 68, 255] } else { [120, 100, 62, 220] };
                        draw_chevron_left(&mut c, cx0 + sc(12.0), rcy, sc(4.2), s, chevron);
                        draw_chevron_right(&mut c, cx1 - sc(12.0), rcy, sc(4.2), s, chevron);
                        draw_slider_bar(&mut c, px(SLIDER_X0), px(SLIDER_X1), rcy, s, *at, marks, *selected);
                    }
                    RowControl::Action { badge, confirming } => {
                        let fill = if *confirming {
                            [96, 58, 14, 228]
                        } else if *selected {
                            [30, 26, 22, 225]
                        } else {
                            [18, 21, 30, 220]
                        };
                        let border = if *selected || *confirming {
                            [232, 178, 62, 250]
                        } else {
                            [142, 108, 46, 220]
                        };
                        c.round_rect(cx0, pill_y0, cx1, pill_y1, sc(4.5), fill, sc(1.05).max(1.0), border);
                        draw_external_open_icon(
                            &mut c,
                            cx1 - sc(13.0),
                            rcy,
                            sc(4.8),
                            s,
                            if *selected || *confirming {
                                [246, 198, 78, 255]
                            } else {
                                [214, 162, 58, 230]
                            },
                        );
                        let (bw, _) = font::measure_proportional(badge, val_font, Weight::SemiBold, 0, traditional_cjk);
                        let text_col = if *confirming {
                            [255, 228, 128]
                        } else {
                            [238, 188, 74]
                        };
                        let bx = ((cx0 + cx1 - sc(16.0)) * 0.5 - bw as f32 * 0.5).max(cx0 + sc(10.0));
                        draw_text_centered_y(
                            &mut c,
                            bx.round() as i32,
                            rcy,
                            badge,
                            val_font,
                            Weight::SemiBold,
                            0,
                            traditional_cjk,
                            text_col,
                            Some((cx1 - sc(26.0)).round() as i32),
                        );
                    }
                }
            }
        }
    }

    // 7. Vertical Scrollbar on right edge of settings pane.
    let track_x0 = px(SCROLL_X0);
    let track_x1 = px(SCROLL_X0 + SCROLL_W);
    let track_y0 = py(status_y1 + 6.0);
    let track_y1 = py(688.0);
    let track_h = (track_y1 - track_y0).max(1.0);
    c.round_rect(
        track_x0,
        track_y0,
        track_x1,
        track_y1,
        sc(SCROLL_W * 0.5),
        [30, 36, 52, 145],
        0.0,
        [0; 4],
    );
    let total = view.total_rows.max(1) as f32;
    let visible = (view.visible_rows.max(1) as f32).min(total);
    let thumb_h = (track_h * (visible / total)).clamp(sc(38.0), track_h);
    let max_scroll = (view.total_rows.saturating_sub(view.visible_rows)).max(1) as f32;
    let frac = (view.scroll_top as f32 / max_scroll).clamp(0.0, 1.0);
    let thumb_y0 = track_y0 + (track_h - thumb_h) * frac;
    c.round_rect(
        track_x0,
        thumb_y0,
        track_x1,
        thumb_y0 + thumb_h,
        sc(SCROLL_W * 0.5),
        [224, 166, 54, 245],
        0.0,
        [0; 4],
    );

    // 7. Bottom Info / Notice Card (`y = 708..768`).
    let info_fill = if view.info_amber {
        [44, 32, 14, 232]
    } else {
        [15, 19, 30, 232]
    };
    let info_border = if view.info_amber {
        [214, 158, 54, 235]
    } else {
        [48, 57, 78, 220]
    };
    c.round_rect(
        px(12.0),
        py(INFO_Y0),
        px(PANEL_W - 12.0),
        py(INFO_Y1),
        sc(8.0),
        info_fill,
        sc(1.0).max(1.0),
        info_border,
    );
    let info_cy = py((INFO_Y0 + INFO_Y1) * 0.5);
    draw_info_icon(&mut c, px(36.0), info_cy, sc(10.0), s, [234, 178, 60, 255]);

    let info_x0 = px(58.0).round() as i32;
    let info_max_w = (px(PANEL_W - 42.0) - px(58.0)).max(80.0) as u32;
    let info = layout_info_text(&view.info_text, info_max_w, s, traditional_cjk, super::menu_text_fit());
    let info_col = if view.info_amber {
        [248, 208, 102]
    } else {
        [218, 226, 240]
    };
    let info_clip = Some(px(PANEL_W - 20.0).round() as i32);
    let above = info.lines.len().saturating_sub(1) as f32 * 0.5;
    for (n, line) in info.lines.iter().enumerate() {
        let cy = info_cy + (n as f32 - above) * info.spacing;
        draw_text_centered_y(&mut c, info_x0, cy, line, info.font_px, Weight::Regular, 0, traditional_cjk, info_col, info_clip);
    }

    // 8. Bottom Keybind Footer Bar + optional one-line restart legend at page foot.
    if let Some(legend) = &view.restart_legend {
        draw_footer_bar(&mut c, view, ox, py(FOOTER_CY_WITH_LEGEND), PANEL_W * s, s, traditional_cjk);
        draw_restart_legend(&mut c, legend, ox, py(LEGEND_CY), PANEL_W * s, s, traditional_cjk);
    } else {
        draw_footer_bar(&mut c, view, ox, py(FOOTER_CY), PANEL_W * s, s, traditional_cjk);
    }

    Picture {
        width,
        height,
        pixels,
        alpha_blend: true,
    }
}

/// Computes font size and total pill width for a highlighted restart-pending tag.
fn layout_pending_tag(tag: &str, max_w: f32, s: f32, traditional_cjk: bool) -> (u32, f32, f32) {
    let pad_x = (6.0 * s).max(3.0);
    let f_norm = (11.0 * s).round().max(8.0) as u32;
    let (tw_norm, _) = font::measure_proportional(tag, f_norm, Weight::SemiBold, 0, traditional_cjk);
    let w_norm = tw_norm as f32 + pad_x * 2.0;
    if w_norm <= max_w {
        return (f_norm, w_norm, pad_x);
    }
    let f_sm = (9.5 * s).round().max(8.0) as u32;
    let pad_sm = (4.5 * s).max(2.5);
    let (tw_sm, _) = font::measure_proportional(tag, f_sm, Weight::SemiBold, 0, traditional_cjk);
    let w_sm = (tw_sm as f32 + pad_sm * 2.0).min(max_w);
    (f_sm, w_sm, pad_sm)
}

#[allow(clippy::too_many_arguments)]
fn draw_pending_tag_pill(
    c: &mut Canvas<'_>,
    tag: &str,
    x0: f32,
    cy: f32,
    w: f32,
    font_px: u32,
    pad_x: f32,
    s: f32,
    traditional_cjk: bool,
) {
    let half_h = (8.0 * s).max(5.5);
    c.round_rect(
        x0,
        cy - half_h,
        x0 + w,
        cy + half_h,
        (3.5 * s).max(2.0),
        [62, 42, 14, 232],
        (0.95 * s).max(1.0),
        [236, 178, 58, 240],
    );
    let tx = (x0 + pad_x).round() as i32;
    let max_tx = (x0 + w - pad_x + 1.0).round() as i32;
    draw_text_centered_y(
        c,
        tx,
        cy,
        tag,
        font_px,
        Weight::SemiBold,
        0,
        traditional_cjk,
        [255, 214, 102],
        Some(max_tx),
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_pending_tag_right(
    c: &mut Canvas<'_>,
    tag: &str,
    right_limit: f32,
    cy: f32,
    avail: f32,
    value_w: f32,
    s: f32,
    traditional_cjk: bool,
) -> f32 {
    let gap = 6.0 * s;
    let max_tag_w = (avail - value_w - gap).max(avail * 0.48).min(avail * 0.68).max(16.0);
    let (font_px, pill_w, pad_x) = layout_pending_tag(tag, max_tag_w, s, traditional_cjk);
    let x0 = (right_limit - pill_w).max(right_limit - avail);
    draw_pending_tag_pill(c, tag, x0, cy, pill_w, font_px, pad_x, s, traditional_cjk);
    pill_w
}

fn draw_pending_tag_left(
    c: &mut Canvas<'_>,
    tag: &str,
    x0: f32,
    cy: f32,
    avail: f32,
    s: f32,
    traditional_cjk: bool,
) {
    let (font_px, pill_w, pad_x) = layout_pending_tag(tag, avail, s, traditional_cjk);
    draw_pending_tag_pill(c, tag, x0, cy, pill_w, font_px, pad_x, s, traditional_cjk);
}

fn draw_restart_legend(
    c: &mut Canvas<'_>,
    legend: &str,
    panel_x0: f32,
    cy: f32,
    panel_w: f32,
    s: f32,
    traditional_cjk: bool,
) {
    let f_leg = (11.5 * s).round().max(8.0) as u32;
    let max_x = (panel_x0 + panel_w - 16.0 * s).round() as i32;
    let min_x = (panel_x0 + 16.0 * s).round() as i32;
    if let Some(rest) = legend.strip_prefix('*') {
        let (sw, _) = font::measure_proportional("*", f_leg, Weight::Bold, 0, traditional_cjk);
        let (rw, _) = font::measure_proportional(rest, f_leg, Weight::Regular, 0, traditional_cjk);
        let total_w = (sw + rw) as f32;
        let x0 = ((panel_x0 + (panel_w - total_w) * 0.5).round() as i32).max(min_x);
        let adv = draw_text_centered_y(
            c,
            x0,
            cy,
            "*",
            f_leg,
            Weight::Bold,
            0,
            traditional_cjk,
            [248, 194, 68],
            Some(max_x),
        );
        draw_text_centered_y(
            c,
            x0 + adv,
            cy,
            rest,
            f_leg,
            Weight::Regular,
            0,
            traditional_cjk,
            [176, 186, 206],
            Some(max_x),
        );
    } else {
        let (lw, _) = font::measure_proportional(legend, f_leg, Weight::Regular, 0, traditional_cjk);
        let x0 = ((panel_x0 + (panel_w - lw as f32) * 0.5).round() as i32).max(min_x);
        draw_text_centered_y(
            c,
            x0,
            cy,
            legend,
            f_leg,
            Weight::Regular,
            0,
            traditional_cjk,
            [176, 186, 206],
            Some(max_x),
        );
    }
}

/// Rasterises a short non-interactive on-screen notice banner in Xiaohu's
/// obsidian + warm-amber pill style (same backdrop as the corner FPS pill,
/// rendered via zero-cost `CopyTextureRegion`).
pub(super) fn raster_notice(text: &str, back_w: u32, back_h: u32) -> Picture {
    let s = menu_scale(back_w, back_h);
    let traditional_cjk = xiaohu_core::i18n::language() == "zh-TW";
    let font_px = (14.5 * s).round().max(10.0) as u32;
    let bar_w = (4.0 * s).round().max(2.0);
    let pad_left = bar_w + 12.0 * s;
    let icon_r = 6.2 * s;
    let icon_gap = 9.0 * s;
    let pad_right = 16.0 * s;
    let text_x0 = pad_left + icon_r * 2.0 + icon_gap;
    let max_panel_w = ((back_w as f32) * 0.78).max(240.0).min(1100.0 * s);
    let max_text_w = (max_panel_w - text_x0 - pad_right).max(80.0).floor() as u32;

    let lines = wrap_proportional(text, max_text_w, font_px, Weight::Bold, traditional_cjk, 2);
    fn split_colon(line: &str) -> Option<(&str, &str)> {
        let (idx, sep_len) = line
            .find(':')
            .map(|i| (i, 1))
            .or_else(|| line.find('：').map(|i| (i, '：'.len_utf8())))?;
        Some((&line[..idx + sep_len], &line[idx + sep_len..]))
    }
    let widest_line = if lines.len() == 1 {
        if let Some((prefix, rest)) = split_colon(&lines[0]) {
            let (pw, _) = font::measure_proportional(prefix, font_px, Weight::Bold, 0, traditional_cjk);
            let (rw, _) = font::measure_proportional(rest, font_px, Weight::SemiBold, 0, traditional_cjk);
            pw + rw
        } else {
            font::measure_proportional(&lines[0], font_px, Weight::SemiBold, 0, traditional_cjk).0
        }
    } else {
        lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let w = if i == 0 { Weight::Bold } else { Weight::SemiBold };
                font::measure_proportional(l, font_px, w, 0, traditional_cjk).0
            })
            .max()
            .unwrap_or(0)
    };
    let width = ((text_x0 + widest_line as f32 + pad_right + 2.0).ceil() as u32)
        .clamp(120, back_w.max(120));
    let line_h = (font_px as f32 * 1.38).ceil();
    let pad_y = (10.0 * s).round().max(6.0);
    let height = ((pad_y * 2.0 + line_h * lines.len().max(1) as f32).ceil() as u32)
        .clamp(28, back_h.max(28));

    let mut pixels = vec![[14u8, 18, 26, 255]; (width * height) as usize];
    let mut c = Canvas {
        pixels: &mut pixels,
        width: width as i32,
        height: height as i32,
    };
    c.draw_pill_backdrop(s);

    let mid_y = height as f32 * 0.5;
    draw_icon(&mut c, MenuIcon::Restart, pad_left + icon_r, mid_y, icon_r, s, [252, 198, 72, 255]);

    let tx0 = text_x0.round() as i32;
    let clip_x = (width as f32 - pad_right + 2.0).round() as i32;
    if lines.len() == 1 {
        let line = &lines[0];
        if let Some((prefix, rest)) = split_colon(line) {
            let adv = draw_text_centered_y(
                &mut c,
                tx0,
                mid_y,
                prefix,
                font_px,
                Weight::Bold,
                0,
                traditional_cjk,
                [255, 204, 78],
                Some(clip_x),
            );
            draw_text_centered_y(
                &mut c,
                tx0 + adv,
                mid_y,
                rest,
                font_px,
                Weight::SemiBold,
                0,
                traditional_cjk,
                [244, 247, 252],
                Some(clip_x),
            );
        } else {
            draw_text_centered_y(
                &mut c,
                tx0,
                mid_y,
                line,
                font_px,
                Weight::SemiBold,
                0,
                traditional_cjk,
                [255, 208, 92],
                Some(clip_x),
            );
        }
    } else if lines.len() >= 2 {
        let y0 = mid_y - line_h * 0.5;
        let y1 = mid_y + line_h * 0.5;
        draw_text_centered_y(
            &mut c,
            tx0,
            y0,
            &lines[0],
            font_px,
            Weight::Bold,
            0,
            traditional_cjk,
            [255, 204, 78],
            Some(clip_x),
        );
        draw_text_centered_y(
            &mut c,
            tx0,
            y1,
            &lines[1],
            font_px,
            Weight::SemiBold,
            0,
            traditional_cjk,
            [244, 247, 252],
            Some(clip_x),
        );
    }

    Picture {
        width,
        height,
        pixels,
        alpha_blend: false,
    }
}

/// Sleek obsidian-navy translucent glass panel matching the target aesthetic:
/// soft dark outer shadow, deep obsidian fill (`alpha ~236`), subtle warm emblem
/// ambient glow at top-left, and crisp `1px` warm-amber-to-slate border.
fn draw_menu_shell(c: &mut Canvas<'_>, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, s: f32) {
    let (w, h) = (x1 - x0, y1 - y0);
    let (cx, cy, hx, hy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5, w * 0.5, h * 0.5);
    let border_w = (1.15 * s).max(1.0);
    let shadow_r = (9.0 * s).max(4.0);

    let ix0 = (x0 - shadow_r - 1.0).floor().max(0.0) as i32;
    let iy0 = (y0 - shadow_r - 1.0).floor().max(0.0) as i32;
    let ix1 = (x1 + shadow_r + 1.0).ceil().min(c.width as f32) as i32;
    let iy1 = (y1 + shadow_r + 1.0).ceil().min(c.height as f32) as i32;

    let inset = r + border_w + 2.0;
    let (core_x0, core_x1) = ((x0 + inset).ceil() as i32, (x1 - inset).floor() as i32);
    let (core_y0, core_y1) = ((y0 + inset).ceil() as i32, (y1 - inset).floor() as i32);

    let panel_fill = |px: f32, py: f32| -> [u8; 4] {
        let nx = ((px - x0) / w).clamp(0.0, 1.0);
        let ny = ((py - y0) / h).clamp(0.0, 1.0);
        // Subtle warm header ambient lift near top-left Xiaohu emblem, fading cleanly into deep navy.
        let top_band = (1.0 - (ny * 9.0).min(1.0)).powi(2);
        let left_warm = (1.0 - ((nx - 0.08).abs() * 2.4).min(1.0)).powi(2);
        let warm = (top_band * (0.30 + 0.70 * left_warm)).clamp(0.0, 1.0);
        let base_r = 16.0 + warm * 20.0 + (1.0 - ny) * 2.0;
        let base_g = 19.0 + warm * 11.0 + (1.0 - ny) * 2.0;
        let base_b = 30.0 - warm * 2.0 + (1.0 - ny) * 2.0;
        [base_r as u8, base_g as u8, base_b as u8, 238]
    };

    let border_color = |px: f32, py: f32| -> [u8; 4] {
        let nx = ((px - x0) / w).clamp(0.0, 1.0);
        let ny = ((py - y0) / h).clamp(0.0, 1.0);
        // Warm golden-bronze edge along top and upper-right, tapering smoothly to slate-navy at bottom/left.
        let top_shine = (1.0 - (ny * 7.5).min(1.0)).powi(2) * (0.45 + 0.55 * (1.0 - ((nx - 0.14).abs() * 1.6).min(1.0)));
        let right_shine = ((nx - 0.92) / 0.08).clamp(0.0, 1.0) * (1.0 - (ny * 1.15).clamp(0.0, 1.0)).powi(2) * 0.55;
        let warm = (top_shine + right_shine).clamp(0.0, 1.0);
        [
            lerp_u8(54, 212, warm),
            lerp_u8(62, 160, warm),
            lerp_u8(84, 62, warm),
            lerp_u8(200, 240, warm),
        ]
    };

    for y in iy0..iy1 {
        let py = y as f32 + 0.5;
        let ny = ((py - y0) / h).clamp(0.0, 1.0);
        let in_core_y = y >= core_y0 && y < core_y1;
        let row_off = (y * c.width) as usize;
        if in_core_y && ny > 0.14 {
            let lift = (1.0 - ny) * 2.0;
            let flat = [(16.0 + lift) as u8, (19.0 + lift) as u8, (30.0 + lift) as u8, 238];
            let mut x = ix0;
            while x < ix1 {
                if x == core_x0 && core_x0 < core_x1 {
                    c.pixels[row_off + core_x0 as usize..row_off + core_x1 as usize].fill(flat);
                    x = core_x1;
                    continue;
                }
                let px = x as f32 + 0.5;
                let d = sd_round_rect(px, py, cx, cy, hx, hy, r);
                if d <= shadow_r {
                    if d > 0.5 {
                        let t = (1.0 - d / shadow_r).clamp(0.0, 1.0);
                        let a = (t * t * 92.0).round() as u8;
                        if a > 0 {
                            c.blend_px(x, y, [4, 6, 12, a]);
                        }
                    } else {
                        let c_out = (0.5 - d).clamp(0.0, 1.0);
                        let c_in = (0.5 - (d + border_w)).clamp(0.0, 1.0);
                        if c_in > 0.002 {
                            c.blend_cov(x, y, flat, c_in);
                        }
                        let c_bd = (c_out - c_in).max(0.0);
                        if c_bd > 0.002 {
                            c.blend_cov(x, y, border_color(px, py), c_bd);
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
                c.pixels[row_off + x as usize] = panel_fill(px, py);
                continue;
            }
            let d = sd_round_rect(px, py, cx, cy, hx, hy, r);
            if d > shadow_r {
                continue;
            }
            if d > 0.5 {
                let t = (1.0 - d / shadow_r).clamp(0.0, 1.0);
                let a = (t * t * 92.0).round() as u8;
                if a > 0 {
                    c.blend_px(x, y, [4, 6, 12, a]);
                }
                continue;
            }
            let c_out = (0.5 - d).clamp(0.0, 1.0);
            let c_in = (0.5 - (d + border_w)).clamp(0.0, 1.0);
            let fill = panel_fill(px, py);
            if c_in > 0.002 {
                c.blend_cov(x, y, fill, c_in);
            }
            let c_bd = (c_out - c_in).max(0.0);
            if c_bd > 0.002 {
                c.blend_cov(x, y, border_color(px, py), c_bd);
            }
        }
    }
}

/// The number of a slider, set against `right`; where it begins.
#[allow(clippy::too_many_arguments)]
fn draw_slider_value(
    c: &mut Canvas<'_>,
    value: &str,
    live: bool,
    amber_dot: bool,
    selected: bool,
    mut right: f32,
    cy: f32,
    s: f32,
    traditional_cjk: bool,
) -> f32 {
    if live {
        let font_px = (11.6 * s).round().max(8.0) as u32;
        let (w, _) = font::measure_proportional("(Live)", font_px, Weight::Regular, 0, traditional_cjk);
        right -= w as f32;
        let x = right.round() as i32;
        draw_text_centered_y(c, x, cy, "(Live)", font_px, Weight::Regular, 0, traditional_cjk, [56, 216, 134], None);
        right -= 7.0 * s;
    } else if amber_dot {
        c.fill_circle(right - 4.0 * s, cy, 2.6 * s, [236, 176, 56, 255]);
        right -= 12.0 * s;
    }
    let (weight, colour) =
        if selected { (Weight::SemiBold, [248, 206, 92]) } else { (Weight::Regular, [222, 228, 238]) };
    let font_px = (13.5 * s).round().max(8.0) as u32;
    let (w, _) = font::measure_proportional(value, font_px, weight, 0, traditional_cjk);
    let x = right - w as f32;
    draw_text_centered_y(c, x.round() as i32, cy, value, font_px, weight, 0, traditional_cjk, colour, None);
    x
}

/// The bar of a slider from `x0` to `x1`: filled up to the knob, a tick at each mark.
#[allow(clippy::too_many_arguments)]
fn draw_slider_bar(c: &mut Canvas<'_>, x0: f32, x1: f32, cy: f32, s: f32, at: u16, marks: &[u16], selected: bool) {
    let x_of = |at: u16| x0 + (x1 - x0) * f32::from(at) / f32::from(u16::MAX);
    let half = 2.0 * s;
    let knob = x_of(at);
    c.round_rect(x0, cy - half, x1, cy + half, half, [46, 54, 74, 245], 0.0, [0; 4]);
    let fill = if selected { [242, 188, 66, 255] } else { [176, 136, 58, 240] };
    c.round_rect(x0, cy - half, knob.max(x0 + 2.0 * half), cy + half, half, fill, 0.0, [0; 4]);
    for &mark in marks {
        let x = x_of(mark);
        let w = (0.7 * s).max(0.5);
        c.round_rect(x - w, cy - 5.5 * s, x + w, cy + 5.5 * s, 0.0, [150, 162, 188, 210], 0.0, [0; 4]);
    }
    let (edge, face) =
        if selected { ([92, 64, 18, 255], [255, 226, 142, 255]) } else { ([40, 48, 66, 255], [206, 214, 230, 255]) };
    c.fill_circle(knob, cy, 7.0 * s, edge);
    c.fill_circle(knob, cy, 5.4 * s, face);
}

/// Glowing emerald (ON) or recessed slate (OFF) toggle switch tuned to match the mockup.
fn draw_menu_toggle(c: &mut Canvas<'_>, x0: f32, cy: f32, s: f32, on: bool) {
    let w = 36.0 * s;
    let h = 18.0 * s;
    let r = h * 0.5;
    let y0 = cy - r;
    let y1 = cy + r;
    let x1 = x0 + w;

    if on {
        c.round_rect(
            x0 - 2.5 * s,
            y0 - 2.5 * s,
            x1 + 2.5 * s,
            y1 + 2.5 * s,
            r + 2.5 * s,
            [36, 224, 118, 48],
            0.0,
            [0; 4],
        );
        c.round_rect_hgrad(
            x0,
            y0,
            x1,
            y1,
            r,
            [26, 184, 96, 255],
            [62, 232, 136, 255],
            (1.0 * s).max(1.0),
            [116, 248, 174, 215],
        );
        let knob_x = x1 - r;
        c.fill_circle(knob_x, cy + 0.6 * s, r - 2.2 * s, [12, 54, 28, 110]);
        c.fill_circle(knob_x, cy, r - 2.4 * s, [252, 254, 255, 255]);
    } else {
        c.round_rect(
            x0,
            y0,
            x1,
            y1,
            r,
            [42, 50, 68, 240],
            (1.0 * s).max(1.0),
            [70, 82, 106, 215],
        );
        let knob_x = x0 + r;
        c.fill_circle(knob_x, cy + 0.5 * s, r - 2.2 * s, [10, 13, 20, 115]);
        c.fill_circle(knob_x, cy, r - 2.5 * s, [224, 232, 244, 255]);
    }
}

/// Tiny decorative inline switch beside `CHANGES AUTO-SAVE`.
fn draw_mini_switch(c: &mut Canvas<'_>, x0: f32, cy: f32, s: f32) {
    let w = 22.0 * s;
    let h = 11.5 * s;
    let r = h * 0.5;
    c.round_rect(
        x0,
        cy - r,
        x0 + w,
        cy + r,
        r,
        [38, 46, 64, 235],
        (0.9 * s).max(1.0),
        [78, 90, 114, 210],
    );
    c.fill_circle(x0 + w - r, cy, r - 1.9 * s, [238, 244, 252, 255]);
}

// ---------------------------------------------------------------------------
// Top Page Tab Bar Layout & Rendering
// ---------------------------------------------------------------------------

/// How the top page tabs were fitted into the available tab-strip width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabFitMode {
    /// All tabs fit at the default font size with full labels.
    Normal,
    /// Font shrunk one step so all tabs fit with full labels.
    ShrunkFont,
    /// Shrunk font plus ellipsis abbreviation so all tabs fit without scrolling.
    Ellipsis,
    /// Horizontally scrolled keeping the active tab fully visible.
    Scrolled,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TabSlot {
    pub(crate) index: usize,
    pub(crate) x0: f32,
    pub(crate) x1: f32,
    pub(crate) label: String,
    pub(crate) abbreviated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TabBarLayout {
    pub(crate) mode: TabFitMode,
    pub(crate) font_px: u32,
    pub(crate) pad_x: f32,
    pub(crate) items: Vec<TabSlot>,
    pub(crate) viewport_x0: f32,
    pub(crate) viewport_x1: f32,
    pub(crate) can_scroll_left: bool,
    pub(crate) can_scroll_right: bool,
}

/// Computes the top tab-bar layout in the exact fallback order:
/// 1. Default font, full labels (`Normal`).
/// 2. Shrink font one step, full labels (`ShrunkFont`).
/// 3. Abbreviate overflowing labels with `...` (`Ellipsis`).
/// 4. Scroll horizontally keeping `active_idx` fully visible (`Scrolled`).
///
/// Coordinates in the returned [`TabSlot`]s are relative to `0.0..available_w`.
pub(crate) fn layout_tab_bar<M, E>(
    labels: &[&str],
    active_idx: usize,
    available_w: f32,
    s: f32,
    measure: M,
    elide: E,
) -> TabBarLayout
where
    M: Fn(&str, u32, bool) -> u32,
    E: Fn(&str, u32, u32, bool) -> String,
{
    let n = labels.len();
    let font_normal = (14.5 * s).round().max(9.0) as u32;
    let font_small = (12.0 * s).round().max(8.0) as u32;
    if n == 0 || available_w <= 1.0 {
        return TabBarLayout {
            mode: TabFitMode::Normal,
            font_px: font_normal,
            pad_x: 18.0 * s,
            items: Vec::new(),
            viewport_x0: 0.0,
            viewport_x1: available_w.max(0.0),
            can_scroll_left: false,
            can_scroll_right: false,
        };
    }

    let active_idx = active_idx.min(n - 1);
    let icon_slot_w = 20.0 * s;

    // Stage 1: Default font, comfortable padding.
    let pad_normal = 18.0 * s;
    let gap_normal = 8.0 * s;
    let min_comfort_w = 132.0 * s;
    let chrome_normal = icon_slot_w + 2.0 * pad_normal;
    let widths_normal: Vec<f32> = labels
        .iter()
        .enumerate()
        .map(|(i, lbl)| (measure(lbl, font_normal, i == active_idx) as f32 + chrome_normal).max(min_comfort_w))
        .collect();
    let total_normal: f32 = widths_normal.iter().sum::<f32>() + (n - 1) as f32 * gap_normal;
    if total_normal <= available_w {
        let mut x = (available_w - total_normal) * 0.5;
        let items = labels
            .iter()
            .enumerate()
            .map(|(i, &lbl)| {
                let x0 = x;
                let x1 = x0 + widths_normal[i];
                x = x1 + gap_normal;
                TabSlot {
                    index: i,
                    x0,
                    x1,
                    label: lbl.to_owned(),
                    abbreviated: false,
                }
            })
            .collect();
        return TabBarLayout {
            mode: TabFitMode::Normal,
            font_px: font_normal,
            pad_x: pad_normal,
            items,
            viewport_x0: 0.0,
            viewport_x1: available_w,
            can_scroll_left: false,
            can_scroll_right: false,
        };
    }

    // Stage 2: Shrink the font a step, tighter padding.
    let pad_small = 12.0 * s;
    let gap_small = 6.0 * s;
    let min_small_w = 92.0 * s;
    let chrome_small = icon_slot_w + 2.0 * pad_small;
    let text_widths_small: Vec<f32> = labels
        .iter()
        .enumerate()
        .map(|(i, lbl)| measure(lbl, font_small, i == active_idx) as f32)
        .collect();
    let widths_small: Vec<f32> = text_widths_small
        .iter()
        .map(|&tw| (tw + chrome_small).max(min_small_w))
        .collect();
    let total_small: f32 = widths_small.iter().sum::<f32>() + (n - 1) as f32 * gap_small;
    if total_small <= available_w {
        let mut x = (available_w - total_small) * 0.5;
        let items = labels
            .iter()
            .enumerate()
            .map(|(i, &lbl)| {
                let x0 = x;
                let x1 = x0 + widths_small[i];
                x = x1 + gap_small;
                TabSlot {
                    index: i,
                    x0,
                    x1,
                    label: lbl.to_owned(),
                    abbreviated: false,
                }
            })
            .collect();
        return TabBarLayout {
            mode: TabFitMode::ShrunkFont,
            font_px: font_small,
            pad_x: pad_small,
            items,
            viewport_x0: 0.0,
            viewport_x1: available_w,
            can_scroll_left: false,
            can_scroll_right: false,
        };
    }

    // Stage 3: Abbreviate overflowing labels with an ellipsis so all tabs fit.
    let min_elided_w = 78.0 * s;
    let min_total = n as f32 * min_elided_w + (n - 1) as f32 * gap_small;
    if min_total <= available_w {
        let mut budget = available_w - (n - 1) as f32 * gap_small;
        let desired: Vec<f32> = text_widths_small
            .iter()
            .map(|&tw| (tw + chrome_small).max(min_elided_w))
            .collect();
        let mut alloc = vec![0.0f32; n];
        let mut fixed = vec![false; n];
        let mut remaining = n;
        loop {
            if remaining == 0 {
                break;
            }
            let share = budget / remaining as f32;
            let mut newly_fixed = false;
            for i in 0..n {
                if !fixed[i] && desired[i] <= share {
                    alloc[i] = desired[i];
                    fixed[i] = true;
                    budget -= desired[i];
                    remaining -= 1;
                    newly_fixed = true;
                }
            }
            if !newly_fixed {
                for i in 0..n {
                    if !fixed[i] {
                        alloc[i] = share;
                    }
                }
                break;
            }
        }
        let total_elided: f32 = alloc.iter().sum::<f32>() + (n - 1) as f32 * gap_small;
        let mut x = ((available_w - total_elided) * 0.5).max(0.0);
        let items = labels
            .iter()
            .enumerate()
            .map(|(i, &lbl)| {
                let w = alloc[i];
                let x0 = x;
                let x1 = x0 + w;
                x = x1 + gap_small;
                let max_text_w = (w - chrome_small).max(8.0);
                let (label, abbreviated) = if text_widths_small[i] > max_text_w + 0.5 {
                    (elide(lbl, max_text_w.floor() as u32, font_small, i == active_idx), true)
                } else {
                    (lbl.to_owned(), false)
                };
                TabSlot {
                    index: i,
                    x0,
                    x1,
                    label,
                    abbreviated,
                }
            })
            .collect();
        return TabBarLayout {
            mode: TabFitMode::Ellipsis,
            font_px: font_small,
            pad_x: pad_small,
            items,
            viewport_x0: 0.0,
            viewport_x1: available_w,
            can_scroll_left: false,
            can_scroll_right: false,
        };
    }

    // Stage 4: Scroll the bar horizontally keeping the current tab fully visible.
    let scroll_ind_w = 18.0 * s;
    let view_w = (available_w - 2.0 * scroll_ind_w).max(min_elided_w);
    let max_single_tab_w = (view_w * 0.65).max(min_elided_w);
    let mut raw_slots = Vec::with_capacity(n);
    let mut cx = 0.0f32;
    for (i, &lbl) in labels.iter().enumerate() {
        let want = (text_widths_small[i] + chrome_small).clamp(min_elided_w, max_single_tab_w);
        let max_text_w = (want - chrome_small).max(8.0);
        let (label, abbreviated) = if text_widths_small[i] > max_text_w + 0.5 {
            (elide(lbl, max_text_w.floor() as u32, font_small, i == active_idx), true)
        } else {
            (lbl.to_owned(), false)
        };
        let x0 = cx;
        let x1 = x0 + want;
        cx = x1 + gap_small;
        raw_slots.push(TabSlot {
            index: i,
            x0,
            x1,
            label,
            abbreviated,
        });
    }
    let content_w = raw_slots.last().map_or(0.0, |slot| slot.x1);
    let active_slot = &raw_slots[active_idx];
    let active_mid = (active_slot.x0 + active_slot.x1) * 0.5;
    let max_scroll = (content_w - view_w).max(0.0);
    let scroll_x = (active_mid - view_w * 0.5).clamp(0.0, max_scroll);
    let shift = scroll_ind_w - scroll_x;
    for slot in &mut raw_slots {
        slot.x0 += shift;
        slot.x1 += shift;
    }

    TabBarLayout {
        mode: TabFitMode::Scrolled,
        font_px: font_small,
        pad_x: pad_small,
        items: raw_slots,
        viewport_x0: scroll_ind_w,
        viewport_x1: available_w - scroll_ind_w,
        can_scroll_left: scroll_x > 0.5,
        can_scroll_right: scroll_x + view_w < content_w - 0.5,
    }
}

/// Draws a top-rounded folder-style tab whose bottom edge sits flush on `y1`,
/// optionally leaving the bottom open so an active tab merges into the page below.
#[allow(clippy::too_many_arguments)]
fn draw_top_tab_shape(
    c: &mut Canvas<'_>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
    top_fill: [u8; 4],
    bot_fill: [u8; 4],
    border_w: f32,
    border_col: [u8; 4],
    clip_x0: i32,
    clip_x1: i32,
) {
    let w = x1 - x0;
    let h = y1 - y0;
    if w <= 1.0 || h <= 1.0 {
        return;
    }
    let r = radius.min(w * 0.5).min(h).max(0.0);
    // Extend the SDF rect below `y1` by `r + border_w + 2` so the bottom corners
    // are completely square and border-free when clipped at `y < y1`.
    let ext_y1 = y1 + r + border_w + 2.0;
    let (cx, cy, hx, hy) = (
        (x0 + x1) * 0.5,
        (y0 + ext_y1) * 0.5,
        w * 0.5,
        (ext_y1 - y0) * 0.5,
    );
    let ix0 = ((x0 - 1.0).floor() as i32).max(clip_x0).max(0);
    let ix1 = ((x1 + 1.0).ceil() as i32).min(clip_x1).min(c.width);
    let iy0 = ((y0 - 1.0).floor() as i32).max(0);
    let iy1 = (y1.ceil() as i32).min(c.height);
    if ix0 >= ix1 || iy0 >= iy1 {
        return;
    }
    for y in iy0..iy1 {
        let py = y as f32 + 0.5;
        let ty = ((py - y0) / h).clamp(0.0, 1.0);
        let fill = [
            lerp_u8(top_fill[0], bot_fill[0], ty),
            lerp_u8(top_fill[1], bot_fill[1], ty),
            lerp_u8(top_fill[2], bot_fill[2], ty),
            lerp_u8(top_fill[3], bot_fill[3], ty),
        ];
        for x in ix0..ix1 {
            let px = x as f32 + 0.5;
            let d = sd_round_rect(px, py, cx, cy, hx, hy, r);
            if d < 0.5 {
                let c_out = (0.5 - d).clamp(0.0, 1.0);
                if border_w > 0.0 && border_col[3] > 0 {
                    let c_in = (0.5 - (d + border_w)).clamp(0.0, 1.0);
                    if fill[3] > 0 && c_in > 0.002 {
                        c.blend_cov(x, y, fill, c_in);
                    }
                    let c_bd = (c_out - c_in).max(0.0);
                    if c_bd > 0.002 {
                        c.blend_cov(x, y, border_col, c_bd);
                    }
                } else if fill[3] > 0 {
                    c.blend_cov(x, y, fill, c_out);
                }
            }
        }
    }
}

/// Measures a bumper/keycap control pill at the left or right end of the top tab bar.
fn measure_hint_pill(label: &str, font_px: u32, with_chevron: bool, s: f32, traditional_cjk: bool) -> f32 {
    let (tw, _) = font::measure_proportional(label, font_px, Weight::Bold, 0, traditional_cjk);
    let pad_x = 10.0 * s;
    let chev = if with_chevron { 12.0 * s } else { 0.0 };
    (tw as f32 + pad_x * 2.0 + chev).max(38.0 * s)
}

#[allow(clippy::too_many_arguments)]
fn draw_hint_pill(
    c: &mut Canvas<'_>,
    x0: f32,
    cy: f32,
    w: f32,
    label: &str,
    font_px: u32,
    chevron_left: bool,
    chevron_right: bool,
    s: f32,
    traditional_cjk: bool,
) {
    let h = 24.0 * s;
    let y0 = cy - h * 0.5;
    let y1 = cy + h * 0.5;
    c.round_rect(
        x0,
        y0,
        x0 + w,
        y1,
        5.5 * s,
        [24, 30, 46, 238],
        (1.1 * s).max(1.0),
        [124, 102, 58, 228],
    );
    let (tw, _) = font::measure_proportional(label, font_px, Weight::Bold, 0, traditional_cjk);
    let tx = if chevron_left {
        draw_chevron_left(c, x0 + 10.5 * s, cy, 3.8 * s, s, [238, 186, 68, 250]);
        x0 + 17.0 * s + ((w - 17.0 * s - 8.0 * s) - tw as f32).max(0.0) * 0.5
    } else if chevron_right {
        draw_chevron_right(c, x0 + w - 10.5 * s, cy, 3.8 * s, s, [238, 186, 68, 250]);
        x0 + 8.0 * s + ((w - 17.0 * s - 8.0 * s) - tw as f32).max(0.0) * 0.5
    } else {
        x0 + (w - tw as f32) * 0.5
    };
    draw_text_centered_y(
        c,
        tx.round() as i32,
        cy,
        label,
        font_px,
        Weight::Bold,
        0,
        traditional_cjk,
        [244, 234, 206],
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_top_tab_bar(
    c: &mut Canvas<'_>,
    view: &MenuView,
    ox: f32,
    oy: f32,
    s: f32,
    one: i32,
    traditional_cjk: bool,
) {
    let px = |v: f32| ox + v * s;
    let py = |v: f32| oy + v * s;
    let sc = |v: f32| v * s;
    let fpx = |v: f32| (v * s).round().max(8.0) as u32;

    // Recessed obsidian trough behind the top tab strip so the raised active tab pops.
    c.fill_rect(
        px(1.5).round() as i32,
        py(TABBAR_Y0).round() as i32 + one,
        px(PANEL_W - 1.5).round() as i32,
        py(TABBAR_Y1).round() as i32,
        [9, 12, 20, 155],
    );

    let bar_cy = py((TABBAR_Y0 + TABBAR_Y1) * 0.5);
    let hint_font = fpx(12.0);
    let edge_pad = sc(16.0);
    let ctrl_gap = sc(12.0);

    // Left end: previous-page control (`LB` / `L1` / `PgUp`).
    let mut strip_x0 = ox + edge_pad;
    if let Some(prev) = &view.prev_page_hint {
        let pw = measure_hint_pill(prev, hint_font, true, s, traditional_cjk);
        draw_hint_pill(c, ox + edge_pad, bar_cy, pw, prev, hint_font, true, false, s, traditional_cjk);
        strip_x0 = ox + edge_pad + pw + ctrl_gap;
    }

    // Right end: next-page control (`RB` / `R1` / `PgDn`, plus optional `Tab` keycap).
    let mut strip_x1 = px(PANEL_W) - edge_pad;
    if let Some(next) = &view.next_page_hint {
        let nw = measure_hint_pill(next, hint_font, true, s, traditional_cjk);
        let nx0 = strip_x1 - nw;
        draw_hint_pill(c, nx0, bar_cy, nw, next, hint_font, false, true, s, traditional_cjk);
        strip_x1 = nx0;
        if let Some(alt) = &view.next_page_alt_hint {
            let aw = measure_hint_pill(alt, hint_font, false, s, traditional_cjk);
            let ax0 = strip_x1 - sc(6.0) - aw;
            draw_hint_pill(c, ax0, bar_cy, aw, alt, hint_font, false, false, s, traditional_cjk);
            strip_x1 = ax0;
        }
        strip_x1 -= ctrl_gap;
    }

    let available_w = (strip_x1 - strip_x0).max(1.0);
    let labels: Vec<&str> = view.page_tabs.iter().map(|t| t.label.as_str()).collect();
    let active_idx = view.page_tabs.iter().position(|t| t.active).unwrap_or(0);
    let layout = layout_tab_bar(
        &labels,
        active_idx,
        available_w,
        s,
        |text, px_h, active| {
            let weight = if active { Weight::Bold } else { Weight::Regular };
            font::measure_proportional(text, px_h, weight, 0, traditional_cjk).0
        },
        |text, max_w, px_h, active| {
            let weight = if active { Weight::Bold } else { Weight::Regular };
            elide_text(text, max_w, px_h, weight, 0, traditional_cjk)
        },
    );

    let clip_x0 = (strip_x0 + layout.viewport_x0).floor() as i32;
    let clip_x1 = (strip_x0 + layout.viewport_x1).ceil() as i32;
    let base_y = py(TABBAR_Y1);
    let base_yi = base_y.round() as i32;

    // Track the active tab's screen span so the baseline divider stops cleanly at its sides.
    let mut active_span: Option<(i32, i32)> = None;

    // Draw inactive tabs first, then the raised active tab on top.
    for pass_active in [false, true] {
        for slot in &layout.items {
            let tab = &view.page_tabs[slot.index];
            if tab.active != pass_active {
                continue;
            }
            let tx0 = strip_x0 + slot.x0;
            let tx1 = strip_x0 + slot.x1;
            if tx1 <= clip_x0 as f32 || tx0 >= clip_x1 as f32 {
                continue;
            }
            if tab.active {
                let y0 = py(TABBAR_Y0 + 5.0);
                let y1 = base_y + sc(1.2);
                draw_top_tab_shape(
                    c,
                    tx0,
                    y0,
                    tx1,
                    y1,
                    sc(7.5),
                    [94, 68, 22, 232],
                    [26, 25, 32, 245],
                    sc(1.35).max(1.0),
                    [236, 180, 62, 250],
                    clip_x0,
                    clip_x1,
                );
                // Crisp golden top accent cap inside the active tab.
                let cap_x0 = ((tx0 + sc(10.0)).round() as i32).max(clip_x0);
                let cap_x1 = ((tx1 - sc(10.0)).round() as i32).min(clip_x1);
                if cap_x0 < cap_x1 {
                    c.fill_rect(
                        cap_x0,
                        y0.round() as i32 + one,
                        cap_x1,
                        y0.round() as i32 + (sc(2.4).round() as i32).max(2),
                        [252, 206, 86, 240],
                    );
                }
                active_span = Some((
                    (tx0.round() as i32).max(clip_x0),
                    (tx1.round() as i32).min(clip_x1),
                ));
            } else {
                let y0 = py(TABBAR_Y0 + 10.0);
                let y1 = base_y;
                draw_top_tab_shape(
                    c,
                    tx0,
                    y0,
                    tx1,
                    y1,
                    sc(6.5),
                    [23, 29, 44, 195],
                    [16, 20, 32, 185],
                    sc(1.0).max(1.0),
                    [58, 68, 92, 180],
                    clip_x0,
                    clip_x1,
                );
            }

            let weight = if tab.active { Weight::Bold } else { Weight::Regular };
            let (lbl_w, _) = font::measure_proportional(&slot.label, layout.font_px, weight, 0, traditional_cjk);
            let icon_gap = sc(7.0);
            let icon_r = sc(if tab.active { 6.5 } else { 5.8 });
            let content_w = icon_r * 2.0 + icon_gap + lbl_w as f32;
            let content_x0 = (tx0 + (tx1 - tx0 - content_w) * 0.5).max(tx0 + layout.pad_x * 0.5);
            let tab_cy = if tab.active {
                py(TABBAR_Y0 + 5.0 + (TABBAR_Y1 - (TABBAR_Y0 + 5.0)) * 0.5)
            } else {
                py(TABBAR_Y0 + 10.0 + (TABBAR_Y1 - (TABBAR_Y0 + 10.0)) * 0.5)
            };

            let icon_cx = content_x0 + icon_r;
            if icon_cx - icon_r >= clip_x0 as f32 && icon_cx + icon_r <= clip_x1 as f32 {
                let icon_col = if tab.active {
                    [248, 202, 82, 255]
                } else {
                    [144, 156, 180, 220]
                };
                draw_icon(c, tab.icon, icon_cx, tab_cy, icon_r, s, icon_col);
            }

            let text_x = (content_x0 + icon_r * 2.0 + icon_gap).round() as i32;
            let text_col = if tab.active {
                [254, 242, 204]
            } else {
                [188, 198, 218]
            };
            let max_text_x = (tx1 - layout.pad_x * 0.4).round().min(clip_x1 as f32) as i32;
            if text_x < max_text_x && text_x >= clip_x0 {
                draw_text_centered_y(
                    c,
                    text_x,
                    tab_cy,
                    &slot.label,
                    layout.font_px,
                    weight,
                    0,
                    traditional_cjk,
                    text_col,
                    Some(max_text_x),
                );
            }
        }
    }

    // Horizontal baseline joining the tab bar to the page below:
    // slate line to the left & right of the active tab, plus a glowing amber
    // underline bridging the active tab directly into the page content.
    let panel_x0 = px(1.0).round() as i32;
    let panel_x1 = px(PANEL_W - 1.0).round() as i32;
    let line_h = one.max(1);
    let base_col = [74, 84, 108, 220];
    if let Some((ax0, ax1)) = active_span {
        if panel_x0 < ax0 {
            c.fill_rect(panel_x0, base_yi, ax0, base_yi + line_h, base_col);
        }
        if ax1 < panel_x1 {
            c.fill_rect(ax1, base_yi, panel_x1, base_yi + line_h, base_col);
        }
        // Bright golden underline connecting active tab to the page below.
        let ul_h = (sc(2.6).round() as i32).max(2);
        c.fill_rect(ax0, base_yi - ul_h / 2, ax1, base_yi + ul_h - ul_h / 2, [246, 194, 68, 255]);
    } else {
        c.fill_rect(panel_x0, base_yi, panel_x1, base_yi + line_h, base_col);
    }

    // Subtle scroll chevrons if the tab bar is in Stage 4 (Scrolled).
    if layout.can_scroll_left {
        draw_chevron_left(c, strip_x0 + layout.viewport_x0 * 0.5, bar_cy, sc(4.2), s, [238, 186, 68, 240]);
    }
    if layout.can_scroll_right {
        draw_chevron_right(
            c,
            strip_x0 + layout.viewport_x1 + (available_w - layout.viewport_x1) * 0.5,
            bar_cy,
            sc(4.2),
            s,
            [238, 186, 68, 240],
        );
    }
}

/// Measures the rendered pixel width of the bottom keybind footer bar at `(f_key, f_cap, gap_item)`.
#[allow(clippy::too_many_arguments)]
fn measure_footer_width(
    view: &MenuView,
    f_key: u32,
    f_cap: u32,
    gap_sm: f32,
    gap_item: f32,
    icon_w: f32,
    cap_pad: f32,
    s: f32,
    traditional_cjk: bool,
) -> f32 {
    let (m_k_w, _) = font::measure_proportional(&view.footer_move.0, f_key, Weight::SemiBold, 0, traditional_cjk);
    let (m_l_w, _) = font::measure_proportional(&view.footer_move.1, f_key, Weight::Regular, 0, traditional_cjk);
    let w1 = icon_w + gap_sm + m_k_w as f32 + gap_sm + m_l_w as f32;

    let (c_k_w, _) = font::measure_proportional(&view.footer_change.0, f_key, Weight::SemiBold, 0, traditional_cjk);
    let (c_l_w, _) = font::measure_proportional(&view.footer_change.1, f_key, Weight::Regular, 0, traditional_cjk);
    let w2 = icon_w + gap_sm + c_k_w as f32 + gap_sm + c_l_w as f32;

    let mut extra_w = 0.0f32;
    let mut extra_count = 0usize;
    if let Some((k, l)) = &view.footer_page {
        let (pk_w, _) = font::measure_proportional(k, f_cap, Weight::SemiBold, 0, traditional_cjk);
        let (pl_w, _) = font::measure_proportional(l, f_key, Weight::Regular, 0, traditional_cjk);
        let cap_w = (pk_w as f32 + cap_pad * 2.0).max(28.0 * s);
        extra_w += cap_w + gap_sm + pl_w as f32;
        extra_count += 1;
    }
    if let Some((k, l, amber)) = &view.footer_restart {
        let (rk_w, _) = font::measure_proportional(
            k,
            f_cap,
            if *amber { Weight::SemiBold } else { Weight::Regular },
            0,
            traditional_cjk,
        );
        let (rl_w, _) = font::measure_proportional(
            l,
            f_key,
            if *amber { Weight::SemiBold } else { Weight::Regular },
            0,
            traditional_cjk,
        );
        let cap_w = (rk_w as f32 + cap_pad * 2.0).max(24.0 * s);
        extra_w += cap_w + gap_sm + rl_w as f32;
        extra_count += 1;
    }

    let (a_cap_w, _) = font::measure_proportional(&view.footer_apply.0, f_cap, Weight::Regular, 0, traditional_cjk);
    let (a_k_w, _) = font::measure_proportional(&view.footer_apply.1, f_key, Weight::SemiBold, 0, traditional_cjk);
    let (a_l_w, _) = font::measure_proportional(&view.footer_apply.2, f_key, Weight::Regular, 0, traditional_cjk);
    let cap1_w = (a_cap_w as f32 + cap_pad * 2.0).max(24.0 * s);
    let w3 = if view.footer_apply.1.is_empty() {
        cap1_w + gap_sm + a_l_w as f32
    } else {
        cap1_w + gap_sm + a_k_w as f32 + gap_sm + a_l_w as f32
    };

    let (f_cap_w, _) = font::measure_proportional(&view.footer_close.0, f_cap, Weight::Regular, 0, traditional_cjk);
    let (f_l_w, _) = font::measure_proportional(&view.footer_close.1, f_key, Weight::Regular, 0, traditional_cjk);
    let cap2_w = (f_cap_w as f32 + cap_pad * 2.0).max(24.0 * s);
    let w4 = cap2_w + gap_sm + f_l_w as f32;

    w1 + w2 + extra_w + w3 + w4 + gap_item * (3 + extra_count) as f32
}

/// Chooses `(f_key, f_cap, gap_sm, gap_item, cap_pad, total_w)` so the footer stays inside `max_w`.
fn layout_footer_bar(view: &MenuView, max_w: f32, s: f32, traditional_cjk: bool) -> (u32, u32, f32, f32, f32, f32) {
    let icon_w = 13.0 * s;
    let base_gap = match (view.footer_page.is_some(), view.footer_restart.is_some()) {
        (true, true) => 18.0 * s,
        (true, false) | (false, true) => 22.0 * s,
        (false, false) => 30.0 * s,
    };
    let candidates = [
        ((12.0 * s).round().max(8.0) as u32, (11.5 * s).round().max(8.0) as u32, 6.0 * s, base_gap, 7.5 * s),
        ((12.0 * s).round().max(8.0) as u32, (11.5 * s).round().max(8.0) as u32, 5.0 * s, 11.0 * s, 6.0 * s),
        ((10.5 * s).round().max(8.0) as u32, (10.0 * s).round().max(8.0) as u32, 4.5 * s, 9.0 * s, 5.5 * s),
        ((9.5 * s).round().max(8.0) as u32, (9.0 * s).round().max(8.0) as u32, 4.0 * s, 7.0 * s, 4.5 * s),
    ];
    let mut best = (candidates[0].0, candidates[0].1, candidates[0].2, candidates[0].3, candidates[0].4, 0.0);
    for (fk, fc, gs, gi, cp) in candidates {
        let tw = measure_footer_width(view, fk, fc, gs, gi, icon_w, cp, s, traditional_cjk);
        best = (fk, fc, gs, gi, cp, tw);
        if tw <= max_w {
            return best;
        }
    }
    best
}

/// Centered bottom keybind footer bar (`MOVE`, `CHANGE`, optional `PAGE`, optional `RESTART`, `APPLY`, `CLOSE`).
#[allow(clippy::too_many_arguments)]
fn draw_footer_bar(
    c: &mut Canvas<'_>,
    view: &MenuView,
    panel_x0: f32,
    cy: f32,
    panel_w: f32,
    s: f32,
    traditional_cjk: bool,
) {
    let icon_w = 13.0 * s;
    let max_w = (panel_w - 24.0 * s).max(120.0);
    let (f_key, f_cap, gap_sm, gap_item, cap_pad, total_w) =
        layout_footer_bar(view, max_w, s, traditional_cjk);

    let (m_k_w, _) = font::measure_proportional(&view.footer_move.0, f_key, Weight::SemiBold, 0, traditional_cjk);
    let (m_l_w, _) = font::measure_proportional(&view.footer_move.1, f_key, Weight::Regular, 0, traditional_cjk);

    let (c_k_w, _) = font::measure_proportional(&view.footer_change.0, f_key, Weight::SemiBold, 0, traditional_cjk);
    let (c_l_w, _) = font::measure_proportional(&view.footer_change.1, f_key, Weight::Regular, 0, traditional_cjk);

    let page_dims = view.footer_page.as_ref().map(|(k, l)| {
        let (pk_w, _) = font::measure_proportional(k, f_cap, Weight::SemiBold, 0, traditional_cjk);
        let (pl_w, _) = font::measure_proportional(l, f_key, Weight::Regular, 0, traditional_cjk);
        let cap_w = (pk_w as f32 + cap_pad * 2.0).max(28.0 * s);
        (pk_w, pl_w, cap_w)
    });

    let restart_dims = view.footer_restart.as_ref().map(|(k, l, amber)| {
        let (rk_w, _) = font::measure_proportional(
            k,
            f_cap,
            if *amber { Weight::SemiBold } else { Weight::Regular },
            0,
            traditional_cjk,
        );
        let (rl_w, _) = font::measure_proportional(
            l,
            f_key,
            if *amber { Weight::SemiBold } else { Weight::Regular },
            0,
            traditional_cjk,
        );
        let cap_w = (rk_w as f32 + cap_pad * 2.0).max(24.0 * s);
        (rk_w, rl_w, cap_w)
    });

    let (a_cap_w, _) = font::measure_proportional(&view.footer_apply.0, f_cap, Weight::Regular, 0, traditional_cjk);
    let (a_k_w, _) = font::measure_proportional(&view.footer_apply.1, f_key, Weight::SemiBold, 0, traditional_cjk);
    let (a_l_w, _) = font::measure_proportional(&view.footer_apply.2, f_key, Weight::Regular, 0, traditional_cjk);
    let cap1_w = (a_cap_w as f32 + cap_pad * 2.0).max(24.0 * s);

    let (f_cap_w, _) = font::measure_proportional(&view.footer_close.0, f_cap, Weight::Regular, 0, traditional_cjk);
    let cap2_w = (f_cap_w as f32 + cap_pad * 2.0).max(24.0 * s);

    let mut x = panel_x0 + ((panel_w - total_w) * 0.5).max(12.0 * s);

    // 1. ↕ MOVE
    draw_double_arrow_v(c, x + icon_w * 0.5, cy, 5.5 * s, s, [218, 226, 240, 240]);
    x += icon_w + gap_sm;
    draw_text_centered_y(c, x.round() as i32, cy, &view.footer_move.0, f_key, Weight::SemiBold, 0, traditional_cjk, [230, 236, 246], None);
    x += m_k_w as f32 + gap_sm;
    draw_text_centered_y(c, x.round() as i32, cy, &view.footer_move.1, f_key, Weight::Regular, 0, traditional_cjk, [144, 156, 178], None);
    x += m_l_w as f32 + gap_item;

    // 2. ↔ CHANGE
    draw_double_arrow_h(c, x + icon_w * 0.5, cy, 5.5 * s, s, [218, 226, 240, 240]);
    x += icon_w + gap_sm;
    draw_text_centered_y(c, x.round() as i32, cy, &view.footer_change.0, f_key, Weight::SemiBold, 0, traditional_cjk, [230, 236, 246], None);
    x += c_k_w as f32 + gap_sm;
    draw_text_centered_y(c, x.round() as i32, cy, &view.footer_change.1, f_key, Weight::Regular, 0, traditional_cjk, [144, 156, 178], None);
    x += c_l_w as f32 + gap_item;

    // 3. Optional [LB / RB] PAGE
    if let (Some((pk, pl)), Some((pk_w, pl_w, cap_w))) = (&view.footer_page, page_dims) {
        c.round_rect(
            x,
            cy - 10.0 * s,
            x + cap_w,
            cy + 10.0 * s,
            4.0 * s,
            [36, 30, 18, 232],
            (1.0 * s).max(1.0),
            [176, 134, 56, 225],
        );
        draw_text_centered_y(
            c,
            (x + (cap_w - pk_w as f32) * 0.5).round() as i32,
            cy,
            pk,
            f_cap,
            Weight::SemiBold,
            0,
            traditional_cjk,
            [246, 206, 98],
            None,
        );
        x += cap_w + gap_sm;
        draw_text_centered_y(c, x.round() as i32, cy, pl, f_key, Weight::Regular, 0, traditional_cjk, [144, 156, 178], None);
        x += pl_w as f32 + gap_item;
    }

    // 4. Optional [R / Y / Triangle] SAVE & RESTART (jumps selection only)
    if let (Some((rk, rl, amber)), Some((rk_w, rl_w, cap_w))) = (&view.footer_restart, restart_dims) {
        let (fill, border, key_col, key_w, lbl_col, lbl_w) = if *amber {
            (
                [62, 42, 14, 236],
                [236, 178, 58, 245],
                [255, 222, 118],
                Weight::SemiBold,
                [246, 202, 92],
                Weight::SemiBold,
            )
        } else {
            (
                [26, 32, 48, 232],
                [62, 72, 96, 225],
                [218, 226, 240],
                Weight::Regular,
                [144, 156, 178],
                Weight::Regular,
            )
        };
        c.round_rect(
            x,
            cy - 10.0 * s,
            x + cap_w,
            cy + 10.0 * s,
            4.0 * s,
            fill,
            (1.0 * s).max(1.0),
            border,
        );
        draw_text_centered_y(
            c,
            (x + (cap_w - rk_w as f32) * 0.5).round() as i32,
            cy,
            rk,
            f_cap,
            key_w,
            0,
            traditional_cjk,
            key_col,
            None,
        );
        x += cap_w + gap_sm;
        draw_text_centered_y(c, x.round() as i32, cy, rl, f_key, lbl_w, 0, traditional_cjk, lbl_col, None);
        x += rl_w as f32 + gap_item;
    }

    // 5. [Enter / A] APPLY
    c.round_rect(
        x,
        cy - 10.0 * s,
        x + cap1_w,
        cy + 10.0 * s,
        4.0 * s,
        [26, 32, 48, 232],
        (1.0 * s).max(1.0),
        [62, 72, 96, 225],
    );
    draw_text_centered_y(
        c,
        (x + (cap1_w - a_cap_w as f32) * 0.5).round() as i32,
        cy,
        &view.footer_apply.0,
        f_cap,
        Weight::Regular,
        0,
        traditional_cjk,
        [218, 226, 240],
        None,
    );
    x += cap1_w + gap_sm;
    if !view.footer_apply.1.is_empty() {
        draw_text_centered_y(c, x.round() as i32, cy, &view.footer_apply.1, f_key, Weight::SemiBold, 0, traditional_cjk, [236, 184, 68], None);
        x += a_k_w as f32 + gap_sm;
    }
    draw_text_centered_y(c, x.round() as i32, cy, &view.footer_apply.2, f_key, Weight::Regular, 0, traditional_cjk, [144, 156, 178], None);
    x += a_l_w as f32 + gap_item;

    // 6. [F1 / B] CLOSE
    c.round_rect(
        x,
        cy - 10.0 * s,
        x + cap2_w,
        cy + 10.0 * s,
        4.0 * s,
        [26, 32, 48, 232],
        (1.0 * s).max(1.0),
        [62, 72, 96, 225],
    );
    draw_text_centered_y(
        c,
        (x + (cap2_w - f_cap_w as f32) * 0.5).round() as i32,
        cy,
        &view.footer_close.0,
        f_cap,
        Weight::Regular,
        0,
        traditional_cjk,
        [218, 226, 240],
        None,
    );
    x += cap2_w + gap_sm;
    draw_text_centered_y(c, x.round() as i32, cy, &view.footer_close.1, f_key, Weight::Regular, 0, traditional_cjk, [144, 156, 178], None);
}

// ---------------------------------------------------------------------------
// Proportional Text Drawing & Word Wrapping
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn draw_text_centered_y(
    c: &mut Canvas<'_>,
    x: i32,
    cy: f32,
    text: &str,
    px_height: u32,
    weight: Weight,
    extra_px: i32,
    traditional_cjk: bool,
    rgb: [u8; 3],
    max_x: Option<i32>,
) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let Some(run) = font::rasterize_proportional(text, px_height, weight, extra_px, traditional_cjk) else {
        return 0;
    };
    // If clipped against `max_x`, cleanly elide with `...` so strings never bleed into controls.
    if let Some(mx) = max_x
        && x + run.advance as i32 > mx
    {
        let avail = (mx - x).max(0) as u32;
        let elided = elide_text(text, avail, px_height, weight, extra_px, traditional_cjk);
        if let Some(elided_run) = font::rasterize_proportional(&elided, px_height, weight, extra_px, traditional_cjk) {
            blit_text_run(c, x, cy, &elided_run, rgb, max_x);
            return elided_run.advance as i32;
        }
    }
    blit_text_run(c, x, cy, &run, rgb, max_x);
    run.advance as i32
}

fn blit_text_run(c: &mut Canvas<'_>, x: i32, cy: f32, run: &TextRun, rgb: [u8; 3], max_x: Option<i32>) {
    // True optical cap-height centering using GDI `tmAscent` and `px_height`:
    // keeps uppercase & mixed-case text dead-center inside pills, keycaps, and rows.
    let cap_mid = (run.ascent as f32 - run.px_height as f32 * 0.35).clamp(0.0, run.height as f32);
    let y0 = (cy - cap_mid).round() as i32;
    let draw_x0 = x - run.pad_x as i32;
    let clip_r = max_x.map_or(c.width, |m| m.min(c.width));
    for ry in 0..run.height as i32 {
        let py = y0 + ry;
        if py < 0 || py >= c.height {
            continue;
        }
        let row_idx = ry as usize * run.width as usize;
        for rx in 0..run.width as i32 {
            let px = draw_x0 + rx;
            if px < 0 || px >= clip_r {
                continue;
            }
            let a = run.alpha[row_idx + rx as usize];
            if a > 0 {
                c.blend_px(px, py, [rgb[0], rgb[1], rgb[2], a]);
            }
        }
    }
}

/// `text`, cut and ended with `...` where it is wider than `max_w` with them.
fn elide_text(
    text: &str,
    max_w: u32,
    px_height: u32,
    weight: Weight,
    extra_px: i32,
    traditional_cjk: bool,
) -> String {
    let width = |text: &str| font::measure_proportional(text, px_height, weight, extra_px, traditional_cjk).0;
    let ell_w = width("...");
    if max_w <= ell_w {
        return String::new();
    }
    let widths = font::prefix_widths(text, px_height, weight, extra_px, traditional_cjk);
    let mut kept = widths.iter().take_while(|&&w| w + ell_w <= max_w).count();
    loop {
        let end = text.char_indices().nth(kept).map_or(text.len(), |(at, _)| at);
        let out = format!("{}...", text[..end].trim_end_matches(' '));
        // The dots, or a part with no wide character, can have another font.
        if kept == 0 || width(&out) <= max_w {
            return out;
        }
        kept -= 1;
    }
}

/// What may not begin a line, and what may not end one, where a line is
/// broken beside a Chinese character.
const NO_LINE_START: &str = "，。、；：？！）」』】》〉〕］｝”’…—～％·,.;:?!)]}%";
const NO_LINE_END: &str = "（「『【《〈〔［｛“‘([{";

/// Whether a line may end between these two characters: at a space, and
/// beside a wide character, as Chinese has no spaces.
fn may_break(before: char, after: char) -> bool {
    if before == ' ' || after == ' ' {
        return true;
    }
    let wide = |c| xiaohu_core::i18n::char_width(c) == 2;
    (wide(before) || wide(after)) && !NO_LINE_START.contains(after) && !NO_LINE_END.contains(before)
}

/// Breaks `text` into at most `max_lines` lines of `max_w` pixels. The last
/// one is elided if the text does not end in it; the flag says so.
///
/// `anywhere` (`XIAOHU_MENU_TEXT_FIT`): a line also ends beside a Chinese
/// character, and inside a word too long for a line. Without it only at a
/// space, and a longer word is elided in the line it stands in.
fn wrap_lines(
    text: &str,
    max_w: u32,
    px_height: u32,
    weight: Weight,
    traditional_cjk: bool,
    max_lines: usize,
    anywhere: bool,
) -> (Vec<String>, bool) {
    let width = |text: &str| font::measure_proportional(text, px_height, weight, 0, traditional_cjk).0;
    let elide = |text: &str| elide_text(text, max_w, px_height, weight, 0, traditional_cjk);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut lines: Vec<String> = Vec::new();
    let mut cut = false;
    let mut rest = text.as_str();
    while !rest.is_empty() {
        if width(rest) <= max_w {
            lines.push(rest.to_owned());
            break;
        }
        if lines.len() + 1 >= max_lines {
            lines.push(elide(rest));
            cut = true;
            break;
        }
        let chars: Vec<(usize, char)> = rest.char_indices().collect();
        let widths = font::prefix_widths(rest, px_height, weight, 0, traditional_cjk);
        // The rest is wider than a line, so one character at least is left.
        let fits = widths.iter().take_while(|&&w| w <= max_w).count().min(chars.len() - 1);
        let end = (1..=fits)
            .rev()
            .filter(|&n| {
                let (before, after) = (chars[n - 1].1, chars[n].1);
                if anywhere { may_break(before, after) } else { before == ' ' || after == ' ' }
            })
            .map(|n| chars[n].0)
            // Measured by itself: a line with no wide character has another font.
            .find(|&at| width(rest[..at].trim_end()) <= max_w);
        let end = match end {
            Some(at) => at,
            // Inside the word, as far as that part fits measured by itself; one character at least.
            None if anywhere => (1..=fits.max(1))
                .rev()
                .map(|n| chars.get(n).map_or(rest.len(), |&(at, _)| at))
                .find(|&at| width(&rest[..at]) <= max_w)
                .unwrap_or_else(|| chars.get(1).map_or(rest.len(), |&(at, _)| at)),
            None => rest.find(' ').unwrap_or(rest.len()),
        };
        let line = rest[..end].trim_end();
        if width(line) <= max_w {
            lines.push(line.to_owned());
        } else {
            lines.push(elide(line));
            cut = true;
        }
        rest = rest[end..].trim_start();
    }
    (lines, cut)
}

fn wrap_proportional(
    text: &str,
    max_w: u32,
    px_height: u32,
    weight: Weight,
    traditional_cjk: bool,
    max_lines: usize,
) -> Vec<String> {
    wrap_lines(text, max_w, px_height, weight, traditional_cjk, max_lines, super::menu_text_fit()).0
}

/// How the info card's text is set: the letters' size, the lines the card
/// holds of them and the distance between two, before scaling. The first is
/// the card's look; the others are for texts that do not fit so.
const INFO_STEPS: [(f32, usize, f32); 3] = [(13.8, 2, 19.0), (12.4, 3, 17.0), (11.2, 4, 13.5)];

struct InfoText {
    lines: Vec<String>,
    font_px: u32,
    /// Pixels from one line's middle to the next one's.
    spacing: f32,
    /// Whether some of the text is not shown.
    cut: bool,
}

/// Sets the info card's text in the largest of [`INFO_STEPS`] it fits in
/// whole (`fit`, `XIAOHU_MENU_TEXT_FIT`; without it in the first), else
/// elided in the last.
fn layout_info_text(text: &str, max_w: u32, s: f32, traditional_cjk: bool, fit: bool) -> InfoText {
    let set = |(size, max_lines, spacing): (f32, usize, f32)| {
        let font_px = (size * s).round().max(8.0) as u32;
        let (lines, cut) = wrap_lines(text, max_w, font_px, Weight::Regular, traditional_cjk, max_lines, fit);
        InfoText { lines, font_px, spacing: spacing * s, cut }
    };
    let mut info = set(INFO_STEPS[0]);
    for &step in &INFO_STEPS[1..] {
        // Letters are not made smaller than 8 pixels: the lines would run
        // into each other.
        if !info.cut || !fit || step.0 * s < 8.0 {
            break;
        }
        info = set(step);
    }
    info
}

// ---------------------------------------------------------------------------
// Subpixel-Antialiased SDF Vector Drawing Primitives & Icon Library
// ---------------------------------------------------------------------------

#[inline]
fn sd_segment(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let pax = px - a.0;
    let pay = py - a.1;
    let bax = b.0 - a.0;
    let bay = b.1 - a.1;
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay).max(1e-6)).clamp(0.0, 1.0);
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

fn stroke_line(c: &mut Canvas<'_>, a: (f32, f32), b: (f32, f32), thickness: f32, col: [u8; 4]) {
    let hr = thickness * 0.5;
    let pad = hr + 1.5;
    let ix0 = (a.0.min(b.0) - pad).floor().max(0.0) as i32;
    let iy0 = (a.1.min(b.1) - pad).floor().max(0.0) as i32;
    let ix1 = (a.0.max(b.0) + pad).ceil().min(c.width as f32) as i32;
    let iy1 = (a.1.max(b.1) + pad).ceil().min(c.height as f32) as i32;
    for y in iy0..iy1 {
        let py = y as f32 + 0.5;
        for x in ix0..ix1 {
            let px = x as f32 + 0.5;
            let d = sd_segment(px, py, a, b) - hr;
            if d < 0.5 {
                c.blend_cov(x, y, col, 0.5 - d);
            }
        }
    }
}

fn stroke_polyline(c: &mut Canvas<'_>, pts: &[(f32, f32)], closed: bool, thickness: f32, col: [u8; 4]) {
    if pts.len() < 2 {
        return;
    }
    let hr = thickness * 0.5;
    let pad = hr + 1.5;
    let (mut min_x, mut min_y) = (f32::MAX, f32::MAX);
    let (mut max_x, mut max_y) = (f32::MIN, f32::MIN);
    for &(px, py) in pts {
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    let ix0 = (min_x - pad).floor().max(0.0) as i32;
    let iy0 = (min_y - pad).floor().max(0.0) as i32;
    let ix1 = (max_x + pad).ceil().min(c.width as f32) as i32;
    let iy1 = (max_y + pad).ceil().min(c.height as f32) as i32;
    let seg_count = if closed { pts.len() } else { pts.len() - 1 };

    // Union SDF across all segments avoids double-blending alpha at shared vertices!
    for y in iy0..iy1 {
        let py = y as f32 + 0.5;
        for x in ix0..ix1 {
            let px = x as f32 + 0.5;
            let mut d = f32::MAX;
            for i in 0..seg_count {
                let a = pts[i];
                let b = pts[(i + 1) % pts.len()];
                d = d.min(sd_segment(px, py, a, b));
            }
            let edge = d - hr;
            if edge < 0.5 {
                c.blend_cov(x, y, col, 0.5 - edge);
            }
        }
    }
}

fn stroke_circle(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, thickness: f32, col: [u8; 4]) {
    let hr = thickness * 0.5;
    let pad = r + hr + 1.5;
    let ix0 = (cx - pad).floor().max(0.0) as i32;
    let iy0 = (cy - pad).floor().max(0.0) as i32;
    let ix1 = (cx + pad).ceil().min(c.width as f32) as i32;
    let iy1 = (cy + pad).ceil().min(c.height as f32) as i32;
    for y in iy0..iy1 {
        let dy = (y as f32 + 0.5) - cy;
        for x in ix0..ix1 {
            let dx = (x as f32 + 0.5) - cx;
            let d = ((dx * dx + dy * dy).sqrt() - r).abs() - hr;
            if d < 0.5 {
                c.blend_cov(x, y, col, 0.5 - d);
            }
        }
    }
}

fn stroke_arc(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, a0_deg: f32, a1_deg: f32, thickness: f32, col: [u8; 4]) {
    let steps = 16usize;
    let mut pts = Vec::with_capacity(steps + 1);
    let r0 = a0_deg.to_radians();
    let r1 = a1_deg.to_radians();
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = r0 + (r1 - r0) * t;
        pts.push((cx + a.cos() * r, cy + a.sin() * r));
    }
    stroke_polyline(c, &pts, false, thickness, col);
}

fn stroke_round_rect(
    c: &mut Canvas<'_>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
    thickness: f32,
    col: [u8; 4],
) {
    c.round_rect(x0, y0, x1, y1, radius, [0; 4], thickness, col);
}

fn draw_chevron_left(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let pts = [
        (cx + r * 0.45, cy - r * 0.92),
        (cx - r * 0.55, cy),
        (cx + r * 0.45, cy + r * 0.92),
    ];
    stroke_polyline(c, &pts, false, (1.45 * s).max(1.1), col);
}

fn draw_chevron_right(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let pts = [
        (cx - r * 0.45, cy - r * 0.92),
        (cx + r * 0.55, cy),
        (cx - r * 0.45, cy + r * 0.92),
    ];
    stroke_polyline(c, &pts, false, (1.45 * s).max(1.1), col);
}

fn draw_chevron_down(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let pts = [
        (cx - r * 0.95, cy - r * 0.40),
        (cx, cy + r * 0.55),
        (cx + r * 0.95, cy - r * 0.40),
    ];
    stroke_polyline(c, &pts, false, (1.40 * s).max(1.1), col);
}

fn draw_external_open_icon(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let t = (1.25 * s).max(1.0);
    // Open square (top-left, bottom-left, bottom-right, mid-right).
    let box_pts = [
        (cx - r * 0.05, cy - r * 0.85),
        (cx - r * 0.85, cy - r * 0.85),
        (cx - r * 0.85, cy + r * 0.85),
        (cx + r * 0.85, cy + r * 0.85),
        (cx + r * 0.85, cy + r * 0.05),
    ];
    stroke_polyline(c, &box_pts, false, t, col);
    // Diagonal arrow pointing top-right + head.
    stroke_line(c, (cx - r * 0.15, cy + r * 0.15), (cx + r * 0.85, cy - r * 0.85), t, col);
    let head = [
        (cx + r * 0.25, cy - r * 0.85),
        (cx + r * 0.85, cy - r * 0.85),
        (cx + r * 0.85, cy - r * 0.25),
    ];
    stroke_polyline(c, &head, false, t, col);
}

fn draw_info_icon(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let t = (1.65 * s).max(1.2);
    stroke_circle(c, cx, cy, r, t, col);
    c.fill_circle(cx, cy - r * 0.36, (1.25 * s).max(1.0), col);
    stroke_line(c, (cx, cy - r * 0.04), (cx, cy + r * 0.46), (1.75 * s).max(1.2), col);
}

fn draw_double_arrow_v(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let t = (1.3 * s).max(1.0);
    stroke_line(c, (cx, cy - r), (cx, cy + r), t, col);
    stroke_polyline(c, &[(cx - r * 0.55, cy - r * 0.42), (cx, cy - r), (cx + r * 0.55, cy - r * 0.42)], false, t, col);
    stroke_polyline(c, &[(cx - r * 0.55, cy + r * 0.42), (cx, cy + r), (cx + r * 0.55, cy + r * 0.42)], false, t, col);
}

fn draw_double_arrow_h(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let t = (1.3 * s).max(1.0);
    stroke_line(c, (cx - r, cy), (cx + r, cy), t, col);
    stroke_polyline(c, &[(cx - r * 0.42, cy - r * 0.55), (cx - r, cy), (cx - r * 0.42, cy + r * 0.55)], false, t, col);
    stroke_polyline(c, &[(cx + r * 0.42, cy - r * 0.55), (cx + r, cy), (cx + r * 0.42, cy + r * 0.55)], false, t, col);
}

/// Draws a crisp SDF vector icon centered at `(cx, cy)` with half-size `r`.
fn draw_icon(c: &mut Canvas<'_>, icon: MenuIcon, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let t = (1.35 * s).max(1.05);
    let p = |nx: f32, ny: f32| (cx + nx * r, cy + ny * r);

    match icon {
        MenuIcon::Monitor => {
            stroke_round_rect(c, cx - 0.85 * r, cy - 0.72 * r, cx + 0.85 * r, cy + 0.36 * r, 0.22 * r, t, col);
            stroke_line(c, p(0.0, 0.36), p(0.0, 0.76), t, col);
            stroke_line(c, p(-0.44, 0.76), p(0.44, 0.76), t, col);
        }
        MenuIcon::Eye => {
            let mut top = Vec::with_capacity(9);
            let mut bot = Vec::with_capacity(9);
            for i in 0..=8 {
                let u = -1.0 + 2.0 * (i as f32 / 8.0);
                let y = (1.0 - u * u).max(0.0).powf(0.75) * 0.54;
                top.push(p(u * 0.88, -y));
                bot.push(p(u * 0.88, y));
            }
            stroke_polyline(c, &top, false, t, col);
            stroke_polyline(c, &bot, false, t, col);
            stroke_circle(c, cx, cy, 0.28 * r, t, col);
        }
        MenuIcon::Cube => {
            let hex = [
                p(0.0, -0.86),
                p(0.76, -0.43),
                p(0.76, 0.43),
                p(0.0, 0.86),
                p(-0.76, 0.43),
                p(-0.76, -0.43),
            ];
            stroke_polyline(c, &hex, true, t, col);
            stroke_line(c, p(0.0, 0.0), p(-0.72, -0.41), t * 0.9, col);
            stroke_line(c, p(0.0, 0.0), p(0.72, -0.41), t * 0.9, col);
            stroke_line(c, p(0.0, 0.0), p(0.0, 0.82), t * 0.9, col);
        }
        MenuIcon::Spark => {
            let star = [
                p(0.0, -0.86),
                p(0.24, -0.24),
                p(0.86, 0.0),
                p(0.24, 0.24),
                p(0.0, 0.86),
                p(-0.24, 0.24),
                p(-0.86, 0.0),
                p(-0.24, -0.24),
            ];
            stroke_polyline(c, &star, true, t * 0.95, col);
        }
        MenuIcon::Sun => {
            stroke_circle(c, cx, cy, 0.34 * r, t, col);
            for k in 0..8 {
                let a = (k as f32 * 45.0).to_radians();
                let (ca, sa) = (a.cos(), a.sin());
                stroke_line(c, p(ca * 0.56, sa * 0.56), p(ca * 0.88, sa * 0.88), t * 0.95, col);
            }
        }
        MenuIcon::Layers => {
            let top = [p(0.0, -0.78), p(0.82, -0.32), p(0.0, 0.12), p(-0.82, -0.32)];
            stroke_polyline(c, &top, true, t * 0.95, col);
            stroke_polyline(c, &[p(-0.78, 0.06), p(0.0, 0.48), p(0.78, 0.06)], false, t * 0.95, col);
            stroke_polyline(c, &[p(-0.78, 0.40), p(0.0, 0.82), p(0.78, 0.40)], false, t * 0.95, col);
        }
        MenuIcon::Bolt => {
            let pts = [
                p(0.14, -0.88),
                p(-0.56, 0.06),
                p(0.04, 0.06),
                p(-0.14, 0.88),
                p(0.56, -0.06),
                p(-0.04, -0.06),
            ];
            stroke_polyline(c, &pts, true, t * 0.95, col);
        }
        MenuIcon::StarGear => {
            stroke_circle(c, cx, cy, 0.44 * r, t, col);
            c.fill_circle(cx, cy, 0.15 * r, col);
            for k in 0..8 {
                let a = (k as f32 * 45.0).to_radians();
                let (ca, sa) = (a.cos(), a.sin());
                stroke_line(c, p(ca * 0.48, sa * 0.48), p(ca * 0.82, sa * 0.82), t, col);
            }
        }
        MenuIcon::Gauge => {
            stroke_arc(c, cx, cy + 0.14 * r, 0.76 * r, 165.0, 375.0, t, col);
            c.fill_circle(cx, cy + 0.22 * r, 0.16 * r, col);
            stroke_line(c, p(0.0, 0.22), p(0.46, -0.28), t, col);
        }
        MenuIcon::Wave => {
            let mut pts = Vec::with_capacity(13);
            for i in 0..=12 {
                let u = i as f32 / 12.0;
                let x = -0.86 + 1.72 * u;
                let y = -(u * std::f32::consts::TAU).sin() * 0.60;
                pts.push(p(x, y));
            }
            stroke_polyline(c, &pts, false, t, col);
        }
        MenuIcon::Fullscreen => {
            let b = 0.72;
            let l = 0.36;
            stroke_polyline(c, &[p(-b, -b + l), p(-b, -b), p(-b + l, -b)], false, t, col);
            stroke_polyline(c, &[p(b - l, -b), p(b, -b), p(b, -b + l)], false, t, col);
            stroke_polyline(c, &[p(-b, b - l), p(-b, b), p(-b + l, b)], false, t, col);
            stroke_polyline(c, &[p(b - l, b), p(b, b), p(b, b - l)], false, t, col);
        }
        MenuIcon::FpsBadge => {
            stroke_round_rect(c, cx - 0.88 * r, cy - 0.56 * r, cx + 0.88 * r, cy + 0.56 * r, 0.28 * r, t, col);
            c.fill_circle(cx - 0.34 * r, cy, 0.17 * r, col);
            stroke_line(c, p(0.06, -0.18), p(0.48, -0.18), t * 0.9, col);
            stroke_line(c, p(0.06, 0.18), p(0.36, 0.18), t * 0.9, col);
        }
        MenuIcon::Bars => {
            let bw = 0.26 * r;
            c.round_rect(cx - 0.72 * r, cy + 0.10 * r, cx - 0.72 * r + bw, cy + 0.74 * r, 0.08 * r, col, 0.0, [0; 4]);
            c.round_rect(cx - 0.13 * r, cy - 0.24 * r, cx - 0.13 * r + bw, cy + 0.74 * r, 0.08 * r, col, 0.0, [0; 4]);
            c.round_rect(cx + 0.46 * r, cy - 0.66 * r, cx + 0.46 * r + bw, cy + 0.74 * r, 0.08 * r, col, 0.0, [0; 4]);
        }
        MenuIcon::Globe => {
            stroke_circle(c, cx, cy, 0.74 * r, t, col);
            stroke_line(c, p(-0.72, 0.0), p(0.72, 0.0), t * 0.85, col);
            stroke_line(c, p(0.0, -0.72), p(0.0, 0.72), t * 0.85, col);
        }
        MenuIcon::Mouse => {
            stroke_round_rect(c, cx - 0.52 * r, cy - 0.82 * r, cx + 0.52 * r, cy + 0.82 * r, 0.50 * r, t, col);
            stroke_line(c, p(0.0, -0.48), p(0.0, -0.12), t, col);
        }
        MenuIcon::Keyboard => {
            stroke_round_rect(c, cx - 0.88 * r, cy - 0.54 * r, cx + 0.88 * r, cy + 0.54 * r, 0.22 * r, t, col);
            for kx in [-0.46, 0.0, 0.46] {
                c.fill_circle(cx + kx * r, cy - 0.14 * r, (0.95 * s).max(0.85), col);
            }
            stroke_line(c, p(-0.42, 0.22), p(0.42, 0.22), t * 0.9, col);
        }
        MenuIcon::Gamepad => {
            stroke_round_rect(c, cx - 0.88 * r, cy - 0.48 * r, cx + 0.88 * r, cy + 0.48 * r, 0.46 * r, t, col);
            stroke_line(c, p(-0.50, 0.0), p(-0.20, 0.0), t * 0.9, col);
            stroke_line(c, p(-0.35, -0.16), p(-0.35, 0.16), t * 0.9, col);
            c.fill_circle(cx + 0.28 * r, cy - 0.10 * r, (1.05 * s).max(0.9), col);
            c.fill_circle(cx + 0.50 * r, cy + 0.10 * r, (1.05 * s).max(0.9), col);
        }
        MenuIcon::KeyList => {
            stroke_round_rect(c, cx - 0.80 * r, cy - 0.64 * r, cx + 0.80 * r, cy + 0.64 * r, 0.20 * r, t, col);
            stroke_line(c, p(-0.44, -0.24), p(0.44, -0.24), t * 0.85, col);
            stroke_line(c, p(-0.44, 0.02), p(0.44, 0.02), t * 0.85, col);
            stroke_line(c, p(-0.44, 0.28), p(0.22, 0.28), t * 0.85, col);
        }
        MenuIcon::Restart => {
            stroke_arc(c, cx, cy, 0.66 * r, -30.0, 260.0, t, col);
            stroke_polyline(c, &[p(0.32, -0.78), p(0.66, -0.44), p(0.24, -0.34)], false, t, col);
        }
        MenuIcon::Power => {
            stroke_arc(c, cx, cy + 0.06 * r, 0.66 * r, -55.0, 235.0, t, col);
            stroke_line(c, p(0.0, -0.82), p(0.0, -0.06), t, col);
        }
        MenuIcon::Reset => {
            stroke_arc(c, cx, cy, 0.66 * r, -80.0, 210.0, t, col);
            stroke_polyline(c, &[p(-0.32, -0.78), p(-0.66, -0.44), p(-0.24, -0.34)], false, t, col);
        }
        MenuIcon::Export => {
            stroke_polyline(c, &[p(-0.74, 0.14), p(-0.74, 0.72), p(0.74, 0.72), p(0.74, 0.14)], false, t, col);
            stroke_line(c, p(0.0, 0.34), p(0.0, -0.74), t, col);
            stroke_polyline(c, &[p(-0.38, -0.38), p(0.0, -0.76), p(0.38, -0.38)], false, t, col);
        }
        MenuIcon::Import => {
            stroke_polyline(c, &[p(-0.74, 0.14), p(-0.74, 0.72), p(0.74, 0.72), p(0.74, 0.14)], false, t, col);
            stroke_line(c, p(0.0, -0.74), p(0.0, 0.34), t, col);
            stroke_polyline(c, &[p(-0.38, -0.02), p(0.0, 0.36), p(0.38, -0.02)], false, t, col);
        }
        MenuIcon::Close => {
            stroke_line(c, p(-0.58, -0.58), p(0.58, 0.58), t, col);
            stroke_line(c, p(-0.58, 0.58), p(0.58, -0.58), t, col);
        }
    }
}

/// Public preview helper for tests: rasterises `view` for a `(back_w, back_h)`
/// output size and returns straight RGBA pixels `(width, height, rgba_bytes)`.
pub fn render_menu_rgba(view: &MenuView, back_w: u32, back_h: u32) -> (u32, u32, Vec<u8>) {
    let pic = raster_menu(view, back_w, back_h);
    let mut bytes = Vec::with_capacity(pic.pixels.len() * 4);
    for p in pic.pixels {
        bytes.extend_from_slice(&p);
    }
    (pic.width, pic.height, bytes)
}

/// Public preview helper for tests: rasterises an on-screen notice banner for
/// `(back_w, back_h)` and returns straight RGBA pixels `(width, height, rgba_bytes)`.
pub fn render_notice_rgba(text: &str, back_w: u32, back_h: u32) -> (u32, u32, Vec<u8>) {
    let pic = raster_notice(text, back_w, back_h);
    let mut bytes = Vec::with_capacity(pic.pixels.len() * 4);
    for p in pic.pixels {
        bytes.extend_from_slice(&p);
    }
    (pic.width, pic.height, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_raster_produces_non_empty_alpha_blended_picture_at_all_resolutions() {
        let view = MenuView {
            brand: "XIAOHU".to_owned(),
            title: "SETTINGS".to_owned(),
            close_keys: "F1 / ESC / B".to_owned(),
            close_label: "CLOSE".to_owned(),
            page_badge: None,
            playtime: Some("Session 0:15   Total 2:30".to_owned()),
            page_tabs: vec![
                PageTab {
                    icon: MenuIcon::Monitor,
                    label: "Xiaohu".to_owned(),
                    active: true,
                },
                PageTab {
                    icon: MenuIcon::Eye,
                    label: "Picture".to_owned(),
                    active: false,
                },
                PageTab {
                    icon: MenuIcon::KeyList,
                    label: "Untested".to_owned(),
                    active: false,
                },
            ],
            prev_page_hint: Some("LB".to_owned()),
            next_page_hint: Some("RB".to_owned()),
            next_page_alt_hint: None,
            current_index: 1,
            total_items: 26,
            tabs: vec![
                SidebarTab {
                    icon: MenuIcon::Monitor,
                    line1: "Visual /".to_owned(),
                    line2: Some("Upscaling".to_owned()),
                    active: true,
                },
                SidebarTab {
                    icon: MenuIcon::Gauge,
                    line1: "Frame Gen /".to_owned(),
                    line2: Some("Performance".to_owned()),
                    active: false,
                },
            ],
            rows: vec![
                MenuRow::Section {
                    icon: MenuIcon::Monitor,
                    title: "VISUAL / UPSCALING".to_owned(),
                },
                MenuRow::Item {
                    icon: MenuIcon::Eye,
                    label: "Upscaler mode".to_owned(),
                    restart_only: false,
                    selected: true,
                    control: RowControl::Choice {
                        value: "Balanced".to_owned(),
                        live: true,
                        amber_dot: false,
                        pending_tag: None,
                    },
                },
                MenuRow::Item {
                    icon: MenuIcon::Sun,
                    label: "Ray Tracing (HW DXR)".to_owned(),
                    restart_only: true,
                    selected: false,
                    control: RowControl::Toggle {
                        on: true,
                        state_label: "On".to_owned(),
                        live: false,
                        amber_dot: true,
                        pending_tag: Some("(restart to apply)".to_owned()),
                    },
                },
                MenuRow::Item {
                    icon: MenuIcon::Monitor,
                    label: "Resolution".to_owned(),
                    restart_only: true,
                    selected: false,
                    control: RowControl::Choice {
                        value: "2560x1440".to_owned(),
                        live: false,
                        amber_dot: true,
                        pending_tag: Some("(restart to apply)".to_owned()),
                    },
                },
            ],
            scroll_top: 0,
            visible_rows: 19,
            total_rows: 31,
            info_text: "Now: Off. After a restart: On. Hardware-accelerated DXR ray tracing on supported GPUs.".to_owned(),
            info_amber: true,
            footer_move: ("UP/DOWN".to_owned(), "MOVE".to_owned()),
            footer_change: ("L/R".to_owned(), "CHANGE".to_owned()),
            footer_page: Some(("LB / RB".to_owned(), "PAGE".to_owned())),
            footer_restart: Some(("Y".to_owned(), "SAVE & RESTART".to_owned(), true)),
            footer_apply: ("Enter".to_owned(), "ENTER".to_owned(), "APPLY".to_owned()),
            footer_close: ("F1".to_owned(), "CLOSE".to_owned()),
            restart_legend: Some("* takes effect after a restart".to_owned()),
        };

        for (w, h) in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
            let pic = raster_menu(&view, w, h);
            assert!(pic.alpha_blend);
            assert!(pic.width <= w && pic.height <= h, "menu {}x{} overflows {}x{}", pic.width, pic.height, w, h);
            // Outer corners stay transparent while center is opaque-ish obsidian glass.
            assert_eq!(pic.pixels[0][3], 0);
            let center = pic.pixels[(pic.height as usize / 2) * pic.width as usize + (pic.width as usize / 2)];
            assert!(center[3] > 200);
        }
    }

    #[test]
    fn restart_pending_tag_legend_and_notice_fit_smallest_and_largest_scales() {
        let prev_lang = xiaohu_core::i18n::language();
        let langs: Vec<&'static str> = xiaohu_core::i18n::languages().map(|(tag, _)| tag).collect();

        for (w, h) in [(1280u32, 720u32), (1920, 1080), (2560, 1440), (3840, 2160)] {
            let s = menu_scale(w, h);
            let ctrl_avail = (CTRL_X1 - CTRL_X0_SIDEBAR - 48.0) * s;
            for &tag in &langs {
                xiaohu_core::i18n::set_language(Some(tag));
                let trad = tag == "zh-TW";
                let pending = xiaohu_core::i18n::lookup("menu.restart.tag").unwrap_or("(restart to apply)");
                let legend = xiaohu_core::i18n::lookup("menu.restart.legend").unwrap_or("* takes effect after a restart");
                let (_, pill_w, _) = layout_pending_tag(pending, ctrl_avail, s, trad);
                assert!(
                    pill_w <= ctrl_avail + 0.5,
                    "locale {tag} at {w}x{h}: pending tag {pending:?} width {pill_w:.1} > {ctrl_avail:.1}"
                );
                let leg_font = (11.5 * s).round().max(8.0) as u32;
                let (leg_w, _) = font::measure_proportional(legend, leg_font, Weight::Regular, 0, trad);
                assert!(
                    (leg_w as f32) <= (PANEL_W - 32.0) * s,
                    "locale {tag} at {w}x{h}: legend {legend:?} overflows panel width"
                );
                let notice = xiaohu_core::i18n::format(
                    "menu.restart.notice",
                    &[&"Ray Tracing (HW DXR), Resolution"],
                );
                let pic = raster_notice(&notice, w, h);
                assert!(!pic.alpha_blend);
                assert!(pic.width <= w && pic.height <= h, "notice {}x{} overflows {}x{}", pic.width, pic.height, w, h);
            }
        }
        // Also verify extreme scale clamps (0.45 and 3.0) never panic or overflow.
        let tiny = raster_notice("Restart the game to apply: Ray Tracing (HW DXR)", 640, 360);
        assert!(tiny.width <= 640 && tiny.height <= 360);
        xiaohu_core::i18n::set_language(Some(prev_lang));
    }

    #[test]
    fn tab_bar_layout_follows_normal_shrink_ellipsis_scroll_order() {
        // Deterministic monospace metric: each char is `font_px * 0.6` wide.
        let measure = |text: &str, font_px: u32, _active: bool| -> u32 {
            (text.chars().count() as f32 * font_px as f32 * 0.6).ceil() as u32
        };
        let elide = |text: &str, max_w: u32, font_px: u32, active: bool| -> String {
            let ell = "...";
            let ell_w = measure(ell, font_px, active);
            if max_w <= ell_w {
                return String::new();
            }
            let mut out = String::new();
            for ch in text.chars() {
                out.push(ch);
                if measure(&out, font_px, active) + ell_w > max_w {
                    out.pop();
                    break;
                }
            }
            out.push_str(ell);
            out
        };

        // 1. Normal fit: 3 standard tabs on a wide strip.
        let labels = ["Xiaohu", "Picture", "Untested"];
        let normal = layout_tab_bar(&labels, 0, 900.0, 1.0, measure, elide);
        assert_eq!(normal.mode, TabFitMode::Normal);
        assert_eq!(normal.items.len(), 3);
        assert!(normal.items.iter().all(|t| !t.abbreviated));
        assert!(!normal.can_scroll_left && !normal.can_scroll_right);

        // 2. Shrunk font: tighten strip so normal font (14.5) overflows, small font (12.0) fits.
        let long_labels = ["Xiaohu Curated", "Picture Quality", "Untested Title Options"];
        let wide_normal = layout_tab_bar(&long_labels, 1, 900.0, 1.0, measure, elide);
        assert_eq!(wide_normal.mode, TabFitMode::Normal);
        let shrunk = layout_tab_bar(&long_labels, 1, 550.0, 1.0, measure, elide);
        assert_eq!(shrunk.mode, TabFitMode::ShrunkFont);
        assert!(shrunk.font_px < wide_normal.font_px);
        assert!(shrunk.items.iter().all(|t| !t.abbreviated));
        assert!(shrunk.items.last().unwrap().x1 <= 550.5);

        // 3. Ellipsis: tighten further so small font overflows, but 3 tabs still fit >= min_elided_w.
        let elided = layout_tab_bar(&long_labels, 2, 320.0, 1.0, measure, elide);
        assert_eq!(elided.mode, TabFitMode::Ellipsis);
        assert!(elided.items.iter().any(|t| t.abbreviated && t.label.ends_with("...")));
        assert!(elided.items.first().unwrap().x0 >= -0.5);
        assert!(elided.items.last().unwrap().x1 <= 320.5);
        assert!(!elided.can_scroll_left && !elided.can_scroll_right);

        // 4. Scrolled: many tabs on a narrow strip where even min_elided_w overflows.
        let many = ["Tab One", "Tab Two", "Tab Three", "Tab Four", "Tab Five", "Tab Six"];
        for active in [0usize, 2, 5] {
            let scrolled = layout_tab_bar(&many, active, 320.0, 1.0, measure, elide);
            assert_eq!(scrolled.mode, TabFitMode::Scrolled);
            let cur = &scrolled.items[active];
            assert!(
                cur.x0 >= scrolled.viewport_x0 - 0.5 && cur.x1 <= scrolled.viewport_x1 + 0.5,
                "active tab {active} [{:.1}, {:.1}] must stay inside viewport [{:.1}, {:.1}]",
                cur.x0,
                cur.x1,
                scrolled.viewport_x0,
                scrolled.viewport_x1
            );
            if active == 0 {
                assert!(!scrolled.can_scroll_left && scrolled.can_scroll_right);
            } else if active == many.len() - 1 {
                assert!(scrolled.can_scroll_left && !scrolled.can_scroll_right);
            }
        }
    }

    #[test]
    fn tab_bar_fits_all_locales_at_1080p_and_1440p() {
        let prev_lang = xiaohu_core::i18n::language();
        let langs: Vec<&'static str> = xiaohu_core::i18n::languages().map(|(tag, _)| tag).collect();
        assert_eq!(langs.len(), 11);

        for (back_w, back_h) in [(1920u32, 1080u32), (2560u32, 1440u32)] {
            let s = menu_scale(back_w, back_h);
            let hint_font = (12.0 * s).round().max(8.0) as u32;
            // Worst-case keyboard hints (`PgUp` on left, `Tab` + `PgDn` on right).
            let left_w = measure_hint_pill("PgUp", hint_font, true, s, false);
            let right_w = measure_hint_pill("PgDn", hint_font, true, s, false)
                + 6.0 * s
                + measure_hint_pill("Tab", hint_font, false, s, false);
            let available_w = PANEL_W * s - 2.0 * (16.0 * s + 12.0 * s) - left_w - right_w;

            for &tag in &langs {
                xiaohu_core::i18n::set_language(Some(tag));
                let trad = tag == "zh-TW";
                let p0 = xiaohu_core::i18n::lookup("menu.page.xiaohu").unwrap_or("Xiaohu");
                let p1 = xiaohu_core::i18n::text("menu.page.picture");
                let p2 = xiaohu_core::i18n::text("menu.page.untested");
                let labels = [p0, p1, p2];
                for active in 0..3 {
                    let layout = layout_tab_bar(
                        &labels,
                        active,
                        available_w,
                        s,
                        |text, px_h, is_act| {
                            let w = if is_act { Weight::Bold } else { Weight::Regular };
                            font::measure_proportional(text, px_h, w, 0, trad).0
                        },
                        |text, max_w, px_h, is_act| {
                            let w = if is_act { Weight::Bold } else { Weight::Regular };
                            elide_text(text, max_w, px_h, w, 0, trad)
                        },
                    );
                    assert_eq!(
                        layout.mode,
                        TabFitMode::Normal,
                        "locale {tag} at {back_w}x{back_h} active={active} should fit cleanly at normal font"
                    );
                    assert!(layout.items.first().unwrap().x0 >= -0.5);
                    assert!(layout.items.last().unwrap().x1 <= available_w + 0.5);
                }
            }
        }
        xiaohu_core::i18n::set_language(Some(prev_lang));
    }

    #[test]
    fn footer_with_restart_shortcut_and_top_row_label_fit_all_locales_at_720p_to_4k() {
        let prev_lang = xiaohu_core::i18n::language();
        let langs: Vec<&'static str> = xiaohu_core::i18n::languages().map(|(tag, _)| tag).collect();
        assert_eq!(langs.len(), 11);

        for (back_w, back_h) in [(1280u32, 720u32), (1920, 1080), (2560, 1440), (3840, 2160)] {
            let s = menu_scale(back_w, back_h);
            let max_footer_w = PANEL_W * s - 24.0 * s;
            let label_font = (14.2 * s).round().max(8.0) as u32;
            let max_label_w = (CTRL_X0_SIDEBAR - 14.0 - ROW_LABEL_X_SIDEBAR) * s;

            for &tag in &langs {
                xiaohu_core::i18n::set_language(Some(tag));
                let trad = tag == "zh-TW";
                let shortcut_lbl = xiaohu_core::i18n::lookup("menu.restart.shortcut")
                    .unwrap_or("SAVE & RESTART")
                    .to_owned();

                for (page_k, restart_k, apply_k, close_k) in [
                    ("PgUp/PgDn/Tab", "R", "Enter", "F1 / Esc"),
                    ("L1 / R1", "Triangle", "Cross", "Circle"),
                ] {
                    let view = MenuView {
                        brand: "XIAOHU".to_owned(),
                        title: "SETTINGS".to_owned(),
                        close_keys: "F1 / ESC".to_owned(),
                        close_label: "CLOSE".to_owned(),
                        page_badge: None,
                        playtime: None,
                        page_tabs: Vec::new(),
                        prev_page_hint: None,
                        next_page_hint: None,
                        next_page_alt_hint: None,
                        current_index: 1,
                        total_items: 1,
                        tabs: Vec::new(),
                        rows: Vec::new(),
                        scroll_top: 0,
                        visible_rows: 19,
                        total_rows: 1,
                        info_text: String::new(),
                        info_amber: false,
                        footer_move: ("UP/DOWN".to_owned(), "MOVE".to_owned()),
                        footer_change: ("L/R".to_owned(), "CHANGE".to_owned()),
                        footer_page: Some((page_k.to_owned(), "PAGE".to_owned())),
                        footer_restart: Some((restart_k.to_owned(), shortcut_lbl.clone(), true)),
                        footer_apply: (apply_k.to_owned(), String::new(), "APPLY".to_owned()),
                        footer_close: (close_k.to_owned(), "CLOSE".to_owned()),
                        restart_legend: Some("* takes effect after a restart".to_owned()),
                    };
                    let (_, _, _, _, _, total_w) = layout_footer_bar(&view, max_footer_w, s, trad);
                    assert!(
                        total_w <= max_footer_w + 0.5,
                        "locale {tag} ({restart_k}) at {back_w}x{back_h}: footer width {total_w:.1} > {max_footer_w:.1}"
                    );
                }

                // Check top pending Save & Restart row label fits inside the Page 0 label column.
                for top_lbl in [
                    xiaohu_core::i18n::lookup("menu.restart.top_one")
                        .unwrap_or("Save & Restart now (1 change)")
                        .to_owned(),
                    xiaohu_core::i18n::format("menu.restart.top_many", &[&8usize]),
                ] {
                    let (lw, _) = font::measure_proportional(&top_lbl, label_font, Weight::SemiBold, 0, trad);
                    assert!(
                        (lw as f32) <= max_label_w + 0.5,
                        "locale {tag} at {back_w}x{back_h}: top row label {top_lbl:?} ({lw}px) > {max_label_w:.1}px"
                    );
                }
            }
        }
        xiaohu_core::i18n::set_language(Some(prev_lang));
    }

    /// The messages of a locale file whose names `wanted` takes.
    fn messages(json: &'static str, wanted: impl Fn(&str) -> bool) -> Vec<(&'static str, String)> {
        json.lines()
            .filter_map(|line| {
                let (name, text) = line.trim().strip_prefix('"')?.split_once("\": \"")?;
                let text = text.trim_end_matches(',').strip_suffix('"')?;
                wanted(name).then(|| (name, text.replace("\\\"", "\"").replace("\\\\", "\\")))
            })
            .collect()
    }

    const LOCALES: [(&str, &str); 11] = [
        ("de", include_str!("../../../../locales/de.json")),
        ("en", include_str!("../../../../locales/en.json")),
        ("es", include_str!("../../../../locales/es.json")),
        ("fr", include_str!("../../../../locales/fr.json")),
        ("it", include_str!("../../../../locales/it.json")),
        ("pl", include_str!("../../../../locales/pl.json")),
        ("pt-BR", include_str!("../../../../locales/pt-BR.json")),
        ("ru", include_str!("../../../../locales/ru.json")),
        ("tr", include_str!("../../../../locales/tr.json")),
        ("zh-CN", include_str!("../../../../locales/zh-CN.json")),
        ("zh-TW", include_str!("../../../../locales/zh-TW.json")),
    ];

    fn no_spaces(text: &str) -> String {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// `-- --nocapture` says how many were cut before.
    #[test]
    fn every_description_is_shown_whole_in_all_languages() {
        for (tag, json) in LOCALES {
            let trad = tag == "zh-TW";
            let one = |wanted: &str| messages(json, |name| name == wanted).pop().expect("message").1;
            // What stands behind a setting that waits for a restart.
            let ending = one("menu.effect.start").replace("{0}", &one("setting.start_reason.vsync"));
            let abouts = messages(json, |name| {
                (name.starts_with("setting.") && name.ends_with(".about")) || name.starts_with("controls.about.")
            });
            assert!(abouts.len() > 100, "{tag}: {}", abouts.len());
            for (w, h) in [(1280u32, 720u32), (1920, 1080), (2560, 1440), (3840, 2160)] {
                let s = menu_scale(w, h);
                let max_w = ((PANEL_W - 100.0) * s) as u32;
                let mut cut_before = 0;
                for (name, about) in &abouts {
                    let text = format!("{about} {ending}");
                    cut_before += u32::from(layout_info_text(&text, max_w, s, trad, false).cut);
                    let info = layout_info_text(&text, max_w, s, trad, true);
                    assert!(!info.cut, "{tag} {name} at {w}x{h}: {:?}", info.lines);
                    assert_eq!(no_spaces(&info.lines.concat()), no_spaces(&text), "{tag} {name} at {w}x{h}");
                    for line in &info.lines {
                        let (lw, _) = font::measure_proportional(line, info.font_px, Weight::Regular, 0, trad);
                        assert!(lw <= max_w, "{tag} {name} at {w}x{h}: {lw} > {max_w}: {line}");
                    }
                    assert!(
                        info.lines.len() as f32 * info.spacing <= (INFO_Y1 - INFO_Y0) * s,
                        "{tag} {name} at {w}x{h}: {} lines leave the card",
                        info.lines.len()
                    );
                }
                println!("{tag} at {w}x{h}: {cut_before} of {} were cut", abouts.len());
            }
        }
    }

    #[test]
    fn a_text_that_fits_two_lines_keeps_the_card_s_look() {
        for fit in [false, true] {
            let info = layout_info_text("Smooths the picture. Applies at once.", 1020, 1.0, false, fit);
            assert_eq!((info.lines.len(), info.font_px, info.spacing, info.cut), (1, 14, 19.0, false));
            let two = "Smooths the picture and keeps its edges still. ".repeat(4);
            let info = layout_info_text(&two, 1020, 1.0, false, fit);
            assert_eq!((info.lines.len(), info.font_px, info.spacing, info.cut), (2, 14, 19.0, false));
        }
    }

    #[test]
    fn chinese_breaks_beside_its_characters_and_not_before_a_comma() {
        let text = "一二三四五六七八九，".repeat(16);
        for max_w in 400..440 {
            let (lines, _) = wrap_lines(&text, max_w, 14, Weight::Regular, false, 8, true);
            assert!(lines.len() > 2);
            assert!(lines.iter().all(|line| !line.starts_with('，')), "{max_w}: {lines:?}");
        }
        // Off: one line, cut.
        let (lines, cut) = wrap_lines(&text, 420, 14, Weight::Regular, false, 2, false);
        assert!(cut && lines.len() == 1 && lines[0].ends_with("..."), "{lines:?}");
        // A Latin word is broken only where it is longer than a line.
        let (lines, _) = wrap_lines("使用 DLSS 帧生成", 60, 14, Weight::Regular, false, 8, true);
        assert!(lines.iter().any(|line| line.contains("DLSS")), "{lines:?}");
        let (lines, cut) = wrap_lines(&"x".repeat(100), 200, 14, Weight::Regular, false, 8, true);
        assert!(!cut && lines.len() > 1 && lines.concat().len() == 100, "{lines:?}");
        // Nothing fits: it ends all the same.
        assert!(wrap_lines("一二三", 1, 14, Weight::Regular, false, 2, true).1);
    }

    #[test]
    fn an_elided_text_is_the_longest_that_fits() {
        let text = "帧生成 draws frames between the game's own, 需要重启";
        let width = |text: &str| font::measure_proportional(text, 14, Weight::Regular, 0, false).0;
        for max_w in [60, 120, 200] {
            let out = elide_text(text, max_w, 14, Weight::Regular, 0, false);
            let kept = out.strip_suffix("...").expect("dots");
            assert!(width(&out) <= max_w && text.starts_with(kept), "{max_w}: {out}");
            assert!(!kept.is_empty());
        }
        assert_eq!(elide_text(text, 2, 14, Weight::Regular, 0, false), "");
    }

    #[cfg(windows)]
    #[test]
    fn a_text_is_measured_without_being_drawn_and_drawn_as_measured() {
        for (text, trad) in [("Measured, not drawn: 7f", false), ("只量不画的一行字", false), ("只量不畫的一行字", true)] {
            for (px, weight, extra) in [(14, Weight::Regular, 0), (21, Weight::Bold, 1), (12, Weight::SemiBold, 0)] {
                let (w, h) = font::measure_proportional(text, px, weight, extra, trad);
                assert!(w > 0 && h > 0);
                let ends = font::prefix_widths(text, px, weight, extra, trad);
                assert_eq!(ends.len(), text.chars().count());
                assert!(ends.is_sorted());
                assert_eq!(ends.last(), Some(&w), "{text} {px}");
                assert!(!font::run_is_kept(text, px, weight, extra, trad), "{text} was drawn to be measured");
                let run = font::rasterize_proportional(text, px, weight, extra, trad).expect("drawn");
                assert_eq!(run.advance, w);
                assert!(font::run_is_kept(text, px, weight, extra, trad));
            }
        }
    }

    fn view_with_sliders(page_tabs: Vec<PageTab>) -> MenuView {
        let slider = |value: &str, at: u16, selected| MenuRow::Item {
            icon: MenuIcon::Gauge,
            label: "Frame-Rate Cap".to_owned(),
            restart_only: false,
            selected,
            control: RowControl::Slider {
                value: value.to_owned(),
                live: true,
                amber_dot: false,
                at,
                marks: vec![3277, 11_700, 28_500],
            },
        };
        MenuView {
            brand: "XIAOHU".to_owned(),
            title: "SETTINGS".to_owned(),
            close_keys: "F1".to_owned(),
            close_label: "CLOSE".to_owned(),
            page_badge: None,
            playtime: None,
            page_tabs,
            prev_page_hint: None,
            next_page_hint: None,
            next_page_alt_hint: None,
            current_index: 1,
            total_items: 3,
            tabs: Vec::new(),
            rows: vec![
                MenuRow::Section { icon: MenuIcon::Gauge, title: "FRAME GEN".to_owned() },
                slider("60 (120 shown with 2x)", 0, true),
                MenuRow::Item {
                    icon: MenuIcon::Close,
                    label: "Close".to_owned(),
                    restart_only: false,
                    selected: false,
                    control: RowControl::Action { badge: "Enter".to_owned(), confirming: false },
                },
                slider("Unlimited", u16::MAX, false),
            ],
            scroll_top: 0,
            visible_rows: 19,
            total_rows: 4,
            info_text: String::new(),
            info_amber: false,
            footer_move: ("UP/DOWN".to_owned(), "MOVE".to_owned()),
            footer_change: ("L/R".to_owned(), "CHANGE".to_owned()),
            footer_page: None,
            footer_restart: None,
            footer_apply: ("Enter".to_owned(), String::new(), "APPLY".to_owned()),
            footer_close: ("F1".to_owned(), "CLOSE".to_owned()),
            restart_legend: None,
        }
    }

    #[test]
    fn the_mouse_meets_a_slider_where_it_is_drawn() {
        let tab = PageTab { icon: MenuIcon::Monitor, label: "Xiaohu".to_owned(), active: true };
        for tabs in [Vec::new(), vec![tab]] {
            let view = view_with_sliders(tabs);
            let bands: Vec<(f32, f32)> = row_bands(&view).collect();
            assert_eq!(bands.len(), 4);
            let middle = |slot: usize| bands[slot].0 + bands[slot].1 * 0.5;
            let half = (SLIDER_X0 + SLIDER_X1) * 0.5;
            assert_eq!(slider_hit(&view, [half, middle(1)]), Some((1, SliderHit::Bar(0.5))));
            assert_eq!(slider_hit(&view, [half, middle(3)]), Some((3, SliderHit::Bar(0.5))));
            let left = SliderHit::Step { right: false };
            assert_eq!(slider_hit(&view, [CTRL_X0_FULL + 12.0, middle(1)]), Some((1, left)));
            let right = SliderHit::Step { right: true };
            assert_eq!(slider_hit(&view, [CTRL_X1 - 12.0, middle(3)]), Some((3, right)));
            // No slider there: another row's control, a label, below the list.
            assert_eq!(slider_hit(&view, [half, middle(2)]), None);
            assert_eq!(slider_hit(&view, [CTRL_X0_FULL - 40.0, middle(1)]), None);
            assert_eq!(slider_hit(&view, [half, BODY_Y1]), None);

            // The knob of the first slider is drawn at the left end of the bar, that of the
            // second at the right end: the picture has it where the mouse meets that part.
            let (w, _, rgba) = render_menu_rgba(&view, 1920, 1080);
            let light = |x: f32, y: f32| {
                let at = (((y + HALO_PAD) as usize) * w as usize + (x + HALO_PAD) as usize) * 4;
                u32::from(rgba[at]) + u32::from(rgba[at + 1]) + u32::from(rgba[at + 2])
            };
            assert!(light(SLIDER_X0, middle(1)) > 480, "knob at the left end");
            assert!(light(SLIDER_X1, middle(1)) < 300, "none at the right one");
            assert!(light(SLIDER_X1, middle(3)) > 480, "knob at the right end");
        }
        assert_eq!((slider_part(SLIDER_X0), slider_part(SLIDER_X1)), (0.0, 1.0));
    }

    #[test]
    fn a_point_of_the_window_is_found_on_the_panel() {
        // The menu in the middle of a picture twice its size.
        let menu = [0.25, 0.25, 0.5, 0.5];
        let near = |[a, b]: [f32; 2], [c, d]: [f32; 2]| (a - c).abs() < 0.01 && (b - d).abs() < 0.01;
        assert!(near(panel_point(menu, [0.5, 0.5]), [PANEL_W * 0.5, PANEL_H * 0.5]));
        assert!(near(panel_point(menu, [0.25, 0.25]), [-HALO_PAD, -HALO_PAD]));
        assert!(panel_point(menu, [0.1, 0.5])[0] < -HALO_PAD);
        assert!(panel_point([0.0; 4], [0.5, 0.5])[0].is_finite());
    }
}
