//! The menu's box as Classic draws its own (`crates/xiaohu-gpu/src/overlay/menu_ui.rs`): the head with the emblem, the tabs, a strip that says how the
//! game runs, rows across the whole width with their values in boxes on the right, below them what the row does, and the keys at the foot. What this
//! menu has beyond Classic's is drawn in the same way: the search, the switch for all settings, the buttons over the foot with their menus.
//!
//! Sizes are Classic's units: 1120 x 826 for the box, one a texel at 1080 lines.
use super::dmenu::{ActionBar, BarLine, BarMenu, BarSpot, EntryLook, Hit, Hits, Knob, Mark, MenuRow, MenuView, RowKind, SAYS, Tone, WARNS};
use crate::panels::brand::canvas::*;
use crate::panels::brand::font::{Weight, measure_proportional};
use crate::panels::brand::pen::{Ink, NONE, Pen, Rgb, solid};
use crate::panels::brand::{self, HALO, HEAD, MENU, Picture, ink, tabs};

/// Heights from the box's upper edge.
const HEAD_H: f32 = 54.0;
const TABS_H: f32 = 44.0;
const STRIP_H: f32 = 26.0;
/// A row's height, and how many there are in the box.
const ROW_H: f32 = 29.5;
pub(super) const ROWS: usize = 16;
/// A row of the first page, which has its sentence on a second line, and one that belongs to the row above it. (Nine of the one and one of the other are as high
/// as the list.)
const FRONT_H: f32 = 49.0;
const UNDER_H: f32 = 28.0;
/// A button's height, and what is between two; an entry of its menu.
const BUTTON_H: f32 = 30.0;
const GAP: f32 = 8.0;
const ENTRY_H: f32 = 30.0;

/// Where the parts are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Geo {
    dock: bool,
    /// Room around the box for its shadow.
    halo: f32,
    w: f32,
    h: f32,
    /// The rows' left and right end, and the boxes' of their values.
    rows_at: [f32; 2],
    value_at: [f32; 2],
    /// The search's own line, in a column.
    search_h: f32,
    pub(super) rows: usize,
    /// What the row does: from here to there; then the buttons, on one line or two; then the keys.
    about: [f32; 2],
    buttons: [f32; 2],
    keys: Option<f32>,
}

impl Geo {
    pub(super) fn boxed() -> Geo {
        let [w, h] = MENU;
        let list = HEAD_H + TABS_H + STRIP_H + 5.0;
        let below = list + ROWS as f32 * ROW_H;
        let buttons = 727.0;
        Geo { dock: false, halo: HALO, w, h, rows_at: [16.0, 1092.0], value_at: [716.0, 1086.0], search_h: 0.0, rows: ROWS, about: [below + 9.0, buttons - 9.0], buttons: [buttons; 2], keys: Some(783.0) }
    }

    /// A column as high as the picture (in units).
    pub(super) fn docked(high: f32) -> Geo {
        const W: f32 = 560.0;
        let h = high.max(560.0);
        let search_h = 38.0;
        let list = HEAD_H + search_h + TABS_H + STRIP_H + 5.0;
        let buttons = [h - 82.0, h - 44.0];
        // (What a row does needs some lines; the rest is the list's.)
        let rows = (((buttons[0] - list - 178.0) / ROW_H) as usize).max(4);
        let below = list + rows as f32 * ROW_H;
        Geo { dock: true, halo: 0.0, w: W, h, rows_at: [12.0, W - 20.0], value_at: [300.0, W - 26.0], search_h, rows, about: [below + 9.0, buttons[0] - 9.0], buttons, keys: None }
    }

    fn list_top(&self) -> f32 {
        HEAD_H + self.search_h + TABS_H + STRIP_H + 5.0
    }

    /// The whole picture's size in units.
    pub(super) fn size(&self) -> [f32; 2] {
        [self.w + 2.0 * self.halo, self.h + 2.0 * self.halo]
    }
}

/// The box at `k` texels a unit, and where its parts are.
pub(super) fn render(v: &MenuView, k: f32, g: &Geo) -> (Picture, Hits) {
    let [width, height] = g.size().map(|n| (n * k).round().max(1.0) as u32);
    let mut pixels = vec![[0u8; 4]; (width * height) as usize];
    let c = Canvas { pixels: &mut pixels, width: width as i32, height: height as i32 };
    let mut p = Pen { c, k, halo: g.halo, text: v.text.clamp(0.8, 1.6), cjk: brand::traditional() };
    let mut hits = Hits::default();

    let ([x0, y0], [x1, y1]) = ([p.at(0.0); 2], [p.at(g.w), p.at(g.h)]);
    draw_menu_shell(&mut p.c, x0, y0, x1, y1, if g.dock { 0.0 } else { 11.0 * k }, k);
    if v.see > 0 {
        let left = 100 - u32::from(v.see.min(100));
        p.c.pixels.iter_mut().for_each(|t| t[3] = (u32::from(t[3]) * left / 100) as u8);
    }
    head(&mut p, v, g, &mut hits);
    strip(&mut p, v, g);
    tab_bar(&mut p, v, g, &mut hits);
    list(&mut p, v, g, &mut hits);
    about(&mut p, v, g);
    foot(&mut p, v, g, &mut hits);
    if let Some(bar) = &v.bar {
        buttons(&mut p, v, bar, g, &mut hits);
    }
    if v.question.is_some() {
        question(&mut p, v, g, &mut hits);
    }
    (Picture { width, height, pixels }, hits)
}

/// The emblem and the names; the search, the switch for all settings, and how the box closes.
fn head(p: &mut Pen, v: &MenuView, g: &Geo, hits: &mut Hits) {
    const Y: f32 = HEAD_H / 2.0;
    const SIZE: f32 = 20.5;
    // (The names keep their size: there is no more room for them.)
    let text = std::mem::replace(&mut p.text, 1.0);
    let (x, y, k) = (p.at(27.0), p.at(Y), p.k);
    p.c.draw_emblem(x, y, k * 0.96);
    let mut x = 48.0;
    let name = if g.dock { HEAD.to_owned() } else { format!("{HEAD} {}", brand::version()) };
    x += p.words(x, Y, &name, SIZE, Weight::Bold, ink::BRAND, g.w) + 8.0;
    x += p.words(x, Y, "//", SIZE, Weight::Regular, ink::STROKES, g.w) + 8.0;
    // (Drawn below, once it is known where the switch for all settings begins: in a column a long word would run into it.)
    let title_at = x;
    x += p.wide(&v.title, SIZE, Weight::Regular) + 20.0;

    // How it closes, in the corner.
    const SMALL: f32 = 12.5;
    let close = v.bar.as_ref().map_or(v.close.as_str(), |bar| bar.close.as_str());
    let (key, does) = (p.wide(&v.close_key, SMALL, Weight::SemiBold), p.wide(close, SMALL, Weight::Regular));
    let right = g.w - 16.0;
    let left = right - key - does - 33.0;
    let place = [left, Y - 14.5, right, Y + 14.5];
    p.round(place, 5.5, ink::PILL, 1.0, ink::EDGE_PILL);
    p.words(left + 12.0, Y, &v.close_key, SMALL, Weight::SemiBold, ink::KEY, right);
    p.words(left + 21.0 + key, Y, close, SMALL, Weight::Regular, ink::KEY_DOES, right);
    hits.bar.push((BarSpot::Close, p.place(place)));

    // All settings, or the main ones.
    let switch = left - 14.0 - 36.0;
    let label = p.wide(&v.expert_label, 13.0, Weight::Regular).min(130.0);
    let from = switch - 8.0 - label;
    p.words(title_at, Y, &v.title, SIZE, Weight::Regular, ink::TITLE, from - 12.0);
    let focused = v.shortcut == Some(Hit::Expert);
    let place = [from - 8.0, Y - 14.5, switch + 42.0, Y + 14.5];
    if focused {
        p.across(place, 6.0, ink::PICKED_LEFT, ink::PICKED_RIGHT, 1.15, ink::PICKED_EDGE);
    }
    p.words(from, Y, &v.expert_label, 13.0, Weight::Regular, if focused { ink::LABEL_PICKED } else { ink::LABEL }, switch - 6.0);
    let (sx, sy, k) = (p.at(switch), p.at(Y), p.k);
    draw_menu_toggle(&mut p.c, sx, sy, k, v.expert);
    hits.shortcuts.push((Hit::Expert, p.place(place)));

    // The search: what was typed, or how to open it.
    let (from, to, y) = if g.dock { (16.0, g.w - 16.0, HEAD_H + g.search_h / 2.0) } else { (x, (from - 20.0).min(x + 300.0), Y) };
    if to - from > 60.0 {
        let place = [from, y - 13.0, to, y + 13.0];
        let open = v.search.is_some();
        p.round(place, 4.5, if open { ink::WELL } else { ink::WELL_QUIET }, 1.0, if open { ink::PICKED_WELL } else { ink::EDGE_WELL });
        let (said, colour) = v.search.as_ref().map_or((v.search_hint.clone(), ink::KEY_DOES), |words| (format!("{words}|"), ink::CHOICE_PICKED));
        p.words(from + 10.0, y, &said, 13.0, Weight::Regular, colour, to - 8.0);
        hits.shortcuts.push((Hit::Search, p.place(place)));
    }
    p.rule([1.0, g.w - 1.0], HEAD_H + g.search_h, ink::RULE_HEAD);
    p.text = text;
}

/// The tabs, with the keys that go through them at both ends.
fn tab_bar(p: &mut Pen, v: &MenuView, g: &Geo, hits: &mut Hits) {
    let (top, bottom) = (HEAD_H + g.search_h, HEAD_H + g.search_h + TABS_H);
    let (y, k, n) = ((top + bottom) / 2.0, p.k, v.tabs.len());
    if n == 0 {
        return;
    }
    let trough = [p.whole(1.5), p.whole(top) + p.hair(), p.whole(g.w - 1.5), p.whole(bottom)];
    p.c.fill_rect(trough[0], trough[1], trough[2], trough[3], ink::TROUGH);
    let open = v.tab.min(n - 1);
    let small = (12.0 * k).round().max(8.0) as u32;
    let mut ends = [p.at(16.0), p.at(g.w - 16.0)];
    for (right, key, to) in [(false, &v.prev_key, (open + n - 1) % n), (true, &v.next_key, (open + 1) % n)] {
        // (The first page stands alone.)
        if n == 1 {
            break;
        }
        let wide = measure_hint_pill(key, small, true, k, p.cjk);
        let x = if right { ends[1] - wide } else { ends[0] };
        let middle = p.at(y);
        draw_hint_pill(&mut p.c, x, middle, wide, key, small, !right, right, k, p.cjk);
        hits.tabs.push((to, [x as u32, p.at(top) as u32, (x + wide) as u32, p.at(bottom) as u32]));
        if right { ends[1] = x - 12.0 * k } else { ends[0] = x + wide + 12.0 * k }
    }
    let names: Vec<&str> = v.tabs.iter().map(String::as_str).collect();
    let weight = |open: bool| if open { Weight::Bold } else { Weight::Regular };
    let cjk = p.cjk;
    // (More of them than this have no signs: their names need the room.)
    let signs = n <= 8;
    let laid = tabs::layout_tab_bar(
        &names,
        open,
        (ends[1] - ends[0]).max(1.0),
        k,
        signs,
        |text, px, open| measure_proportional(text, px, weight(open), 0, cjk).0,
        |text, most, px, open| elide_text(text, most, px, weight(open), 0, cjk),
    );
    let clip = [(ends[0] + laid.viewport_x0).floor(), (ends[0] + laid.viewport_x1).ceil()];
    let base = p.at(bottom);
    let mut under = None;
    // (The open one last: it lies over its neighbours.)
    for of_open in [false, true] {
        for slot in laid.items.iter().filter(|slot| (slot.index == open) == of_open) {
            let (x0, x1) = (ends[0] + slot.x0, ends[0] + slot.x1);
            let seen = [x0.max(clip[0]), x1.min(clip[1])];
            if seen[0] >= seen[1] {
                continue;
            }
            let lit = of_open || v.hover_tab == Some(slot.index);
            let from = p.at(top + if of_open { 5.0 } else { 10.0 });
            let (fills, edge, line, r, to) = if of_open {
                ([ink::TAB_TOP, ink::TAB_BOTTOM], ink::TAB_EDGE, 1.35, 7.5, base + 1.2 * k)
            } else {
                ([ink::TAB_QUIET_TOP, ink::TAB_QUIET_BOTTOM], if lit { ink::HINT_EDGE } else { ink::TAB_QUIET_EDGE }, 1.0, 6.5, base)
            };
            draw_top_tab_shape(&mut p.c, x0, from, x1, to, r * k, fills[0], fills[1], (line * k).max(1.0), edge, clip[0] as i32, clip[1] as i32);
            if of_open {
                let cap = [(x0 + 10.0 * k).max(clip[0]) as i32, (x1 - 10.0 * k).min(clip[1]) as i32];
                let line = from.round() as i32;
                p.c.fill_rect(cap[0], line + p.hair(), cap[1], line + ((2.4 * k).round() as i32).max(2), ink::TAB_CAP);
                under = Some(seen.map(|x| x.round() as i32));
            }
            let words = measure_proportional(&slot.label, laid.font_px, weight(of_open), 0, cjk).0 as f32;
            let r = k * if of_open { 6.5 } else { 5.8 };
            let before = if signs { 2.0 * r + 7.0 * k } else { 0.0 };
            let start = (x0 + (x1 - x0 - before - words) / 2.0).max(x0 + laid.pad_x / 2.0);
            let middle = (from + base) / 2.0;
            if start >= clip[0] && start + 2.0 * r <= clip[1] {
                if signs {
                    let icon = v.tab_icons.get(slot.index).copied().unwrap_or(MenuIcon::StarGear);
                    draw_icon(&mut p.c, icon, start + r, middle, r, k, if of_open { ink::TAB_ICON } else { ink::TAB_QUIET_ICON });
                }
                let end = (x1 - laid.pad_x * 0.4).min(clip[1]) as i32;
                let colour = if lit { ink::TAB_TEXT } else { ink::TAB_QUIET_TEXT };
                draw_text_centered_y(&mut p.c, (start + before).round() as i32, middle, &slot.label, laid.font_px, weight(of_open), 0, cjk, colour, Some(end));
            }
            hits.tabs.push((slot.index, [seen[0] as u32, p.at(top) as u32, seen[1] as u32, base as u32]));
        }
    }
    // The line below them; the open tab goes over into the page.
    let (from, to, y, hair) = (p.whole(1.0), p.whole(g.w - 1.0), base.round() as i32, p.hair());
    match under {
        Some([x0, x1]) => {
            p.c.fill_rect(from, y, x0, y + hair, ink::TAB_BASE);
            p.c.fill_rect(x1, y, to, y + hair, ink::TAB_BASE);
            let thick = ((2.6 * k).round() as i32).max(2);
            p.c.fill_rect(x0, y - thick / 2, x1, y + thick - thick / 2, ink::TAB_LINE);
        }
        None => p.c.fill_rect(from, y, to, y + hair, ink::TAB_BASE),
    }
    for (there, x, way) in [
        (laid.can_scroll_left, ends[0] + laid.viewport_x0 / 2.0, draw_chevron_left as fn(&mut Canvas<'_>, f32, f32, f32, f32, Ink)),
        (laid.can_scroll_right, (ends[1] + ends[0] + laid.viewport_x1) / 2.0, draw_chevron_right),
    ] {
        if there {
            let y = p.at((top + bottom) / 2.0);
            way(&mut p.c, x, y, 4.2 * k, k, ink::CHEVRON_FAR);
        }
    }
}

/// How the game runs now, and which row of how many is picked.
fn strip(p: &mut Pen, v: &MenuView, g: &Geo) {
    let top = HEAD_H + g.search_h + TABS_H;
    let y = top + STRIP_H / 2.0;
    const SIZE: f32 = 11.5;
    let text = std::mem::replace(&mut p.text, 1.0);
    let rows: Vec<usize> = (0..v.rows.len()).filter(|&i| matches!(v.rows[i], MenuRow::Setting { .. })).collect();
    let at = rows.iter().position(|&i| i == v.picked).map_or(1, |at| at + 1);
    let mut end = g.w - 16.0;
    end -= p.words_to(end, y, &format!("{at:02} / {:02}", rows.len().max(1)), 13.0, Weight::SemiBold, ink::COUNTER) + 18.0;
    // The last seconds, for who wants them.
    if !v.graph.is_empty() && !g.dock {
        const WIDE: f32 = 66.0;
        for (j, (name, most, colour)) in [("VRAM", 100.0, ink::POOL_BUFFERS), ("GPU", 100.0, ink::LIVE), ("MS", 50.0, ink::VALUE)].into_iter().enumerate() {
            let j = 2 - j;
            let left = end - WIDE;
            let step = WIDE / v.graph.len().max(48) as f32;
            for (i, sample) in v.graph.iter().enumerate() {
                let (x, high) = (left + i as f32 * step, 17.0 * (sample[j] / most).clamp(0.0, 1.0));
                let (x0, x1, y0, y1) = (p.whole(x), p.whole(x + step).max(p.whole(x) + 1), p.whole(y + 9.0 - high), p.whole(y + 9.0));
                p.c.fill_rect(x0, y0, x1, y1, solid(colour));
            }
            end = left - 6.0;
            end -= p.words_to(end, y, name, 10.5, Weight::SemiBold, ink::STRIP) + 12.0;
        }
    }
    let mut x = 16.0;
    if !g.dock {
        x += p.words(x, y, &v.autosave, SIZE, Weight::SemiBold, ink::STRIP, end) + 8.0;
        let (sx, sy, k) = (p.at(x), p.at(y), p.k);
        draw_mini_switch(&mut p.c, sx, sy, k * 0.92);
        x += 31.0;
        let (line, hair) = ([p.whole(x), p.whole(y - 6.0), p.whole(y + 6.0)], p.hair());
        p.c.fill_rect(line[0], line[1], line[0] + hair, line[2], ink::SEPARATOR);
        x += 12.0;
    }
    if let Some(live) = &v.live {
        let (gx, gy, k) = (p.at(x + 3.2), p.at(y), p.k);
        p.c.glow_dot(gx, gy, 3.0 * k, 5.0 * k, solid(ink::ON));
        x += 11.0;
        x += p.words(x, y, &format!("{} {}", live.figure, live.line), SIZE, Weight::Bold, ink::ON, end) + 14.0;
        if live.memory.is_some() && x < end - 40.0 {
            x += p.words(x, y, &live.memory_line, SIZE, Weight::SemiBold, if live.memory_full { ink::WARN } else { ink::STRIP }, end) + 14.0;
        }
    }
    if v.preview {
        let says = v.hold.as_str();
        if x + p.wide(says, SIZE, Weight::SemiBold) < end {
            p.words(x, y, says, SIZE, Weight::SemiBold, ink::STRIP, end);
        }
    }
    p.rule([1.0, g.w - 1.0], top + STRIP_H, ink::EDGE_WELL);
    p.text = text;
}

fn mark(of: Mark) -> Rgb {
    match of {
        Mark::Good => ink::ON,
        Mark::Warn => ink::NOTICE_ALONE,
        Mark::Bad => ink::RED,
        Mark::Info => ink::ABOUT,
        Mark::Quiet => ink::KEY_DOES,
    }
}

/// The lines that are shown from `first` on: each with its upper edge and its height. (A column has no room for the first page's second lines: there all are
/// alike.)
fn places(v: &MenuView, g: &Geo, first: usize) -> Vec<(usize, f32, f32)> {
    let mut top = g.list_top();
    let mut all = Vec::new();
    for (i, row) in v.rows.iter().enumerate().skip(first).take(g.rows) {
        let high = match v.front.get(i) {
            Some(front) if !g.dock && !matches!(row, MenuRow::Heading(_)) => if front.under { UNDER_H } else { FRONT_H },
            _ => ROW_H,
        };
        all.push((i, top, high));
        top += high;
    }
    all
}

fn list(p: &mut Pen, v: &MenuView, g: &Geo, hits: &mut Hits) {
    let total = v.rows.len();
    let picked_at = Some(v.picked).filter(|&i| i < total);
    let first = super::dmenu::list_top(v.top, picked_at, total, g.rows);
    hits.list = (v.tab, first, total, g.rows);
    let ([left, right], top) = (g.rows_at, g.list_top());
    let places = places(v, g, first);
    for (slot, &(i, y0, high)) in places.iter().enumerate() {
        let y = y0 + high / 2.0;
        match &v.rows[i] {
            MenuRow::Heading(name) => heading(p, v, g, name, i, [y0, y], hits),
            _ if i == 1 && v.presets.as_ref().is_some_and(|(_, names)| !names.is_empty()) => presets(p, v, g, i, [y0, y], hits),
            _ => {
                let clean = |next: &MenuRow| matches!(next, MenuRow::Heading(_)) || i + 1 == v.picked;
                let belongs = v.front.get(i + 1).is_some_and(|next| next.under);
                if i != v.picked && slot + 1 < g.rows && !belongs && v.rows.get(i + 1).is_some_and(|next| !clean(next)) {
                    p.rule([left + 4.0, right - 4.0], y0 + high, ink::RULE_ROW);
                }
                setting(p, v, g, i, [y0, y, y0 + high], hits);
            }
        }
    }
    // How far down the list this is.
    let (y0, y1) = (top + 1.0, top + g.rows as f32 * ROW_H);
    let x = g.w - 10.0;
    p.round([x, y0, x + 3.5, y1], 1.75, ink::TRACK, 0.0, NONE);
    let part = ((y1 - y0) * g.rows as f32 / total.max(g.rows) as f32).max(38.0);
    let from = y0 + (y1 - y0 - part) * first as f32 / total.saturating_sub(g.rows).max(1) as f32;
    p.round([x, from, x + 3.5, from + part], 1.75, ink::THUMB, 0.0, NONE);
    if let Some(chosen) = v.choosing {
        if let Some(&(_, y0, high)) = places.iter().find(|(i, ..)| *i == v.picked) {
            values(p, v, g, chosen, [y0, y0 + high], hits);
        }
    }
}

/// A section's name; over the presets with the button that finds settings by itself.
fn heading(p: &mut Pen, v: &MenuView, g: &Geo, name: &str, i: usize, [y0, y]: [f32; 2], hits: &mut Hits) {
    let [left, right] = g.rows_at;
    let line = name.strip_prefix(SAYS).map(|says| (says, ink::STRIP)).or_else(|| name.strip_prefix(WARNS).map(|says| (says, ink::WARN)));
    if let Some((says, colour)) = line {
        p.words(left + 6.0, y, says, 12.2, Weight::SemiBold, colour, right - 4.0);
        return;
    }
    p.round([left + 6.0, y - 6.5, left + 9.0, y + 6.5], 1.5, ink::AMBER, 0.0, NONE);
    p.words(left + 18.0, y, name, 12.2, Weight::Bold, ink::SECTION, g.value_at[0] - 8.0);
    if i == 0 && v.presets.is_some() {
        let [from, to] = g.value_at;
        button(p, [from, y - 10.5, to, y + 10.5], &v.optimize_label, v.shortcut == Some(Hit::Optimize), false);
        hits.shortcuts.push((Hit::Optimize, p.place([from, y0, to, y0 + ROW_H])));
    }
}

/// A box that does something: orange around it, and its word in the middle.
fn button(p: &mut Pen, place: [f32; 4], word: &str, picked: bool, again: bool) {
    let fill = if again { ink::BUTTON } else if picked { ink::BUTTON_PICKED } else { ink::PILL };
    p.round(place, 4.5, fill, 1.05, if picked || again { ink::BUTTON_EDGE } else { ink::BUTTON_EDGE_QUIET });
    p.middle([place[0], place[2]], (place[1] + place[3]) / 2.0, word, 13.5, Weight::SemiBold, if again { ink::ACTION_AGAIN } else { ink::ACTION });
}

/// The presets side by side, the one that is on in orange.
fn presets(p: &mut Pen, v: &MenuView, g: &Geo, i: usize, [y0, y]: [f32; 2], hits: &mut Hits) {
    let Some((on, names)) = &v.presets else { return };
    let [left, right] = g.rows_at;
    if v.picked == i {
        p.across([left, y0 + 1.0, right, y0 + ROW_H - 1.0], 6.0, ink::PICKED_LEFT, ink::PICKED_RIGHT, 1.15, ink::PICKED_EDGE);
    }
    let each = (right - left - 8.0) / names.len() as f32;
    for (n, name) in names.iter().enumerate() {
        let x = left + 4.0 + n as f32 * each;
        let place = [x + 2.0, y - 10.5, x + each - 2.0, y + 10.5];
        if n == *on {
            p.across(place, 4.5, with(ink::BAR_BOTTOM, 210), with(ink::BAR_TOP, 210), 1.0, ink::BUTTON_EDGE);
        } else {
            p.round(place, 4.5, ink::WELL_QUIET, 1.0, ink::EDGE_WELL);
        }
        let [r, g, b, _] = ink::GROUND;
        p.middle([place[0], place[2]], y, name, 13.0, if n == *on { Weight::Bold } else { Weight::Regular }, if n == *on { [r, g, b] } else { ink::CHOICE });
        hits.shortcuts.push((Hit::Preset(n), p.place([x, y0, x + each, y0 + ROW_H])));
    }
}

fn setting(p: &mut Pen, v: &MenuView, g: &Geo, i: usize, [y0, y, y1]: [f32; 3], hits: &mut Hits) {
    let MenuRow::Setting { label, value, tone, toggle, place, pending, dim, tags, kind, icon } = &v.rows[i] else { return };
    let (picked, dim) = (i == v.picked, *dim);
    let ([left, right], [from, to]) = (g.rows_at, g.value_at);
    if picked {
        p.across([left, y0 + 1.0, right, y1 - 1.0], 6.0, ink::PICKED_LEFT, ink::PICKED_RIGHT, 1.15, ink::PICKED_EDGE);
    }
    let weight = if picked { Weight::SemiBold } else { Weight::Regular };
    // The tags beside the value, from right to left, as long as the name keeps some room.
    let mut end = from - 12.0;
    let mut tagged: Option<[f32; 2]> = None;
    for (word, of) in tags.iter().rev() {
        let start = end - p.wide(word, 10.5, Weight::SemiBold) - 12.0;
        if start < left + if g.dock { 150.0 } else { 260.0 } {
            break;
        }
        let colour = mark(*of);
        let warns = matches!(of, Mark::Warn);
        p.round([start, y - 8.0, end, y + 8.0], 3.5, if warns { ink::INFO_AMBER } else { ink::KEYCAP }, 0.95, if warns { ink::PICKED_WELL } else { with(solid(colour), 120) });
        p.words(start + 6.0, y, word, 10.5, Weight::SemiBold, colour, end);
        tagged = Some([start, tagged.map_or(end, |t| t[1])]);
        end = start - 6.0;
    }
    let colour = if dim { ink::DIM } else if picked { ink::LABEL_PICKED } else { ink::LABEL };
    let star = if *pending { p.wide(" *", 14.2, Weight::Bold) } else { 0.0 };
    let front = v.front.get(i).filter(|_| !g.dock);
    // Where the name begins, its middle and its size: alone in its line, over its sentence, or set in below the row it belongs to.
    let (x, middle, size) = match front {
        None => (left + 36.0, y, 14.2),
        Some(front) if front.under => (left + 70.0, y, 13.4),
        Some(_) => (left + 36.0, y0 + 16.5, 15.0),
    };
    if front.is_some_and(|front| front.under) {
        p.round([left + 52.0, y - 9.0, left + 53.3, y + 1.3], 0.4, ink::EDGE, 0.0, NONE);
        p.round([left + 52.0, y, left + 64.0, y + 1.3], 0.4, ink::EDGE, 0.0, NONE);
    } else {
        p.sign(*icon, left + 18.0, y, 6.3, if picked { ink::ICON_PICKED } else { ink::ICON });
    }
    let mut behind = x + p.words(x, middle, label, size, weight, colour, end - star - 4.0);
    if *pending {
        behind += p.words(behind, middle, " *", 14.2, Weight::Bold, ink::VALUE, end);
    }
    if let Some(front) = front {
        let beside = if front.under { &front.says } else { &front.tech };
        if !beside.is_empty() && behind + 40.0 < end {
            p.words(behind + 9.0, middle, beside, 11.8, Weight::Regular, ink::KEY_DOES, end - 4.0);
        }
        if !front.under {
            p.words(x, y0 + 34.5, &front.says, 12.2, Weight::Regular, ink::STRIP, end - 4.0);
        }
    }

    let well = [from, y - 10.5, to, y + 10.5];
    let mut back = None;
    let shown = |on: Rgb| if dim { ink::DIM } else { on };
    if let RowKind::Slider(knob) = kind {
        slider(p, i, [from, to], [y0, y], value, knob, picked, dim, hits);
        let tag = tagged.map(|[a, b]| (p.at(a) as u32, p.at(b) as u32));
        hits.rows.push((i, p.place([left, y0, right, y1]), None, tag));
        return;
    }
    match toggle {
        Some(on) => {
            let (x, middle, k) = (p.at(from), p.at(y), p.k);
            draw_menu_toggle(&mut p.c, x, middle, k, *on);
            p.words(from + 44.0, y, value, 13.5, if *on { Weight::SemiBold } else { Weight::Regular }, shown(if *on { ink::ON } else { ink::OFF }), to);
        }
        None if *kind == RowKind::Action || *tone == Tone::Plain && !dim => {
            button(p, well, value, picked, false);
            let (x, middle, k) = (p.at(to - 13.0), p.at(y), p.k);
            draw_external_open_icon(&mut p.c, x, middle, 4.8 * k, k, if picked { ink::ICON_PICKED } else { ink::CHEVRON_QUIET });
        }
        None => {
            p.round(well, 4.5, if picked { ink::WELL } else { ink::WELL_QUIET }, if picked { 1.1 } else { 1.0 }, if picked { ink::PICKED_WELL } else { ink::EDGE_WELL });
            let mut end = to - 24.0;
            if let Some((at, of)) = place {
                end -= p.words_to(end, y, &format!("{at}/{of}"), 11.0, Weight::Regular, ink::KEY_DOES) + 8.0;
            }
            if picked {
                p.chevron(draw_chevron_left, from + 12.0, y, 4.2, ink::CHEVRON);
                p.chevron(draw_chevron_right, to - 12.0, y, 4.2, ink::CHEVRON);
                back = Some([p.at(from) as u32, p.at(from + 26.0) as u32]);
                let wide = p.wide(value, 13.5, Weight::SemiBold);
                let x = ((from + to - wide) / 2.0).min(end - wide).max(from + 24.0);
                p.words(x, y, value, 13.5, Weight::SemiBold, shown(ink::CHOICE_PICKED), end);
            } else {
                p.chevron(draw_chevron_down, to - 12.0, y, 3.8, ink::CHEVRON_QUIET);
                p.words(from + 12.0, y, value, 13.5, Weight::Regular, shown(ink::CHOICE), end);
            }
        }
    }
    let tag = tagged.map(|[a, b]| (p.at(a) as u32, p.at(b) as u32));
    hits.rows.push((i, p.place([left, y0, right, y1]), back.map(|[a, b]| (a, b)), tag));
}

/// A value over the bar it is a place on: filled up to the knob, with a line at each mark.
#[allow(clippy::too_many_arguments)]
fn slider(p: &mut Pen, i: usize, [from, to]: [f32; 2], [y0, y]: [f32; 2], value: &str, knob: &Knob, picked: bool, dim: bool, hits: &mut Hits) {
    let well = [from, y - 13.0, to, y + 13.0];
    p.round(well, 4.5, if picked { ink::WELL } else { ink::WELL_QUIET }, if picked { 1.1 } else { 1.0 }, if picked { ink::PICKED_WELL } else { ink::EDGE_WELL });
    let ink = if dim { ink::DIM } else if picked { ink::CHOICE_PICKED } else { ink::CHOICE };
    let weight = if picked { Weight::SemiBold } else { Weight::Regular };
    let wide = p.wide(value, 13.0, weight);
    p.words(((from + to - wide) / 2.0).max(from + 8.0), y - 3.5, value, 13.0, weight, ink, to - 8.0);
    let (left, right, line) = (from + 10.0, to - 10.0, y + 8.0);
    let at = |of: u16| left + (right - left) * f32::from(of) / f32::from(u16::MAX);
    p.round([left, line - 1.5, right, line + 1.5], 1.5, ink::TRACK, 0.0, NONE);
    let on = if dim { ink::THUMB } else { ink::AMBER };
    if knob.at > 0 {
        p.round([left, line - 1.5, at(knob.at), line + 1.5], 1.5, on, 0.0, NONE);
    }
    for x in knob.marks.map(at) {
        p.round([x - 0.8, line - 3.5, x + 0.8, line + 3.5], 0.5, ink::THUMB, 0.0, NONE);
    }
    let x = at(knob.at);
    p.round([x - 4.0, line - 4.0, x + 4.0, line + 4.0], 4.0, on, 0.0, NONE);
    let bar = [p.at(left) as u32, p.at(right) as u32];
    hits.slides.push((i, p.place([from, y0, to, y0 + ROW_H]), bar));
}

/// The values one of which is being chosen, below the row's box or above it (`row`: the row's edges). Where each has a line that explains it, the list is as
/// wide as that needs; a column has no room for them.
fn values(p: &mut Pen, v: &MenuView, g: &Geo, chosen: usize, row: [f32; 2], hits: &mut Hits) {
    const MOST: usize = 9;
    let n = v.values.len().min(MOST);
    if n == 0 {
        return;
    }
    let explained = !g.dock && v.explain.len() == v.values.len();
    let line = if explained { 30.0 } else { 24.0 };
    let from = chosen.saturating_sub(n / 2).min(v.values.len() - n);
    let high = n as f32 * line + 10.0;
    let below = row[1] + 2.0;
    let y0 = if below + high <= g.about[1] { below } else { (row[0] - high - 2.0).max(HEAD_H) };
    let [x0, x1] = if explained { [330.0, g.value_at[1]] } else { g.value_at };
    let best = v.best.as_ref().filter(|_| explained);
    let wide_best = best.map_or(0.0, |(_, word)| p.wide(word, 10.5, Weight::SemiBold) + 22.0);
    // (The lines begin where the longest name ends.)
    let named = |(k, (name, _)): (usize, &(String, bool))| p.wide(name, 13.5, Weight::SemiBold) + if best.is_some_and(|(at, _)| *at == k) { wide_best } else { 0.0 };
    let lines_at = x0 + 28.0 + v.values.iter().enumerate().map(named).fold(60.0, f32::max) + 20.0;
    p.round([x0, y0, x1, y0 + high], 7.0, with(ink::GROUND, 250), 1.1, ink::PICKED_WELL);
    hits.values_box = Some(p.place([x0, y0, x1, y0 + high]));
    for (slot, (name, now)) in v.values[from..from + n].iter().enumerate() {
        let y = y0 + 5.0 + (slot as f32 + 0.5) * line;
        hits.values.push((from + slot, p.place([x0, y - line / 2.0, x1, y + line / 2.0])));
        let picked = from + slot == chosen;
        if picked {
            p.across([x0 + 5.0, y - line / 2.0 + 1.0, x1 - 5.0, y + line / 2.0 - 1.0], 4.5, ink::PICKED_LEFT, ink::PICKED_RIGHT, 1.0, ink::PICKED_EDGE);
        }
        if *now {
            let (x, middle, k) = (p.at(x0 + 17.0), p.at(y), p.k);
            p.c.fill_circle(x, middle, 3.0 * k, ink::AMBER);
        }
        let (weight, colour) = if picked { (Weight::SemiBold, ink::CHOICE_PICKED) } else { (Weight::Regular, ink::CHOICE) };
        let end = x0 + 28.0 + p.words(x0 + 28.0, y, name, 13.5, weight, colour, x1 - 10.0);
        if let Some((_, word)) = best.filter(|(at, _)| *at == from + slot) {
            p.round([end + 8.0, y - 8.0, end + wide_best - 2.0, y + 8.0], 3.5, ink::KEYCAP, 0.95, with(solid(ink::ON), 120));
            p.words(end + 14.0, y, word, 10.5, Weight::SemiBold, ink::ON, end + wide_best);
        }
        if explained {
            p.words(lines_at, y, &v.explain[from + slot], 12.4, Weight::Regular, ink::ABOUT, x1 - 12.0);
        }
    }
}

/// What the row does, and what is to be known about it; what a change just did comes first, in orange.
fn about(p: &mut Pen, v: &MenuView, g: &Geo) {
    // (Lines that warn come before the help too, where there is room for them in any case.)
    let warnings = || v.notes.iter().filter_map(|note| note.strip_prefix(WARNS));
    let ([y0, y1], warns) = (g.about, !v.note.is_empty() || warnings().next().is_some());
    let [left, right] = [12.0, g.w - 12.0];
    p.round([left, y0, right, y1], 8.0, if warns { ink::INFO_AMBER } else { ink::INFO }, 1.0, if warns { ink::PICKED_EDGE } else { ink::EDGE_INFO });
    let x = if g.dock { left + 14.0 } else { 58.0 };
    if !g.dock {
        let (ix, iy, k) = (p.at(36.0), p.at(y0 + 22.0), p.k);
        draw_info_icon(&mut p.c, ix, iy, 10.0 * k, k, ink::ICON_INFO);
    }
    let room = right - 14.0 - x;
    let mut parts: Vec<(&str, Rgb)> = Vec::new();
    parts.extend(std::iter::once(&*v.note).chain(warnings()).map(|text| (text, ink::ABOUT_AMBER)));
    parts.push((&v.about, ink::ABOUT));
    for note in v.notes.iter().filter(|note| !note.starts_with(WARNS)) {
        let (first, plain) = note.split_once('\t').unwrap_or((note, ""));
        parts.extend([(first, ink::COUNTER), (plain, ink::KEY_DOES)].into_iter().filter(|(text, _)| !text.trim().is_empty()));
    }
    parts.retain(|(text, _)| !text.trim().is_empty());
    let mut top = y0 + 8.0;
    if !v.about_title.is_empty() {
        p.words(x, top + 8.0, &v.about_title, 13.8, Weight::SemiBold, ink::CHOICE_PICKED, right - 12.0);
        top += 18.0 * p.text.max(1.0);
    }
    // The largest letters all of it fits in; else the smallest, and what there is no room for is cut off.
    let free = y1 - 6.0 - top;
    let set = |p: &Pen, size: f32| -> Vec<(String, Rgb)> {
        parts.iter().flat_map(|&(text, colour)| p.lines(text, size, room, 12).into_iter().map(move |line| (line, colour))).collect()
    };
    let (mut size, mut lines) = (0.0, Vec::new());
    for wanted in [13.4, 12.4, 11.4, 10.4] {
        (size, lines) = (wanted, set(p, wanted));
        if lines.len() as f32 * wanted * p.text * 1.32 <= free {
            break;
        }
    }
    let step = size * p.text * 1.32;
    let fit = ((free / step) as usize).max(1);
    if lines.len() > fit {
        lines.truncate(fit);
        if let Some((last, _)) = lines.last_mut() {
            last.push_str("...");
        }
    }
    for (n, (line, colour)) in lines.iter().enumerate() {
        p.words(x, top + (n as f32 + 0.5) * step, line, size, Weight::Regular, *colour, right - 8.0);
    }
}

/// The keys and what they do; below them what waits for a new start.
fn foot(p: &mut Pen, v: &MenuView, g: &Geo, hits: &mut Hits) {
    let Some(y) = g.keys else { return };
    let text = std::mem::replace(&mut p.text, 1.0);
    let mut keys: Vec<(&str, &str)> = v.hint.split("   ").filter_map(|one| one.trim().split_once(' ')).collect();
    keys.push((v.tools_key, v.tools_label));
    let wide = |p: &Pen, size: f32, gap: f32| -> f32 {
        keys.iter().map(|(key, does)| (p.wide(key, size, Weight::Regular) + 14.0).max(24.0) + 6.0 + p.wide(does, size, Weight::Regular)).sum::<f32>() + gap * (keys.len() - 1) as f32
    };
    let (size, gap) = [(12.0, 24.0), (12.0, 12.0), (10.5, 10.0), (9.5, 7.0)].into_iter().find(|&(size, gap)| wide(p, size, gap) <= g.w - 32.0).unwrap_or((9.5, 5.0));
    let mut x = ((g.w - wide(p, size, gap)) / 2.0).max(16.0);
    for (n, (key, does)) in keys.iter().enumerate() {
        let from = x;
        let cap = (p.wide(key, size, Weight::Regular) + 14.0).max(24.0);
        p.round([x, y - 10.0, x + cap, y + 10.0], 4.0, ink::KEYCAP, 1.0, ink::EDGE_KEYCAP);
        p.middle([x, x + cap], y, key, size, Weight::Regular, ink::ABOUT);
        x += cap + 6.0;
        x += p.words(x, y, does, size, Weight::Regular, ink::KEY_DOES, g.w - 8.0);
        if n + 1 == keys.len() {
            // (On a pad it is the key for all settings.)
            let hit = if v.tools_key == "T" { Hit::More } else { Hit::Expert };
            hits.shortcuts.push((hit, p.place([from, y - 12.0, x + 4.0, y + 12.0])));
        }
        x += gap;
    }
    if let Some(waiting) = &v.waiting {
        let says = format!("* {} ({}): {}. {}", waiting.title, waiting.rows.len(), waiting.rows.join(", "), waiting.how);
        let wide = p.wide(&says, 11.5, Weight::SemiBold).min(g.w - 32.0);
        let x = (g.w - wide) / 2.0;
        p.words(x, y + 26.0, &says, 11.5, Weight::SemiBold, mark(Mark::Warn), g.w - 14.0);
        // (A click on it opens the menu beside "Save", where "Save and restart now" is the first.)
        if v.bar.is_some() {
            hits.bar.push((BarSpot::SaveMore, p.place([x - 6.0, y + 16.0, (x + wide + 6.0).min(g.w - 12.0), y + 36.0])));
        }
    }
    p.text = text;
}

/// A button over the foot: what it is, its words (some before the name, quieter), whether it opens a menu.
struct Button<'a> {
    hit: Hit,
    before: Option<&'a str>,
    name: &'a str,
    opens: bool,
    /// It stands on the right, and on the lower line of a column.
    right: bool,
}

fn buttons(p: &mut Pen, v: &MenuView, bar: &ActionBar, g: &Geo, hits: &mut Hits) {
    let button = |hit, name, right| Button { hit, before: None, name, opens: false, right };
    let mut all: Vec<Button> = Vec::new();
    for (i, menu) in bar.menus.iter().enumerate() {
        // (The simple view has the profile and the saves alone.)
        if !v.compact || menu.prefix.is_some() || bar.save_data == Some(i) {
            all.push(Button { hit: Hit::Bar(BarSpot::Menu(i)), before: menu.prefix.as_deref(), name: &menu.label, opens: true, right: false });
        }
    }
    all.push(button(Hit::Bar(BarSpot::Zip), &bar.zip, g.dock || !v.compact));
    if v.compact {
        all.push(button(Hit::More, &v.more, false));
    }
    all.push(button(Hit::Bar(BarSpot::Close), &bar.close, true));
    all.push(button(Hit::Bar(BarSpot::Save), &bar.save, true));
    all.push(Button { opens: true, ..button(Hit::Bar(BarSpot::SaveMore), "", true) });

    let text = p.text;
    let of = |p: &Pen, b: &Button, size: f32| {
        let words = b.before.map_or(0.0, |w| p.wide(w, size, Weight::Regular) + 5.0) + p.wide(b.name, size, Weight::SemiBold);
        words + if b.opens { 18.0 } else { 0.0 } + if b.name.is_empty() { 12.0 } else { 24.0 }
    };
    let row = |p: &Pen, size: f32, right: bool| all.iter().filter(|b| b.right == right).map(|b| of(p, b, size) + GAP).sum::<f32>() - GAP;
    // Smaller words before anything is cut off; a column has a line for each side.
    let mut size = 13.0;
    loop {
        let need = if g.dock { row(p, size, false).max(row(p, size, true)) } else { row(p, size, false) + row(p, size, true) + GAP };
        if need <= g.w - 32.0 || size <= 8.5 {
            break;
        }
        size -= 0.5;
    }
    let open = bar.open.as_ref().map(|menu| menu.from);
    let mut x = [16.0, g.w - 16.0 - row(p, size, true)];
    let mut trigger = None;
    for b in &all {
        let side = usize::from(b.right);
        let wide = of(p, b, size);
        let y0 = g.buttons[side];
        let place = [x[side], y0, (x[side] + wide).min(g.w - 12.0), y0 + BUTTON_H];
        x[side] += wide + if b.hit == Hit::Bar(BarSpot::Save) { 2.0 } else { GAP };
        let spot = if let Hit::Bar(spot) = b.hit { Some(spot) } else { None };
        let lit = spot.is_some() && (bar.focus == spot || open == spot) || v.shortcut == Some(b.hit);
        let main = matches!(spot, Some(BarSpot::Save | BarSpot::SaveMore));
        let (colour, quiet) = if lit {
            p.round(place, 5.5, ink::BUTTON, 1.2, ink::BUTTON_EDGE);
            (ink::ACTION_AGAIN, ink::ACTION)
        } else if main {
            p.across(place, 5.5, ink::BAR_BOTTOM, ink::BAR_TOP, 1.0, ink::BUTTON_EDGE);
            let [r, g, b, _] = ink::GROUND;
            ([r, g, b], [r, g, b])
        } else {
            p.round(place, 5.5, ink::PILL, 1.0, ink::EDGE_PILL);
            (ink::KEY, ink::KEY_DOES)
        };
        let (mut at, y, end) = (place[0] + if b.name.is_empty() { 6.0 } else { 12.0 }, y0 + BUTTON_H / 2.0, place[2] - 6.0);
        if let Some(before) = b.before {
            at += p.words(at, y, before, size, Weight::Regular, quiet, end) + 5.0;
        }
        p.words(at, y, b.name, size, Weight::SemiBold, colour, end);
        if b.opens {
            p.chevron(draw_chevron_down, place[2] - 14.0, y, 4.2, solid(colour));
        }
        match spot {
            Some(spot) => hits.bar.push((spot, p.place(place))),
            None => hits.shortcuts.push((b.hit, p.place(place))),
        }
        if spot.is_some() && spot == open {
            trigger = Some(place);
        }
    }
    if let (Some(menu), Some(from)) = (&bar.open, trigger) {
        opened(p, menu, from, g, hits);
    }
    p.text = text;
}

/// The menu of a button, over it.
fn opened(p: &mut Pen, menu: &BarMenu, from: [f32; 4], g: &Geo, hits: &mut Hits) {
    const SIZE: f32 = 13.0;
    let indent = |look: &EntryLook| if matches!(look, EntryLook::Radio(_) | EntryLook::UnderRadios) { 16.0 } else { 0.0 };
    let need = menu.lines.iter().map(|line| match line {
        BarLine::Entry { label, hint, look } => p.wide(label, SIZE, Weight::Regular) + indent(look) + if hint.is_empty() { 0.0 } else { 24.0 + p.wide(hint, 12.0, Weight::Regular) },
        BarLine::Divider => 0.0,
    });
    let wide = (need.fold(0.0, f32::max) + 36.0).max(menu.min_width).min(g.w - 24.0);
    let head = if menu.header.is_some() { 24.0 } else { 0.0 };
    let high = 12.0 + head + menu.lines.iter().map(|line| if matches!(line, BarLine::Divider) { 9.0 } else { ENTRY_H }).sum::<f32>();
    let y1 = g.buttons[0].min(from[1]) - 6.0;
    let y0 = y1 - high;
    let x0 = if from[2] > g.w - 60.0 { from[2] - wide } else { from[0] }.clamp(12.0, g.w - 12.0 - wide);
    let x1 = x0 + wide;
    p.round([x0, y0, x1, y1], 7.0, with(ink::GROUND, 252), 1.1, ink::PICKED_WELL);
    hits.menu = Some(p.place([x0, y0, x1, y1]));
    let mut y = y0 + 6.0;
    if let Some(title) = &menu.header {
        p.words(x0 + 16.0, y + head / 2.0, title, 11.5, Weight::SemiBold, ink::SECTION, x1 - 8.0);
        y += head;
    }
    for (n, line) in menu.lines.iter().enumerate() {
        let BarLine::Entry { label, hint, look } = line else {
            p.rule([x0 + 12.0, x1 - 12.0], y + 4.0, ink::RULE);
            y += 9.0;
            continue;
        };
        let (place, middle) = ([x0 + 5.0, y + 1.0, x1 - 5.0, y + ENTRY_H - 1.0], y + ENTRY_H / 2.0);
        let (picked, warns) = (menu.focus == Some(n), *look == EntryLook::Warn);
        if picked {
            p.across(place, 5.0, ink::PICKED_LEFT, ink::PICKED_RIGHT, 1.0, ink::PICKED_EDGE);
        }
        if *look == EntryLook::Radio(true) {
            let (x, cy, k) = (p.at(x0 + 19.0), p.at(middle), p.k);
            p.c.fill_circle(x, cy, 3.0 * k, ink::AMBER);
        }
        let colour = if warns { ink::WARN } else if picked { ink::CHOICE_PICKED } else { ink::CHOICE };
        p.words(x0 + 16.0 + indent(look), middle, label, SIZE, if picked { Weight::SemiBold } else { Weight::Regular }, colour, x1 - 10.0);
        if !hint.is_empty() {
            p.words_to(x1 - 16.0, middle, hint, 12.0, Weight::Regular, ink::KEY_DOES);
        }
        hits.entries.push((n, p.place([x0 + 5.0, y, x1 - 5.0, y + ENTRY_H])));
        y += ENTRY_H;
    }
}

/// A question over the middle of the box, with its two answers.
fn question(p: &mut Pen, v: &MenuView, g: &Geo, hits: &mut Hits) {
    let Some(q) = &v.question else { return };
    let half = (g.w / 2.0 - 16.0).min(290.0);
    let [x0, x1] = [g.w / 2.0 - half, g.w / 2.0 + half];
    let lines = p.lines(&q.text, 13.5, 2.0 * half - 48.0, 6);
    let step = 19.0 * p.text;
    let high = 112.0 + lines.len() as f32 * step;
    let y0 = (g.h - high) / 2.0;
    p.round([x0, y0, x1, y0 + high], 10.0, with(ink::GROUND, 253), 1.4, ink::BUTTON_EDGE);
    p.words(x0 + 24.0, y0 + 28.0, &q.title, 16.0, Weight::Bold, ink::BRAND, x1 - 16.0);
    for (n, line) in lines.iter().enumerate() {
        p.words(x0 + 24.0, y0 + 56.0 + (n as f32 + 0.5) * step - 6.0, line, 13.5, Weight::Regular, ink::ABOUT, x1 - 16.0);
    }
    let (mut x, y) = (x1 - 24.0, y0 + high - 32.0);
    for (word, yes) in [(&q.no, false), (&q.yes, true)] {
        let wide = p.wide(word, 13.5, Weight::SemiBold) + 32.0;
        let place = [x - wide, y - 14.0, x, y + 14.0];
        if yes {
            button(p, place, word, true, true);
        } else {
            p.round(place, 4.5, ink::PILL, 1.0, ink::EDGE_PILL);
            p.middle([place[0], place[2]], y, word, 13.5, Weight::Regular, ink::KEY);
        }
        hits.answers.push((yes, p.place(place)));
        x -= wide + 10.0;
    }
}
