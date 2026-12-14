//! Rich RGBA telemetry card modes for `F9`:
//! - [`paint_normal`]: modern single-column obsidian telemetry card with 2px top accent bar,
//!   large KPI header, filled-area frame-time graph, 2-column pacing grid, and segmented VRAM bar.
//! - [`paint_dev`]: structured 2-column engineering dashboard with full pacing/system telemetry on
//!   the left and color-coded D3D12MA memory pool breakdown bars on the right.

use super::super::panels;
use super::super::perf::{PanelInput, PanelOpts, VramInfo};
use super::canvas::{Align, Canvas, Face};
use super::paint::{
    O_AMBER, O_DIM, O_FG, O_HITCH, O_LABEL, O_TEXT, O_WHITE, fg_chip_text, fit_text, gb,
    glass_alpha, paint_glass_backdrop, size_label, stripe_alpha, ui_scale,
};

const POOL_FREE: [u8; 3] = [112, 132, 162];
const POOL_OTHER: [u8; 3] = [136, 140, 150];
const POOL_UNNAMED: [u8; 3] = [84, 92, 110];
const POOL_ROW_MIN_BYTES: u64 = 64 << 20;
const MAX_POOL_ROWS: usize = 11;

fn fmt_low(ms: Option<f32>) -> (String, String) {
    match ms {
        Some(v) if v > 0.0 => {
            let fps = format!("{:.0} fps", 1000.0 / v.max(0.001));
            let ms_s = if v < 99.95 { format!("{v:.1} ms") } else { format!("{v:.0} ms") };
            (fps, ms_s)
        }
        _ => ("--".into(), String::new()),
    }
}

fn fmt_rate_and_time(ms: f32) -> String {
    let time = if ms < 99.95 { format!("{ms:.1}") } else { format!("{ms:.0}") };
    format!("{:.0} fps · {time} ms", 1000.0 / ms.max(0.001))
}

/// Draws the KPI header (large FPS, optional `(Shown)`, right-aligned frame time, and optional FG chip).
/// Returns the height consumed.
#[allow(clippy::too_many_arguments)]
fn draw_kpi_header(
    c: &mut Canvas,
    x: f32,
    y: f32,
    w: f32,
    k: f32,
    opts: PanelOpts,
    input: &PanelInput,
    theme: panels::Theme,
    strong_shadow: bool,
) -> f32 {
    let fps_str = input
        .title_fps
        .map_or_else(|| "--".to_owned(), |v| format!("{v:.0}"));
    let ms_str = input
        .title_ms
        .map_or_else(|| "--.- ms".to_owned(), |v| format!("{v:.1} ms"));

    let fps_sz = 30.0 * k;
    let (_, fps_h) = Canvas::measure(Face::Mono, fps_sz, 700, &fps_str);
    let mut cx = x;
    cx += c.text(
        Face::Mono,
        cx,
        y,
        fps_sz,
        700,
        O_WHITE,
        1.0,
        Align::Left,
        strong_shadow,
        &fps_str,
    );

    if input.fg_each > 1
        && let Some(shown) = input.shown_fps
    {
        let shown_s = format!("({shown:.0})");
        let sz = 14.5 * k;
        let (_, sh) = Canvas::measure(Face::Mono, sz, 600, &shown_s);
        cx += 5.0 * k;
        cx += c.text(
            Face::Mono,
            cx,
            y + fps_h - sh - 4.0 * k,
            sz,
            600,
            O_FG,
            1.0,
            Align::Left,
            strong_shadow,
            &shown_s,
        );
    }

    let unit_sz = 11.5 * k;
    let (_, unit_h) = Canvas::measure(Face::Ui, unit_sz, 600, "FPS");
    c.text(
        Face::Ui,
        cx + 5.0 * k,
        y + fps_h - unit_h - 4.5 * k,
        unit_sz,
        600,
        O_LABEL,
        1.0,
        Align::Left,
        strong_shadow,
        "FPS",
    );

    // Right side: frame time + optional compact FG chip.
    let ms_sz = 15.0 * k;
    let (_, ms_h) = Canvas::measure(Face::Mono, ms_sz, 600, &ms_str);
    c.text(
        Face::Mono,
        x + w,
        y + 2.0 * k,
        ms_sz,
        600,
        theme.accent,
        1.0,
        Align::Right,
        strong_shadow,
        &ms_str,
    );

    let mut right_bottom = y + 2.0 * k + ms_h;
    if opts.fg
        && let Some(chip) = fg_chip_text(input.fg_each, input.fg_backend, false)
    {
        let chip_sz = 10.5 * k;
        let (tw, th) = Canvas::measure(Face::Ui, chip_sz, 700, &chip);
        let cw = tw + 12.0 * k;
        let ch = th + 4.0 * k;
        let chip_x = (x + w - cw).max(x);
        let chip_y = y + 2.0 * k + ms_h + 3.0 * k;
        let cr = ch * 0.45;
        c.fill_rounded_rect(chip_x, chip_y, cw, ch, cr, O_FG, 0.18);
        c.stroke_rounded_rect(chip_x, chip_y, cw, ch, cr, 1.0, O_FG, 0.55);
        c.text(
            Face::Ui,
            chip_x + 6.0 * k,
            chip_y + (ch - th) * 0.5,
            chip_sz,
            700,
            O_FG,
            1.0,
            Align::Left,
            strong_shadow,
            &chip,
        );
        right_bottom = chip_y + ch;
    }

    (y + fps_h).max(right_bottom) - y
}

/// Draws a sleek 2-column metric grid cell (muted `Open Sans` label above, tabular value + optional sub-value).
#[allow(clippy::too_many_arguments)]
fn draw_metric_cell(
    c: &mut Canvas,
    x: f32,
    y: f32,
    w: f32,
    k: f32,
    label: &str,
    value: &str,
    sub: &str,
    val_color: [u8; 3],
    strong_shadow: bool,
) -> f32 {
    let lbl_sz = 10.5 * k;
    let val_sz = 13.5 * k;
    let sub_sz = 10.5 * k;
    let lbl = fit_text(Face::Ui, lbl_sz, 600, label, w);
    let (_, lh) = Canvas::measure(Face::Ui, lbl_sz, 600, &lbl);
    c.text(Face::Ui, x, y, lbl_sz, 600, O_LABEL, 1.0, Align::Left, strong_shadow, &lbl);

    let vy = y + lh + 1.5 * k;
    let (_, vh) = Canvas::measure(Face::Mono, val_sz, 600, value);
    let vw = c.text(Face::Mono, x, vy, val_sz, 600, val_color, 1.0, Align::Left, strong_shadow, value);
    if !sub.is_empty() && vw + 6.0 * k < w {
        let (_, sh) = Canvas::measure(Face::Mono, sub_sz, 400, sub);
        c.text(
            Face::Mono,
            x + vw + 5.0 * k,
            vy + vh - sh - 1.0 * k,
            sub_sz,
            400,
            O_DIM,
            1.0,
            Align::Left,
            strong_shadow,
            sub,
        );
    }
    lh + 1.5 * k + vh
}

/// Draws a single key-value telemetry row (`Open Sans` muted label left, `JetBrains Mono` value right).
#[allow(clippy::too_many_arguments)]
fn draw_kv_row(
    c: &mut Canvas,
    x: f32,
    y: f32,
    w: f32,
    k: f32,
    label: &str,
    value: &str,
    val_color: [u8; 3],
    strong_shadow: bool,
) -> f32 {
    let lbl_sz = 11.5 * k;
    let val_sz = 12.0 * k;
    let (vw, vh) = Canvas::measure(Face::Mono, val_sz, 600, value);
    let max_lbl_w = (w - vw - 8.0 * k).max(24.0 * k);
    let lbl = fit_text(Face::Ui, lbl_sz, 400, label, max_lbl_w);
    let (_, lh) = Canvas::measure(Face::Ui, lbl_sz, 400, &lbl);
    let row_h = lh.max(vh);
    c.text(
        Face::Ui,
        x,
        y + (row_h - lh) * 0.5,
        lbl_sz,
        400,
        O_LABEL,
        1.0,
        Align::Left,
        strong_shadow,
        &lbl,
    );
    c.text(
        Face::Mono,
        x + w,
        y + (row_h - vh) * 0.5,
        val_sz,
        600,
        val_color,
        1.0,
        Align::Right,
        strong_shadow,
        value,
    );
    row_h
}

/// Draws the bottom GPU% + VRAM segmented progress bar section (with target-budget tick mark).
#[allow(clippy::too_many_arguments)]
fn draw_vram_section(
    c: &mut Canvas,
    x: f32,
    y: f32,
    w: f32,
    k: f32,
    input: &PanelInput,
    theme: panels::Theme,
    dev: bool,
    strong_shadow: bool,
) -> f32 {
    let mut cy = y;
    c.fill_rect(x, cy, w, 1.0, [255, 255, 255], 0.10);
    cy += 8.0 * k;

    let lbl_sz = 11.5 * k;
    let val_sz = 12.5 * k;

    // Header row: GPU XX% (left) + VRAM X.X / XX.X GB (right)
    let mut header_h = 0.0f32;
    if let Some(busy) = input.gpu_busy {
        let gpu_val = if dev && let Some(copied) = input.copied_mb {
            format!("{busy:.0}% · {copied:.0} MB/f")
        } else {
            format!("{busy:.0}%")
        };
        let (lw, lh) = Canvas::measure(Face::Ui, lbl_sz, 600, "GPU");
        let (_, vh) = Canvas::measure(Face::Mono, val_sz, 600, &gpu_val);
        header_h = header_h.max(lh.max(vh));
        c.text(Face::Ui, x, cy + (header_h - lh) * 0.5, lbl_sz, 600, O_LABEL, 1.0, Align::Left, strong_shadow, "GPU");
        c.text(
            Face::Mono,
            x + lw + 5.0 * k,
            cy + (header_h - vh) * 0.5,
            val_sz,
            600,
            O_WHITE,
            1.0,
            Align::Left,
            strong_shadow,
            &gpu_val,
        );
    }

    if let Some(vram) = &input.vram {
        let vram_col = if vram.used > vram.budget {
            O_HITCH
        } else if vram.over_target {
            O_AMBER
        } else {
            O_WHITE
        };
        let vram_val = format!("{:.1} / {:.1} GB", gb(vram.used), gb(vram.budget));
        let (vw, vh) = Canvas::measure(Face::Mono, val_sz, 600, &vram_val);
        let (lw, lh) = Canvas::measure(Face::Ui, lbl_sz, 600, "VRAM");
        header_h = header_h.max(lh.max(vh));
        c.text(
            Face::Mono,
            x + w,
            cy + (header_h - vh) * 0.5,
            val_sz,
            600,
            vram_col,
            1.0,
            Align::Right,
            strong_shadow,
            &vram_val,
        );
        c.text(
            Face::Ui,
            x + w - vw - 5.0 * k - lw,
            cy + (header_h - lh) * 0.5,
            lbl_sz,
            600,
            O_LABEL,
            1.0,
            Align::Left,
            strong_shadow,
            "VRAM",
        );
    }
    if header_h > 0.0 {
        cy += header_h + 6.0 * k;
    }

    if let Some(vram) = &input.vram {
        let scale_bytes = vram.budget.max(vram.used).max(1);
        let frac = (vram.used as f64 / scale_bytes as f64) as f32;
        let target_mark = (vram.target > 0 && vram.target < scale_bytes)
            .then_some((vram.target as f64 / scale_bytes as f64) as f32);
        let bar_col = if vram.used > vram.budget {
            O_HITCH
        } else if vram.over_target {
            O_AMBER
        } else {
            theme.accent
        };
        let bar_h = (7.0 * k).max(4.0);
        c.draw_progress_bar(x, cy, w, bar_h, frac, bar_col, target_mark, true);
        cy += bar_h;

        if vram.over_target {
            cy += 5.0 * k;
            let warn = fit_text(Face::Ui, 10.5 * k, 600, larp_core::i18n::text("perf.vram_over_target"), w - 10.0 * k);
            let (_, wh) = Canvas::measure(Face::Ui, 10.5 * k, 600, &warn);
            let bh = wh + 4.0 * k;
            c.fill_rounded_rect(x, cy, w, bh, 4.0 * k, O_AMBER, 0.14);
            c.stroke_rounded_rect(x, cy, w, bh, 4.0 * k, 1.0, O_AMBER, 0.42);
            c.text(
                Face::Ui,
                x + 6.0 * k,
                cy + (bh - wh) * 0.5,
                10.5 * k,
                600,
                O_AMBER,
                1.0,
                Align::Left,
                strong_shadow,
                &warn,
            );
            cy += bh;
        }
    }

    cy - y
}

/// Paints the `Normal` modern obsidian telemetry card.
pub(super) fn paint_normal(opts: PanelOpts, input: &PanelInput, output: (u32, u32)) -> Canvas {
    let theme = panels::colour();
    let opacity = panels::opacity();
    let strong_shadow = glass_alpha(opacity) <= 0.0;

    let mut k = ui_scale(output.1);
    let max_w = (output.0 as f32 * 0.94).max(240.0);
    let base_w = 336.0;
    if base_w * k > max_w {
        k = (max_w / base_w).clamp(0.45, 3.0);
    }

    let pad = 14.0 * k;
    let inner_w = base_w * k - 2.0 * pad;
    let has_vram = opts.vram && (input.gpu_busy.is_some() || input.vram.is_some());

    // Measure exact height cleanly via a tiny dry-run pass of section heights.
    let (_, fps_h) = Canvas::measure(Face::Mono, 30.0 * k, 700, "144");
    let (_, ms_h) = Canvas::measure(Face::Mono, 15.0 * k, 600, "16.7 ms");
    let fg_h = if opts.fg && input.fg_each > 1 {
        let (_, ch) = Canvas::measure(Face::Ui, 10.5 * k, 700, "Real");
        ms_h + 2.0 * k + 3.0 * k + ch + 4.0 * k
    } else {
        ms_h + 2.0 * k
    };
    let kpi_h = fps_h.max(fg_h);

    let mut total_h = pad + 2.0 * k + kpi_h;
    if opts.graph {
        total_h += 10.0 * k + 52.0 * k;
    }
    // 2-column metric grid (1% Low / 0.1% Low) + Hitches row
    let (_, lbl_h) = Canvas::measure(Face::Ui, 10.5 * k, 600, "1% Low");
    let (_, val_h) = Canvas::measure(Face::Mono, 13.5 * k, 600, "60 fps");
    let (_, kv_h) = Canvas::measure(Face::Mono, 12.0 * k, 600, "0");
    total_h += 10.0 * k + (lbl_h + 1.5 * k + val_h) + 7.0 * k + kv_h;

    if has_vram {
        let (_, v_hdr_h) = Canvas::measure(Face::Mono, 12.5 * k, 600, "8.0 / 11.0 GB");
        total_h += 10.0 * k + 1.0 + 8.0 * k + v_hdr_h;
        if let Some(vram) = &input.vram {
            total_h += 6.0 * k + (7.0 * k).max(4.0);
            if vram.over_target {
                let (_, wh) = Canvas::measure(Face::Ui, 10.5 * k, 600, "VRAM");
                total_h += 5.0 * k + wh + 4.0 * k;
            }
        }
    }
    total_h += pad;

    let w = (base_w * k).ceil().min(output.0.max(1) as f32) as u32;
    let h = total_h.ceil().min(output.1.max(1) as f32) as u32;
    let (wf, hf) = (w as f32, h as f32);
    let radius = 10.0 * k;

    let mut c = Canvas::new(w, h);
    paint_glass_backdrop(&mut c, wf, hf, radius, theme, opacity);
    let sa = stripe_alpha(opacity);
    if sa > 0.0 {
        c.fill_top_accent_bar(0.0, 0.0, wf, hf, radius, (2.5 * k).max(2.0), theme.accent, sa);
    }

    let mut y = pad + 2.0 * k;
    let used_kpi = draw_kpi_header(&mut c, pad, y, inner_w, k, opts, input, theme, strong_shadow);
    y += used_kpi;

    if opts.graph {
        y += 10.0 * k;
        let gh = 52.0 * k;
        c.draw_area_graph(pad, y, inner_w, gh, &input.times, theme.accent, O_HITCH, false);
        if let Some(&max_ms) = input.times.iter().max_by(|a, b| a.total_cmp(b)) {
            let cap = format!("{:.0} ms", max_ms.max(33.3).min(200.0));
            c.text(
                Face::Mono,
                pad + inner_w - 5.0 * k,
                y + 3.0 * k,
                9.5 * k,
                400,
                O_DIM,
                0.85,
                Align::Right,
                strong_shadow,
                &cap,
            );
        }
        y += gh;
    }

    // Compact 2-column metric grid: 1% Low | 0.1% Low, then Hitches
    y += 10.0 * k;
    let col_gap = 10.0 * k;
    let col_w = (inner_w - col_gap) * 0.5;
    let (low1_v, low1_s) = fmt_low(input.stats.lows.map(|l| l[0]));
    let (low01_v, low01_s) = fmt_low(input.stats.lows.map(|l| l[1]));
    let c1_h = draw_metric_cell(
        &mut c,
        pad,
        y,
        col_w,
        k,
        larp_core::i18n::text("perf.1pct_low"),
        &low1_v,
        &low1_s,
        O_WHITE,
        strong_shadow,
    );
    let c2_h = draw_metric_cell(
        &mut c,
        pad + col_w + col_gap,
        y,
        col_w,
        k,
        larp_core::i18n::text("perf.01pct_low"),
        &low01_v,
        &low01_s,
        O_WHITE,
        strong_shadow,
    );
    y += c1_h.max(c2_h) + 7.0 * k;

    let hitch_col = if input.stats.hitches > 0 { O_HITCH } else { O_DIM };
    y += draw_kv_row(
        &mut c,
        pad,
        y,
        inner_w,
        k,
        larp_core::i18n::text("perf.hitches"),
        &format!("{}", input.stats.hitches),
        hitch_col,
        strong_shadow,
    );

    if has_vram {
        y += 10.0 * k;
        draw_vram_section(&mut c, pad, y, inner_w, k, input, theme, false, strong_shadow);
    }

    c
}

/// Prepares the sorted pool breakdown rows matching `perf`'s exact accounting.
fn collect_pool_rows(vram: &VramInfo) -> (Vec<(String, u64, [u8; 3])>, Vec<(f32, [u8; 3])>, u64) {
    let mut parts: Vec<(String, u64, [u8; 3])> = vram
        .pools
        .iter()
        .map(|&(name, bytes, col)| (name.to_owned(), bytes, col))
        .collect();
    if vram.heaps_free > 0 {
        parts.push((
            larp_core::i18n::text("perf.heaps_free").to_owned(),
            vram.heaps_free,
            POOL_FREE,
        ));
    }
    parts.sort_by_key(|p| std::cmp::Reverse(p.1));
    let named = vram.named_total;
    let unnamed = vram.used.saturating_sub(named);
    let scale = vram.budget.max(vram.used).max(named).max(1);

    let stacked: Vec<(f32, [u8; 3])> = parts
        .iter()
        .map(|p| ((p.1 as f64 / scale as f64) as f32, p.2))
        .chain((unnamed > 0).then_some(((unnamed as f64 / scale as f64) as f32, POOL_UNNAMED)))
        .collect();

    if unnamed > 0 {
        let at = parts.iter().position(|p| p.1 < unnamed).unwrap_or(parts.len());
        parts.insert(
            at,
            (
                larp_core::i18n::text("perf.unnamed_vram").to_owned(),
                unnamed,
                POOL_UNNAMED,
            ),
        );
    }

    let small: u64 = parts
        .iter()
        .filter(|p| p.1 < POOL_ROW_MIN_BYTES)
        .map(|p| p.1)
        .sum();
    parts.retain(|p| p.1 >= POOL_ROW_MIN_BYTES);
    if small > 0 {
        parts.push((
            larp_core::i18n::text("perf.smaller_pools").to_owned(),
            small,
            POOL_OTHER,
        ));
    }
    if parts.len() > MAX_POOL_ROWS {
        let extra: u64 = parts.drain(MAX_POOL_ROWS - 1..).map(|p| p.1).sum();
        parts.push((
            larp_core::i18n::text("perf.smaller_pools").to_owned(),
            extra,
            POOL_OTHER,
        ));
    }
    (parts, stacked, scale)
}

/// Paints the `Dev` structured 2-column engineering dashboard.
pub(super) fn paint_dev(opts: PanelOpts, input: &PanelInput, output: (u32, u32)) -> Canvas {
    let theme = panels::colour();
    let opacity = panels::opacity();
    let strong_shadow = glass_alpha(opacity) <= 0.0;

    let mut k = ui_scale(output.1);
    let max_w = (output.0 as f32 * 0.94).max(360.0);
    let max_h = (output.1 as f32 * 0.92).max(240.0);
    let base_w = 644.0;
    if base_w * k > max_w {
        k = (max_w / base_w).clamp(0.45, 3.0);
    }

    let pools_data = input.vram.as_ref().map(collect_pool_rows);

    let compute_dims = |k: f32| -> (f32, f32, f32, f32) {
        let pad = 14.0 * k;
        let gutter = 18.0 * k;
        let left_w = 336.0 * k;
        let right_w = base_w * k - 2.0 * pad - gutter - left_w;

        let (_, fps_h) = Canvas::measure(Face::Mono, 30.0 * k, 700, "144");
        let (_, ms_h) = Canvas::measure(Face::Mono, 15.0 * k, 600, "16.7 ms");
        let fg_h = if opts.fg && input.fg_each > 1 {
            let (_, ch) = Canvas::measure(Face::Ui, 10.5 * k, 700, "Real");
            ms_h + 2.0 * k + 3.0 * k + ch + 4.0 * k
        } else {
            ms_h + 2.0 * k
        };
        let kpi_h = fps_h.max(fg_h);
        let (_, lbl_h) = Canvas::measure(Face::Ui, 10.5 * k, 600, "1% Low");
        let (_, val_h) = Canvas::measure(Face::Mono, 13.5 * k, 600, "60 fps");
        let (_, kv_h) = Canvas::measure(Face::Mono, 12.0 * k, 600, "60.0%");

        let mut left_h = kpi_h;
        if opts.graph {
            left_h += 9.0 * k + 46.0 * k;
        }
        left_h += 9.0 * k + (lbl_h + 1.5 * k + val_h);

        // Engineering KV rows: Hitches, Longest, Target Held, Dropped, [divider], Commit,
        // Shared VRAM (if vram), Pipelines, Compiling (if waiting > 0).
        let eng_rows = 4usize; // Hitches, Longest, Target Held, Dropped
        let mut sys_rows = 2usize; // Commit, Pipelines
        if input.vram.is_some() {
            sys_rows += 1; // Shared VRAM
        }
        if input.pipelines[3] > 0 {
            sys_rows += 1; // Compiling
        }
        left_h += 7.0 * k + eng_rows as f32 * (kv_h + 4.0 * k);
        left_h += 4.0 * k + 1.0 + 7.0 * k + sys_rows as f32 * (kv_h + 4.0 * k);

        if opts.vram && (input.gpu_busy.is_some() || input.vram.is_some()) {
            let (_, v_hdr_h) = Canvas::measure(Face::Mono, 12.5 * k, 600, "8.0 / 11.0 GB");
            left_h += 6.0 * k + 1.0 + 8.0 * k + v_hdr_h;
            if let Some(vram) = &input.vram {
                left_h += 6.0 * k + (7.0 * k).max(4.0);
                if vram.over_target {
                    let (_, wh) = Canvas::measure(Face::Ui, 10.5 * k, 600, "VRAM");
                    left_h += 5.0 * k + wh + 4.0 * k;
                }
            }
        }

        let (_, pool_hdr_h) = Canvas::measure(Face::Ui, 11.0 * k, 700, "MEMORY POOLS");
        let (_, pool_row_h) = Canvas::measure(Face::Mono, 11.5 * k, 600, "4.0 GB");
        let pool_count = pools_data.as_ref().map_or(1, |(rows, _, _)| rows.len().max(1));
        let right_h = pool_hdr_h
            + 7.0 * k
            + (6.0 * k).max(4.0)
            + 10.0 * k
            + pool_count as f32 * (pool_row_h + 3.0 * k + (3.5 * k).max(2.5) + 7.0 * k);

        let total_h = pad + 2.0 * k + left_h.max(right_h) + pad;
        (base_w * k, total_h, left_w, right_w)
    };

    let (mut wf, mut hf, mut left_w, mut right_w) = compute_dims(k);
    if hf > max_h {
        k *= (max_h / hf).clamp(0.45, 1.0);
        (wf, hf, left_w, right_w) = compute_dims(k);
    }

    let w = wf.ceil().min(output.0.max(1) as f32) as u32;
    let h = hf.ceil().min(output.1.max(1) as f32) as u32;
    let (wf, hf) = (w as f32, h as f32);
    let pad = 14.0 * k;
    let gutter = 18.0 * k;
    let radius = 10.0 * k;

    let mut c = Canvas::new(w, h);
    paint_glass_backdrop(&mut c, wf, hf, radius, theme, opacity);
    let sa = stripe_alpha(opacity);
    if sa > 0.0 {
        c.fill_top_accent_bar(0.0, 0.0, wf, hf, radius, (2.5 * k).max(2.0), theme.accent, sa);
    }

    // Subtle vertical divider between Left (telemetry) and Right (memory pools).
    let div_x = pad + left_w + gutter * 0.5;
    c.fill_rect(div_x, pad + 4.0 * k, 1.0, hf - 2.0 * pad - 6.0 * k, [255, 255, 255], 0.10);

    // ==================== LEFT COLUMN ====================
    let mut ly = pad + 2.0 * k;
    ly += draw_kpi_header(&mut c, pad, ly, left_w, k, opts, input, theme, strong_shadow);

    if opts.graph {
        ly += 9.0 * k;
        let gh = 46.0 * k;
        c.draw_area_graph(pad, ly, left_w, gh, &input.times, theme.accent, O_HITCH, false);
        if let Some(&max_ms) = input.times.iter().max_by(|a, b| a.total_cmp(b)) {
            let cap = format!("{:.0} ms", max_ms.max(33.3).min(200.0));
            c.text(
                Face::Mono,
                pad + left_w - 5.0 * k,
                ly + 3.0 * k,
                9.5 * k,
                400,
                O_DIM,
                0.85,
                Align::Right,
                strong_shadow,
                &cap,
            );
        }
        ly += gh;
    }

    // 1% Low / 0.1% Low cells
    ly += 9.0 * k;
    let col_gap = 10.0 * k;
    let half_w = (left_w - col_gap) * 0.5;
    let (low1_v, low1_s) = fmt_low(input.stats.lows.map(|l| l[0]));
    let (low01_v, low01_s) = fmt_low(input.stats.lows.map(|l| l[1]));
    let c1_h = draw_metric_cell(
        &mut c,
        pad,
        ly,
        half_w,
        k,
        larp_core::i18n::text("perf.1pct_low"),
        &low1_v,
        &low1_s,
        O_WHITE,
        strong_shadow,
    );
    let c2_h = draw_metric_cell(
        &mut c,
        pad + half_w + col_gap,
        ly,
        half_w,
        k,
        larp_core::i18n::text("perf.01pct_low"),
        &low01_v,
        &low01_s,
        O_WHITE,
        strong_shadow,
    );
    ly += c1_h.max(c2_h) + 7.0 * k;

    let row_gap = 4.0 * k;
    let hitch_col = if input.stats.hitches > 0 { O_HITCH } else { O_DIM };
    ly += draw_kv_row(
        &mut c,
        pad,
        ly,
        left_w,
        k,
        larp_core::i18n::text("perf.hitches"),
        &format!("{}", input.stats.hitches),
        hitch_col,
        strong_shadow,
    ) + row_gap;

    let longest_s = input
        .stats
        .lows
        .map_or_else(|| "--".to_owned(), |[_, _, longest]| fmt_rate_and_time(longest));
    ly += draw_kv_row(
        &mut c,
        pad,
        ly,
        left_w,
        k,
        larp_core::i18n::text("perf.longest"),
        &longest_s,
        O_TEXT,
        strong_shadow,
    ) + row_gap;

    let held_s = match (input.stats.held_30_pct, input.stats.held_60_pct) {
        (Some(p30), Some(p60)) => format!("30: {p30:.0}% · 60: {p60:.0}%"),
        _ => "--".to_owned(),
    };
    ly += draw_kv_row(
        &mut c,
        pad,
        ly,
        left_w,
        k,
        larp_core::i18n::text("perf.target_held"),
        &held_s,
        theme.accent,
        strong_shadow,
    ) + row_gap;

    let drop_col = if input.dropped > 0 { O_AMBER } else { O_DIM };
    ly += draw_kv_row(
        &mut c,
        pad,
        ly,
        left_w,
        k,
        larp_core::i18n::text("perf.dropped"),
        &format!("{}", input.dropped),
        drop_col,
        strong_shadow,
    ) + row_gap;

    ly += 4.0 * k;
    c.fill_rect(pad, ly, left_w, 1.0, [255, 255, 255], 0.10);
    ly += 7.0 * k;

    ly += draw_kv_row(
        &mut c,
        pad,
        ly,
        left_w,
        k,
        "Commit",
        &format!("{:.1} GB", gb(input.commit_bytes)),
        O_WHITE,
        strong_shadow,
    ) + row_gap;

    if let Some(vram) = &input.vram {
        let sh_col = if vram.shared_used > vram.shared_budget { O_AMBER } else { O_TEXT };
        ly += draw_kv_row(
            &mut c,
            pad,
            ly,
            left_w,
            k,
            larp_core::i18n::text("perf.shared"),
            &format!("{:.1} / {:.1} GB", gb(vram.shared_used), gb(vram.shared_budget)),
            sh_col,
            strong_shadow,
        ) + row_gap;
    }

    let [made, loaded, making, waiting] = input.pipelines;
    ly += draw_kv_row(
        &mut c,
        pad,
        ly,
        left_w,
        k,
        larp_core::i18n::text("perf.pipelines"),
        &format!("{}", made + loaded),
        O_WHITE,
        strong_shadow,
    ) + row_gap;

    if waiting > 0 {
        let queued = waiting.saturating_sub(making);
        let detail = larp_core::i18n::format("perf.compiling_detail", &[&making, &queued]);
        ly += draw_kv_row(
            &mut c,
            pad,
            ly,
            left_w,
            k,
            larp_core::i18n::text("perf.compiling"),
            &detail,
            O_AMBER,
            strong_shadow,
        ) + row_gap;
    }

    if opts.vram && (input.gpu_busy.is_some() || input.vram.is_some()) {
        ly += 4.0 * k;
        draw_vram_section(&mut c, pad, ly, left_w, k, input, theme, true, strong_shadow);
    }

    // ==================== RIGHT COLUMN (MEMORY POOLS) ====================
    let rx = pad + left_w + gutter;
    let mut ry = pad + 4.0 * k;
    let hdr_sz = 11.0 * k;
    let (_, hdr_h) = Canvas::measure(Face::Ui, hdr_sz, 700, "MEMORY POOLS");
    c.text(
        Face::Ui,
        rx,
        ry,
        hdr_sz,
        700,
        theme.accent,
        1.0,
        Align::Left,
        strong_shadow,
        "MEMORY POOLS",
    );
    if let Some(vram) = &input.vram {
        let tot = format!("{:.1} / {:.1} GB", gb(vram.used), gb(vram.budget));
        c.text(
            Face::Mono,
            rx + right_w,
            ry,
            11.0 * k,
            600,
            O_LABEL,
            1.0,
            Align::Right,
            strong_shadow,
            &tot,
        );
    }
    ry += hdr_h + 7.0 * k;

    if let (Some(vram), Some((rows, stacked, scale))) = (&input.vram, &pools_data) {
        let stacked_h = (6.0 * k).max(4.0);
        let budget_mark = (vram.budget > 0 && vram.budget <= *scale)
            .then_some((vram.budget as f64 / *scale as f64) as f32);
        c.draw_stacked_bar(rx, ry, right_w, stacked_h, stacked, budget_mark);
        ry += stacked_h + 10.0 * k;

        let name_sz = 11.5 * k;
        let val_sz = 11.5 * k;
        let bar_h = (3.5 * k).max(2.5);
        for (name, bytes, col) in rows {
            let val = size_label(*bytes);
            let (vw, vh) = Canvas::measure(Face::Mono, val_sz, 600, &val);
            let dot_r = (3.0 * k).max(2.0);
            let max_name_w = (right_w - vw - dot_r * 2.0 - 12.0 * k).max(24.0 * k);
            let label = fit_text(Face::Ui, name_sz, 400, name, max_name_w);
            let (_, nh) = Canvas::measure(Face::Ui, name_sz, 400, &label);
            let row_h = nh.max(vh);

            c.fill_circle(rx + dot_r, ry + row_h * 0.5, dot_r, *col, 0.96);
            let text_col = if *col == POOL_UNNAMED { O_LABEL } else { O_TEXT };
            c.text(
                Face::Ui,
                rx + dot_r * 2.0 + 6.0 * k,
                ry + (row_h - nh) * 0.5,
                name_sz,
                400,
                text_col,
                1.0,
                Align::Left,
                strong_shadow,
                &label,
            );
            c.text(
                Face::Mono,
                rx + right_w,
                ry + (row_h - vh) * 0.5,
                val_sz,
                600,
                O_WHITE,
                1.0,
                Align::Right,
                strong_shadow,
                &val,
            );
            ry += row_h + 3.0 * k;

            let frac = (*bytes as f64 / (*scale).max(1) as f64) as f32;
            c.draw_progress_bar(rx, ry, right_w, bar_h, frac, *col, None, false);
            ry += bar_h + 7.0 * k;
        }
    } else {
        c.text(
            Face::Ui,
            rx,
            ry + 8.0 * k,
            11.5 * k,
            400,
            O_DIM,
            1.0,
            Align::Left,
            strong_shadow,
            "--",
        );
    }

    c
}
