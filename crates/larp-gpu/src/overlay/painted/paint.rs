// Ported from the author's own panels for VIctory and Darner (their `hud.rs`): the palette.
//! What a painted panel is drawn from: the figures of the moment ([`Snapshot`]) and the palette.

/// The figures a painted panel is drawn from, taken every half second.
#[derive(Clone)]
pub(super) struct Snapshot {
    /// The title's frame rate, its frame time, the 1 % low's rate, and the 0.1 % low's rate
    /// (once at least 1000 frames are recorded).
    pub(super) fps: f64,
    pub(super) frame_ms: f64,
    pub(super) low1_fps: f64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) low01_fps: Option<f64>,
    /// Frame generation: frames shown for each of the title's (0: off), and whether it is AMD's.
    pub(super) generation: (u32, bool),
    /// The frames a second the screen shows (generated ones included).
    pub(super) screen_fps: f64,
    /// Whether any frame counts yet (until then the figures show "--").
    pub(super) counted: bool,
    pub(super) height: u32,
}

// Palette (sRGB 0..255), matching Battlemage Unified obsidian + dynamic theme accent.
pub(super) const O_WHITE: [u8; 3] = [248, 250, 252];
pub(super) const O_LABEL: [u8; 3] = [148, 163, 184];
pub(super) const O_SEP: [u8; 3] = [100, 116, 139];
pub(super) const O_FG: [u8; 3] = [52, 211, 153];

/// Active theme accent RGB derived dynamically from `panels::colour()`.
pub(super) fn accent() -> [u8; 3] {
    super::super::panels::colour().accent
}
