//! The minimal performance pill: one compact line in the Battlemage Unified obsidian style:
//! colored FPS (and `(Shown)` when FG is active) · frame time (ms) · optional 1% low.

use super::super::panels::{self, Part};
use super::canvas::{Align, Canvas};
use super::paint::{O_FG, O_LABEL, O_SEP, O_WHITE, Snapshot, accent};

/// The reference's height: layouts are drawn for a screen of this many pixels and scaled to the
/// screen's own.
const REF_H: f32 = 941.0;

/// Reference units to pixels for a screen `height` high.
pub(super) fn scale(height: u32) -> f32 {
    (height as f32 / REF_H).max(0.5)
}

/// The minimal pill: colored `FPS` (`(Shown)` when FG active) · `ms` · `1% low`
/// (with `panel_small_detail` controlling `1% low`).
pub(super) fn paint(s: &Snapshot, height: u32) -> Canvas {
    let k = scale(height) * panels::scale();
    let theme_accent = accent();
    let mut parts: Vec<(String, i32, [u8; 3])> = vec![
        (format!("{:.0}", s.fps), 600, theme_accent),
    ];
    if s.generation.0 > 1 {
        parts.push((format!("({:.0})", s.screen_fps), 600, O_FG));
    }
    parts.push(("FPS".into(), 400, O_LABEL));
    parts.push(("·".into(), 400, O_SEP));
    parts.push((format!("{:.1}", s.frame_ms), 600, O_WHITE));
    parts.push(("ms".into(), 400, O_LABEL));
    if panels::shows(Part::SmallDetail) && s.counted {
        parts.push(("·".into(), 400, O_SEP));
        parts.push(("1%".into(), 400, O_LABEL));
        parts.push((format!("{:.0}", s.low1_fps), 600, O_WHITE));
    }
    let size = 18.0;
    let pad_left = 16.0;
    let pad_right = 14.0;
    let gaps: Vec<f32> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i == 0 {
                0.0
            } else if p.0 == "·" || parts[i - 1].0 == "·" {
                8.0
            } else {
                5.0
            }
        })
        .collect();
    // Drawn on a wide picture first, then cut to what it took: clean horizontal padding at both ends.
    let h = ((16.0 + 18.0) * k).ceil() as u32;
    let mut c = Canvas::new((1400.0 * k).ceil() as u32, h);
    c.k = k;
    let mut x = pad_left;
    for (i, (t, weight, colour)) in parts.iter().enumerate() {
        x += gaps[i];
        let (drawn, lift) = if *weight >= 600 {
            (size * super::canvas::FIGURES, 1.5)
        } else {
            (size, 0.0)
        };
        let mid = (8.0 + 9.0) - lift;
        x += c.text(
            x * k,
            (mid - drawn * 0.62) * k,
            size * k,
            *weight,
            *colour,
            1.0,
            Align::Left,
            t,
        ) / k;
    }
    let w = (((x + pad_right) * k).ceil() as u32).min(c.w);
    let mut out = Canvas::new(w, h);
    out.k = k;
    for row in 0..h {
        let from = (row * c.w * 4) as usize;
        let to = (row * w * 4) as usize;
        out.px[to..to + (w * 4) as usize].copy_from_slice(&c.px[from..from + (w * 4) as usize]);
    }
    out
}
