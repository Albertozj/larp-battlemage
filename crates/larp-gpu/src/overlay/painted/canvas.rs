//! Anti-aliased 32-bit premultiplied RGBA vector + TrueType canvas for the in-game `F9` HUD.
//! Uses embedded `Open Sans` (labels/UI) and `JetBrains Mono` (strictly tabular numbers) with
//! automatic CJK fallback (`Microsoft YaHei UI` / `Microsoft JhengHei UI`) so non-Latin scripts
//! never render as tofu boxes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::super::fonts;

/// Hard upper bound on cached rasterized string masks per painting thread so live FPS/ms
/// counters never grow unboundedly over multi-hour sessions.
pub(crate) const MAX_CACHE_ENTRIES: usize = 512;

/// A premultiplied RGBA picture (bytes R, G, B, A).
pub(crate) struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// Logical typography face for HUD text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Face {
    /// Embedded `Open Sans` (fallback `Segoe UI`) for crisp UI labels and headings.
    #[default]
    Ui,
    /// Embedded `JetBrains Mono` (fallback `Consolas`) for strictly aligned tabular figures.
    Mono,
    /// System CJK face (`Microsoft YaHei UI` / `Microsoft JhengHei UI`) for wide glyphs.
    Cjk,
}

impl Face {
    fn family(self) -> &'static str {
        match self {
            Face::Ui => fonts::ui_face(),
            Face::Mono => fonts::mono_face(),
            Face::Cjk => fonts::cjk_face(),
        }
    }
}

/// Horizontal text alignment relative to `x`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Right,
    #[allow(dead_code)]
    Center,
}

/// Signed distance to a rounded rectangle centered at `(cx, cy)` with half-extents `(hx, hy)`
/// and corner radius `r`. Negative inside, positive outside.
#[inline]
fn sdf_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

/// Distance from point `(px, py)` to line segment `(ax, ay)-(bx, by)`.
#[inline]
fn dist_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 1e-6 {
        (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (qx, qy) = (ax + t * dx, ay + t * dy);
    ((px - qx).powi(2) + (py - qy).powi(2)).sqrt()
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas {
            w,
            h,
            px: vec![0; (w as usize) * (h as usize) * 4],
        }
    }

    /// `color` at `alpha` over what is there, at one pixel (premultiplied-alpha Porter-Duff over).
    #[inline]
    pub fn put(&mut self, x: i32, y: i32, [r, g, b]: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha <= 0.0 {
            return;
        }
        let a = alpha.min(1.0);
        let i = ((y as u32 * self.w + x as u32) * 4) as usize;
        let keep = 1.0 - a;
        let p = &mut self.px[i..i + 4];
        p[0] = (f32::from(r) * a + f32::from(p[0]) * keep).round() as u8;
        p[1] = (f32::from(g) * a + f32::from(p[1]) * keep).round() as u8;
        p[2] = (f32::from(b) * a + f32::from(p[2]) * keep).round() as u8;
        p[3] = (255.0 * a + f32::from(p[3]) * keep).round() as u8;
    }

    /// Subpixel-covered axis-aligned rectangle.
    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: [u8; 3], alpha: f32) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let (x1, y1) = (x + w, y + h);
        let ix0 = (x.floor() as i32).max(0);
        let iy0 = (y.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(self.w as i32);
        let iy1 = (y1.ceil() as i32).min(self.h as i32);
        for py in iy0..iy1 {
            let cy = (y1.min(py as f32 + 1.0) - y.max(py as f32)).clamp(0.0, 1.0);
            for px in ix0..ix1 {
                let cx = (x1.min(px as f32 + 1.0) - x.max(px as f32)).clamp(0.0, 1.0);
                let cov = cx * cy;
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Anti-aliased filled rounded rectangle.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
        let (cx, cy, hx, hy) = (x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5);
        let ix0 = (x.floor() as i32 - 1).max(0);
        let iy0 = (y.floor() as i32 - 1).max(0);
        let ix1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let iy1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        for py in iy0..iy1 {
            let sy = py as f32 + 0.5;
            for px in ix0..ix1 {
                let sx = px as f32 + 0.5;
                let d = sdf_rounded_box(sx, sy, cx, cy, hx, hy, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Anti-aliased rounded obsidian glass card with subtle bilinear theme corner gradient.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_glass_card(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        corners: [[f32; 3]; 4],
        alpha: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
        let (cx, cy, hx, hy) = (x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5);
        let ix0 = (x.floor() as i32 - 1).max(0);
        let iy0 = (y.floor() as i32 - 1).max(0);
        let ix1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let iy1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        let inv_w = 1.0 / w.max(1.0);
        let inv_h = 1.0 / h.max(1.0);
        for py in iy0..iy1 {
            let sy = py as f32 + 0.5;
            let fy = ((sy - y) * inv_h).clamp(0.0, 1.0);
            for px in ix0..ix1 {
                let sx = px as f32 + 0.5;
                let d = sdf_rounded_box(sx, sy, cx, cy, hx, hy, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let fx = ((sx - x) * inv_w).clamp(0.0, 1.0);
                let mut rgb = [0u8; 3];
                for c in 0..3 {
                    let top = corners[0][c] + (corners[1][c] - corners[0][c]) * fx;
                    let bot = corners[2][c] + (corners[3][c] - corners[2][c]) * fx;
                    // Ground into rich obsidian while preserving subtle theme tint.
                    let base = (top + (bot - top) * fy) * 0.32 + [7.0, 9.0, 13.0][c];
                    rgb[c] = base.round().clamp(4.0, 42.0) as u8;
                }
                self.put(px, py, rgb, alpha * cov);
            }
        }
    }

    /// Anti-aliased inner 1px (or `thickness` px) rounded rectangle border.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        thickness: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || thickness <= 0.0 || alpha <= 0.0 {
            return;
        }
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
        let (cx, cy, hx, hy) = (x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5);
        let ix0 = (x.floor() as i32 - 1).max(0);
        let iy0 = (y.floor() as i32 - 1).max(0);
        let ix1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let iy1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        for py in iy0..iy1 {
            let sy = py as f32 + 0.5;
            for px in ix0..ix1 {
                let sx = px as f32 + 0.5;
                let d = sdf_rounded_box(sx, sy, cx, cy, hx, hy, r);
                let outer = (0.5 - d).clamp(0.0, 1.0);
                let inner = (0.5 - (d + thickness)).clamp(0.0, 1.0);
                let cov = (outer - inner).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Crisp accent bar clipped cleanly inside the top edge of a rounded card.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_top_accent_bar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        bar_h: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        if w <= 0.0 || bar_h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
        let (cx, cy, hx, hy) = (x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5);
        let y_end = y + bar_h;
        let ix0 = (x.floor() as i32 - 1).max(0);
        let iy0 = (y.floor() as i32 - 1).max(0);
        let ix1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let iy1 = (y_end.ceil() as i32 + 1).min(self.h as i32);
        for py in iy0..iy1 {
            let sy = py as f32 + 0.5;
            let bar_cov = (y_end - py as f32).clamp(0.0, 1.0);
            if bar_cov <= 0.0 {
                continue;
            }
            for px in ix0..ix1 {
                let sx = px as f32 + 0.5;
                let d = sdf_rounded_box(sx, sy, cx, cy, hx, hy, r);
                let cov = (0.5 - d).clamp(0.0, 1.0) * bar_cov;
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Crisp left accent stripe clipped cleanly inside the left edge of a rounded pill/card.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_left_accent_stripe(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stripe_w: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        if h <= 0.0 || stripe_w <= 0.0 || alpha <= 0.0 {
            return;
        }
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
        let (cx, cy, hx, hy) = (x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5);
        let x_end = x + stripe_w;
        let ix0 = (x.floor() as i32 - 1).max(0);
        let iy0 = (y.floor() as i32 - 1).max(0);
        let ix1 = (x_end.ceil() as i32 + 1).min(self.w as i32);
        let iy1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        for py in iy0..iy1 {
            let sy = py as f32 + 0.5;
            for px in ix0..ix1 {
                let sx = px as f32 + 0.5;
                let stripe_cov = (x_end - px as f32).clamp(0.0, 1.0);
                if stripe_cov <= 0.0 {
                    continue;
                }
                let d = sdf_rounded_box(sx, sy, cx, cy, hx, hy, r);
                let cov = (0.5 - d).clamp(0.0, 1.0) * stripe_cov;
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Anti-aliased filled circle.
    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: [u8; 3], alpha: f32) {
        if r <= 0.0 || alpha <= 0.0 {
            return;
        }
        let ix0 = ((cx - r).floor() as i32 - 1).max(0);
        let iy0 = ((cy - r).floor() as i32 - 1).max(0);
        let ix1 = ((cx + r).ceil() as i32 + 1).min(self.w as i32);
        let iy1 = ((cy + r).ceil() as i32 + 1).min(self.h as i32);
        for py in iy0..iy1 {
            let sy = py as f32 + 0.5;
            for px in ix0..ix1 {
                let sx = px as f32 + 0.5;
                let d = ((sx - cx).powi(2) + (sy - cy).powi(2)).sqrt() - r;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Smooth filled-area frame-time graph with translucent accent gradient fill, anti-aliased
    /// top stroke, and crimson spikes for hitches.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_area_graph(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        samples: &[f32],
        accent: [u8; 3],
        hitch_color: [u8; 3],
        compact: bool,
    ) {
        if w < 6.0 || h < 6.0 {
            return;
        }
        let rad = if compact { 3.0 } else { 5.0 };
        self.fill_rounded_rect(x, y, w, h, rad, [2, 6, 12], if compact { 0.42 } else { 0.48 });
        self.stroke_rounded_rect(x, y, w, h, rad, 1.0, [255, 255, 255], 0.07);

        let pad = if compact { 2.0 } else { 3.0 };
        let (gx, gy, gw, gh) = (x + pad, y + pad, (w - 2.0 * pad).max(1.0), (h - 2.0 * pad).max(1.0));

        // Subtle mid reference line for full-size graph.
        if !compact {
            let mid_y = gy + gh * 0.5;
            self.fill_rect(gx, mid_y, gw, 1.0, [255, 255, 255], 0.07);
        }

        if samples.is_empty() {
            return;
        }

        let mut sorted: Vec<f32> = samples.iter().copied().filter(|v| v.is_finite() && *v > 0.0).collect();
        if sorted.is_empty() {
            return;
        }
        sorted.sort_unstable_by(f32::total_cmp);
        let median = sorted[sorted.len() / 2];
        let max_ms = *sorted.last().unwrap_or(&33.3);
        let hitch_thresh = (1.5 * median).max(25.0);
        // Scale ceiling smoothly so normal 60/120fps stays legible while spikes still pop.
        let top_ms = max_ms.max(33.3).min(200.0);

        let n = samples.len();
        let step_x = if n > 1 { gw / (n - 1) as f32 } else { gw };
        let pts: Vec<(f32, f32, bool)> = samples
            .iter()
            .enumerate()
            .map(|(i, &ms)| {
                let px = if n > 1 { gx + i as f32 * step_x } else { gx + gw * 0.5 };
                let norm = (ms.max(0.0) / top_ms).clamp(0.02, 1.0);
                let py = gy + gh * (1.0 - norm);
                (px, py, ms > hitch_thresh)
            })
            .collect();

        // 1. Translucent vertical gradient fill under the polyline.
        let ix0 = (gx.floor() as i32).max(0);
        let ix1 = ((gx + gw).ceil() as i32).min(self.w as i32);
        let iy_bot = ((gy + gh).ceil() as i32).min(self.h as i32);
        let bottom_f = gy + gh;

        for px in ix0..ix1 {
            let sx = px as f32 + 0.5;
            let (curve_y, is_hitch) = if pts.len() == 1 {
                (pts[0].1, pts[0].2)
            } else {
                let rel = ((sx - gx) / step_x).clamp(0.0, (pts.len() - 1) as f32);
                let i0 = (rel.floor() as usize).min(pts.len() - 1);
                let i1 = (i0 + 1).min(pts.len() - 1);
                let frac = rel - i0 as f32;
                let cy = pts[i0].1 + (pts[i1].1 - pts[i0].1) * frac;
                (cy, pts[i0].2 || pts[i1].2)
            };
            let fill_col = if is_hitch { hitch_color } else { accent };
            let span = (bottom_f - curve_y).max(1.0);
            let iy_top = (curve_y.floor() as i32).max(gy.floor() as i32).max(0);
            for py in iy_top..iy_bot {
                let sy = py as f32 + 0.5;
                if sy < curve_y {
                    continue;
                }
                let t = ((sy - curve_y) / span).clamp(0.0, 1.0);
                let top_a = if is_hitch { 0.42 } else { 0.30 };
                let bot_a = if is_hitch { 0.08 } else { 0.04 };
                let a = top_a + (bot_a - top_a) * t;
                self.put(px, py, fill_col, a);
            }
        }

        // 2. Crisp anti-aliased top stroke along the curve segments.
        let half_w = if compact { 0.65 } else { 0.85 };
        for seg in pts.windows(2) {
            let (ax, ay, ha) = seg[0];
            let (bx, by, hb) = seg[1];
            let col = if ha || hb { hitch_color } else { accent };
            let sx0 = (ax.min(bx) - half_w - 1.0).floor() as i32;
            let sx1 = (ax.max(bx) + half_w + 1.0).ceil() as i32;
            let sy0 = (ay.min(by) - half_w - 1.0).floor() as i32;
            let sy1 = (ay.max(by) + half_w + 1.0).ceil() as i32;
            for py in sy0.max(0)..sy1.min(self.h as i32) {
                for px in sx0.max(0)..sx1.min(self.w as i32) {
                    let d = dist_segment(px as f32 + 0.5, py as f32 + 0.5, ax, ay, bx, by);
                    let cov = (half_w + 0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.put(px, py, col, 0.96 * cov);
                    }
                }
            }
        }
    }

    /// Sleek horizontal progress bar (optionally segmented) with an optional target-budget tick.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_progress_bar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fraction: f32,
        color: [u8; 3],
        target_mark: Option<f32>,
        segmented: bool,
    ) {
        if w <= 2.0 || h <= 1.0 {
            return;
        }
        let r = h * 0.5;
        self.fill_rounded_rect(x, y, w, h, r, [255, 255, 255], 0.10);
        let fill_w = (w * fraction.clamp(0.0, 1.0)).min(w);
        if fill_w >= 1.5 {
            self.fill_rounded_rect(x, y, fill_w, h, r, color, 0.94);
        }
        // Subtle segment divider ticks for the VRAM bar.
        if segmented && w >= 40.0 {
            const SEGMENTS: usize = 8;
            for i in 1..SEGMENTS {
                let tx = x + w * (i as f32 / SEGMENTS as f32);
                self.fill_rect(tx, y, 1.0, h, [8, 12, 20], 0.55);
            }
        }
        if let Some(mark) = target_mark {
            let mx = x + w * mark.clamp(0.02, 0.98);
            self.fill_rect(mx - 0.75, y - 1.5, 1.5, h + 3.0, [248, 250, 252], 0.92);
        }
    }

    /// Multi-segment stacked bar for Dev memory pool overview.
    pub fn draw_stacked_bar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        parts: &[(f32, [u8; 3])],
        budget_mark: Option<f32>,
    ) {
        if w <= 2.0 || h <= 1.0 {
            return;
        }
        let r = h * 0.5;
        self.fill_rounded_rect(x, y, w, h, r, [255, 255, 255], 0.10);
        let (cx, cy, hx, hy) = (x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5);
        let mut cursor = x;
        for &(frac, col) in parts {
            let seg_w = w * frac.max(0.0);
            if seg_w < 0.5 {
                continue;
            }
            let x_end = (cursor + seg_w).min(x + w);
            let ix0 = (cursor.floor() as i32).max(0);
            let ix1 = (x_end.ceil() as i32).min(self.w as i32);
            let iy0 = (y.floor() as i32).max(0);
            let iy1 = ((y + h).ceil() as i32).min(self.h as i32);
            for py in iy0..iy1 {
                let sy = py as f32 + 0.5;
                for px in ix0..ix1 {
                    let sx = px as f32 + 0.5;
                    let seg_cov = (x_end.min(px as f32 + 1.0) - cursor.max(px as f32)).clamp(0.0, 1.0);
                    if seg_cov <= 0.0 {
                        continue;
                    }
                    let d = sdf_rounded_box(sx, sy, cx, cy, hx, hy, r);
                    let mask = (0.5 - d).clamp(0.0, 1.0);
                    if mask > 0.0 {
                        self.put(px, py, col, 0.92 * mask * seg_cov);
                    }
                }
            }
            cursor = x_end;
            if cursor >= x + w {
                break;
            }
        }
        if let Some(mark) = budget_mark {
            let mx = x + w * mark.clamp(0.02, 0.98);
            self.fill_rect(mx - 0.75, y - 1.5, 1.5, h + 3.0, [248, 250, 252], 0.90);
        }
    }

    /// Measures `(advance_width, line_height)` for `text` without drawing it.
    pub fn measure(face: Face, size: f32, weight: i32, text: &str) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, size);
        }
        let resolved = if fonts::needs_cjk_fallback(text) { Face::Cjk } else { face };
        GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            g.choose(resolved);
            g.cached(size, weight, text)
                .map_or((0.0, size), |m| (m.advance, m.height as f32))
        })
    }

    /// Draws anti-aliased `text` using `face` (automatically routing wide/CJK text to system CJK
    /// fallback) with optional subtle legibility drop-shadow. Returns typographic advance width.
    #[allow(clippy::too_many_arguments)]
    pub fn text(
        &mut self,
        face: Face,
        x: f32,
        y: f32,
        size: f32,
        weight: i32,
        color: [u8; 3],
        alpha: f32,
        align: Align,
        strong_shadow: bool,
        text: &str,
    ) -> f32 {
        if text.is_empty() || alpha <= 0.0 {
            return 0.0;
        }
        let resolved = if fonts::needs_cjk_fallback(text) { Face::Cjk } else { face };
        let Some(found) = GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            g.choose(resolved);
            g.cached(size, weight, text)
        }) else {
            return 0.0;
        };
        let x0 = match align {
            Align::Left => x,
            Align::Right => x - found.advance,
            Align::Center => x - found.advance * 0.5,
        }
        .round() as i32;
        let y0 = y.round() as i32;

        let (w, h, mask) = (found.width, found.height, &found.mask);
        let off = (size / 16.0).round().max(1.0) as i32;
        if strong_shadow {
            // Transparent-background mode: crisp multi-direction halo for readability over bright scenes.
            for (dx, dy, a) in [
                (off, off, 0.78 * alpha),
                (off, 0, 0.50 * alpha),
                (0, off, 0.50 * alpha),
                (-off, 0, 0.28 * alpha),
                (0, -off, 0.28 * alpha),
            ] {
                self.blit_mask(x0 + dx, y0 + dy, w, h, mask, [0, 0, 0], a);
            }
        } else {
            // Obsidian glass card: subtle single drop-shadow keeps typography razor-sharp.
            self.blit_mask(x0 + 1, y0 + 1, w, h, mask, [0, 0, 0], 0.42 * alpha);
        }
        self.blit_mask(x0, y0, w, h, mask, color, alpha);
        found.advance
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_mask(
        &mut self,
        x0: i32,
        y0: i32,
        w: u32,
        h: u32,
        mask: &[u8],
        color: [u8; 3],
        alpha: f32,
    ) {
        if alpha <= 0.0 {
            return;
        }
        for yy in 0..h {
            let py = y0 + yy as i32;
            if py < 0 || py >= self.h as i32 {
                continue;
            }
            let row = (yy * w) as usize;
            for xx in 0..w {
                let m = mask[row + xx as usize];
                if m > 0 {
                    self.put(x0 + xx as i32, py, color, alpha * f32::from(m) / 255.0);
                }
            }
        }
    }
}

struct CachedMask {
    advance: f32,
    width: u32,
    height: u32,
    mask: Vec<u8>,
}

thread_local! {
    static GDI: RefCell<Option<Gdi>> = const { RefCell::new(None) };
}

/// A memory device context with a 32-bit DIB to super-sample TrueType text into, plus bounded cache.
struct Gdi {
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    bits: *mut u8,
    bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    bw: u32,
    bh: u32,
    fonts: Vec<((Face, u32, i32), windows_sys::Win32::Graphics::Gdi::HFONT)>,
    face: Face,
    /// Bounded cache of rendered string coverage masks (capped at [`MAX_CACHE_ENTRIES`]).
    cache: HashMap<(Face, u32, i32, String), Rc<CachedMask>>,
}

impl Drop for Gdi {
    fn drop(&mut self) {
        use windows_sys::Win32::Graphics::Gdi::{DeleteDC, DeleteObject};
        // SAFETY: our DC, deleted first so nothing of ours is selected into a live one,
        // then the bitmap and the fonts we made; none is used after.
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
            for &(_, font) in &self.fonts {
                DeleteObject(font);
            }
        }
    }
}

impl Gdi {
    fn new() -> Gdi {
        use windows_sys::Win32::Graphics::Gdi::*;
        let _ = fonts::ensure_loaded();
        let (bw, bh) = (4096u32, 512u32);
        // SAFETY: a memory DC and a DIB section of our own, selected into it for the run.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = bw as i32;
            bi.bmiHeader.biHeight = -(bh as i32);
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            Gdi {
                dc,
                bits: bits.cast(),
                bitmap: bmp,
                bw,
                bh,
                fonts: Vec::new(),
                face: Face::Ui,
                cache: HashMap::new(),
            }
        }
    }

    fn choose(&mut self, face: Face) {
        self.face = face;
    }

    fn font(&mut self, size: f32, weight: i32) {
        use windows_sys::Win32::Graphics::Gdi::*;
        let px = size.round().max(1.0) as u32;
        let key = (self.face, px, weight);
        let font = match self.fonts.iter().find(|f| f.0 == key) {
            Some(f) => f.1,
            None => {
                let face: Vec<u16> = self.face.family().encode_utf16().chain([0]).collect();
                let pitch = match self.face {
                    Face::Mono => u32::from(FIXED_PITCH | FF_MODERN),
                    Face::Ui | Face::Cjk => u32::from(VARIABLE_PITCH | FF_SWISS),
                };
                // SAFETY: plain font creation; kept for the thread's lifetime and deleted on Drop.
                let f = unsafe {
                    CreateFontW(
                        -(px as i32),
                        0,
                        0,
                        0,
                        weight,
                        0,
                        0,
                        0,
                        u32::from(DEFAULT_CHARSET),
                        u32::from(OUT_TT_PRECIS),
                        u32::from(CLIP_DEFAULT_PRECIS),
                        u32::from(ANTIALIASED_QUALITY),
                        pitch,
                        face.as_ptr(),
                    )
                };
                self.fonts.push((key, f));
                f
            }
        };
        // SAFETY: our DC and a font of ours.
        unsafe { SelectObject(self.dc, font) };
    }

    fn times(&self, size: f32) -> u32 {
        (self.bh / (size.round().max(1.0) as u32 * 2)).clamp(1, 4)
    }

    /// Looks up or rasterizes a string mask, enforcing the [`MAX_CACHE_ENTRIES`] upper bound.
    fn cached(&mut self, size: f32, weight: i32, text: &str) -> Option<Rc<CachedMask>> {
        let key = (
            self.face,
            (size * 4.0).round() as u32,
            weight,
            text.to_owned(),
        );
        if let Some(found) = self.cache.get(&key) {
            return Some(Rc::clone(found));
        }
        if self.cache.len() >= MAX_CACHE_ENTRIES {
            self.cache.clear();
        }
        let made = Rc::new(self.draw(size, weight, text)?);
        self.cache.insert(key, Rc::clone(&made));
        Some(made)
    }

    fn draw(&mut self, size: f32, weight: i32, text: &str) -> Option<CachedMask> {
        use windows_sys::Win32::Graphics::Gdi::*;
        if self.dc.is_null() || self.bits.is_null() || text.is_empty() {
            return None;
        }
        let times = self.times(size);
        self.font(size * times as f32, weight);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = windows_sys::Win32::Foundation::SIZE::default();
        // SAFETY: our DC, its DIB's memory (bw x bh x 4 bytes), the string and its length.
        unsafe {
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut sz);
            let advance = (sz.cx.max(0) as f32 / times as f32).min((self.bw / times) as f32);
            let (w, h) = (
                ((sz.cx.max(1) as u32).div_ceil(times) + 2).min(self.bw / times),
                ((sz.cy.max(1) as u32).div_ceil(times) + 1).min(self.bh / times),
            );
            let (lw, lh) = (w * times, h * times);
            for row in 0..lh {
                std::ptr::write_bytes(
                    self.bits.add((row * self.bw * 4) as usize),
                    0,
                    (lw * 4) as usize,
                );
            }
            TextOutW(self.dc, 0, 0, wide.as_ptr(), wide.len() as i32);
            GdiFlush();
            let mut sum = vec![0u32; (w * h) as usize];
            for row in 0..lh {
                for col in 0..lw {
                    let p = self.bits.add(((row * self.bw + col) * 4) as usize);
                    let cover = (*p).max(*p.add(1)).max(*p.add(2));
                    sum[((row / times) * w + col / times) as usize] += u32::from(cover);
                }
            }
            let whole = (times * times * 255) as f32;
            let mask = sum
                .iter()
                .map(|&v| ((v as f32 / whole).powf(0.82) * 255.0).round() as u8)
                .collect();
            Some(CachedMask {
                advance,
                width: w,
                height: h,
                mask,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_cache_stays_bounded_under_max_entries() {
        let mut gdi = Gdi::new();
        gdi.choose(Face::Mono);
        for i in 0..(MAX_CACHE_ENTRIES + 128) {
            let s = format!("{i:04}.5 ms");
            let mask = gdi.cached(14.0, 600, &s);
            assert!(mask.is_some(), "rasterization must succeed for {s}");
            assert!(
                gdi.cache.len() <= MAX_CACHE_ENTRIES,
                "cache grew to {} > {}",
                gdi.cache.len(),
                MAX_CACHE_ENTRIES
            );
        }
        assert!(gdi.cache.len() <= MAX_CACHE_ENTRIES);
    }

    #[test]
    fn cjk_and_latin_text_rasterize_cleanly_on_canvas() {
        let mut c = Canvas::new(320, 64);
        let w_latin = c.text(Face::Ui, 8.0, 8.0, 16.0, 600, [248, 250, 252], 1.0, Align::Left, false, "1% Low");
        let w_mono = c.text(Face::Mono, 100.0, 8.0, 16.0, 600, [56, 189, 248], 1.0, Align::Left, false, "144.0");
        let w_cjk = c.text(Face::Ui, 8.0, 32.0, 16.0, 400, [248, 250, 252], 1.0, Align::Left, false, "1% 低帧 · 水平条");
        assert!(w_latin > 0.0);
        assert!(w_mono > 0.0);
        assert!(w_cjk > 0.0);
        assert!(c.px.chunks_exact(4).any(|p| p[3] > 180));
    }
}
