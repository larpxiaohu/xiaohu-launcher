//! What everything is drawn with: boxes with smooth edges, the emblem, switches, signs and words, on texels in ordinary memory. From Classic's
//! `overlay.rs` and `overlay/menu_ui.rs`.
#![allow(clippy::too_many_arguments, reason = "as Classic has them, so that what is changed there can be brought over")]
use super::font::{self, TextRun, Weight};
use super::ink;

/// Something drawn: rows from above to below, red, green, blue and how much it covers (the colours are not multiplied by that).
#[derive(Clone)]
pub(in crate::panels) struct Picture {
    pub(in crate::panels) width: u32,
    pub(in crate::panels) height: u32,
    pub(in crate::panels) pixels: Vec<[u8; 4]>,
}

impl Picture {
    pub(in crate::panels) fn size(&self) -> [u32; 2] {
        [self.width, self.height]
    }

    /// Its texels as [`super::super::Pane`] has them.
    pub(in crate::panels) fn texels(&self) -> Vec<u32> {
        let texel = |&[r, g, b, a]: &[u8; 4]| {
            let part = |c: u8| (u32::from(c) * u32::from(a) + 127) / 255;
            u32::from(a) << 24 | part(r) << 16 | part(g) << 8 | part(b)
        };
        self.pixels.iter().map(texel).collect()
    }
}

/// The same colour, covering so much.
pub(in crate::panels) const fn with([r, g, b, _]: [u8; 4], covers: u8) -> [u8; 4] {
    [r, g, b, covers]
}

#[inline]
pub(in crate::panels) fn sd_round_rect(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
pub(in crate::panels) fn sd_triangle(px: f32, py: f32, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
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
pub(in crate::panels) fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

#[inline]
pub(in crate::panels) fn lerp_rgba(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    [
        lerp_u8(a[0], b[0], t),
        lerp_u8(a[1], b[1], t),
        lerp_u8(a[2], b[2], t),
        lerp_u8(a[3], b[3], t),
    ]
}
pub(in crate::panels) struct Canvas<'a> {
    pub(in crate::panels) pixels: &'a mut [[u8; 4]],
    pub(in crate::panels) width: i32,
    pub(in crate::panels) height: i32,
}

impl<'a> Canvas<'a> {
    #[inline]
    pub(in crate::panels) fn blend_px(&mut self, x: i32, y: i32, src: [u8; 4]) {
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
    pub(in crate::panels) fn blend_cov(&mut self, x: i32, y: i32, col: [u8; 4], cov: f32) {
        if cov <= 0.002 {
            return;
        }
        let a = (f32::from(col[3]) * cov.clamp(0.0, 1.0)).round() as u8;
        if a > 0 {
            self.blend_px(x, y, [col[0], col[1], col[2], a]);
        }
    }

    pub(in crate::panels) fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: [u8; 4]) {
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

    pub(in crate::panels) fn round_rect(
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

    pub(in crate::panels) fn round_rect_hgrad(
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

    pub(in crate::panels) fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, col: [u8; 4]) {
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

    pub(in crate::panels) fn glow_dot(&mut self, cx: f32, cy: f32, r: f32, halo: f32, col: [u8; 4]) {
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

    pub(in crate::panels) fn fill_triangle(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), col: [u8; 4]) {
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
    /// Geometric Xiaohu V-wing amber emblem for the header bar.
    pub(in crate::panels) fn draw_emblem(&mut self, cx: f32, cy: f32, s: f32) {
        self.glow_dot(cx, cy, 3.5 * s, 16.0 * s, ink::EMBLEM_GLOW);
        let (gold_hi, gold_mid, gold_deep) = (ink::EMBLEM_HIGH, ink::EMBLEM_MIDDLE, ink::EMBLEM_DEEP);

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
    /// Full-bleed Xiaohu corner obsidian + warm amber pill backdrop (zero black
    /// corners under `CopyTextureRegion`, `0.000 ms` GPU cost when menu is closed).
    pub(in crate::panels) fn draw_pill_backdrop(&mut self, s: f32) {
        let (pw, ph) = (self.width, self.height);
        let border = (1.0 * s).round().max(1.0) as i32;
        let bar_w = (4.0 * s).round().max(2.0) as i32;

        for y in 0..ph {
            let t = y as f32 / ph.max(1) as f32;
            let col = lerp_rgba(ink::CARD_TOP, ink::CARD_BOTTOM, t);
            self.fill_rect(0, y, pw, y + 1, col);
        }
        // Subtle warm amber top-left inner sheen beside the amber bar.
        let sheen_w = (44.0 * s).round() as i32;
        for x in bar_w..(bar_w + sheen_w).min(pw) {
            let t = 1.0 - (x - bar_w) as f32 / sheen_w.max(1) as f32;
            let a = (t * t * 38.0).round() as u8;
            if a > 0 {
                self.fill_rect(x, 0, x + 1, ph, with(ink::SHEEN, a));
            }
        }
        // Hairline borders + amber top sheen.
        self.fill_rect(bar_w, 0, pw, border, ink::EDGE);
        let top_sheen = (54.0 * s).round() as i32;
        for x in bar_w..(bar_w + top_sheen).min(pw) {
            let t = 1.0 - (x - bar_w) as f32 / top_sheen.max(1) as f32;
            let a = (t * 175.0).round() as u8;
            if a > 0 {
                self.fill_rect(x, 0, x + 1, border, with(ink::SHEEN_TOP, a));
            }
        }
        self.fill_rect(bar_w, ph - border, pw, ph, ink::EDGE);
        self.fill_rect(pw - border, 0, pw, ph, ink::EDGE_RIGHT);
        // Glowing warm amber left bar.
        for y in 0..ph {
            let t = y as f32 / ph.max(1) as f32;
            let bar_col = lerp_rgba(ink::BAR_TOP, ink::BAR_BOTTOM, t);
            self.fill_rect(0, y, bar_w, y + 1, bar_col);
        }
    }

    /// Full-bleed obsidian + amber corner/top telemetry card backdrop.
    pub(in crate::panels) fn draw_card_backdrop(&mut self, s: f32) {
        let (pw, ph) = (self.width, self.height);
        let border = (1.0 * s).round().max(1.0) as i32;
        let bar_w = (3.0 * s).round().max(2.0) as i32;
        for y in 0..ph {
            let t = y as f32 / ph.max(1) as f32;
            let col = lerp_rgba(ink::PANEL_TOP, ink::PANEL_BOTTOM, t);
            self.fill_rect(0, y, pw, y + 1, col);
        }
        self.fill_rect(0, 0, pw, border, ink::CARD_CAP);
        self.fill_rect(0, ph - border, pw, ph, ink::EDGE);
        self.fill_rect(pw - border, 0, pw, ph, ink::EDGE);
        for y in 0..ph {
            let t = y as f32 / ph.max(1) as f32;
            let bar_col = lerp_rgba(ink::PANEL_BAR_TOP, ink::PANEL_BAR_BOTTOM, t);
            self.fill_rect(0, y, bar_w, y + 1, bar_col);
        }
    }
}

/// Sleek obsidian-navy translucent glass panel matching the target aesthetic:
/// soft dark outer shadow, deep obsidian fill (`alpha ~236`), subtle warm emblem
/// ambient glow at top-left, and crisp `1px` warm-amber-to-slate border.
pub(in crate::panels) fn draw_menu_shell(c: &mut Canvas<'_>, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, s: f32) {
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
        let part = |i: usize| {
            let (ground, light) = (f32::from(ink::SHELL[i]), f32::from(ink::SHELL_LIGHT[i]));
            (ground + warm * (light - ground) + (1.0 - ny) * 2.0) as u8
        };
        [part(0), part(1), part(2), ink::SHELL[3]]
    };

    let border_color = |px: f32, py: f32| -> [u8; 4] {
        let nx = ((px - x0) / w).clamp(0.0, 1.0);
        let ny = ((py - y0) / h).clamp(0.0, 1.0);
        // Warm golden-bronze edge along top and upper-right, tapering smoothly to slate-navy at bottom/left.
        let top_shine = (1.0 - (ny * 7.5).min(1.0)).powi(2) * (0.45 + 0.55 * (1.0 - ((nx - 0.14).abs() * 1.6).min(1.0)));
        let right_shine = ((nx - 0.92) / 0.08).clamp(0.0, 1.0) * (1.0 - (ny * 1.15).clamp(0.0, 1.0)).powi(2) * 0.55;
        let warm = (top_shine + right_shine).clamp(0.0, 1.0);
        lerp_rgba(ink::SHELL_EDGE, ink::SHELL_EDGE_WARM, warm)
    };

    for y in iy0..iy1 {
        let py = y as f32 + 0.5;
        let ny = ((py - y0) / h).clamp(0.0, 1.0);
        let in_core_y = y >= core_y0 && y < core_y1;
        let row_off = (y * c.width) as usize;
        if in_core_y && ny > 0.14 {
            let lift = (1.0 - ny) * 2.0;
            let [red, green, blue, covers] = ink::SHELL;
            let flat = [(f32::from(red) + lift) as u8, (f32::from(green) + lift) as u8, (f32::from(blue) + lift) as u8, covers];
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
                        let a = (t * t * f32::from(ink::SHADOW[3])).round() as u8;
                        if a > 0 {
                            c.blend_px(x, y, with(ink::SHADOW, a));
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
                let a = (t * t * f32::from(ink::SHADOW[3])).round() as u8;
                if a > 0 {
                    c.blend_px(x, y, with(ink::SHADOW, a));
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

/// Glowing emerald (ON) or recessed slate (OFF) toggle switch tuned to match the mockup.
pub(in crate::panels) fn draw_menu_toggle(c: &mut Canvas<'_>, x0: f32, cy: f32, s: f32, on: bool) {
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
            ink::ON_GLOW,
            0.0,
            [0; 4],
        );
        c.round_rect_hgrad(
            x0,
            y0,
            x1,
            y1,
            r,
            ink::ON_LEFT,
            ink::ON_RIGHT,
            (1.0 * s).max(1.0),
            ink::ON_EDGE,
        );
        let knob_x = x1 - r;
        c.fill_circle(knob_x, cy + 0.6 * s, r - 2.2 * s, ink::ON_SHADE);
        c.fill_circle(knob_x, cy, r - 2.4 * s, ink::ON_KNOB);
    } else {
        c.round_rect(
            x0,
            y0,
            x1,
            y1,
            r,
            ink::OFF_GROUND,
            (1.0 * s).max(1.0),
            ink::OFF_EDGE,
        );
        let knob_x = x0 + r;
        c.fill_circle(knob_x, cy + 0.5 * s, r - 2.2 * s, ink::OFF_SHADE);
        c.fill_circle(knob_x, cy, r - 2.5 * s, ink::OFF_KNOB);
    }
}

/// Tiny decorative inline switch beside the words that changes are saved by themselves.
pub(in crate::panels) fn draw_mini_switch(c: &mut Canvas<'_>, x0: f32, cy: f32, s: f32) {
    let w = 22.0 * s;
    let h = 11.5 * s;
    let r = h * 0.5;
    c.round_rect(
        x0,
        cy - r,
        x0 + w,
        cy + r,
        r,
        ink::MINI_GROUND,
        (0.9 * s).max(1.0),
        ink::MINI_EDGE,
    );
    c.fill_circle(x0 + w - r, cy, r - 1.9 * s, ink::MINI_KNOB);
}

/// Draws a top-rounded folder-style tab whose bottom edge sits flush on `y1`,
/// optionally leaving the bottom open so an active tab merges into the page below.
#[allow(clippy::too_many_arguments)]
pub(in crate::panels) fn draw_top_tab_shape(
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
pub(in crate::panels) fn measure_hint_pill(label: &str, font_px: u32, with_chevron: bool, s: f32, traditional_cjk: bool) -> f32 {
    let (tw, _) = font::measure_proportional(label, font_px, Weight::Bold, 0, traditional_cjk);
    let pad_x = 10.0 * s;
    let chev = if with_chevron { 12.0 * s } else { 0.0 };
    (tw as f32 + pad_x * 2.0 + chev).max(38.0 * s)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::panels) fn draw_hint_pill(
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
        ink::HINT,
        (1.1 * s).max(1.0),
        ink::HINT_EDGE,
    );
    let (tw, _) = font::measure_proportional(label, font_px, Weight::Bold, 0, traditional_cjk);
    let tx = if chevron_left {
        draw_chevron_left(c, x0 + 10.5 * s, cy, 3.8 * s, s, ink::CHEVRON_HINT);
        x0 + 17.0 * s + ((w - 17.0 * s - 8.0 * s) - tw as f32).max(0.0) * 0.5
    } else if chevron_right {
        draw_chevron_right(c, x0 + w - 10.5 * s, cy, 3.8 * s, s, ink::CHEVRON_HINT);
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
        ink::HINT_TEXT,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
pub(in crate::panels) fn draw_text_centered_y(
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
    let Some(run) = font::rasterize_run(text, px_height, weight, extra_px, traditional_cjk) else {
        return 0;
    };
    // If clipped against `max_x`, cleanly elide with `...` so strings never bleed into controls.
    if let Some(mx) = max_x
        && x + run.advance as i32 > mx
    {
        let avail = (mx - x).max(0) as u32;
        let elided = elide_text(text, avail, px_height, weight, extra_px, traditional_cjk);
        if let Some(elided_run) = font::rasterize_run(&elided, px_height, weight, extra_px, traditional_cjk) {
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
pub(in crate::panels) fn elide_text(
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
    let wide = |c| xiaohu_native_core::i18n::char_width(c) == 2;
    (wide(before) || wide(after)) && !NO_LINE_START.contains(after) && !NO_LINE_END.contains(before)
}

/// Breaks `text` into at most `max_lines` lines of `max_w` pixels. The last
/// one is elided if the text does not end in it; the flag says so.
///
/// `anywhere` (`XIAOHU_MENU_TEXT_FIT`): a line also ends beside a Chinese
/// character, and inside a word too long for a line. Without it only at a
/// space, and a longer word is elided in the line it stands in.
pub(in crate::panels) fn wrap_lines(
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
pub(in crate::panels) fn wrap_proportional(
    text: &str,
    max_w: u32,
    px_height: u32,
    weight: Weight,
    traditional_cjk: bool,
    max_lines: usize,
) -> Vec<String> {
    wrap_lines(text, max_w, px_height, weight, traditional_cjk, max_lines, true).0
}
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

pub(in crate::panels) fn stroke_line(c: &mut Canvas<'_>, a: (f32, f32), b: (f32, f32), thickness: f32, col: [u8; 4]) {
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

pub(in crate::panels) fn draw_chevron_left(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let pts = [
        (cx + r * 0.45, cy - r * 0.92),
        (cx - r * 0.55, cy),
        (cx + r * 0.45, cy + r * 0.92),
    ];
    stroke_polyline(c, &pts, false, (1.45 * s).max(1.1), col);
}

pub(in crate::panels) fn draw_chevron_right(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let pts = [
        (cx - r * 0.45, cy - r * 0.92),
        (cx + r * 0.55, cy),
        (cx - r * 0.45, cy + r * 0.92),
    ];
    stroke_polyline(c, &pts, false, (1.45 * s).max(1.1), col);
}

pub(in crate::panels) fn draw_chevron_down(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let pts = [
        (cx - r * 0.95, cy - r * 0.40),
        (cx, cy + r * 0.55),
        (cx + r * 0.95, cy - r * 0.40),
    ];
    stroke_polyline(c, &pts, false, (1.40 * s).max(1.1), col);
}

pub(in crate::panels) fn draw_external_open_icon(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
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

pub(in crate::panels) fn draw_info_icon(c: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
    let t = (1.65 * s).max(1.2);
    stroke_circle(c, cx, cy, r, t, col);
    c.fill_circle(cx, cy - r * 0.36, (1.25 * s).max(1.0), col);
    stroke_line(c, (cx, cy - r * 0.04), (cx, cy + r * 0.46), (1.75 * s).max(1.2), col);
}

/// Draws a crisp SDF vector icon centered at `(cx, cy)` with half-size `r`.
pub(in crate::panels) fn draw_icon(c: &mut Canvas<'_>, icon: MenuIcon, cx: f32, cy: f32, r: f32, s: f32, col: [u8; 4]) {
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

/// Crisp vector icon drawn via subpixel-antialiased SDF primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::panels) enum MenuIcon {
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
