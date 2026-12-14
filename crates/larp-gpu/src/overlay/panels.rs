//! How the performance panels look, from the settings menu (live) or the
//! start (`LARP_PANEL_*`, set by `larp run` from the menu's file): the corner
//! the small and medium panels sit in, how dark the shade behind the panels
//! is, and which of their parts show.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

/// A part of the panels that can be hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The 1% low detail after the frame rate and frame time (minimal).
    SmallDetail = 0,
    /// The frame-time sparkline graph (normal / dev).
    Graph = 1,
    /// GPU % and VRAM usage rows (normal / dev).
    Vram = 2,
    /// Frame-generation detail line (normal / dev).
    Fg = 3,
}

/// Each part's key in the menu's file.
pub const PARTS: [(Part, &str); 4] = [
    (Part::SmallDetail, "panel_small_detail"),
    (Part::Graph, "panel_graph"),
    (Part::Vram, "panel_vram"),
    (Part::Fg, "panel_fg"),
];

const UNREAD: u32 = u32::MAX;
/// The hidden parts, a bit each ([`UNREAD`] until the start was read).
static HIDDEN: AtomicU32 = AtomicU32::new(UNREAD);
/// The corner: bit 0 the right side, bit 1 the bottom (`u8::MAX` unread).
static CORNER: AtomicU8 = AtomicU8::new(u8::MAX);
/// The shade's strength in percent (`u8::MAX` unread).
static OPACITY: AtomicU8 = AtomicU8::new(u8::MAX);
/// Sentinel stored in [`COLOUR`] when `"auto"` (or a removed legacy key) is active,
/// resolving dynamically from the host GPU vendor on read.
const AUTO: u8 = u8::MAX - 1;
/// The background's colour: an index into [`COLOURS`], [`AUTO`], or `u8::MAX` (unread).
static COLOUR: AtomicU8 = AtomicU8::new(u8::MAX);

/// Active overlay / menu theme derived from [`COLOURS`] and [`ACCENTS`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub key: &'static str,
    pub background: [[f32; 3]; 4],
    pub accent: [u8; 3],
}

/// The background's concrete colours by their keys in the menu's file; each at
/// its corners (top left, top right, bottom left, bottom right): a little lighter at the top right.
pub const COLOURS: [(&str, [[f32; 3]; 4]); 4] = [
    ("cobalt", [[8.0, 12.0, 20.0], [18.0, 36.0, 62.0], [6.0, 9.0, 16.0], [12.0, 22.0, 40.0]]),
    ("emerald", [[11.0, 22.0, 32.0], [20.0, 56.0, 52.0], [8.0, 16.0, 26.0], [16.0, 42.0, 40.0]]),
    ("crimson", [[14.0, 10.0, 12.0], [48.0, 16.0, 26.0], [10.0, 7.0, 9.0], [30.0, 12.0, 18.0]]),
    ("graphite", [[38.0, 40.0, 44.0], [62.0, 65.0, 70.0], [30.0, 32.0, 35.0], [44.0, 46.0, 50.0]]),
];

/// Dynamic accent RGB paired 1:1 with [`COLOURS`].
pub const ACCENTS: [(&str, [u8; 3]); 4] = [
    ("cobalt", [56, 189, 248]),    // #38BDF8 Arc Cobalt
    ("emerald", [52, 211, 153]),   // #34D399 Emerald
    ("crimson", [244, 63, 94]),    // #F43F5E Radeon Crimson
    ("graphite", [148, 163, 184]), // #94A3B8 Slate
];

const VENDOR_AMD: u32 = 0x1002;
const VENDOR_NVIDIA: u32 = 0x10de;

/// Resolves `"auto"` to an index in [`COLOURS`] from the active GPU vendor:
/// Intel -> `cobalt`, AMD -> `crimson`, NVIDIA -> `emerald`, unknown -> `graphite`.
fn auto_index_for(is_intel: bool, is_amd: bool, vendor: u32) -> usize {
    if is_intel || vendor == crate::host::INTEL {
        0 // cobalt
    } else if is_amd {
        2 // crimson
    } else if vendor == VENDOR_NVIDIA {
        1 // emerald
    } else {
        3 // graphite
    }
}

fn active_auto_index() -> usize {
    let vendor = crate::host::host_vendor();
    let is_intel = crate::host::is_intel() || crate::host::is_intel_vendor();
    let is_amd = crate::host::host_if_initialized().map_or(vendor == VENDOR_AMD, |h| h.is_amd());
    auto_index_for(is_intel, is_amd, vendor)
}

fn colour_slot_of(value: &str) -> u8 {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return AUTO;
    }
    COLOURS.iter().position(|c| c.0 == trimmed).map_or(AUTO, |idx| idx as u8)
}

/// Accent RGB for a named `panel_color` key (`"auto"` and removed legacy keys resolve by GPU vendor).
pub fn accent_for(key: &str) -> [u8; 3] {
    let key = key.trim();
    ACCENTS
        .iter()
        .find(|(k, _)| *k == key)
        .map_or_else(|| ACCENTS[active_auto_index()].1, |(_, rgb)| *rgb)
}

fn colour_index() -> usize {
    let mut slot = COLOUR.load(Ordering::Relaxed);
    if slot == u8::MAX {
        let wanted = var("panel_color").unwrap_or_default();
        slot = colour_slot_of(&wanted);
        COLOUR.store(slot, Ordering::Relaxed);
    }
    if slot == AUTO {
        active_auto_index()
    } else {
        usize::from(slot).min(COLOURS.len() - 1)
    }
}

/// The active theme (key, corner background gradient, and accent RGB).
pub fn colour() -> Theme {
    let idx = colour_index();
    let (key, background) = COLOURS[idx];
    Theme { key, background, accent: ACCENTS[idx].1 }
}

/// The active theme accent RGB.
pub fn accent() -> [u8; 3] {
    colour().accent
}

/// The background's colour at its corners.
pub fn background() -> [[f32; 3]; 4] {
    colour().background
}


fn var(key: &str) -> Option<String> {
    std::env::var(format!("LARP_{}", key.to_ascii_uppercase())).ok().filter(|v| !v.trim().is_empty())
}

fn corner_of(value: &str) -> u8 {
    match value.trim() {
        "top-right" | "right" => 1,
        "bottom-left" => 2,
        "bottom-right" => 3,
        _ => 0,
    }
}

fn opacity_of(value: &str) -> u8 {
    value.trim().parse::<u32>().map_or(50, |p| p.min(100) as u8)
}

fn off(value: &str) -> bool {
    matches!(value.trim(), "0" | "off" | "false")
}

fn hidden() -> u32 {
    let h = HIDDEN.load(Ordering::Acquire);
    if h != UNREAD {
        return h;
    }
    // Only the legacy `LARP_PANEL_SMALL_DETAIL` env var is read from the environment;
    // newer toggles (`panel_graph`, `panel_vram`, `panel_fg`) live strictly in `menu_style.ini`.
    let read = match var("panel_small_detail") {
        Some(v) if off(&v) => 1u32 << Part::SmallDetail as u32,
        _ => 0,
    };
    let _ = HIDDEN.compare_exchange(UNREAD, read, Ordering::AcqRel, Ordering::Acquire);
    HIDDEN.load(Ordering::Acquire)
}

/// Whether `part` shows.
pub fn shows(part: Part) -> bool {
    hidden() & 1 << part as u32 == 0
}

/// The corner: whether it is on the right, and whether at the bottom.
pub fn sides() -> (bool, bool) {
    let mut c = CORNER.load(Ordering::Relaxed);
    if c == u8::MAX {
        c = corner_of(&var("panel_corner").unwrap_or_default());
        CORNER.store(c, Ordering::Relaxed);
    }
    (c & 1 != 0, c & 2 != 0)
}

/// The shade's strength behind the panels, 0 to 1.
pub fn opacity() -> f32 {
    let mut p = OPACITY.load(Ordering::Relaxed);
    if p == u8::MAX {
        p = var("panel_opacity").map_or(50, |v| opacity_of(&v));
        OPACITY.store(p, Ordering::Relaxed);
    }
    f32::from(p) / 100.0
}

/// The panels' size and their letters' size, in percent (`u8::MAX` unread).
static SCALE: AtomicU8 = AtomicU8::new(u8::MAX);

fn percent(at: &AtomicU8, key: &str) -> f32 {
    let mut p = at.load(Ordering::Relaxed);
    if p == u8::MAX {
        p = var(key).and_then(|v| v.trim().parse::<u32>().ok()).map_or(100, |v| v.clamp(50, 200) as u8);
        at.store(p, Ordering::Relaxed);
    }
    f32::from(p) / 100.0
}

/// How much larger (or smaller) the panels are drawn than their own size.
pub fn scale() -> f32 {
    percent(&SCALE, "panel_scale")
}

/// Monotonic revision bumped whenever any live overlay style/visibility option changes.
static STYLE_REV: AtomicU64 = AtomicU64::new(0);

/// Current overlay style revision (used to trigger immediate HUD repaints on F10 changes).
pub(crate) fn revision() -> u64 {
    STYLE_REV.load(Ordering::Acquire)
}

/// Sets an option of the panels by its key in the menu's file, at once.
/// False if the key is not one of theirs.
pub fn set(key: &str, value: &str) -> bool {
    match key {
        "panel_corner" => CORNER.store(corner_of(value), Ordering::Relaxed),
        "panel_opacity" => OPACITY.store(opacity_of(value), Ordering::Relaxed),
        "panel_scale" => SCALE.store(value.trim().parse::<u32>().map_or(100, |v| v.clamp(50, 200)) as u8, Ordering::Relaxed),
        "panel_color" => COLOUR.store(colour_slot_of(value), Ordering::Relaxed),
        _ => {
            let Some(&(part, _)) = PARTS.iter().find(|(_, k)| *k == key) else { return false };
            let bit = 1u32 << part as u32;
            let _ = hidden();
            if off(value) {
                HIDDEN.fetch_or(bit, Ordering::AcqRel);
            } else {
                HIDDEN.fetch_and(!bit, Ordering::AcqRel);
            }
        }
    }
    STYLE_REV.fetch_add(1, Ordering::Release);
    true
}

/// Where a box `(w, h)` goes in an output `(width, height)`: in the corner,
/// `margin` from its edges (at the edge where it does not fit).
pub(crate) fn place((w, h): (u32, u32), (width, height): (u32, u32), margin: u32) -> (u32, u32) {
    let (right, bottom) = sides();
    let (room_x, room_y) = (width.saturating_sub(w), height.saturating_sub(h));
    let x = if right { room_x.saturating_sub(margin) } else { margin.min(room_x) };
    let y = if bottom { room_y.saturating_sub(margin) } else { margin.min(room_y) };
    (x, y)
}

/// Where a horizontal bar `(w, h)` goes in an output `(width, height)`: centered horizontally,
/// docked at the top edge (when corner is Top-Left/Top-Right) or bottom edge (when corner is
/// Bottom-Left/Bottom-Right).
pub(crate) fn place_bar((w, h): (u32, u32), (width, height): (u32, u32), margin: u32) -> (u32, u32) {
    let (_, bottom) = sides();
    let x = width.saturating_sub(w) / 2;
    let room_y = height.saturating_sub(h);
    let y = if bottom { room_y.saturating_sub(margin) } else { margin.min(room_y) };
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_have_four_palettes_with_matching_accents() {
        assert_eq!(COLOURS.len(), 4);
        assert_eq!(COLOURS.len(), ACCENTS.len());
        let expected_keys = ["cobalt", "emerald", "crimson", "graphite"];
        for (idx, (key, _)) in COLOURS.iter().enumerate() {
            assert_eq!(*key, expected_keys[idx]);
            assert_eq!(ACCENTS[idx].0, *key, "COLOURS and ACCENTS must align at {idx}");
        }
        assert_eq!(accent_for("cobalt"), [0x38, 0xBD, 0xF8]);
        assert_eq!(accent_for("emerald"), [0x34, 0xD3, 0x99]);
        assert_eq!(accent_for("crimson"), [0xF4, 0x3F, 0x5E]);
        assert_eq!(accent_for("graphite"), [0x94, 0xA3, 0xB8]);
    }

    #[test]
    fn auto_resolution_matches_gpu_vendor_and_legacy_keys_fall_back_cleanly() {
        // Pure GPU vendor resolution.
        assert_eq!(COLOURS[auto_index_for(true, false, crate::host::INTEL)].0, "cobalt");
        assert_eq!(COLOURS[auto_index_for(false, false, crate::host::INTEL)].0, "cobalt");
        assert_eq!(COLOURS[auto_index_for(false, true, VENDOR_AMD)].0, "crimson");
        assert_eq!(COLOURS[auto_index_for(false, false, VENDOR_NVIDIA)].0, "emerald");
        assert_eq!(COLOURS[auto_index_for(false, false, 0)].0, "graphite");
        assert_eq!(COLOURS[auto_index_for(false, false, 0x1414)].0, "graphite");
        // DXVK reporting NVIDIA with AMD's PCI vendor ID must not force crimson when !is_amd.
        assert_eq!(COLOURS[auto_index_for(false, false, VENDOR_AMD)].0, "graphite");

        // Slot mapping for all 5 supported keys and every removed legacy key.
        assert_eq!(colour_slot_of("cobalt"), 0);
        assert_eq!(colour_slot_of("emerald"), 1);
        assert_eq!(colour_slot_of("crimson"), 2);
        assert_eq!(colour_slot_of("graphite"), 3);
        assert_eq!(colour_slot_of("auto"), AUTO);
        assert_eq!(colour_slot_of("AUTO"), AUTO);
        assert_eq!(colour_slot_of(""), AUTO);
        for legacy in ["black", "plum", "brown", "navy", "petrol", "forest", "wine", "violet", "midnight"] {
            assert_eq!(colour_slot_of(legacy), AUTO, "legacy key {legacy:?} must map to AUTO");
        }

        // Live set() + colour() round-trip across concrete keys, auto, and legacy keys.
        let prev = COLOUR.load(Ordering::Relaxed);
        for key in ["cobalt", "emerald", "crimson", "graphite"] {
            assert!(set("panel_color", key));
            assert_eq!(colour().key, key);
            assert_eq!(colour().accent, accent_for(key));
        }
        let expected_auto = COLOURS[active_auto_index()].0;
        for key in ["auto", "black", "plum", "midnight"] {
            assert!(set("panel_color", key));
            assert_eq!(colour().key, expected_auto, "{key:?} should resolve to active GPU auto palette");
        }
        COLOUR.store(prev, Ordering::Relaxed);
    }

    #[test]
    fn panel_part_toggles_update_visibility_without_env_vars() {
        for (part, key) in PARTS {
            let prev = shows(part);
            assert!(set(key, "0"));
            assert!(!shows(part), "{key} should hide {part:?}");
            assert!(set(key, "1"));
            assert!(shows(part), "{key} should show {part:?}");
            let _ = set(key, if prev { "1" } else { "0" });
        }
        assert!(!set("panel_unknown_flag", "0"));
    }

    #[test]
    fn bar_placement_centers_horizontally_on_top_or_bottom_edge() {
        let prev = CORNER.load(Ordering::Relaxed);
        for (corner, expect_bottom) in [
            ("top-left", false),
            ("top-right", false),
            ("bottom-left", true),
            ("bottom-right", true),
        ] {
            assert!(set("panel_corner", corner));
            let (x, y) = place_bar((800, 34), (1920, 1080), 16);
            assert_eq!(x, (1920 - 800) / 2, "corner={corner}");
            assert_eq!(y, if expect_bottom { 1080 - 34 - 16 } else { 16 }, "corner={corner}");
        }
        CORNER.store(prev, Ordering::Relaxed);
    }
}
