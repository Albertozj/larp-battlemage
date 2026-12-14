//! Shared palette, glass styling, and formatting helpers for the 32-bit RGBA `F9` HUD.

use super::super::panels;
use super::super::perf::{PanelInput, PanelOpts, Size};
use super::canvas::Canvas;

// Palette (sRGB 0..255), matching Battlemage Unified obsidian + dynamic theme accent.
pub(super) const O_WHITE: [u8; 3] = [248, 250, 252];
pub(super) const O_TEXT: [u8; 3] = [226, 232, 240];
pub(super) const O_LABEL: [u8; 3] = [148, 163, 184];
pub(super) const O_DIM: [u8; 3] = [100, 116, 139];
pub(super) const O_FG: [u8; 3] = [52, 211, 153];
pub(super) const O_AMBER: [u8; 3] = [251, 191, 36];
pub(super) const O_HITCH: [u8; 3] = [244, 63, 94];

/// Complete snapshot sent from `perf` to the background HUD painting thread.
#[derive(Clone, Debug)]
pub(crate) struct HudFrame {
    pub(crate) mode: Size,
    pub(crate) opts: PanelOpts,
    pub(crate) input: PanelInput,
    pub(crate) output: (u32, u32),
}

/// Reference height: at 1080p with 100% user scale, `k == 1.0`.
const REF_H: f32 = 1080.0;

/// Effective UI scale factor for output height and live `panels::scale()`.
pub(super) fn ui_scale(output_h: u32) -> f32 {
    (output_h as f32 / REF_H).clamp(0.65, 3.0) * panels::scale()
}

/// Obsidian glass fill opacity mapped smoothly from `panels::opacity()` (`0.0..=1.0`).
pub(super) fn glass_alpha(opacity: f32) -> f32 {
    if opacity <= 0.001 {
        0.0
    } else {
        (0.42 + 0.52 * opacity).clamp(0.42, 0.94)
    }
}

/// Subtle accent-tinted 1px border alpha for glass cards and pills.
pub(super) fn border_alpha(opacity: f32) -> f32 {
    if opacity <= 0.001 {
        0.0
    } else {
        (0.24 + 0.24 * opacity).clamp(0.22, 0.48)
    }
}

/// Accent stripe / top bar alpha.
pub(super) fn stripe_alpha(opacity: f32) -> f32 {
    if opacity <= 0.001 {
        0.0
    } else {
        (0.78 + 0.20 * opacity).clamp(0.75, 0.98)
    }
}

/// Draws the rounded obsidian glass backdrop + 1px accent-tinted border.
pub(super) fn paint_glass_backdrop(
    c: &mut Canvas,
    w: f32,
    h: f32,
    radius: f32,
    theme: panels::Theme,
    opacity: f32,
) {
    let bg_a = glass_alpha(opacity);
    if bg_a <= 0.0 {
        return;
    }
    c.fill_glass_card(0.0, 0.0, w, h, radius, theme.background, bg_a);
    c.stroke_rounded_rect(0.0, 0.0, w, h, radius, 1.0, theme.accent, border_alpha(opacity));
}

pub(super) fn gb(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

/// Formats bytes as `X.X GB` from 1 GiB up, else `XXX MB`.
pub(super) fn size_label(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", gb(bytes))
    } else {
        format!("{} MB", bytes >> 20)
    }
}

/// Formats a compact FG chip string (`Real · 2x XeSS` or `2x XeSS`), `None` when FG is inactive.
pub(super) fn fg_chip_text(fg_each: u32, fg_backend: &str, compact: bool) -> Option<String> {
    if fg_each <= 1 {
        return None;
    }
    let backend = if fg_backend.is_empty() { "FG" } else { fg_backend };
    if compact {
        Some(format!("{fg_each}x {backend}"))
    } else {
        Some(format!("Real · {fg_each}x {backend}"))
    }
}

/// Truncates a label with `…` so it fits within `max_w` pixels.
pub(super) fn fit_text(
    face: super::canvas::Face,
    size: f32,
    weight: i32,
    text: &str,
    max_w: f32,
) -> String {
    if max_w <= 4.0 {
        return String::new();
    }
    if Canvas::measure(face, size, weight, text).0 <= max_w {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    for n in (1..chars.len()).rev() {
        let mut s: String = chars[..n].iter().collect();
        while s.ends_with(' ') {
            s.pop();
        }
        s.push('…');
        if Canvas::measure(face, size, weight, &s).0 <= max_w {
            return s;
        }
    }
    "…".to_owned()
}
