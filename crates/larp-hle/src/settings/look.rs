//! The redesigned `F10` in-game settings menu: a 3-zone obsidian-glass
//! interface built on a 1920 × 1080 reference canvas with embedded `Open Sans`
//! and `JetBrains Mono` typography (plus automatic CJK fallback).
//!
//! - Top header bar: `BATTLEMAGE UNIFIED` branding and live mini telemetry pill
//!   (active console profile + live FPS & VRAM when available).
//! - Left vertical sidebar: every category listed vertically with zero
//!   horizontal clipping, active accent bar, and per-category modified counts.
//! - Center settings list: generous rounded dark-glass row cards with drawn
//!   toggle switches, segmented pills, progress sliders, and built-in shared
//!   AAA quality presets (`Low` / `Medium` / `High` / `Ultra`).
//! - Right inspector panel: wrapped description, color-coded effect badge
//!   (`Immediately` / `Frame Reset` / `Next Launch`), Current vs Default card,
//!   and an elevated choice picker modal when `Enter` opens selection.
//! - Bottom footer legend: keyboard & gamepad hints (`Q / E` or `LB / RB`
//!   switches sidebar category; `Left / Right` always adjusts the selected row;
//!   `M` toggles the classic text panel).
//!
//! Painted on the CPU with GDI into an output-sized RGBA buffer only when
//! state changes, then blended over SDR or HDR10 frames by `larp_gpu::overlay`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use larp_game::settings::{
    LAYOUT, Page, QUALITY_PRESETS, UNTESTED_TABS, When, default_start_index, is_unused_by_title,
    untested_tab,
};

use crate::modules::gameinput::mouse;

use super::State;
use super::menu::{
    self, BACK, CONFIRM, DOWN, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, STYLE, UP,
};

/// Element currently hovered by the mouse cursor in the modern sidebar look.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum HoverTarget {
    Sidebar(usize),
    Row(usize),
    Choice(usize),
}

/// Where the cursor is in the modern sidebar F10 look.
#[derive(Default)]
pub(super) struct Place {
    tab: usize,
    /// Per tab: the row picked (an index into the tab's rows).
    row: Vec<usize>,
    /// Per tab, the list's vertical offset in the 1920 × 1080 reference layout.
    scroll: Vec<f32>,
    /// Asking whether to reset the tab's options to their defaults.
    ask_reset: bool,
    /// Choosing a value of the row from its list (Enter opened it): the
    /// value the cursor is on.
    pub(super) choosing: Option<usize>,
    /// Element currently hovered by the mouse cursor (cleared on keyboard/pad nav).
    pub(super) hover: Option<HoverTarget>,
    /// The last input came from a pad: its buttons are shown at the foot.
    pub(super) pad: bool,
}

/// A row of a tab: an option (index into `State::opts`), a quality preset, or a menu action.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Item {
    /// Shared AAA quality preset (`Low` / `Medium` / `High` / `Ultra`).
    QualityPreset,
    Opt(usize),
    Style,
    Console,
    See,
    /// The size of the F10 look's text.
    Text,
    /// NVIDIA's shader heap.
    Heap,
    /// One of `super::extra::STARTS`.
    Start(usize),
    /// Writes every F10 setting to a shareable `.ini` (`super::share`).
    Export,
    /// Reads such a file, chosen in a dialog, and applies it.
    Import,
    /// The recommended settings for this PC, reviewed before anything changes
    /// (`super::recommend`).
    Recommend,
    /// Starts the game again (two presses).
    Restart,
    /// Keyboard driving.
    KeyboardDriving,
}

struct Section {
    title: &'static str,
    items: Vec<Item>,
}

struct Tab {
    name: &'static str,
    sections: Vec<Section>,
    untested: bool,
}

/// The tabs with all live options (excluding the 5 dead `UNUSED_BY_TITLE_KEYS`).
fn tabs(s: &State) -> Vec<Tab> {
    let find = |key: &str| {
        if is_unused_by_title(key) {
            return None;
        }
        s.opts.iter().position(|o| o.def.key == key)
    };
    let mut placed = vec![false; s.opts.len()];
    let mut tabs: Vec<Tab> = LAYOUT
        .iter()
        .map(|(name, sections)| Tab {
            name,
            untested: false,
            sections: sections
                .iter()
                .map(|(title, keys)| Section {
                    title,
                    items: keys
                        .iter()
                        .filter_map(|&k| {
                            if k == "*style" {
                                return Some(Item::Style);
                            }
                            if k == "*see" {
                                return Some(Item::See);
                            }
                            if k == "*text" {
                                return Some(Item::Text);
                            }
                            if k == "*heap" {
                                return Some(Item::Heap);
                            }
                            if k == "*recommend" {
                                return Some(Item::Recommend);
                            }
                            if k == "*restart" {
                                return Some(Item::Restart);
                            }
                            if k == "*export" {
                                return Some(Item::Export);
                            }
                            if k == "*import" {
                                return Some(Item::Import);
                            }
                            if k == "*keyboard_driving" {
                                return Some(Item::KeyboardDriving);
                            }
                            if let Some(key) = k.strip_prefix('+') {
                                return super::extra::start(key).map(Item::Start);
                            }
                            if k == "*console" {
                                return Some(Item::Console);
                            }
                            let o = find(k).filter(|&o| s.opts[o].def.page == Page::Picture)?;
                            placed[o] = true;
                            Some(Item::Opt(o))
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();

    // Built-in AAA quality preset row at the top of the Display tab.
    if let Some(display) = tabs.first_mut() {
        display.sections.insert(
            0,
            Section {
                title: "look.preset.section",
                items: vec![Item::QualityPreset],
            },
        );
    }

    // Tested options this layout does not name: under "Other" in the first tab.
    let other: Vec<Item> = (0..s.opts.len())
        .filter(|&o| {
            !placed[o]
                && s.opts[o].def.page == Page::Picture
                && !is_unused_by_title(s.opts[o].def.key)
        })
        .map(Item::Opt)
        .collect();
    if let Some(display) = tabs.first_mut() {
        display.sections.push(Section { title: "look.section.other", items: other });
    }

    let mut untested: Vec<Vec<Item>> = vec![Vec::new(); UNTESTED_TABS.len()];
    for (o, opt) in s.opts.iter().enumerate() {
        if opt.def.page == Page::Untested && !is_unused_by_title(opt.def.key) {
            untested[untested_tab(opt.def.key)].push(Item::Opt(o));
        }
    }
    for (idx, (name, items)) in UNTESTED_TABS.iter().zip(untested).enumerate() {
        let mut sections = Vec::new();
        // Also expose the AAA Quality Preset at the top of the Quality tab.
        if idx == 0 {
            sections.push(Section {
                title: "look.preset.section",
                items: vec![Item::QualityPreset],
            });
        }
        sections.push(Section { title: "look.section.untested", items });
        tabs.push(Tab { name, sections, untested: true });
    }
    for t in &mut tabs {
        t.sections.retain(|sec| !sec.items.is_empty());
    }
    tabs.retain(|t| !t.sections.is_empty());
    tabs
}

fn rows(tab: &Tab) -> Vec<Item> {
    tab.sections.iter().flat_map(|s| s.items.iter().copied()).collect()
}

fn t(key: &str) -> &str {
    larp_core::i18n::text(key)
}

/// Whether `item` currently differs from its default value.
fn item_modified(s: &State, item: Item) -> bool {
    match item {
        Item::QualityPreset => super::extra::active_quality_preset(s).is_some(),
        Item::Opt(o) => s.opts[o].env.is_none() && s.opts[o].wanted.is_some(),
        Item::Style => menu::classic(s),
        Item::See => menu::see(s) != menu::SEE_DEFAULT,
        Item::Text => text_size(s).0 != TEXTS[0].0,
        Item::Heap => super::extra::asked().is_some(),
        Item::Start(i) => {
            let def = &super::extra::STARTS[i];
            if def.key == "graphics_preset" {
                super::extra::performance_backup_available(s)
            } else {
                !super::extra::fixed(i) && super::extra::current(s, i) != default_start_index(def)
            }
        }
        Item::Console => {
            let chosen = menu::series_s(s);
            let running = crate::console::current() == crate::console::Console::SeriesS;
            !menu::console_fixed() && chosen != running
        }
        Item::KeyboardDriving => mouse::keyboard_driving_wanted(),
        Item::Export | Item::Import | Item::Recommend | Item::Restart => false,
    }
}

/// Count of non-default settings in a tab (for the sidebar modified-count badge).
fn tab_modified_count(s: &State, tab: &Tab) -> usize {
    tab.sections
        .iter()
        .flat_map(|sec| sec.items.iter().copied())
        .filter(|&item| !matches!(item, Item::QualityPreset) && item_modified(s, item))
        .count()
}

/// How many values a row has and the index of the one it has, in the order
/// the picker lists them; none for a row whose value is not chosen here.
fn values_of(s: &State, item: &Item) -> Option<(usize, usize)> {
    match *item {
        Item::QualityPreset => {
            Some((QUALITY_PRESETS.len(), super::extra::active_quality_preset(s).unwrap_or(2)))
        }
        Item::Opt(o) if s.opts[o].env.is_none() => {
            Some((s.opts[o].def.choices.len() + 1, menu::index(s.opts[o].wanted)))
        }
        Item::Style => Some((2, usize::from(menu::classic(s)))),
        Item::Text => {
            Some((TEXTS.len(), TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0)))
        }
        Item::Heap => {
            let now = super::extra::asked().or(super::extra::heap().flatten());
            Some((
                super::extra::HEAPS.len(),
                super::extra::HEAPS.iter().position(|&mb| Some(mb) == now).unwrap_or(0),
            ))
        }
        Item::Start(i) if !super::extra::fixed(i) => {
            Some((super::extra::STARTS[i].values.len(), super::extra::current(s, i)))
        }
        Item::See => {
            Some((menu::SEES.len(), menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(0)))
        }
        Item::Console if !menu::console_fixed() => Some((2, usize::from(menu::series_s(s)))),
        Item::KeyboardDriving => Some((2, usize::from(mouse::keyboard_driving_wanted()))),
        _ => None,
    }
}

/// The row given its value `to`, an index as [`values_of`] counts.
fn set_to(s: &mut State, item: Item, to: usize) {
    match item {
        Item::QualityPreset => {
            super::extra::apply_quality_preset(s, to);
        }
        Item::Opt(o) => {
            if menu::index(s.opts[o].wanted) != to {
                menu::change(s, o, menu::pick(to));
            }
        }
        Item::Style => {
            if (to == 1) != menu::classic(s) {
                menu::switch_style(s);
            }
        }
        Item::Text => menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0)),
        Item::Heap => {
            let mb = super::extra::HEAPS[to];
            let now = super::extra::asked().or(super::extra::heap().flatten());
            if Some(mb) != now && !super::extra::set_heap(mb) {
                s.menu.note = Some(t("look.heap.refused").to_owned());
            }
        }
        Item::Start(i) => {
            if super::extra::current(s, i) != to {
                super::extra::set(s, i, to);
            }
        }
        Item::See => menu::set_see(s, menu::SEES[to]),
        Item::Console => {
            if (to == 1) != menu::series_s(s) {
                menu::switch_console(s);
            }
        }
        Item::KeyboardDriving => menu::set_keyboard_driving(s, to != 0),
        Item::Restart | Item::Export | Item::Import | Item::Recommend => {}
    }
}

/// The modern sidebar F10 look's input handler:
/// - `PREV_PAGE` / `NEXT_PAGE` (`Q`/`E`, `LB`/`RB`) switch the vertical sidebar category.
/// - `UP` / `DOWN` move rows in the active category.
/// - `LEFT` / `RIGHT` ALWAYS step the selected row's value.
/// - `M` (`STYLE`) switches to the classic fallback panel.
pub(super) fn act_on(s: &mut State, act: u32) {
    let tabs = tabs(s);
    let n = tabs.len();
    if n == 0 {
        return;
    }
    s.menu.look.row.resize(n, 0);
    s.menu.look.tab = s.menu.look.tab.min(n - 1);
    let tab = s.menu.look.tab;
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row[tab].min(list.len().saturating_sub(1));
    let armed = s.menu.note.as_deref() == Some(t("look.restart.again"));
    s.menu.note = None;

    // Reset the tab? Yes or no, nothing else.
    if s.menu.look.ask_reset {
        if act & CONFIRM != 0 {
            for item in &list {
                if let Item::Opt(o) = *item
                    && s.opts[o].env.is_none()
                {
                    menu::change(s, o, None);
                }
            }
            s.menu.look.ask_reset = false;
        } else if act & BACK != 0 {
            s.menu.look.ask_reset = false;
        }
        return;
    }

    // Choosing from the row's list modal: up and down move, Enter takes, Back leaves.
    if let Some(k) = s.menu.look.choosing {
        let Some((count, _)) = list.get(at).and_then(|i| values_of(s, i)) else {
            s.menu.look.choosing = None;
            return;
        };
        if act & UP != 0 {
            s.menu.look.choosing = Some((k + count - 1) % count);
        } else if act & DOWN != 0 {
            s.menu.look.choosing = Some((k + 1) % count);
        } else if act & CONFIRM != 0 {
            s.menu.look.choosing = None;
            set_to(s, list[at], k);
        } else if act & BACK != 0 {
            s.menu.look.choosing = None;
        }
        return;
    }

    if act & STYLE != 0 {
        menu::switch_style(s);
        return;
    }

    if act & UP != 0 {
        if !list.is_empty() {
            s.menu.look.row[tab] = (at + list.len() - 1) % list.len();
        }
    } else if act & DOWN != 0 {
        if !list.is_empty() {
            s.menu.look.row[tab] = (at + 1) % list.len();
        }
    } else if act & PREV_PAGE != 0 {
        s.menu.look.tab = (tab + n - 1) % n;
    } else if act & NEXT_PAGE != 0 {
        s.menu.look.tab = (tab + 1) % n;
    } else if act & RESET_ALL != 0 {
        s.menu.look.ask_reset = true;
    } else if act & CONFIRM != 0
        && let Some((count, now)) = list.get(at).and_then(|i| values_of(s, i))
        && count > 2
    {
        s.menu.look.choosing = Some(now);
    } else if act & (LEFT | RIGHT | CONFIRM | RESET) != 0 {
        let back = act & LEFT != 0;
        match list.get(at) {
            Some(Item::QualityPreset) => {
                if act & RESET != 0 {
                    super::extra::reset_quality_preset(s);
                } else {
                    let count = QUALITY_PRESETS.len();
                    let next = match super::extra::active_quality_preset(s) {
                        Some(idx) => {
                            if back {
                                (idx + count - 1) % count
                            } else {
                                (idx + 1) % count
                            }
                        }
                        None => {
                            if back {
                                count - 1
                            } else {
                                0
                            }
                        }
                    };
                    super::extra::apply_quality_preset(s, next);
                }
            }
            Some(Item::Export) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::export(s));
                }
            }
            Some(Item::Import) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::start_import(s));
                }
            }
            Some(Item::Recommend) => {
                if act & CONFIRM != 0 {
                    super::recommend::open(s, false);
                }
            }
            Some(Item::Restart) => {
                if act & CONFIRM != 0 {
                    if !armed {
                        s.menu.note = Some(t("look.restart.again").to_owned());
                    } else if !super::extra::restart() {
                        s.menu.note = Some(t("look.restart.failed").to_owned());
                    }
                }
            }
            Some(Item::Style) => {
                if act & RESET == 0 || menu::classic(s) {
                    menu::switch_style(s);
                }
            }
            Some(Item::Text) => {
                let now = TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0);
                let count = TEXTS.len();
                let to = if act & RESET != 0 {
                    0
                } else if back {
                    (now + count - 1) % count
                } else {
                    (now + 1) % count
                };
                menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0));
            }
            Some(Item::Heap) => {
                if act & RESET == 0 {
                    let now = super::extra::asked().or(super::extra::heap().flatten());
                    let to = match now {
                        Some(1024) if !back => 2048,
                        Some(2048) if back => 1024,
                        Some(mb @ (1024 | 2048)) => mb,
                        _ => {
                            if back {
                                2048
                            } else {
                                1024
                            }
                        }
                    };
                    if Some(to) != now && !super::extra::set_heap(to) {
                        s.menu.note = Some(t("look.heap.refused").to_owned());
                    }
                }
            }
            Some(&Item::Start(i)) if super::extra::STARTS[i].key == "graphics_preset" => {
                if act & CONFIRM != 0 {
                    super::extra::toggle_performance_preset(s);
                } else if act & RIGHT != 0 {
                    super::extra::apply_performance_preset(s);
                } else if act & (RESET | LEFT) != 0 {
                    super::extra::restore_performance_preset(s);
                }
            }
            Some(&Item::Start(i)) if super::extra::fixed(i) => {
                s.menu.note = Some(t("look.start.fixed").to_owned());
            }
            Some(&Item::Start(i)) => {
                let def = &super::extra::STARTS[i];
                let count = def.values.len();
                let now = super::extra::current(s, i);
                let to = if act & RESET != 0 {
                    default_start_index(def)
                } else if back {
                    (now + count - 1) % count
                } else {
                    (now + 1) % count
                };
                super::extra::set(s, i, to);
            }
            Some(Item::See) => {
                let now = menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(2);
                let count = menu::SEES.len();
                let to = if act & RESET != 0 {
                    menu::SEE_DEFAULT
                } else {
                    menu::SEES[if back { (now + count - 1) % count } else { (now + 1) % count }]
                };
                menu::set_see(s, to);
            }
            Some(Item::Console) if menu::console_fixed() => {
                s.menu.note = Some(t("look.console.cli").to_owned());
            }
            Some(Item::Console) => {
                if act & RESET == 0 || menu::series_s(s) {
                    menu::switch_console(s);
                }
            }
            Some(Item::KeyboardDriving) => {
                let now = usize::from(mouse::keyboard_driving_wanted());
                let to = if act & RESET != 0 { 0 } else { 1 - now };
                if to != now {
                    menu::set_keyboard_driving(s, to != 0);
                }
            }
            Some(&Item::Opt(o)) => match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
                Some(var) => {
                    s.menu.note = Some(larp_core::i18n::format("menu.note.fixed_by_env", &[&var]))
                }
                None if act & RESET != 0 => menu::change(s, o, None),
                None => {
                    let count = s.opts[o].def.choices.len() + 1;
                    let now = menu::index(s.opts[o].wanted);
                    let next = if back { (now + count - 1) % count } else { (now + 1) % count };
                    menu::change(s, o, menu::pick(next));
                }
            },
            None => {}
        }
    } else if act & BACK != 0 {
        menu::close(s);
    }
}

// ---------------------------------------------------------------- view model

/// A row's visual control rendered at the right of its card.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Control {
    /// Two-state rounded toggle switch.
    Switch(bool),
    /// Segmented pill strip for <= 4 short discrete choices.
    Segmented { active: Option<usize> },
    /// Progress slider track + tabular readout for numeric ranges.
    Slider { fraction: f32 },
    /// Value pill badge + index + chevrons (or single action button).
    Choice,
}

/// Visual tone for the inspector's "Takes effect" pill badge.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EffectTone {
    None,
    Now,
    Reset,
    Later,
    Locked,
}

#[derive(Clone)]
struct EffectBadge {
    label: String,
    tone: EffectTone,
}

/// A line in the center settings list.
#[derive(Clone)]
enum Line {
    Heading(String),
    Row {
        label: String,
        value: String,
        values: Vec<String>,
        control: Control,
        dim: bool,
        pending: bool,
        modified: bool,
    },
}

#[derive(Clone)]
struct SidebarTab {
    name: String,
    modified: usize,
    untested: bool,
}

// 1920 × 1080 reference layout geometry constants.
const HEADER_H: f32 = 74.0;
const BODY_TOP: f32 = 90.0;
const BODY_BOTTOM: f32 = 1010.0;
const SIDEBAR_X0: f32 = 24.0;
const SIDEBAR_X1: f32 = 314.0;
const LIST_CARD_X0: f32 = 330.0;
const LIST_CARD_X1: f32 = 1310.0;
const LIST_TOP: f32 = 154.0;
const LIST_BOTTOM: f32 = 992.0;
const INSPECTOR_X0: f32 = 1326.0;
const INSPECTOR_X1: f32 = 1896.0;
const FOOTER_Y0: f32 = 1024.0;

const HEADING_H: f32 = 46.0;
const HEADING_GAP: f32 = 18.0;
const ROW_H: f32 = 64.0;
/// Reference X threshold where a center option row transitions from label to control.
const ROW_CONTROL_HIT_X0: f32 = LIST_CARD_X0 + 500.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct RefRect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl RefRect {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

struct ChoiceModalGeom {
    modal: RefRect,
    start: usize,
    end: usize,
    rows: Vec<(usize, RefRect)>,
}

/// Shared 1920 × 1080 reference hitboxes for every sidebar category item.
fn sidebar_tab_rects(untested_flags: impl IntoIterator<Item = bool>) -> Vec<RefRect> {
    let mut out = Vec::new();
    let mut sy = BODY_TOP + 60.0;
    let mut drew_untested_sep = false;
    for untested in untested_flags {
        if untested && !drew_untested_sep {
            drew_untested_sep = true;
            sy += 8.0 + 20.0 + 18.0;
        }
        let item_h = 54.0;
        out.push(RefRect {
            x0: SIDEBAR_X0 + 10.0,
            y0: sy,
            x1: SIDEBAR_X1 - 10.0,
            y1: sy + item_h - 4.0,
        });
        sy += item_h;
    }
    out
}

/// Shared 1920 × 1080 reference geometry for the elevated choice picker modal.
fn choice_modal_geom(option_count: usize, cursor: usize) -> Option<ChoiceModalGeom> {
    if option_count == 0 {
        return None;
    }
    let max_vis = 12usize;
    let shown_count = option_count.min(max_vis);
    let row_pitch = 46.0;
    let modal_h = (118.0 + shown_count as f32 * row_pitch).min(BODY_BOTTOM - BODY_TOP - 28.0);
    let modal_y0 = BODY_TOP + ((BODY_BOTTOM - BODY_TOP) - modal_h) * 0.5;
    let modal_y1 = modal_y0 + modal_h;
    let modal = RefRect {
        x0: INSPECTOR_X0 + 10.0,
        y0: modal_y0,
        x1: INSPECTOR_X1 - 10.0,
        y1: modal_y1,
    };
    let start = if option_count <= max_vis {
        0
    } else {
        cursor.saturating_sub(max_vis / 2).min(option_count - max_vis)
    };
    let end = (start + max_vis).min(option_count);
    let mx0 = modal.x0 + 22.0;
    let mx1 = modal.x1 - 22.0;
    let mut my = modal_y0 + 62.0;
    let mut rows = Vec::with_capacity(end - start);
    for idx in start..end {
        rows.push((
            idx,
            RefRect {
                x0: mx0,
                y0: my,
                x1: mx1,
                y1: my + row_pitch - 6.0,
            },
        ));
        my += row_pitch;
    }
    Some(ChoiceModalGeom {
        modal,
        start,
        end,
        rows,
    })
}

fn tab_line_kinds(tab: &Tab, picked_row: usize) -> (Vec<bool>, usize, Vec<(usize, usize)>) {
    let mut is_heading = Vec::new();
    let mut picked_line = 0usize;
    let mut row_lines = Vec::new();
    let mut row_idx = 0usize;
    for section in &tab.sections {
        is_heading.push(true);
        for _ in &section.items {
            let line_idx = is_heading.len();
            if row_idx == picked_row {
                picked_line = line_idx;
            }
            row_lines.push((row_idx, line_idx));
            is_heading.push(false);
            row_idx += 1;
        }
    }
    (is_heading, picked_line, row_lines)
}

fn visible_row_rects(layout: &ListLayout, row_lines: &[(usize, usize)]) -> Vec<(usize, RefRect)> {
    let mut out = Vec::new();
    for &(row_idx, line_idx) in row_lines {
        let Some(&(y0, y1)) = layout.bounds.get(line_idx) else {
            continue;
        };
        let (ry0, ry1) = (y0 - layout.scroll, y1 - layout.scroll);
        if ry0 < LIST_TOP - 0.5 || ry1 > LIST_BOTTOM + 0.5 {
            continue;
        }
        out.push((
            row_idx,
            RefRect {
                x0: LIST_CARD_X0 + 18.0,
                y0: ry0 + 3.0,
                x1: LIST_CARD_X1 - 24.0,
                y1: ry1 - 3.0,
            },
        ));
    }
    out
}

#[derive(Clone)]
struct ListLayout {
    bounds: Vec<(f32, f32)>,
    scroll: f32,
}

impl ListLayout {
    fn from_kinds(is_heading: &[bool], picked: usize, previous: f32) -> Self {
        let mut y = LIST_TOP;
        let mut bounds = Vec::with_capacity(is_heading.len());
        for (i, &heading) in is_heading.iter().enumerate() {
            if heading {
                if i > 0 {
                    y += HEADING_GAP;
                }
                bounds.push((y, y + HEADING_H));
                y += HEADING_H;
            } else {
                bounds.push((y, y + ROW_H));
                y += ROW_H;
            }
        }
        let mut scroll = previous.clamp(0.0, (y - LIST_BOTTOM).max(0.0));
        if let Some(&(start, end)) = bounds.get(picked) {
            // Keep a section heading with its first row when scrolling back up.
            let start = if picked > 0 && is_heading[picked - 1] {
                bounds[picked - 1].0
            } else {
                start
            };
            scroll = scroll.clamp(end - LIST_BOTTOM, start - LIST_TOP);
        }
        Self { bounds, scroll }
    }

    fn new(lines: &[Line], picked: usize, previous: f32) -> Self {
        let is_heading: Vec<bool> = lines.iter().map(|l| matches!(l, Line::Heading(_))).collect();
        Self::from_kinds(&is_heading, picked, previous)
    }
}

fn hit_test_ref(s: &State, all_tabs: &[Tab], rx: f32, ry: f32) -> Option<HoverTarget> {
    if all_tabs.is_empty() || s.menu.look.ask_reset {
        return None;
    }
    let tab = s.menu.look.tab.min(all_tabs.len() - 1);
    let list = rows(&all_tabs[tab]);
    let at = s.menu.look.row.get(tab).copied().unwrap_or(0).min(list.len().saturating_sub(1));

    if let Some(cursor) = s.menu.look.choosing {
        let (count, _) = list.get(at).and_then(|i| values_of(s, i))?;
        let geom = choice_modal_geom(count, cursor)?;
        for (idx, rect) in geom.rows {
            if rect.contains(rx, ry) {
                return Some(HoverTarget::Choice(idx));
            }
        }
        return None;
    }

    for (i, rect) in sidebar_tab_rects(all_tabs.iter().map(|t| t.untested)).into_iter().enumerate() {
        if rect.contains(rx, ry) {
            return Some(HoverTarget::Sidebar(i));
        }
    }

    let prev_scroll = s.menu.look.scroll.get(tab).copied().unwrap_or(0.0);
    let (is_heading, picked_line, row_lines) = tab_line_kinds(&all_tabs[tab], at);
    let layout = ListLayout::from_kinds(&is_heading, picked_line, prev_scroll);
    for (row_idx, rect) in visible_row_rects(&layout, &row_lines) {
        if rect.contains(rx, ry) {
            return Some(HoverTarget::Row(row_idx));
        }
    }
    None
}

fn wheel_scroll(s: &mut State, all_tabs: &[Tab], notches: i32) -> bool {
    if notches == 0 || all_tabs.is_empty() || s.menu.look.ask_reset {
        return false;
    }
    let n = all_tabs.len();
    s.menu.look.row.resize(n, 0);
    s.menu.look.scroll.resize(n, 0.0);
    s.menu.look.tab = s.menu.look.tab.min(n - 1);
    let tab = s.menu.look.tab;
    let list = rows(&all_tabs[tab]);
    if list.is_empty() {
        return false;
    }
    let at = s.menu.look.row[tab].min(list.len() - 1);

    if let Some(cursor) = s.menu.look.choosing {
        let Some((count, _)) = list.get(at).and_then(|i| values_of(s, i)) else {
            s.menu.look.choosing = None;
            return true;
        };
        let next = if notches > 0 {
            cursor.saturating_sub(notches as usize)
        } else {
            (cursor + (-notches) as usize).min(count.saturating_sub(1))
        };
        if next != cursor {
            s.menu.look.choosing = Some(next);
            return true;
        }
        return false;
    }

    let (is_heading, picked_line, row_lines) = tab_line_kinds(&all_tabs[tab], at);
    let layout = ListLayout::from_kinds(&is_heading, picked_line, s.menu.look.scroll[tab]);
    let content_end = layout.bounds.last().map_or(LIST_TOP, |&(_, e)| e);
    let max_scroll = (content_end - LIST_BOTTOM).max(0.0);
    let delta_px = -(notches as f32) * ROW_H;
    let target_scroll = (layout.scroll + delta_px).clamp(0.0, max_scroll);

    if (target_scroll - layout.scroll).abs() > 0.5 {
        let eff_start = |line_idx: usize| -> f32 {
            if line_idx > 0 && is_heading[line_idx - 1] {
                layout.bounds[line_idx - 1].0
            } else {
                layout.bounds[line_idx].0
            }
        };
        let compatible = |line_idx: usize| -> bool {
            let start = eff_start(line_idx);
            let end = layout.bounds[line_idx].1;
            target_scroll >= end - LIST_BOTTOM - 0.5 && target_scroll <= start - LIST_TOP + 0.5
        };
        if !compatible(picked_line) {
            let next_row = if delta_px > 0.0 {
                row_lines
                    .iter()
                    .find(|&&(_, li)| compatible(li))
                    .map_or(list.len() - 1, |&(ri, _)| ri)
            } else {
                row_lines
                    .iter()
                    .rev()
                    .find(|&&(_, li)| compatible(li))
                    .map_or(0, |&(ri, _)| ri)
            };
            s.menu.look.row[tab] = next_row;
        }
        s.menu.look.scroll[tab] = target_scroll;
        return true;
    }

    // List does not overflow (or already at scroll limit): step row clamped without wrapping.
    let next_row = if notches > 0 {
        at.saturating_sub(notches as usize)
    } else {
        (at + (-notches) as usize).min(list.len() - 1)
    };
    if next_row != at {
        s.menu.look.row[tab] = next_row;
        return true;
    }
    false
}

/// Applies queued mouse move, wheel, and click events to the modern sidebar F10 look.
/// Returns `true` when state or hover highlight changed and the overlay should repaint.
pub(super) fn handle_mouse(s: &mut State, events: &[mouse::MenuMouseEvent]) -> bool {
    let all_tabs = tabs(s);
    if all_tabs.is_empty() {
        return false;
    }
    let n = all_tabs.len();
    s.menu.look.row.resize(n, 0);
    s.menu.look.scroll.resize(n, 0.0);
    s.menu.look.tab = s.menu.look.tab.min(n - 1);

    let mut dirty = false;
    for &event in events {
        match event {
            mouse::MenuMouseEvent::Move(cur) => {
                let next_hover = Geo::for_size(cur.width, cur.height, 1.0)
                    .to_ref(cur.x as f32, cur.y as f32)
                    .and_then(|(rx, ry)| hit_test_ref(s, &all_tabs, rx, ry));
                if next_hover != s.menu.look.hover {
                    s.menu.look.hover = next_hover;
                    dirty = true;
                }
            }
            mouse::MenuMouseEvent::Wheel(notches) => {
                s.menu.look.pad = false;
                if wheel_scroll(s, &all_tabs, notches) {
                    dirty = true;
                }
            }
            mouse::MenuMouseEvent::RightClick(_) => {
                s.menu.look.pad = false;
                if s.menu.look.ask_reset {
                    s.menu.look.ask_reset = false;
                    s.menu.look.hover = None;
                    dirty = true;
                } else if s.menu.look.choosing.is_some() {
                    s.menu.look.choosing = None;
                    s.menu.look.hover = None;
                    dirty = true;
                }
            }
            mouse::MenuMouseEvent::LeftClick(cur) => {
                s.menu.look.pad = false;
                let Some((rx, ry)) = Geo::for_size(cur.width, cur.height, 1.0)
                    .to_ref(cur.x as f32, cur.y as f32)
                else {
                    continue;
                };
                if s.menu.look.ask_reset {
                    let dialog = RefRect {
                        x0: 610.0,
                        y0: 380.0,
                        x1: 1310.0,
                        y1: 690.0,
                    };
                    if !dialog.contains(rx, ry) {
                        s.menu.look.ask_reset = false;
                        s.menu.look.hover = hit_test_ref(s, &all_tabs, rx, ry);
                        dirty = true;
                    }
                    continue;
                }

                let tab = s.menu.look.tab.min(n - 1);
                let list = rows(&all_tabs[tab]);
                let at = s.menu.look.row[tab].min(list.len().saturating_sub(1));

                if let Some(cursor) = s.menu.look.choosing {
                    if let Some((count, _)) = list.get(at).and_then(|i| values_of(s, i))
                        && let Some(geom) = choice_modal_geom(count, cursor)
                    {
                        if let Some((idx, _)) =
                            geom.rows.iter().find(|&&(_, rect)| rect.contains(rx, ry))
                        {
                            s.menu.look.choosing = None;
                            set_to(s, list[at], *idx);
                            s.menu.look.hover = hit_test_ref(s, &all_tabs, rx, ry);
                            dirty = true;
                        } else if !geom.modal.contains(rx, ry) {
                            s.menu.look.choosing = None;
                            s.menu.look.hover = hit_test_ref(s, &all_tabs, rx, ry);
                            dirty = true;
                        }
                    } else {
                        s.menu.look.choosing = None;
                        dirty = true;
                    }
                    continue;
                }

                // 1. Sidebar category click
                if let Some(clicked_tab) = sidebar_tab_rects(all_tabs.iter().map(|t| t.untested))
                    .into_iter()
                    .position(|rect| rect.contains(rx, ry))
                {
                    if s.menu.look.tab != clicked_tab {
                        s.menu.look.tab = clicked_tab;
                        s.menu.note = None;
                        s.menu.look.hover = Some(HoverTarget::Sidebar(clicked_tab));
                        dirty = true;
                    }
                    continue;
                }

                // 2. Center option list row click
                let (is_heading, picked_line, row_lines) = tab_line_kinds(&all_tabs[tab], at);
                let layout = ListLayout::from_kinds(&is_heading, picked_line, s.menu.look.scroll[tab]);
                if let Some((row_idx, _)) = visible_row_rects(&layout, &row_lines)
                    .into_iter()
                    .find(|(_, rect)| rect.contains(rx, ry))
                {
                    let was_active = at == row_idx;
                    let on_control = rx >= ROW_CONTROL_HIT_X0;
                    s.menu.look.row[tab] = row_idx;
                    if was_active || on_control {
                        act_on(s, CONFIRM);
                    }
                    s.menu.look.hover = hit_test_ref(s, &all_tabs, rx, ry);
                    dirty = true;
                }
            }
        }
    }
    dirty
}

/// Pure snapshot read from `State` under its lock so painting on present needs no lock.
#[derive(Clone)]
struct View {
    chinese: bool,
    title: String,
    console_pill: String,
    telemetry_fps: Option<String>,
    telemetry_vram: Option<String>,
    pending_any: bool,
    tabs: Vec<SidebarTab>,
    tab: usize,
    lines: Vec<Line>,
    layout: ListLayout,
    picked: usize,
    help_title: String,
    help_text: String,
    effect: EffectBadge,
    current_value: Option<String>,
    default_value: Option<String>,
    selected_modified: bool,
    options: Vec<(String, bool)>,
    pub(super) choosing: Option<usize>,
    hover: Option<HoverTarget>,
    notes: Vec<String>,
    foot_note: Option<String>,
    pad: bool,
    ask_reset: bool,
    see: u8,
    text: f32,
    words: Words,
}

#[derive(Clone)]
struct Words {
    options: String,
    reset_title: String,
    reset_text: String,
    yes: String,
    no: String,
    on: String,
    off: String,
}

fn upper(text: &str, chinese: bool) -> String {
    if chinese {
        text.to_owned()
    } else {
        text.to_uppercase()
    }
}

/// The sizes of the F10 look's text: kept value, message key, scale.
const TEXTS: [(&str, &str, f32); 4] = [
    ("small", "look.text.small", 1.0),
    ("medium", "look.text.medium", 1.12),
    ("large", "look.text.large", 1.25),
    ("xlarge", "look.text.xlarge", 1.4),
];

fn text_size(s: &State) -> (&'static str, &'static str, f32) {
    let kept = menu::value(s, "text");
    TEXTS.iter().copied().find(|t| Some(t.0) == kept.as_deref()).unwrap_or(TEXTS[0])
}

/// The text size kept in the menu's file, by its name (`small` when none).
pub(super) fn text_name(s: &State) -> &'static str {
    text_size(s).0
}

/// The names of the text sizes, the default first.
pub(super) fn text_names() -> Vec<&'static str> {
    TEXTS.iter().map(|t| t.0).collect()
}

fn heap_name(mb: Option<u32>) -> String {
    match mb {
        Some(mb) => format!("{mb} MiB"),
        None => format!("512 MiB ({})", t("look.heap.driver_default")),
    }
}

fn console_name(series_s: bool) -> &'static str {
    if series_s {
        "Xbox Series S"
    } else {
        "Xbox Series X"
    }
}

fn console_short(series_s: bool) -> &'static str {
    if series_s {
        "SERIES S"
    } else {
        "SERIES X"
    }
}

/// Returns `true` when `values` fits cleanly in a segmented pill control (2..=4 short items).
fn fits_segmented(values: &[String]) -> bool {
    if !(2..=4).contains(&values.len()) {
        return false;
    }
    let total_chars: usize = values.iter().map(|v| v.chars().count()).sum();
    values.iter().all(|v| !v.is_empty() && v.chars().count() <= 11) && total_chars <= 30
}

/// Parses a leading numeric value from a choice string (e.g. `"+0.5"`, `"100%"`, `"80 %"`, `"2x"`).
fn numeric_choice(text: &str) -> Option<f32> {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("off") {
        return Some(0.0);
    }
    let stripped = trimmed
        .trim_end_matches(" nits")
        .trim_end_matches(" MiB")
        .trim_end_matches(" EV")
        .trim_end_matches(" %")
        .trim_end_matches('%')
        .trim_end_matches('x')
        .trim();
    stripped.parse::<f32>().ok()
}

/// Detects whether a list of values represents a numeric range and returns a slider control.
fn numeric_slider(values: &[String], active_idx: Option<usize>, skip_first: bool) -> Option<Control> {
    let start = usize::from(skip_first);
    if values.len() < start + 4 {
        return None;
    }
    let slice = &values[start..];
    if !slice.iter().all(|v| numeric_choice(v).is_some()) {
        return None;
    }
    let n = slice.len();
    let fraction = match active_idx {
        Some(i) if i >= start => ((i - start) as f32 / (n - 1).max(1) as f32).clamp(0.0, 1.0),
        _ => 0.0,
    };
    Some(Control::Slider { fraction })
}

fn pick_control_for_choices(
    values: &[String],
    active_idx: Option<usize>,
    skip_first_for_slider: bool,
) -> Control {
    if let Some(slider) = numeric_slider(values, active_idx, skip_first_for_slider) {
        return slider;
    }
    if fits_segmented(values) {
        return Control::Segmented { active: active_idx };
    }
    Control::Choice
}

fn view(s: &mut State) -> View {
    let chinese = larp_core::i18n::language().starts_with("zh");
    let tabs = tabs(s);
    let tab = s.menu.look.tab.min(tabs.len().saturating_sub(1));
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row.get(tab).copied().unwrap_or(0).min(list.len().saturating_sub(1));
    let style_words = [t("look.menu_style.new").to_owned(), t("look.menu_style.classic").to_owned()];
    let console_words = [console_name(false).to_owned(), console_name(true).to_owned()];
    let preset_labels: Vec<String> = QUALITY_PRESETS.iter().map(|p| t(p.label_key).to_owned()).collect();

    let mut lines = Vec::new();
    let mut picked = 0;
    let mut n = 0;
    let mut pending_any = false;

    for section in &tabs[tab].sections {
        lines.push(Line::Heading(upper(t(section.title), chinese)));
        for item in &section.items {
            if n == at {
                picked = lines.len();
            }
            n += 1;
            let modified = item_modified(s, *item);
            lines.push(match *item {
                Item::QualityPreset => {
                    let active = super::extra::active_quality_preset(s);
                    let value = active
                        .map(|idx| preset_labels[idx].clone())
                        .unwrap_or_else(|| t("look.preset.custom").to_owned());
                    let control = if fits_segmented(&preset_labels) {
                        Control::Segmented { active }
                    } else {
                        Control::Choice
                    };
                    Line::Row {
                        label: t("look.preset.label").to_owned(),
                        value,
                        values: preset_labels.clone(),
                        control,
                        dim: false,
                        pending: false,
                        modified,
                    }
                }
                Item::Style => {
                    let idx = usize::from(menu::classic(s));
                    let vals = style_words.to_vec();
                    let control = pick_control_for_choices(&vals, Some(idx), false);
                    Line::Row {
                        label: t("look.menu_style.label").to_owned(),
                        value: style_words[idx].clone(),
                        values: vals,
                        control,
                        dim: false,
                        pending: false,
                        modified,
                    }
                }
                Item::Export => Line::Row {
                    label: t("look.share.export.label").to_owned(),
                    value: t("look.share.export.value").to_owned(),
                    values: vec![t("look.share.export.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                    modified: false,
                },
                Item::Import => Line::Row {
                    label: t("look.share.import.label").to_owned(),
                    value: t("look.share.import.value").to_owned(),
                    values: vec![t("look.share.import.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                    modified: false,
                },
                Item::Recommend => Line::Row {
                    label: t("recommend.row.label").to_owned(),
                    value: t("recommend.row.value").to_owned(),
                    values: vec![t("recommend.row.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                    modified: false,
                },
                Item::Restart => Line::Row {
                    label: t("look.restart.label").to_owned(),
                    value: t("look.restart.value").to_owned(),
                    values: vec![t("look.restart.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                    modified: false,
                },
                Item::KeyboardDriving => {
                    let on = mouse::keyboard_driving_wanted();
                    Line::Row {
                        label: t("controls.keyboard_driving.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: false,
                        pending: false,
                        modified,
                    }
                }
                Item::Text => {
                    let cur = text_size(s);
                    let idx = TEXTS.iter().position(|x| x.0 == cur.0).unwrap_or(0);
                    let vals: Vec<String> = TEXTS.iter().map(|x| t(x.1).to_owned()).collect();
                    let control = pick_control_for_choices(&vals, Some(idx), false);
                    Line::Row {
                        label: t("look.text.label").to_owned(),
                        value: t(cur.1).to_owned(),
                        values: vals,
                        control,
                        dim: false,
                        pending: false,
                        modified,
                    }
                }
                Item::Heap => {
                    let read = super::extra::heap();
                    let pending = super::extra::asked().is_some_and(|a| Some(Some(a)) != read);
                    pending_any |= pending;
                    let shown = super::extra::asked().map(Some).or(read);
                    Line::Row {
                        label: t("look.heap.label").to_owned(),
                        value: shown.map_or_else(|| t("look.heap.unknown").to_owned(), heap_name),
                        values: super::extra::HEAPS.iter().map(|&mb| heap_name(Some(mb))).collect(),
                        control: Control::Choice,
                        dim: read.is_none(),
                        pending,
                        modified,
                    }
                }
                Item::Start(i) => {
                    let o = &super::extra::STARTS[i];
                    let cur_idx = super::extra::current(s, i);
                    let fixed = super::extra::fixed(i);
                    let values: Vec<String> =
                        o.values.iter().map(|v| super::extra::name(v.1).to_owned()).collect();
                    let off_on = o.values.len() == 2
                        && o.values.iter().all(|v| v.1.starts_with("menu.choice.o"));
                    let control = if off_on {
                        Control::Switch(o.values[cur_idx].0 == "1")
                    } else {
                        pick_control_for_choices(&values, Some(cur_idx), false)
                    };
                    Line::Row {
                        label: t(&format!("look.start.{}.label", o.key)).to_owned(),
                        value: values[cur_idx].clone(),
                        values,
                        control,
                        dim: fixed,
                        pending: false,
                        modified,
                    }
                }
                Item::See => {
                    let cur = menu::see(s);
                    let idx = menu::SEES.iter().position(|&v| v == cur).unwrap_or(2);
                    let vals: Vec<String> = menu::SEES.iter().map(|v| format!("{v} %")).collect();
                    let control = pick_control_for_choices(&vals, Some(idx), false);
                    Line::Row {
                        label: t("look.see.label").to_owned(),
                        value: format!("{cur} %"),
                        values: vals,
                        control,
                        dim: false,
                        pending: false,
                        modified,
                    }
                }
                Item::Console => {
                    let chosen = menu::series_s(s);
                    let running = crate::console::current() == crate::console::Console::SeriesS;
                    let pending = !menu::console_fixed() && chosen != running;
                    pending_any |= pending;
                    Line::Row {
                        label: t("look.console.label").to_owned(),
                        value: console_words[usize::from(chosen)].clone(),
                        values: console_words.to_vec(),
                        control: Control::Choice,
                        dim: menu::console_fixed(),
                        pending,
                        modified,
                    }
                }
                Item::Opt(o) => {
                    let opt = &s.opts[o];
                    let label = menu::setting_label(opt.def).to_owned();
                    match &opt.env {
                        Some((text, _)) => Line::Row {
                            label,
                            value: text.clone(),
                            values: vec![text.clone()],
                            control: Control::Choice,
                            dim: true,
                            pending: false,
                            modified: false,
                        },
                        None => {
                            let raw_values: Vec<String> = std::iter::once(opt.display_text(None))
                                .chain((0..opt.def.choices.len()).map(|i| opt.display_text(Some(i))))
                                .collect();
                            let texts: Vec<&str> = opt.def.choices.iter().map(|c| c.text).collect();
                            let active_idx = menu::index(opt.wanted);
                            let control = match opt.wanted {
                                Some(i) if texts == ["off", "on"] => Control::Switch(i == 1),
                                _ => {
                                    if let Some(slider) = numeric_slider(&raw_values, Some(active_idx), true) {
                                        slider
                                    } else {
                                        Control::Choice
                                    }
                                }
                            };
                            let pending =
                                opt.wanted != opt.running && matches!(opt.when(s.live), When::Start(_));
                            pending_any |= pending;
                            let values: Vec<String> = raw_values
                                .into_iter()
                                .enumerate()
                                .map(|(j, v)| with_size(s, opt, j.checked_sub(1), v))
                                .collect();
                            let value = with_size(s, opt, opt.wanted, opt.display_text(opt.wanted));
                            Line::Row {
                                label,
                                value,
                                values,
                                control,
                                dim: unused(s, opt),
                                pending,
                                modified,
                            }
                        }
                    }
                }
            });
        }
    }

    // Build right-side inspector details for the currently selected item.
    let selected_item = list.get(at).copied();
    let selected_modified = selected_item.is_some_and(|it| item_modified(s, it));
    let (help_title, help_text, effect, current_value, default_value, options, mut notes) =
        match selected_item {
            Some(Item::QualityPreset) => {
                let active = super::extra::active_quality_preset(s);
                let cur_text = active
                    .map(|idx| preset_labels[idx].clone())
                    .unwrap_or_else(|| t("look.preset.custom").to_owned());
                let about = active
                    .map(|idx| t(QUALITY_PRESETS[idx].about_key).to_owned())
                    .unwrap_or_else(|| t("look.preset.about").to_owned());
                let opts = QUALITY_PRESETS
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (t(p.label_key).to_owned(), active == Some(i)))
                    .collect();
                (
                    t("look.preset.label").to_owned(),
                    about,
                    EffectBadge { label: t("menu.when.reset").to_owned(), tone: EffectTone::Reset },
                    Some(cur_text),
                    Some(t("look.preset.custom").to_owned()),
                    opts,
                    vec![format!("\t{}", t("look.preset.about"))],
                )
            }
            Some(Item::Style) => (
                t("look.menu_style.label").to_owned(),
                t("look.menu_style.about").to_owned(),
                EffectBadge { label: t("menu.when.now").to_owned(), tone: EffectTone::Now },
                Some(style_words[usize::from(menu::classic(s))].clone()),
                Some(style_words[0].clone()),
                vec![
                    (style_words[0].clone(), !menu::classic(s)),
                    (style_words[1].clone(), menu::classic(s)),
                ],
                Vec::new(),
            ),
            Some(Item::Export) => (
                t("look.share.export.label").to_owned(),
                larp_core::i18n::format("look.share.export.about", &[&super::share::FILE_NAME]),
                EffectBadge { label: t("menu.when.now").to_owned(), tone: EffectTone::Now },
                None,
                None,
                Vec::new(),
                vec![t("look.share.effect").to_owned()],
            ),
            Some(Item::Import) => (
                t("look.share.import.label").to_owned(),
                t("look.share.import.about").to_owned(),
                EffectBadge { label: t("menu.when.now").to_owned(), tone: EffectTone::Now },
                None,
                None,
                Vec::new(),
                vec![t("look.share.effect").to_owned()],
            ),
            Some(Item::Recommend) => (
                t("recommend.row.label").to_owned(),
                t("recommend.row.about").to_owned(),
                EffectBadge { label: t("menu.when.now").to_owned(), tone: EffectTone::Now },
                None,
                None,
                Vec::new(),
                Vec::new(),
            ),
            Some(Item::Restart) => (
                t("look.restart.label").to_owned(),
                t("look.restart.about").to_owned(),
                EffectBadge { label: t("menu.when.start").to_owned(), tone: EffectTone::Later },
                None,
                None,
                Vec::new(),
                Vec::new(),
            ),
            Some(Item::KeyboardDriving) => {
                let on = mouse::keyboard_driving_wanted();
                (
                    t("controls.keyboard_driving.label").to_owned(),
                    t("controls.about.keyboard_driving").to_owned(),
                    EffectBadge { label: t("menu.when.now").to_owned(), tone: EffectTone::Now },
                    Some(t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned()),
                    Some(t("menu.choice.off").to_owned()),
                    vec![
                        (t("menu.choice.off").to_owned(), !on),
                        (t("menu.choice.on").to_owned(), on),
                    ],
                    Vec::new(),
                )
            }
            Some(Item::Text) => (
                t("look.text.label").to_owned(),
                t("look.text.about").to_owned(),
                EffectBadge { label: t("menu.when.now").to_owned(), tone: EffectTone::Now },
                Some(t(text_size(s).1).to_owned()),
                Some(t(TEXTS[0].1).to_owned()),
                TEXTS.iter().map(|x| (t(x.1).to_owned(), x.0 == text_size(s).0)).collect(),
                Vec::new(),
            ),
            Some(Item::Heap) => {
                let read = super::extra::heap();
                let shown = super::extra::asked().map(Some).or(read);
                let mut notes = vec![t("look.heap.admin").to_owned()];
                if read.is_none() {
                    notes.push(t("look.heap.unknown").to_owned());
                }
                if let Some(a) = super::extra::asked() {
                    notes.push(format!(
                        "\t{}",
                        larp_core::i18n::format("look.heap.asked", &[&heap_name(Some(a))])
                    ));
                }
                (
                    t("look.heap.label").to_owned(),
                    t("look.heap.about").to_owned(),
                    EffectBadge { label: t("menu.when.start").to_owned(), tone: EffectTone::Later },
                    Some(shown.map_or_else(|| t("look.heap.unknown").to_owned(), heap_name)),
                    Some(heap_name(None)),
                    super::extra::HEAPS
                        .iter()
                        .map(|&mb| (heap_name(Some(mb)), read == Some(Some(mb))))
                        .collect(),
                    notes,
                )
            }
            Some(Item::Start(i)) => {
                let o = &super::extra::STARTS[i];
                let cur_idx = super::extra::current(s, i);
                let def_idx = default_start_index(o);
                let live_now = matches!(
                    o.key,
                    "display_mode"
                        | "graphics_preset"
                        | "ds_trigger_strength"
                        | "ds_lightbar"
                        | "haptics_gain"
                        | "sensitivity"
                        | "invert_y"
                        | "wheel_invert"
                ) || o.key.starts_with("panel_")
                    || (o.key == "ds_haptics" && crate::modules::gameinput::dualsense_haptics_live())
                    || (o.key == "vehicle_auto_center"
                        && crate::vehicle::auto_center_hook_active());
                let fixed = super::extra::fixed(i);
                let effect = if fixed {
                    EffectBadge {
                        label: o.first.unwrap_or("ENV").to_owned(),
                        tone: EffectTone::Locked,
                    }
                } else if live_now {
                    EffectBadge { label: t("menu.when.now").to_owned(), tone: EffectTone::Now }
                } else {
                    EffectBadge { label: t("menu.when.start").to_owned(), tone: EffectTone::Later }
                };
                let mut notes = if live_now {
                    Vec::new()
                } else {
                    vec![t("look.console.next").to_owned()]
                };
                if fixed {
                    notes.push(larp_core::i18n::format(
                        "look.start.fixed_by",
                        &[&o.first.unwrap_or("")],
                    ));
                }
                (
                    t(&format!("look.start.{}.label", o.key)).to_owned(),
                    t(&format!("look.start.{}.about", o.key)).to_owned(),
                    effect,
                    Some(super::extra::name(o.values[cur_idx].1).to_owned()),
                    Some(super::extra::name(o.values[def_idx].1).to_owned()),
                    o.values
                        .iter()
                        .enumerate()
                        .map(|(j, v)| (super::extra::name(v.1).to_owned(), j == cur_idx))
                        .collect(),
                    notes,
                )
            }
            Some(Item::See) => (
                t("look.see.label").to_owned(),
                t("look.see.about").to_owned(),
                EffectBadge { label: t("menu.when.now").to_owned(), tone: EffectTone::Now },
                Some(format!("{} %", menu::see(s))),
                Some(format!("{} %", menu::SEE_DEFAULT)),
                menu::SEES
                    .iter()
                    .map(|&v| (format!("{v} %"), v == menu::see(s)))
                    .collect(),
                Vec::new(),
            ),
            Some(Item::Console) => {
                let chosen = menu::series_s(s);
                let running = crate::console::current() == crate::console::Console::SeriesS;
                let fixed = menu::console_fixed();
                let mut notes = vec![t("look.console.next").to_owned()];
                if fixed {
                    notes.push(t("look.console.cli").to_owned());
                }
                notes.push(format!(
                    "\t{}",
                    larp_core::i18n::format("menu.status.this_run", &[&console_name(running)])
                ));
                (
                    t("look.console.label").to_owned(),
                    t("look.console.about").to_owned(),
                    EffectBadge {
                        label: if fixed { "--console".to_owned() } else { t("menu.when.start").to_owned() },
                        tone: if fixed { EffectTone::Locked } else { EffectTone::Later },
                    },
                    Some(console_words[usize::from(chosen)].clone()),
                    Some(console_name(running).to_owned()),
                    vec![
                        (console_words[0].clone(), !chosen),
                        (console_words[1].clone(), chosen),
                    ],
                    notes,
                )
            }
            Some(Item::Opt(o)) => {
                let opt = &s.opts[o];
                let layer = opt.def.target.layer_default().is_some();
                let short =
                    larp_core::i18n::text(if layer { "menu.value.default" } else { "menu.value.title" });
                let shown = opt.display_text(None);
                let whose = t(if layer { "look.default.layer_name" } else { "look.default.title_name" });
                let detail = shown
                    .strip_prefix(short)
                    .map(str::trim)
                    .and_then(|d| d.strip_prefix('('))
                    .and_then(|d| d.strip_suffix(')'));
                let default_text = match detail {
                    Some(d) if !d.is_empty() => format!("{whose}: {d}"),
                    _ => whose.to_owned(),
                };
                let mut options =
                    vec![(with_size(s, opt, None, default_text.clone()), opt.wanted.is_none())];
                options.extend((0..opt.def.choices.len()).map(|i| {
                    (
                        with_size(s, opt, Some(i), opt.display_text(Some(i))),
                        opt.wanted == Some(i),
                    )
                }));
                let mut notes = Vec::new();
                if matches!(opt.def.key, "scaling_mode" | "upscaler_mode") {
                    let (w, h) = output_size(s);
                    notes.push(larp_core::i18n::format(
                        "look.res.output",
                        &[&format!("{w} × {h}")],
                    ));
                    if unused(s, opt) {
                        notes.push(
                            t(if opt.def.key == "scaling_mode" {
                                "look.res.unused_upscaler"
                            } else {
                                "look.res.needs_upscaler"
                            })
                            .to_owned(),
                        );
                    }
                }
                let effect = match (&opt.env, opt.def.env) {
                    (Some((text, _)), Some(var)) => {
                        notes.push(larp_core::i18n::format("menu.effect.env", &[&var, text]));
                        EffectBadge { label: var.to_owned(), tone: EffectTone::Locked }
                    }
                    _ => {
                        let when = opt.when(s.live);
                        let soon = matches!(when, When::Now | When::Reset);
                        let running = if opt.wanted != opt.running && !soon {
                            larp_core::i18n::format(
                                "menu.status.this_run",
                                &[&opt.display_text(opt.running)],
                            )
                        } else {
                            super::ours_status(opt.def.target)
                        };
                        notes.push(format!("{}\t{running}", super::file::when_localized(when)));
                        match when {
                            When::Now => EffectBadge {
                                label: t("menu.when.now").to_owned(),
                                tone: EffectTone::Now,
                            },
                            When::Reset => EffectBadge {
                                label: t("menu.when.reset").to_owned(),
                                tone: EffectTone::Reset,
                            },
                            When::Start(_) => EffectBadge {
                                label: t("menu.when.start").to_owned(),
                                tone: EffectTone::Later,
                            },
                        }
                    }
                };
                if opt.env.is_none() {
                    let key = if layer { "look.default.layer" } else { "look.default.title" };
                    notes.push(format!("\t{}", t(key)));
                }
                if s.manager.is_none() && opt.def.target.in_block() {
                    notes.push(t("menu.status.no_hooks").to_owned());
                }
                let cur_val = match &opt.env {
                    Some((text, _)) => text.clone(),
                    None => with_size(s, opt, opt.wanted, opt.display_text(opt.wanted)),
                };
                (
                    menu::setting_label(opt.def).to_owned(),
                    menu::setting_about(opt.def).to_owned(),
                    effect,
                    Some(cur_val),
                    Some(default_text),
                    options,
                    notes,
                )
            }
            None => (
                String::new(),
                String::new(),
                EffectBadge { label: String::new(), tone: EffectTone::None },
                None,
                None,
                Vec::new(),
                Vec::new(),
            ),
        };

    if tabs[tab].untested {
        notes.push(format!("\t{}", t("menu.page_about.untested")));
    }

    let foot_note = match &s.menu.note {
        Some(note) => Some(note.clone()),
        None if pending_any => Some(t("look.pending_restart").to_owned()),
        None => None,
    };

    s.menu.look.scroll.resize(tabs.len(), 0.0);
    let layout = ListLayout::new(&lines, picked, s.menu.look.scroll[tab]);
    s.menu.look.scroll[tab] = layout.scroll;

    let (fps, vram) = larp_gpu::overlay::perf::live_summary();
    let telemetry_fps = fps.map(|f| format!("{:.0} FPS", f.round()));
    let telemetry_vram = vram.map(|(used, budget)| {
        let gib = (1u64 << 30) as f64;
        format!("{:.1}/{:.1} GB", used as f64 / gib, budget as f64 / gib)
    });
    let console_pill = console_short(crate::console::current() == crate::console::Console::SeriesS).to_owned();

    let sidebar_tabs = tabs
        .iter()
        .map(|tab_def| SidebarTab {
            name: t(tab_def.name).to_owned(),
            modified: tab_modified_count(s, tab_def),
            untested: tab_def.untested,
        })
        .collect();

    View {
        chinese,
        title: t("look.title").to_owned(),
        console_pill,
        telemetry_fps,
        telemetry_vram,
        pending_any,
        tabs: sidebar_tabs,
        tab,
        lines,
        layout,
        picked,
        help_title,
        help_text,
        effect,
        current_value,
        default_value,
        selected_modified,
        options,
        choosing: s.menu.look.choosing,
        hover: s.menu.look.hover,
        notes,
        foot_note,
        pad: s.menu.look.pad,
        ask_reset: s.menu.look.ask_reset,
        see: menu::see(s),
        text: text_size(s).2,
        words: Words {
            options: t("look.options").to_owned(),
            reset_title: upper(t("look.reset.title"), chinese),
            reset_text: t("look.reset.text").to_owned(),
            yes: upper(t("look.reset.yes"), chinese),
            no: upper(t("look.reset.no"), chinese),
            on: t("menu.choice.on").to_owned(),
            off: t("menu.choice.off").to_owned(),
        },
    }
}

fn opt_of<'a>(s: &'a State, key: &str) -> Option<&'a super::Opt> {
    s.opts.iter().find(|o| o.def.key == key)
}

fn value_of(opt: &super::Opt) -> Option<f64> {
    match &opt.env {
        Some((_, v)) => Some(*v),
        None => opt.wanted.map(|i| opt.def.choices[i].value),
    }
}

fn output_size(s: &State) -> (u32, u32) {
    match opt_of(s, "resolution").and_then(value_of) {
        Some(v) => larp_game::settings::size_of(v),
        None if crate::console::current() == crate::console::Console::SeriesS => (1920, 1080),
        None => (3840, 2160),
    }
}

fn upscaler_on(s: &State) -> bool {
    opt_of(s, "upscaler").and_then(value_of).is_none_or(|v| v != 0.0)
}

fn unused(s: &State, opt: &super::Opt) -> bool {
    match opt.def.key {
        "scaling_mode" => upscaler_on(s),
        "upscaler_mode" => !upscaler_on(s),
        _ => false,
    }
}

fn with_size(s: &State, opt: &super::Opt, pick: Option<usize>, text: String) -> String {
    let (w, h) = output_size(s);
    let size = match opt.def.key {
        "scaling_mode" => {
            let i = match pick {
                Some(i) => Some(i),
                None => opt.title.map(|v| v as usize),
            };
            i.and_then(|i| opt.def.choices.get(i)).and_then(|c| {
                let (a, b) = c.text.split_once('/')?;
                let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
                Some(((w as f64 * a / b).round() as u32, (h as f64 * a / b).round() as u32))
            })
        }
        "upscaler_mode" => {
            let r = match &opt.env {
                Some((_, v)) => *v,
                None => pick.map_or(0.5, |i| opt.def.choices[i].value),
            };
            let side = |x: u32| (((x as f64 * r) / 16.0).round() as u32 * 16).max(16);
            Some((side(w), side(h)))
        }
        _ => None,
    };
    match size {
        Some((a, b)) => format!("{text} · {a} × {b}"),
        None => text,
    }
}

/// Shows the menu as it stands in the redesigned sidebar look, from the next present on.
/// Returns `false` if GDI cannot paint (the caller falls back to the classic panel).
pub(super) fn show(s: &mut State) -> bool {
    if s.opts.is_empty() {
        return false;
    }
    let v = view(s);
    if paint(&v, 320, 180).is_none() {
        return false;
    }
    larp_gpu::overlay::show_painted(Arc::new(move |w, h| {
        paint(&v, w, h)
            .map(|(width, height, px)| Arc::new(larp_gpu::overlay::PaintedStrip::new(width, height, px)))
    }));
    true
}

// ---------------------------------------------------------------- painting

type Rgb = (u8, u8, u8);

const WHITE: Rgb = (0xFF, 0xFF, 0xFF);
const IVORY: Rgb = (0xE2, 0xE8, 0xF0);
const INK: Rgb = (0x09, 0x0D, 0x16);
const DIM: Rgb = (0x94, 0xA3, 0xB8);
const MUTED: Rgb = (0x64, 0x74, 0x8B);
const EMERALD: Rgb = (0x34, 0xD3, 0x99);
const EMERALD_BG: Rgb = (0x0D, 0x2E, 0x26);
const CYAN: Rgb = (0x38, 0xBD, 0xF8);
const CYAN_BG: Rgb = (0x0E, 0x29, 0x3B);
const AMBER: Rgb = (0xFB, 0xBF, 0x24);
const AMBER_BG: Rgb = (0x33, 0x26, 0x0B);
const ROSE: Rgb = (0xFB, 0x71, 0x85);
const ROSE_BG: Rgb = (0x36, 0x12, 0x1A);
const TRACK_OFF: Rgb = (0x2A, 0x36, 0x4B);
const TRACK_OFF_PICKED: Rgb = (0x3B, 0x4A, 0x63);

/// Active F10 obsidian-glass palette derived dynamically from `larp_gpu::overlay::panels::colour()`.
#[derive(Clone, Copy)]
struct MenuTheme {
    bg_tl: Rgb,
    bg_tr: Rgb,
    bg_bl: Rgb,
    bg_br: Rgb,
    header_bg: Rgb,
    card: Rgb,
    card_row: Rgb,
    subcard: Rgb,
    border: Rgb,
    border_subtle: Rgb,
    accent: Rgb,
    accent_fill: Rgb,
    badge_fill: Rgb,
}

impl MenuTheme {
    fn active() -> Self {
        let t = larp_gpu::overlay::panels::colour();
        let accent: Rgb = (t.accent[0], t.accent[1], t.accent[2]);
        let darken = |c: [f32; 3], lift: f32| -> Rgb {
            (
                (c[0] * 0.24 + 7.0 + lift).round().clamp(7.0, 34.0) as u8,
                (c[1] * 0.24 + 9.0 + lift).round().clamp(9.0, 36.0) as u8,
                (c[2] * 0.24 + 14.0 + lift).round().clamp(12.0, 44.0) as u8,
            )
        };
        let bg_tl = darken(t.background[0], 0.0);
        let bg_tr = darken(t.background[1], 3.0);
        let bg_bl = darken(t.background[2], 0.0);
        let bg_br = darken(t.background[3], 2.0);
        let card = mix_rgb(bg_tl, (13, 18, 28), 0.65);
        let card_row = mix_rgb(card, (26, 34, 48), 0.45);
        let subcard = mix_rgb(card, (8, 12, 20), 0.55);
        Self {
            bg_tl,
            bg_tr,
            bg_bl,
            bg_br,
            header_bg: mix_rgb(bg_tl, (10, 14, 22), 0.72),
            card,
            card_row,
            subcard,
            border: mix_rgb(card, accent, 0.34),
            border_subtle: mix_rgb(card, WHITE, 0.12),
            accent,
            accent_fill: mix_rgb(card, accent, 0.22),
            badge_fill: mix_rgb(card, accent, 0.26),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FontFamily {
    Ui,
    Mono,
}

type Font = (FontFamily, u32, i32);

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const DEFAULT_CHARSET: u32 = 1;

struct Canvas {
    dc: *mut c_void,
    bitmap: *mut c_void,
    old: *mut c_void,
    bits: *mut u8,
    w: i32,
    h: i32,
    fonts: HashMap<(&'static str, u32, i32), *mut c_void>,
    chinese: bool,
}

impl Canvas {
    fn new(w: u32, h: u32, chinese: bool) -> Option<Canvas> {
        let _ = larp_gpu::overlay::fonts::ensure_loaded();
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                height: -(h as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        // SAFETY: self-owned DC and DIB section, released in `Drop`.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            Some(Canvas {
                dc,
                bitmap,
                old,
                bits: bits.cast(),
                w: w as i32,
                h: h as i32,
                fonts: HashMap::new(),
                chinese,
            })
        }
    }

    fn px(&mut self) -> &mut [u8] {
        // SAFETY: DIB pixel slice valid for canvas lifetime after GdiFlush.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    fn font_for(&mut self, (family, px, weight): Font, text: &str) -> *mut c_void {
        let face = if self.chinese || larp_gpu::overlay::fonts::needs_cjk_fallback(text) {
            larp_gpu::overlay::fonts::cjk_face()
        } else {
            match family {
                FontFamily::Ui => larp_gpu::overlay::fonts::ui_face(),
                FontFamily::Mono => larp_gpu::overlay::fonts::mono_face(),
            }
        };
        *self.fonts.entry((face, px, weight)).or_insert_with(|| {
            let name: Vec<u16> = face.encode_utf16().chain([0]).collect();
            // SAFETY: self-owned HFONT, deleted in `Drop`.
            unsafe {
                CreateFontW(
                    -(px as i32),
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    0,
                    0,
                    ANTIALIASED_QUALITY,
                    0,
                    name.as_ptr(),
                )
            }
        })
    }

    fn width(&mut self, text: &str, font: Font) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let f = self.font_for(font, text);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = GdiSize { cx: 0, cy: 0 };
        // SAFETY: valid DC, HFONT, and UTF-16 buffer.
        unsafe {
            SelectObject(self.dc, f);
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut size);
        }
        size.cx as f32
    }

    /// Draws `text` starting at `x` with vertical center at `mid`.
    fn text(&mut self, x: f32, mid: f32, text: &str, font: Font, (r, g, b): Rgb) {
        if text.is_empty() {
            return;
        }
        let f = self.font_for(font, text);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let offset = match font.0 {
            FontFamily::Ui => 0.66,
            FontFamily::Mono => 0.64,
        };
        let top = mid - font.1 as f32 * offset;
        // SAFETY: valid DC, HFONT, and UTF-16 buffer.
        unsafe {
            SelectObject(self.dc, f);
            SetTextColor(self.dc, u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
            TextOutW(self.dc, x.round() as i32, top.round() as i32, wide.as_ptr(), wide.len() as i32);
        }
    }

    fn text_right(&mut self, right: f32, mid: f32, text: &str, font: Font, rgb: Rgb) {
        let w = self.width(text, font);
        self.text(right - w, mid, text, font, rgb);
    }

    fn text_center(&mut self, cx: f32, mid: f32, text: &str, font: Font, rgb: Rgb) {
        let w = self.width(text, font);
        self.text(cx - w / 2.0, mid, text, font, rgb);
    }

    fn fitted(&mut self, text: &str, font: Font, room: f32) -> String {
        if room <= 0.0 {
            return String::new();
        }
        if self.width(text, font) <= room {
            return text.to_owned();
        }
        let chars: Vec<char> = text.chars().collect();
        for n in (0..chars.len()).rev() {
            let cut = chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
            if self.width(&cut, font) <= room {
                return cut;
            }
        }
        String::new()
    }

    fn wrap(&mut self, text: &str, font: Font, room: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        let cjk = text.chars().any(|c| larp_core::i18n::char_width(c) > 1);
        let pieces: Vec<String> = if cjk {
            text.chars().map(String::from).collect()
        } else {
            text.split_whitespace().map(|w| format!("{w} ")).collect()
        };
        for p in pieces {
            let next = format!("{line}{p}");
            if !line.is_empty() && self.width(next.trim_end(), font) > room {
                lines.push(line.trim_end().to_owned());
                line = p;
            } else {
                line = next;
            }
        }
        if !line.trim().is_empty() {
            lines.push(line.trim_end().to_owned());
        }
        lines
    }

    fn put(px: &mut [u8], w: i32, h: i32, x: i32, y: i32, (r, g, b): Rgb, a: f32, solid: bool) {
        if x < 0 || y < 0 || x >= w || y >= h || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let i = (y * w + x) as usize * 4;
        let p = &mut px[i..i + 4];
        p[0] = mix(p[0], b, a);
        p[1] = mix(p[1], g, a);
        p[2] = mix(p[2], r, a);
        if solid {
            let old = if p[3] == 0 { 255.0 } else { f32::from(p[3]) };
            p[3] = (old + (255.0 - old) * a).round().clamp(1.0, 255.0) as u8;
        }
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a: f32, solid: bool) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, rgb, a * cx * cy, solid);
            }
        }
    }

    fn shape(
        &mut self,
        (x0, y0, x1, y1): (f32, f32, f32, f32),
        rgb: Rgb,
        a: f32,
        solid: bool,
        d: impl Fn(f32, f32) -> f32,
    ) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32 - 1).max(0)..(y1.ceil() as i32 + 1).min(h) {
            for x in (x0.floor() as i32 - 1).max(0)..(x1.ceil() as i32 + 1).min(w) {
                let cover = (0.5 - d(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    Self::put(px, w, h, x, y, rgb, a * cover, solid);
                }
            }
        }
    }

    /// Anti-aliased filled rounded rectangle.
    #[allow(clippy::too_many_arguments)]
    fn round_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, rgb: Rgb, a: f32, solid: bool) {
        let hw = ((x1 - x0) * 0.5).max(0.0);
        let hh = ((y1 - y0) * 0.5).max(0.0);
        let rad = r.min(hw).min(hh).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let bx = hw - rad;
        let by = hh - rad;
        self.shape((x0, y0, x1, y1), rgb, a, solid, |px, py| {
            let qx = (px - cx).abs() - bx;
            let qy = (py - cy).abs() - by;
            let ox = qx.max(0.0);
            let oy = qy.max(0.0);
            (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - rad
        });
    }

    /// Anti-aliased rounded rectangle border stroke.
    #[allow(clippy::too_many_arguments)]
    fn round_outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, t: f32, rgb: Rgb, a: f32) {
        let hw = ((x1 - x0) * 0.5).max(0.0);
        let hh = ((y1 - y0) * 0.5).max(0.0);
        let rad = r.min(hw).min(hh).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let bx = hw - rad;
        let by = hh - rad;
        let half_t = (t * 0.5).max(0.5);
        self.shape(
            (x0 - half_t, y0 - half_t, x1 + half_t, y1 + half_t),
            rgb,
            a,
            true,
            |px, py| {
                let qx = (px - cx).abs() - bx;
                let qy = (py - cy).abs() - by;
                let ox = qx.max(0.0);
                let oy = qy.max(0.0);
                let sd = (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - rad;
                sd.abs() - half_t
            },
        );
    }

    fn capsule(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: Rgb) {
        let r = h / 2.0;
        let (ax, bx, cy) = (x + r, x + w - r, y + r);
        self.shape((x, y, x + w, y + h), rgb, 1.0, true, |px, py| {
            let qx = px.clamp(ax, bx);
            ((px - qx).powi(2) + (py - cy).powi(2)).sqrt() - r
        });
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, rgb: Rgb) {
        self.shape((cx - r, cy - r, cx + r, cy + r), rgb, 1.0, true, |px, py| {
            ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r
        });
    }

    fn line(&mut self, (ax, ay): (f32, f32), (bx, by): (f32, f32), t: f32, rgb: Rgb) {
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let r = t / 2.0;
        let b = (ax.min(bx) - r, ay.min(by) - r, ax.max(bx) + r, ay.max(by) + r);
        self.shape(b, rgb, 1.0, true, |px, py| {
            let s = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
            ((px - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r
        });
    }

    fn chevron(&mut self, x: f32, y: f32, h: f32, right: bool, rgb: Rgb) {
        let w = h * 0.45 * if right { 1.0 } else { -1.0 };
        let t = (h * 0.14).max(1.4);
        self.line((x - w / 2.0, y - h / 2.0), (x + w / 2.0, y), t, rgb);
        self.line((x + w / 2.0, y), (x - w / 2.0, y + h / 2.0), t, rgb);
    }

    /// Converts BGRA DIB pixels into straight-alpha RGBA for the overlay blend pass.
    /// GDI leaves alpha 0 on touched glyph pixels, which become opaque (255).
    fn finish(mut self) -> Vec<[u8; 4]> {
        self.px()
            .chunks_exact(4)
            .map(|p| [p[2], p[1], p[0], if p[3] == 0 { 255 } else { p[3] }])
            .collect()
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: objects created by `new` and `font_for`, deselected before deletion.
        unsafe {
            SelectObject(self.dc, self.old);
            for &f in self.fonts.values() {
                DeleteObject(f);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

fn mix(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    (mix(a.0, b.0, t), mix(a.1, b.1, t), mix(a.2, b.2, t))
}

/// Width-aware 16:9 reference projection (`1920 × 1080` centered inside any aspect ratio).
#[derive(Clone, Copy)]
struct Geo {
    k: f32,
    ox: f32,
    oy: f32,
    text: f32,
}

impl Geo {
    fn for_size(w: u32, h: u32, text: f32) -> Self {
        let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
        Self {
            k,
            ox: (w as f32 - 1920.0 * k) / 2.0,
            oy: (h as f32 - 1080.0 * k) / 2.0,
            text,
        }
    }
    fn x(&self, v: f32) -> f32 {
        self.ox + v * self.k
    }
    fn y(&self, v: f32) -> f32 {
        self.oy + v * self.k
    }
    fn s(&self, v: f32) -> f32 {
        v * self.k
    }
    fn to_ref(&self, px: f32, py: f32) -> Option<(f32, f32)> {
        if self.k <= 0.0 {
            return None;
        }
        Some(((px - self.ox) / self.k, (py - self.oy) / self.k))
    }
    /// Fixed-scale font size for compact pills/badges so large text scales never clip pills.
    fn px_capped(&self, v: f32, max_scale: f32) -> u32 {
        (v * self.k * self.text.min(max_scale)).round().max(8.0) as u32
    }
}

fn effect_colors(tone: EffectTone, theme: MenuTheme) -> (Rgb, Rgb, Rgb) {
    match tone {
        EffectTone::Now => (EMERALD_BG, EMERALD, EMERALD),
        EffectTone::Reset => (CYAN_BG, CYAN, CYAN),
        EffectTone::Later => (AMBER_BG, AMBER, AMBER),
        EffectTone::Locked => (ROSE_BG, ROSE, ROSE),
        EffectTone::None => (theme.subcard, theme.border, IVORY),
    }
}

/// Draws a single row's control (toggle switch, segmented pills, progress slider, or choice pill).
#[allow(clippy::too_many_arguments)]
fn draw_control(
    c: &mut Canvas,
    geo: Geo,
    theme: MenuTheme,
    control: Control,
    value: &str,
    values: &[String],
    mid: f32,
    row_x1: f32,
    label_end: f32,
    picked: bool,
    dim: bool,
    pending: bool,
    yes_no: (&str, &str),
) {
    let mono_val: Font = (FontFamily::Mono, geo.px_capped(17.0, 1.15), 600);
    let mono_small: Font = (FontFamily::Mono, geo.px_capped(14.5, 1.15), 500);
    let ui_val: Font = (FontFamily::Ui, geo.px_capped(18.5, 1.15), 600);

    let ink = if dim {
        DIM
    } else if picked {
        WHITE
    } else {
        IVORY
    };
    let val_ink = if dim {
        DIM
    } else if pending {
        AMBER
    } else if picked {
        theme.accent
    } else {
        WHITE
    };

    let right_edge = row_x1 - geo.s(18.0);

    match control {
        Control::Switch(on) => {
            let sw_w = geo.s(54.0);
            let sw_h = geo.s(26.0);
            let sw_x = right_edge - sw_w;
            let track = if on {
                theme.accent
            } else if picked {
                TRACK_OFF_PICKED
            } else {
                TRACK_OFF
            };
            c.capsule(sw_x, mid - sw_h * 0.5, sw_w, sw_h, track);
            let thumb_r = sw_h * 0.5 - geo.s(3.2);
            let thumb_cx = if on { sw_x + sw_w - sw_h * 0.5 } else { sw_x + sw_h * 0.5 };
            c.disc(thumb_cx, mid, thumb_r, WHITE);
            let word = if on { yes_no.0 } else { yes_no.1 };
            c.text_right(
                sw_x - geo.s(12.0),
                mid,
                word,
                mono_val,
                if dim { DIM } else if on { theme.accent } else { DIM },
            );
        }
        Control::Segmented { active } => {
            let count = values.len().max(1);
            let seg_font: Font = (FontFamily::Ui, geo.px_capped(15.5, 1.12), 600);
            let max_total = (right_edge - label_end - geo.s(24.0)).clamp(geo.s(180.0), geo.s(410.0));
            let pill_h = geo.s(34.0);
            let pad = geo.s(3.0);
            let seg_w = (max_total - pad * 2.0) / count as f32;
            let x0 = right_edge - max_total;
            let y0 = mid - pill_h * 0.5;
            c.round_rect(x0, y0, right_edge, y0 + pill_h, geo.s(8.0), theme.subcard, 0.96, true);
            c.round_outline(
                x0,
                y0,
                right_edge,
                y0 + pill_h,
                geo.s(8.0),
                geo.s(1.0).max(1.0),
                if picked { theme.accent } else { theme.border_subtle },
                if picked { 0.55 } else { 0.75 },
            );
            for (i, seg) in values.iter().enumerate() {
                let sx0 = x0 + pad + i as f32 * seg_w;
                let sx1 = sx0 + seg_w;
                let is_on = active == Some(i);
                if is_on {
                    c.round_rect(
                        sx0 + geo.s(1.0),
                        y0 + pad,
                        sx1 - geo.s(1.0),
                        y0 + pill_h - pad,
                        geo.s(6.0),
                        if dim { MUTED } else { theme.accent },
                        1.0,
                        true,
                    );
                }
                let fitted = c.fitted(seg, seg_font, (seg_w - geo.s(8.0)).max(geo.s(16.0)));
                c.text_center(
                    (sx0 + sx1) * 0.5,
                    mid,
                    &fitted,
                    seg_font,
                    if is_on { INK } else if picked { IVORY } else { DIM },
                );
            }
        }
        Control::Slider { fraction } => {
            let chev_h = geo.s(13.0);
            let chev_r = right_edge - geo.s(4.0);
            let chev_l = chev_r - geo.s(26.0);
            let chev_ink = if picked { theme.accent } else { MUTED };
            c.chevron(chev_l, mid, chev_h, false, chev_ink);
            c.chevron(chev_r, mid, chev_h, true, chev_ink);

            let val_right = chev_l - geo.s(16.0);
            let val_room = geo.s(150.0);
            let shown = c.fitted(value, mono_val, val_room);
            let val_w = c.width(&shown, mono_val);
            c.text_right(val_right, mid, &shown, mono_val, val_ink);

            let track_end = val_right - val_w.max(geo.s(54.0)) - geo.s(16.0);
            let avail_track = (track_end - label_end - geo.s(24.0)).min(geo.s(180.0));
            if avail_track >= geo.s(64.0) {
                let track_x0 = track_end - avail_track;
                let track_h = geo.s(7.0);
                c.capsule(track_x0, mid - track_h * 0.5, avail_track, track_h, TRACK_OFF);
                let fill_w = (avail_track * fraction.clamp(0.0, 1.0)).max(track_h);
                if fraction > 0.001 {
                    c.capsule(
                        track_x0,
                        mid - track_h * 0.5,
                        fill_w.min(avail_track),
                        track_h,
                        if dim { MUTED } else { theme.accent },
                    );
                }
                let knob_x = track_x0 + avail_track * fraction.clamp(0.0, 1.0);
                let knob_r = if picked { geo.s(7.0) } else { geo.s(5.5) };
                c.disc(knob_x, mid, knob_r, if picked { WHITE } else { IVORY });
            }
        }
        Control::Choice => {
            let multi = values.len() > 1;
            let chev_h = geo.s(13.0);
            let mut end = right_edge;
            if multi {
                let chev_r = right_edge - geo.s(4.0);
                let chev_l = chev_r - geo.s(26.0);
                let chev_ink = if picked { theme.accent } else { MUTED };
                c.chevron(chev_l, mid, chev_h, false, chev_ink);
                c.chevron(chev_r, mid, chev_h, true, chev_ink);
                end = chev_l - geo.s(16.0);

                if let Some(i) = values.iter().position(|v| v == value) {
                    let count = format!("{}/{}", i + 1, values.len());
                    c.text_right(end, mid, &count, mono_small, if picked { IVORY } else { MUTED });
                    end -= c.width(&count, mono_small) + geo.s(14.0);
                }
            }
            let room = (end - label_end - geo.s(30.0)).max(geo.s(120.0));
            let shown = c.fitted(value, ui_val, room);
            let sw = c.width(&shown, ui_val);
            let pad_x = geo.s(12.0);
            let pad_y = geo.s(15.0);
            let bx0 = (end - sw - pad_x).max(label_end + geo.s(12.0));
            let bx1 = end + pad_x * 0.65;
            if picked || pending || !multi {
                let fill = if pending {
                    AMBER_BG
                } else if picked {
                    theme.badge_fill
                } else {
                    theme.subcard
                };
                let stroke = if pending {
                    AMBER
                } else if picked {
                    theme.accent
                } else {
                    theme.border_subtle
                };
                c.round_rect(bx0, mid - pad_y, bx1, mid + pad_y, geo.s(7.0), fill, 0.92, true);
                c.round_outline(
                    bx0,
                    mid - pad_y,
                    bx1,
                    mid + pad_y,
                    geo.s(7.0),
                    geo.s(1.0).max(1.0),
                    stroke,
                    if picked || pending { 0.75 } else { 0.65 },
                );
            }
            c.text_right(end, mid, &shown, ui_val, if multi { val_ink } else { ink });
        }
    }
}

/// Draws a keycap + label pair ending at `right` and returns the new left edge `x`.
#[allow(clippy::too_many_arguments)]
fn draw_footer_hint(
    c: &mut Canvas,
    geo: Geo,
    theme: MenuTheme,
    right: f32,
    mid: f32,
    keycap: &str,
    label: &str,
) -> f32 {
    let key_font: Font = (FontFamily::Mono, geo.px_capped(13.5, 1.1), 700);
    let lbl_font: Font = (FontFamily::Ui, geo.px_capped(15.0, 1.1), 500);
    let lw = c.width(label, lbl_font);
    let kw = c.width(keycap, key_font);
    let cap_w = (kw + geo.s(14.0)).max(geo.s(26.0));
    let cap_h = geo.s(24.0);
    let gap = geo.s(8.0);
    let lbl_x = right - lw;
    let cap_x1 = lbl_x - gap;
    let cap_x0 = cap_x1 - cap_w;

    c.round_rect(cap_x0, mid - cap_h * 0.5, cap_x1, mid + cap_h * 0.5, geo.s(5.0), theme.subcard, 0.95, true);
    c.round_outline(
        cap_x0,
        mid - cap_h * 0.5,
        cap_x1,
        mid + cap_h * 0.5,
        geo.s(5.0),
        geo.s(1.0).max(1.0),
        theme.border,
        0.75,
    );
    c.text_center((cap_x0 + cap_x1) * 0.5, mid, keycap, key_font, theme.accent);
    c.text(lbl_x, mid, label, lbl_font, IVORY);
    cap_x0
}

/// Renders the entire 3-zone AAA F10 sidebar menu into an output-sized RGBA buffer.
fn paint(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    if w < 64 || h < 36 {
        return None;
    }
    let mut c = Canvas::new(w, h, v.chinese)?;
    let theme = MenuTheme::active();
    let geo = Geo::for_size(w, h, v.text);

    // 1. Full-bleed translucent obsidian-glass backdrop tinted by `panel_color`.
    {
        let alpha = (255.0 * (1.0 - f32::from(v.see) / 100.0)).round() as u8;
        let (fw, fh) = ((w.max(2) - 1) as f32, (h.max(2) - 1) as f32);
        let px = c.px();
        for y in 0..h as usize {
            let ty = y as f32 / fh;
            let l = mix_rgb(theme.bg_tl, theme.bg_bl, ty);
            let r = mix_rgb(theme.bg_tr, theme.bg_br, ty);
            for x in 0..w as usize {
                let col = mix_rgb(l, r, x as f32 / fw);
                let i = (y * w as usize + x) * 4;
                px[i..i + 4].copy_from_slice(&[col.2, col.1, col.0, alpha]);
            }
        }
    }

    let line_t = geo.s(1.0).max(1.0);
    let card_r = geo.s(12.0);

    // 2. Top Header Bar (~74px ref) with brand title, badge, and live telemetry pill.
    c.rect(0.0, 0.0, w as f32, geo.y(HEADER_H), theme.header_bg, 0.90, true);
    c.rect(0.0, 0.0, w as f32, geo.s(3.0).max(2.0), theme.accent, 1.0, true);
    c.rect(0.0, geo.y(HEADER_H) - line_t, w as f32, geo.y(HEADER_H), theme.border, 0.55, true);

    let hdr_mid = geo.y(HEADER_H * 0.5 + 1.0);
    let brand_font: Font = (FontFamily::Ui, geo.px_capped(23.0, 1.15), 700);
    let badge_font: Font = (FontFamily::Mono, geo.px_capped(13.5, 1.15), 700);
    let brand = "BATTLEMAGE UNIFIED";
    c.text(geo.x(SIDEBAR_X0 + 6.0), hdr_mid, brand, brand_font, WHITE);
    let bw = c.width(brand, brand_font);

    let tag_x0 = geo.x(SIDEBAR_X0 + 22.0) + bw;
    let tag_text = upper(&v.title, v.chinese);
    let tw = c.width(&tag_text, badge_font);
    let tag_x1 = tag_x0 + tw + geo.s(18.0);
    c.round_rect(
        tag_x0,
        hdr_mid - geo.s(13.0),
        tag_x1,
        hdr_mid + geo.s(13.0),
        geo.s(6.0),
        theme.badge_fill,
        0.95,
        true,
    );
    c.round_outline(
        tag_x0,
        hdr_mid - geo.s(13.0),
        tag_x1,
        hdr_mid + geo.s(13.0),
        geo.s(6.0),
        line_t,
        theme.accent,
        0.65,
    );
    c.text_center((tag_x0 + tag_x1) * 0.5, hdr_mid, &tag_text, badge_font, theme.accent);

    // Right side of header: live telemetry pill (Console + FPS + VRAM or version).
    let mut tele_parts = vec![v.console_pill.clone()];
    if let Some(fps) = &v.telemetry_fps {
        tele_parts.push(fps.clone());
    }
    if let Some(vram) = &v.telemetry_vram {
        tele_parts.push(format!("VRAM {vram}"));
    }
    if tele_parts.len() == 1 {
        tele_parts.push("v0.3-unified".to_owned());
    }
    let tele_str = tele_parts.join("  ·  ");
    let tele_font: Font = (FontFamily::Mono, geo.px_capped(14.5, 1.12), 600);
    let tele_w = c.width(&tele_str, tele_font);
    let tele_x1 = geo.x(INSPECTOR_X1);
    let tele_x0 = tele_x1 - tele_w - geo.s(36.0);
    c.round_rect(
        tele_x0,
        hdr_mid - geo.s(17.0),
        tele_x1,
        hdr_mid + geo.s(17.0),
        geo.s(17.0),
        theme.subcard,
        0.95,
        true,
    );
    c.round_outline(
        tele_x0,
        hdr_mid - geo.s(17.0),
        tele_x1,
        hdr_mid + geo.s(17.0),
        geo.s(17.0),
        line_t,
        theme.border,
        0.70,
    );
    c.disc(tele_x0 + geo.s(14.0), hdr_mid, geo.s(4.0), EMERALD);
    c.text(tele_x0 + geo.s(26.0), hdr_mid, &tele_str, tele_font, IVORY);

    if v.pending_any {
        let pend_str = "RESTART PENDING";
        let pw = c.width(pend_str, badge_font);
        let px1 = tele_x0 - geo.s(12.0);
        let px0 = px1 - pw - geo.s(20.0);
        c.round_rect(
            px0,
            hdr_mid - geo.s(15.0),
            px1,
            hdr_mid + geo.s(15.0),
            geo.s(15.0),
            AMBER_BG,
            0.95,
            true,
        );
        c.round_outline(
            px0,
            hdr_mid - geo.s(15.0),
            px1,
            hdr_mid + geo.s(15.0),
            geo.s(15.0),
            line_t,
            AMBER,
            0.85,
        );
        c.text_center((px0 + px1) * 0.5, hdr_mid, pend_str, badge_font, AMBER);
    }

    // 3. Zone 1 — Left Vertical Sidebar (290px ref, ZERO horizontal clipping).
    c.round_rect(
        geo.x(SIDEBAR_X0),
        geo.y(BODY_TOP),
        geo.x(SIDEBAR_X1),
        geo.y(BODY_BOTTOM),
        card_r,
        theme.card,
        0.84,
        true,
    );
    c.round_outline(
        geo.x(SIDEBAR_X0),
        geo.y(BODY_TOP),
        geo.x(SIDEBAR_X1),
        geo.y(BODY_BOTTOM),
        card_r,
        line_t,
        theme.border,
        0.55,
    );

    let micro_font: Font = (FontFamily::Mono, geo.px_capped(12.5, 1.1), 700);
    let side_hdr_y = geo.y(BODY_TOP + 26.0);
    c.text(geo.x(SIDEBAR_X0 + 18.0), side_hdr_y, "CATEGORIES", micro_font, MUTED);
    let cat_keys = if v.pad { "LB / RB" } else { "Q / E" };
    c.text_right(geo.x(SIDEBAR_X1 - 16.0), side_hdr_y, cat_keys, micro_font, theme.accent);
    c.rect(
        geo.x(SIDEBAR_X0 + 14.0),
        geo.y(BODY_TOP + 46.0),
        geo.x(SIDEBAR_X1 - 14.0),
        geo.y(BODY_TOP + 46.0) + line_t,
        theme.border_subtle,
        0.75,
        true,
    );

    let tab_font_active: Font = (FontFamily::Ui, geo.px_capped(18.5, 1.15), 700);
    let tab_font_idle: Font = (FontFamily::Ui, geo.px_capped(18.5, 1.15), 500);
    let count_font: Font = (FontFamily::Mono, geo.px_capped(13.0, 1.1), 700);

    let mut sy = BODY_TOP + 60.0;
    let mut drew_untested_sep = false;
    for (i, tab_info) in v.tabs.iter().enumerate() {
        if tab_info.untested && !drew_untested_sep {
            drew_untested_sep = true;
            sy += 8.0;
            c.rect(
                geo.x(SIDEBAR_X0 + 16.0),
                geo.y(sy),
                geo.x(SIDEBAR_X1 - 16.0),
                geo.y(sy) + line_t,
                theme.border_subtle,
                0.70,
                true,
            );
            sy += 20.0;
            c.text(geo.x(SIDEBAR_X0 + 18.0), geo.y(sy), "ADVANCED / ENGINE", micro_font, MUTED);
            sy += 18.0;
        }
        let item_h = 54.0;
        let active = i == v.tab;
        let hovered = !active && v.hover == Some(HoverTarget::Sidebar(i));
        let ix0 = geo.x(SIDEBAR_X0 + 10.0);
        let ix1 = geo.x(SIDEBAR_X1 - 10.0);
        let iy0 = geo.y(sy);
        let iy1 = geo.y(sy + item_h - 4.0);
        let imid = (iy0 + iy1) * 0.5;

        if active {
            c.round_rect(ix0, iy0, ix1, iy1, geo.s(9.0), theme.accent_fill, 0.96, true);
            c.round_outline(ix0, iy0, ix1, iy1, geo.s(9.0), line_t, theme.accent, 0.55);
            c.round_rect(
                ix0 + geo.s(2.0),
                iy0 + geo.s(7.0),
                ix0 + geo.s(6.5),
                iy1 - geo.s(7.0),
                geo.s(2.5),
                theme.accent,
                1.0,
                true,
            );
        } else if hovered {
            c.round_rect(ix0, iy0, ix1, iy1, geo.s(9.0), theme.subcard, 0.92, true);
            c.round_outline(ix0, iy0, ix1, iy1, geo.s(9.0), line_t, theme.accent, 0.45);
        }

        let badge_reserve = if tab_info.modified > 0 { geo.s(42.0) } else { geo.s(12.0) };
        let tf = if active { tab_font_active } else { tab_font_idle };
        let name_room = (ix1 - ix0) - geo.s(22.0) - badge_reserve;
        let fitted = c.fitted(&tab_info.name, tf, name_room);
        c.text(
            ix0 + geo.s(18.0),
            imid,
            &fitted,
            tf,
            if active || hovered { WHITE } else { IVORY },
        );

        if tab_info.modified > 0 {
            let badge = tab_info.modified.to_string();
            let bw = c.width(&badge, count_font);
            let pill_w = (bw + geo.s(14.0)).max(geo.s(24.0));
            let pill_h = geo.s(22.0);
            let px1 = ix1 - geo.s(10.0);
            let px0 = px1 - pill_w;
            c.round_rect(
                px0,
                imid - pill_h * 0.5,
                px1,
                imid + pill_h * 0.5,
                pill_h * 0.5,
                if active { theme.accent } else { theme.badge_fill },
                0.96,
                true,
            );
            c.text_center(
                (px0 + px1) * 0.5,
                imid,
                &badge,
                count_font,
                if active { INK } else { theme.accent },
            );
        }

        sy += item_h;
    }

    // 4. Zone 2 — Center Settings List (980px ref).
    c.round_rect(
        geo.x(LIST_CARD_X0),
        geo.y(BODY_TOP),
        geo.x(LIST_CARD_X1),
        geo.y(BODY_BOTTOM),
        card_r,
        theme.card,
        0.84,
        true,
    );
    c.round_outline(
        geo.x(LIST_CARD_X0),
        geo.y(BODY_TOP),
        geo.x(LIST_CARD_X1),
        geo.y(BODY_BOTTOM),
        card_r,
        line_t,
        theme.border,
        0.55,
    );

    let list_hdr_y = geo.y(BODY_TOP + 28.0);
    let cat_title = v.tabs.get(v.tab).map_or("", |tab_info| tab_info.name.as_str());
    let cat_font: Font = (FontFamily::Ui, geo.px_capped(22.0, 1.15), 700);
    c.text(geo.x(LIST_CARD_X0 + 22.0), list_hdr_y, cat_title, cat_font, WHITE);
    c.rect(
        geo.x(LIST_CARD_X0 + 18.0),
        geo.y(BODY_TOP + 54.0),
        geo.x(LIST_CARD_X1 - 18.0),
        geo.y(BODY_TOP + 54.0) + line_t,
        theme.border_subtle,
        0.75,
        true,
    );

    let ys = &v.layout.bounds;
    let scroll = v.layout.scroll;
    let content_end = ys.last().map_or(LIST_TOP, |&(_, end)| end);
    let row_x0 = geo.x(LIST_CARD_X0 + 18.0);
    let row_x1 = geo.x(LIST_CARD_X1 - 24.0);
    let heading_font: Font = (FontFamily::Ui, geo.px_capped(15.0, 1.15), 700);
    let label_font: Font = (FontFamily::Ui, geo.px_capped(20.0, 1.2), 500);
    let label_font_picked: Font = (FontFamily::Ui, geo.px_capped(20.0, 1.2), 600);
    let yes_no = (v.words.on.as_str(), v.words.off.as_str());

    let mut counter = (0usize, 0usize);
    for (i, (line, &(y0, y1))) in v.lines.iter().zip(ys).enumerate() {
        let mut row_idx = 0usize;
        if matches!(line, Line::Row { .. }) {
            row_idx = counter.1;
            counter.1 += 1;
            if i == v.picked {
                counter.0 = counter.1;
            }
        }
        let (y0, y1) = (y0 - scroll, y1 - scroll);
        if y0 < LIST_TOP - 0.5 || y1 > LIST_BOTTOM + 0.5 {
            continue;
        }
        if matches!(line, Line::Heading(_))
            && ys.get(i + 1).is_some_and(|&(_, next)| next - scroll > LIST_BOTTOM + 0.5)
        {
            continue;
        }
        let mid = geo.y((y0 + y1) * 0.5);
        match line {
            Line::Heading(title) => {
                c.text(row_x0 + geo.s(4.0), geo.y(y0 + 24.0), title, heading_font, theme.accent);
                let hw = c.width(title, heading_font);
                let rule_x0 = (row_x0 + hw + geo.s(18.0)).min(row_x1);
                if rule_x0 + geo.s(20.0) < row_x1 {
                    c.rect(
                        rule_x0,
                        geo.y(y0 + 24.0),
                        row_x1,
                        geo.y(y0 + 24.0) + line_t,
                        theme.border_subtle,
                        0.65,
                        true,
                    );
                }
            }
            Line::Row {
                label,
                value,
                values,
                control,
                dim,
                pending,
                modified,
            } => {
                let picked = i == v.picked;
                let hovered = !picked && v.hover == Some(HoverTarget::Row(row_idx));
                let ry0 = geo.y(y0 + 3.0);
                let ry1 = geo.y(y1 - 3.0);
                let r_rad = geo.s(9.0);
                if picked {
                    c.round_rect(row_x0, ry0, row_x1, ry1, r_rad, theme.accent_fill, 0.96, true);
                    c.round_outline(
                        row_x0,
                        ry0,
                        row_x1,
                        ry1,
                        r_rad,
                        geo.s(1.2).max(1.0),
                        theme.accent,
                        0.62,
                    );
                    c.round_rect(
                        row_x0 + geo.s(2.0),
                        ry0 + geo.s(8.0),
                        row_x0 + geo.s(6.5),
                        ry1 - geo.s(8.0),
                        geo.s(2.5),
                        theme.accent,
                        1.0,
                        true,
                    );
                } else if hovered {
                    c.round_rect(row_x0, ry0, row_x1, ry1, r_rad, theme.subcard, 0.94, true);
                    c.round_outline(
                        row_x0,
                        ry0,
                        row_x1,
                        ry1,
                        r_rad,
                        line_t,
                        theme.accent,
                        0.45,
                    );
                } else {
                    c.round_rect(row_x0, ry0, row_x1, ry1, r_rad, theme.card_row, 0.72, true);
                    c.round_outline(
                        row_x0,
                        ry0,
                        row_x1,
                        ry1,
                        r_rad,
                        line_t,
                        theme.border_subtle,
                        0.32,
                    );
                }

                // Modified / pending status dot at left edge of row.
                if *pending {
                    c.disc(row_x0 + geo.s(15.0), mid, geo.s(3.8), AMBER);
                } else if *modified {
                    c.disc(row_x0 + geo.s(15.0), mid, geo.s(3.6), theme.accent);
                }

                let lf = if picked { label_font_picked } else { label_font };
                let label_ink = if *dim {
                    DIM
                } else if picked || hovered {
                    WHITE
                } else {
                    IVORY
                };
                let label_x = row_x0 + geo.s(28.0);
                let label_max = geo.s(430.0);
                let fitted_label = c.fitted(label, lf, label_max);
                c.text(label_x, mid, &fitted_label, lf, label_ink);
                let label_end = label_x + c.width(&fitted_label, lf);

                draw_control(
                    &mut c,
                    geo,
                    theme,
                    *control,
                    value,
                    values,
                    mid,
                    row_x1,
                    label_end,
                    picked,
                    *dim,
                    *pending,
                    yes_no,
                );
            }
        }
    }

    // Row index readout in center card header ("4 / 22" in JetBrains Mono).
    if counter.0 > 0 {
        let cf: Font = (FontFamily::Mono, geo.px_capped(15.5, 1.12), 600);
        let text = format!("{} / {}", counter.0, counter.1);
        c.text_right(geo.x(LIST_CARD_X1 - 22.0), list_hdr_y, &text, cf, DIM);
    }

    // Thin rounded scrollbar along right edge of center card.
    let total = content_end - LIST_TOP;
    if total > LIST_BOTTOM - LIST_TOP + 0.5 {
        let sx0 = geo.x(LIST_CARD_X1 - 12.0);
        let sx1 = geo.x(LIST_CARD_X1 - 6.0);
        c.round_rect(sx0, geo.y(LIST_TOP), sx1, geo.y(LIST_BOTTOM), geo.s(3.0), theme.subcard, 0.7, true);
        let shown = (LIST_BOTTOM - LIST_TOP) / total;
        let t0 = LIST_TOP + (LIST_BOTTOM - LIST_TOP) * (scroll / total);
        let t1 = (t0 + (LIST_BOTTOM - LIST_TOP) * shown).min(LIST_BOTTOM);
        c.round_rect(sx0, geo.y(t0), sx1, geo.y(t1), geo.s(3.0), theme.accent, 0.80, true);
    }

    // 5. Zone 3 — Right Inspector Panel (570px ref).
    c.round_rect(
        geo.x(INSPECTOR_X0),
        geo.y(BODY_TOP),
        geo.x(INSPECTOR_X1),
        geo.y(BODY_BOTTOM),
        card_r,
        theme.card,
        0.84,
        true,
    );
    c.round_outline(
        geo.x(INSPECTOR_X0),
        geo.y(BODY_TOP),
        geo.x(INSPECTOR_X1),
        geo.y(BODY_BOTTOM),
        card_r,
        line_t,
        theme.border,
        0.55,
    );

    let ix0 = geo.x(INSPECTOR_X0 + 24.0);
    let ix1 = geo.x(INSPECTOR_X1 - 24.0);
    let iroom = ix1 - ix0;
    let mut iy = BODY_TOP + 34.0;

    let insp_title_font: Font = (FontFamily::Ui, geo.px_capped(23.0, 1.18), 700);
    for line in c.wrap(&v.help_title, insp_title_font, iroom).into_iter().take(2) {
        c.text(ix0, geo.y(iy), &line, insp_title_font, WHITE);
        iy += 31.0;
    }

    // Color-coded "Takes effect" pill badge.
    if !v.effect.label.is_empty() && v.effect.tone != EffectTone::None {
        iy += 6.0;
        let (bg, border_c, txt_c) = effect_colors(v.effect.tone, theme);
        let eff_font: Font = (FontFamily::Mono, geo.px_capped(13.5, 1.12), 700);
        let badge_txt = format!("TAKES EFFECT: {}", upper(&v.effect.label, v.chinese));
        let fitted = c.fitted(&badge_txt, eff_font, iroom - geo.s(26.0));
        let ew = c.width(&fitted, eff_font);
        let pill_h = geo.s(28.0);
        let py0 = geo.y(iy) - pill_h * 0.5;
        let px1 = (ix0 + ew + geo.s(26.0)).min(ix1);
        c.round_rect(ix0, py0, px1, py0 + pill_h, pill_h * 0.5, bg, 0.96, true);
        c.round_outline(ix0, py0, px1, py0 + pill_h, pill_h * 0.5, line_t, border_c, 0.85);
        c.disc(ix0 + geo.s(12.0), geo.y(iy), geo.s(3.5), txt_c);
        c.text(ix0 + geo.s(22.0), geo.y(iy), &fitted, eff_font, txt_c);
        iy += 28.0;
    } else {
        iy += 6.0;
    }

    c.rect(ix0, geo.y(iy), ix1, geo.y(iy) + geo.s(1.5).max(1.0), theme.accent, 0.65, true);
    iy += 18.0;

    // Current vs Default comparison card in JetBrains Mono.
    if let (Some(cur), Some(def)) = (&v.current_value, &v.default_value) {
        let box_h = 74.0;
        c.round_rect(ix0, geo.y(iy), ix1, geo.y(iy + box_h), geo.s(9.0), theme.subcard, 0.94, true);
        c.round_outline(
            ix0,
            geo.y(iy),
            ix1,
            geo.y(iy + box_h),
            geo.s(9.0),
            line_t,
            theme.border_subtle,
            0.65,
        );
        let mid_x = (ix0 + ix1) * 0.5;
        c.rect(
            mid_x,
            geo.y(iy + 12.0),
            mid_x + line_t,
            geo.y(iy + box_h - 12.0),
            theme.border_subtle,
            0.60,
            true,
        );
        let col_w = (mid_x - ix0) - geo.s(24.0);
        let val_mono: Font = (FontFamily::Mono, geo.px_capped(16.5, 1.12), 600);

        c.text(ix0 + geo.s(14.0), geo.y(iy + 21.0), "CURRENT", micro_font, MUTED);
        let cur_fit = c.fitted(cur, val_mono, col_w);
        c.text(
            ix0 + geo.s(14.0),
            geo.y(iy + 49.0),
            &cur_fit,
            val_mono,
            if v.selected_modified { theme.accent } else { WHITE },
        );

        c.text(mid_x + geo.s(14.0), geo.y(iy + 21.0), "DEFAULT", micro_font, MUTED);
        let def_fit = c.fitted(def, val_mono, col_w);
        c.text(mid_x + geo.s(14.0), geo.y(iy + 49.0), &def_fit, val_mono, IVORY);

        iy += box_h + 22.0;
    }

    // Wrapped description.
    let help_font: Font = (FontFamily::Ui, geo.px_capped(18.5, 1.15), 400);
    let help_strong: Font = (FontFamily::Ui, geo.px_capped(18.5, 1.15), 600);
    let step = 29.0;
    for line in c.wrap(&v.help_text, help_font, iroom) {
        if iy > BODY_BOTTOM - 90.0 {
            break;
        }
        c.text(ix0, geo.y(iy), &line, help_font, IVORY);
        iy += step;
    }

    // Additional notes (render resolution, active status, untested notice).
    if !v.notes.is_empty() {
        iy += 12.0;
        let note_font: Font = (FontFamily::Ui, geo.px_capped(16.5, 1.12), 400);
        for note in &v.notes {
            let (warn, plain) = note.split_once('\t').unwrap_or((note.as_str(), ""));
            for (part, ink) in [(warn, AMBER), (plain, DIM)] {
                for line in c.wrap(part, note_font, iroom) {
                    if iy > BODY_BOTTOM - 32.0 {
                        break;
                    }
                    c.text(ix0, geo.y(iy), &line, note_font, ink);
                    iy += 25.0;
                }
            }
        }
    }

    // Compact options summary when not in picker modal and room remains.
    if v.choosing.is_none() && v.options.len() > 1 && iy + 70.0 < BODY_BOTTOM {
        iy += 14.0;
        c.text(ix0, geo.y(iy), &upper(&v.words.options, v.chinese), micro_font, theme.accent);
        iy += 26.0;
        let opt_font: Font = (FontFamily::Ui, geo.px_capped(16.5, 1.12), 400);
        let opt_strong: Font = (FontFamily::Ui, geo.px_capped(16.5, 1.12), 700);
        for (opt_text, is_cur) in &v.options {
            if iy > BODY_BOTTOM - 22.0 {
                break;
            }
            if *is_cur {
                c.disc(ix0 + geo.s(6.0), geo.y(iy), geo.s(3.5), theme.accent);
            }
            let fitted = c.fitted(opt_text, opt_font, iroom - geo.s(22.0));
            c.text(
                ix0 + geo.s(18.0),
                geo.y(iy),
                &fitted,
                if *is_cur { opt_strong } else { opt_font },
                if *is_cur { theme.accent } else { DIM },
            );
            iy += 26.0;
        }
    }

    // 6. Elevated Dropdown / Choice Picker Modal when `Enter` opened `choosing`.
    if let Some(cursor) = v.choosing
        && let Some(geom) = choice_modal_geom(v.options.len(), cursor)
    {
        // Dim the left/center panes slightly so focus snaps to the choice picker.
        c.rect(
            geo.x(SIDEBAR_X0),
            geo.y(BODY_TOP),
            geo.x(LIST_CARD_X1),
            geo.y(BODY_BOTTOM),
            INK,
            0.48,
            false,
        );

        let modal_x0 = geo.x(geom.modal.x0);
        let modal_x1 = geo.x(geom.modal.x1);
        let modal_y0 = geo.y(geom.modal.y0);
        let modal_y1 = geo.y(geom.modal.y1);

        c.round_rect(modal_x0, modal_y0, modal_x1, modal_y1, card_r, theme.header_bg, 0.98, true);
        c.round_outline(
            modal_x0,
            modal_y0,
            modal_x1,
            modal_y1,
            card_r,
            geo.s(1.6).max(1.5),
            theme.accent,
            0.85,
        );

        let mx0 = modal_x0 + geo.s(22.0);
        let mx1 = modal_x1 - geo.s(22.0);
        let title_fit = c.fitted(&v.help_title, help_strong, mx1 - mx0 - geo.s(70.0));
        c.text(mx0, modal_y0 + geo.s(28.0), &title_fit, help_strong, WHITE);
        let pos_txt = format!("{} / {}", cursor + 1, v.options.len());
        c.text_right(mx1, modal_y0 + geo.s(28.0), &pos_txt, micro_font, theme.accent);
        c.rect(
            mx0,
            modal_y0 + geo.s(50.0),
            mx1,
            modal_y0 + geo.s(50.0) + line_t,
            theme.border,
            0.70,
            true,
        );

        for ((idx, rect), (opt_text, is_cur)) in
            geom.rows.iter().zip(v.options[geom.start..geom.end].iter())
        {
            let is_pick = *idx == cursor;
            let is_hover = !is_pick && v.hover == Some(HoverTarget::Choice(*idx));
            let ry0 = geo.y(rect.y0);
            let ry1 = geo.y(rect.y1);
            let rmid = (ry0 + ry1) * 0.5;
            if is_pick {
                c.round_rect(mx0, ry0, mx1, ry1, geo.s(8.0), theme.accent_fill, 0.98, true);
                c.round_outline(mx0, ry0, mx1, ry1, geo.s(8.0), line_t, theme.accent, 0.70);
                c.round_rect(
                    mx0 + geo.s(2.0),
                    ry0 + geo.s(6.0),
                    mx0 + geo.s(6.0),
                    ry1 - geo.s(6.0),
                    geo.s(2.0),
                    theme.accent,
                    1.0,
                    true,
                );
            } else if is_hover {
                c.round_rect(mx0, ry0, mx1, ry1, geo.s(8.0), theme.subcard, 0.95, true);
                c.round_outline(mx0, ry0, mx1, ry1, geo.s(8.0), line_t, theme.accent, 0.50);
            }
            if *is_cur {
                c.disc(mx1 - geo.s(14.0), rmid, geo.s(4.0), theme.accent);
            }
            let fitted = c.fitted(
                opt_text,
                if is_pick || *is_cur { help_strong } else { help_font },
                mx1 - mx0 - geo.s(46.0),
            );
            c.text(
                mx0 + geo.s(18.0),
                rmid,
                &fitted,
                if is_pick || *is_cur { help_strong } else { help_font },
                if is_pick || is_hover { WHITE } else if *is_cur { theme.accent } else { IVORY },
            );
        }

        let picker_foot = if v.pad {
            "D-PAD Move   ·   A Apply   ·   B Cancel"
        } else {
            "↑/↓ Move   ·   Enter Apply   ·   Esc Cancel"
        };
        c.text_center((mx0 + mx1) * 0.5, modal_y1 - geo.s(22.0), picker_foot, micro_font, DIM);
    }

    // 7. Bottom Footer Legend (~52px ref).
    c.rect(0.0, geo.y(FOOTER_Y0), w as f32, h as f32, theme.header_bg, 0.92, true);
    c.rect(0.0, geo.y(FOOTER_Y0), w as f32, geo.y(FOOTER_Y0) + line_t, theme.border, 0.55, true);

    let foot_mid = geo.y(FOOTER_Y0 + 28.0);
    let mut right = geo.x(INSPECTOR_X1);
    let hints: &[(&str, &str)] = if v.pad {
        &[
            ("LB/RB", "Category"),
            ("D-PAD", "Select / Adjust"),
            ("A", "Choose"),
            ("Y", "Reset Tab"),
            ("B", "Close"),
        ]
    } else {
        &[
            ("Q/E", "Category"),
            ("↑/↓", "Select"),
            ("←/→", "Adjust"),
            ("ENTER", "Choose"),
            ("R", "Reset Tab"),
            ("M", "Classic"),
            ("F10", "Close"),
        ]
    };
    for &(keycap, label) in hints.iter().rev() {
        right = draw_footer_hint(&mut c, geo, theme, right, foot_mid, keycap, label);
        right -= geo.s(18.0);
    }

    if let Some(note) = &v.foot_note {
        let nf: Font = (FontFamily::Ui, geo.px_capped(15.5, 1.12), 600);
        let note_x = geo.x(SIDEBAR_X0 + 6.0);
        let room = (right - note_x - geo.s(16.0)).max(geo.s(120.0));
        let fitted = c.fitted(note, nf, room);
        c.text(note_x, foot_mid, &fitted, nf, AMBER);
    }

    // 8. Reset-Tab Confirmation Modal.
    if v.ask_reset {
        c.rect(0.0, 0.0, w as f32, h as f32, INK, 0.72, false);
        let dx0 = geo.x(610.0);
        let dx1 = geo.x(1310.0);
        let dy0 = geo.y(380.0);
        let dy1 = geo.y(690.0);
        c.round_rect(dx0, dy0, dx1, dy1, geo.s(14.0), theme.header_bg, 0.98, true);
        c.round_outline(dx0, dy0, dx1, dy1, geo.s(14.0), geo.s(1.6).max(1.5), AMBER, 0.85);

        let title_f: Font = (FontFamily::Ui, geo.px_capped(28.0, 1.15), 700);
        let mut ty = 438.0;
        for line in c.wrap(&v.words.reset_title, title_f, dx1 - dx0 - geo.s(64.0)) {
            c.text(dx0 + geo.s(32.0), geo.y(ty), &line, title_f, WHITE);
            ty += 38.0;
        }
        c.rect(
            dx0 + geo.s(32.0),
            geo.y(ty + 6.0),
            dx1 - geo.s(32.0),
            geo.y(ty + 6.0) + geo.s(1.5).max(1.0),
            AMBER,
            0.75,
            true,
        );
        ty += 34.0;
        for line in c.wrap(&v.words.reset_text, help_font, dx1 - dx0 - geo.s(64.0)) {
            c.text(dx0 + geo.s(32.0), geo.y(ty), &line, help_font, IVORY);
            ty += 30.0;
        }
        let btn_mid = dy1 - geo.s(38.0);
        let mut bx = dx1 - geo.s(32.0);
        let no_key = if v.pad { "B" } else { "ESC" };
        let yes_key = if v.pad { "A" } else { "ENTER" };
        bx = draw_footer_hint(&mut c, geo, theme, bx, btn_mid, no_key, &v.words.no);
        bx -= geo.s(26.0);
        draw_footer_hint(&mut c, geo, theme, bx, btn_mid, yes_key, &v.words.yes);
    }

    Some((w, h, c.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Opt, SETTINGS, file};
    use larp_game::settings::UNUSED_BY_TITLE_KEYS;

    fn fresh_state() -> State {
        State {
            // Nonexistent directory under temp_dir so `save()` never creates stray files in the repo.
            path: std::env::temp_dir()
                .join("larp-hle-look-test-nowrite")
                .join("settings.ini"),
            file: file::File::parse(""),
            opts: SETTINGS
                .iter()
                .map(|def| Opt {
                    def,
                    wanted: None,
                    running: None,
                    queued: None,
                    title: None,
                    env: None,
                })
                .collect(),
            menu: Default::default(),
            manager: None,
            live: false,
            applied: false,
        }
    }

    #[test]
    fn fresh_install_defaults_to_modern_sidebar_menu_and_m_toggles_classic() {
        let mut state = fresh_state();
        assert!(!menu::classic(&state), "fresh state must default to modern sidebar F10 menu");
        act_on(&mut state, STYLE);
        assert!(menu::classic(&state), "M must toggle to classic menu");
        menu::switch_style(&mut state);
        assert!(!menu::classic(&state), "switching style again returns to modern sidebar");
    }

    #[test]
    fn untested_tabs() {
        assert_eq!(untested_tab("shadow_soft_shadows"), 1);
        assert_eq!(untested_tab("rt_local_shadows"), 1);
        assert_eq!(untested_tab("water_quality"), 3);
        assert_eq!(untested_tab("texture_distance_hd_models"), 2);
        assert_eq!(untested_tab("object_detail_distance"), 2);
        assert_eq!(untested_tab("lighting_quality"), 0);
    }

    #[test]
    fn the_display_tab_has_the_hdr_and_screen_effect_rows_and_each_is_an_option() {
        let display = LAYOUT.iter().find(|(tab, _)| *tab == "look.tab.display").expect("display tab");
        let section = |title: &str| display.1.iter().find(|(t, _)| *t == title).map(|(_, keys)| *keys);
        assert_eq!(section("look.section.hdr"), Some(&["hdr", "hdr_paper_white", "hdr_peak_nits"][..]));
        assert_eq!(section("look.section.effects"), Some(&["vignette", "film_grain", "lens_flares"][..]));
        for key in [
            "hdr",
            "hdr_paper_white",
            "hdr_peak_nits",
            "vignette",
            "film_grain",
            "lens_flares",
            "motion_blur",
        ] {
            assert!(larp_game::settings::SETTINGS.iter().any(|s| s.key == key), "{key} is no option");
            assert!(
                LAYOUT.iter().flat_map(|(_, sections)| sections.iter()).any(|(_, keys)| keys.contains(&key)),
                "{key} has no row"
            );
        }
    }

    #[test]
    fn the_display_tab_has_the_weather_fix_row_and_it_is_an_option() {
        let display = LAYOUT.iter().find(|(tab, _)| *tab == "look.tab.display").expect("display tab");
        let section = display.1.iter().find(|(title, _)| *title == "look.section.weather").map(|(_, keys)| *keys);
        assert_eq!(section, Some(&["weather_fix"][..]));
        assert!(larp_game::settings::SETTINGS.iter().any(|s| s.key == "weather_fix"), "weather_fix is no option");
        for key in ["look.section.weather", "setting.weather_fix.label", "setting.weather_fix.about"] {
            assert_ne!(larp_core::i18n::text(key), key, "{key} has no text");
        }
    }

    #[test]
    fn controls_tab_includes_keyboard_driving_toggle() {
        let controls = LAYOUT
            .iter()
            .find(|(tab, _)| *tab == "look.tab.controls")
            .expect("controls tab");
        assert!(controls.1.iter().any(|(_, items)| items.contains(&"*keyboard_driving")));
    }

    #[test]
    fn unused_by_title_keys_are_hidden_from_all_f10_tabs() {
        let state = fresh_state();
        let all_tabs = tabs(&state);
        assert!(all_tabs.len() >= 10, "expected primary + untested tabs");
        for tab in &all_tabs {
            for item in rows(tab) {
                if let Item::Opt(o) = item {
                    let key = state.opts[o].def.key;
                    assert!(
                        !UNUSED_BY_TITLE_KEYS.contains(&key),
                        "dead key {key} leaked into F10 tab {}",
                        tab.name
                    );
                }
            }
        }
    }

    #[test]
    fn sidebar_navigation_uses_page_keys_and_left_right_steps_values() {
        let mut state = fresh_state();
        let total_tabs = tabs(&state).len();
        assert_eq!(state.menu.look.tab, 0);

        // PREV_PAGE wraps to last sidebar tab; NEXT_PAGE wraps back to 0.
        act_on(&mut state, PREV_PAGE);
        assert_eq!(state.menu.look.tab, total_tabs - 1);
        act_on(&mut state, NEXT_PAGE);
        assert_eq!(state.menu.look.tab, 0);

        // Row 0 on Display is QualityPreset. LEFT/RIGHT must adjust its value, NOT switch tabs!
        act_on(&mut state, RIGHT);
        assert_eq!(state.menu.look.tab, 0, "RIGHT must never switch sidebar category");
        assert_eq!(super::super::extra::active_quality_preset(&state), Some(0));

        act_on(&mut state, RIGHT);
        assert_eq!(state.menu.look.tab, 0);
        assert_eq!(super::super::extra::active_quality_preset(&state), Some(1));

        act_on(&mut state, LEFT);
        assert_eq!(state.menu.look.tab, 0, "LEFT must never switch sidebar category");
        assert_eq!(super::super::extra::active_quality_preset(&state), Some(0));
    }

    #[test]
    fn quality_presets_apply_live_and_respect_env_locks_and_caps() {
        let mut state = fresh_state();
        // Lock texture_detail via env to ensure preset apply leaves env-locked options untouched.
        let tex_idx = state.opts.iter().position(|o| o.def.key == "texture_detail").unwrap();
        state.opts[tex_idx].env = Some(("2 levels down".to_owned(), 2.0));

        // Apply each tier (Low=0, Medium=1, High=2, Ultra=3) via act_on picker confirmation.
        for expected_idx in 0..QUALITY_PRESETS.len() {
            super::super::extra::apply_quality_preset(&mut state, expected_idx);
            assert_eq!(
                super::super::extra::active_quality_preset(&state),
                Some(expected_idx),
                "preset {} should match after apply",
                QUALITY_PRESETS[expected_idx].id
            );
            // Env-locked texture_detail must stay None in wanted.
            assert_eq!(state.opts[tex_idx].wanted, None);
            // Safety caps verified in State: rt_local_shadows == low, gi <= high.
            let rt_local = state.opts.iter().find(|o| o.def.key == "rt_local_shadows").unwrap();
            assert_eq!(rt_local.wanted.map(|i| rt_local.def.choices[i].text), Some("low"));
            let gi = state.opts.iter().find(|o| o.def.key == "global_illumination_quality").unwrap();
            assert_ne!(gi.wanted.map(|i| gi.def.choices[i].text), Some("ultra"));
        }

        // Pressing M toggles classic style cleanly.
        assert!(!menu::classic(&state));
        act_on(&mut state, STYLE);
        assert!(menu::classic(&state));
    }

    fn row(label: &str, control: Control) -> Line {
        Line::Row {
            label: label.into(),
            value: "b".into(),
            values: vec!["a".into(), "b".into()],
            control,
            dim: false,
            pending: true,
            modified: true,
        }
    }

    fn sample(ask_reset: bool) -> View {
        let lines = vec![
            Line::Heading("H".into()),
            row("one", Control::Choice),
            row("two", Control::Switch(true)),
            Line::Row {
                label: "Quality preset".into(),
                value: "High".into(),
                values: vec!["Low".into(), "Medium".into(), "High".into(), "Ultra".into()],
                control: Control::Segmented { active: Some(2) },
                dim: false,
                pending: false,
                modified: true,
            },
            Line::Row {
                label: "Gamma".into(),
                value: "15".into(),
                values: vec!["Default".into(), "0".into(), "10".into(), "15".into(), "30".into()],
                control: Control::Slider { fraction: 0.5 },
                dim: false,
                pending: false,
                modified: false,
            },
        ];
        View {
            layout: ListLayout::new(&lines, 1, 0.0),
            chinese: false,
            title: "LARP SETTINGS".into(),
            console_pill: "SERIES X".into(),
            telemetry_fps: Some("60 FPS".into()),
            telemetry_vram: Some("6.2/11.4 GB".into()),
            pending_any: true,
            tabs: (0..10)
                .map(|i| SidebarTab {
                    name: format!("Category {i}"),
                    modified: if i == 0 { 2 } else { 0 },
                    untested: i >= 6,
                })
                .collect(),
            tab: 0,
            lines,
            picked: 1,
            help_title: "Sample Setting".into(),
            help_text: "Some help text that wraps cleanly inside the right inspector card.".into(),
            effect: EffectBadge { label: "Immediately".into(), tone: EffectTone::Now },
            current_value: Some("High".into()),
            default_value: Some("Default (Game)".into()),
            selected_modified: true,
            options: vec![("Low".into(), false), ("High".into(), true)],
            choosing: None,
            hover: None,
            notes: vec!["note\tplain".into()],
            foot_note: Some("pending".into()),
            pad: false,
            ask_reset,
            see: 20,
            text: 1.0,
            words: Words {
                options: "Options".into(),
                reset_title: "RESET?".into(),
                reset_text: "text".into(),
                yes: "YES".into(),
                no: "NO".into(),
                on: "On".into(),
                off: "Off".into(),
            },
        }
    }

    #[test]
    fn moving_up_from_the_bottom_moves_the_highlight_inside_the_list() {
        let mut state = fresh_state();
        act_on(&mut state, UP);
        let last = view(&mut state);
        assert_eq!(last.layout.bounds[last.picked].1 - last.layout.scroll, LIST_BOTTOM);
        act_on(&mut state, UP);
        let up = view(&mut state);
        assert!(up.picked < last.picked);
        assert_eq!(up.layout.scroll, last.layout.scroll);
        assert!(up.layout.bounds[up.picked].1 - up.layout.scroll < LIST_BOTTOM);

        act_on(&mut state, NEXT_PAGE);
        assert_eq!(view(&mut state).layout.scroll, 0.0);
        act_on(&mut state, PREV_PAGE);
        let back = view(&mut state);
        assert_eq!((back.picked, back.layout.scroll), (up.picked, up.layout.scroll));
    }

    #[test]
    fn scrolling_up_keeps_the_heading_with_its_first_row() {
        let mut lines = vec![row("option", Control::Choice); 24];
        lines[9] = Line::Heading("section".into());
        let bottom = ListLayout::new(&lines, 23, 0.0);
        let up = ListLayout::new(&lines, 10, bottom.scroll);
        assert_eq!(up.bounds[9].0 - up.scroll, LIST_TOP);
        let short = ListLayout::new(&lines[..3], 2, up.scroll);
        assert_eq!(short.scroll, 0.0);
    }

    #[test]
    fn paints() {
        for ask in [false, true] {
            let (w, h, px) = paint(&sample(ask), 1280, 720).expect("painted");
            assert_eq!(px.len(), (w * h) as usize);
            assert!(px.iter().any(|p| p[3] == 255));
        }
        // Choice picker modal also paints cleanly.
        let mut v_choose = sample(false);
        v_choose.choosing = Some(1);
        let (w, h, px) = paint(&v_choose, 1920, 1080).expect("painted modal");
        assert_eq!(px.len(), (w * h) as usize);
        // The background is see-through (20% see -> alpha 204).
        let (_, _, px) = paint(&sample(false), 1280, 720).unwrap();
        assert!(px.iter().any(|p| p[3] == 204));
    }

    #[test]
    fn the_sidebar_tab_shown_is_solid_on_a_see_through_background() {
        let mut v = sample(false);
        (v.tab, v.see) = (0, 80);
        let (w, _, px) = paint(&v, 1920, 1080).expect("painted");
        // Inside the active sidebar tab's left accent bar (`x = 38, y = 175`) on a see-through bg.
        assert_eq!(px[(175 * w + 38) as usize][3], 255);
        // Gap between header and body (`x = 10, y = 82`) remains see-through (`alpha = 51`).
        assert_eq!(px[(82 * w + 10) as usize][3], 51);
    }

    #[test]
    fn geo_maps_viewport_pixels_to_reference_layout_across_aspect_ratios() {
        for (w, h) in [(1920, 1080), (1280, 720), (2560, 1080), (1600, 1200)] {
            let geo = Geo::for_size(w, h, 1.0);
            for (rx, ry) in [(SIDEBAR_X0 + 40.0, BODY_TOP + 80.0), (LIST_CARD_X0 + 200.0, 500.0), (1600.0, 540.0)] {
                let px = geo.x(rx);
                let py = geo.y(ry);
                let (got_x, got_y) = geo.to_ref(px, py).expect("valid ref coords");
                assert!((got_x - rx).abs() < 0.01, "{w}x{h} x mismatch: {got_x} vs {rx}");
                assert!((got_y - ry).abs() < 0.01, "{w}x{h} y mismatch: {got_y} vs {ry}");
            }
        }
    }

    #[test]
    fn mouse_hover_click_and_choice_modal_transitions_work() {
        let mut state = fresh_state();
        let all_tabs = tabs(&state);
        assert!(all_tabs.len() >= 3);
        let tab_rects = sidebar_tab_rects(all_tabs.iter().map(|t| t.untested));
        let geo = Geo::for_size(1280, 720, 1.0);
        let to_cursor = |rx: f32, ry: f32| mouse::MenuCursor {
            x: geo.x(rx).round() as i32,
            y: geo.y(ry).round() as i32,
            width: 1280,
            height: 720,
        };

        // 1. Hovering sidebar tab 2 highlights Sidebar(2); clicking switches to tab 2.
        let t2 = tab_rects[2];
        let t2_mid = to_cursor((t2.x0 + t2.x1) * 0.5, (t2.y0 + t2.y1) * 0.5);
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::Move(t2_mid)]));
        assert_eq!(state.menu.look.hover, Some(HoverTarget::Sidebar(2)));
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::LeftClick(t2_mid)]));
        assert_eq!(state.menu.look.tab, 2);

        // Switch back to tab 0 (Display), where row 0 is QualityPreset (4 choices -> picker modal).
        let t0 = tab_rects[0];
        let t0_mid = to_cursor((t0.x0 + t0.x1) * 0.5, (t0.y0 + t0.y1) * 0.5);
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::LeftClick(t0_mid)]));
        assert_eq!(state.menu.look.tab, 0);

        // 2. Click row 1 on its label half: selects row 1 without opening picker.
        let (is_heading, picked_line, row_lines) = tab_line_kinds(&all_tabs[0], 0);
        let layout = ListLayout::from_kinds(&is_heading, picked_line, 0.0);
        let rrects = visible_row_rects(&layout, &row_lines);
        assert!(rrects.len() >= 2);
        let r1 = rrects[1].1;
        let r1_label = to_cursor(r1.x0 + 40.0, (r1.y0 + r1.y1) * 0.5);
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::Move(r1_label)]));
        assert_eq!(state.menu.look.hover, Some(HoverTarget::Row(1)));
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::LeftClick(r1_label)]));
        assert_eq!(state.menu.look.row[0], 1);
        assert_eq!(state.menu.look.choosing, None);

        // 3. Click row 0 directly on its control half -> selects row 0 AND opens choice picker!
        let r0 = rrects[0].1;
        let r0_ctrl = to_cursor(ROW_CONTROL_HIT_X0 + 80.0, (r0.y0 + r0.y1) * 0.5);
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::LeftClick(r0_ctrl)]));
        assert_eq!(state.menu.look.row[0], 0);
        let opened_cursor = state.menu.look.choosing.expect("choice picker should open");

        // 4. Hovering and clicking choice 1 (Medium) inside modal applies it and closes picker.
        let geom = choice_modal_geom(QUALITY_PRESETS.len(), opened_cursor).expect("modal geom");
        let c1 = geom.rows[1].1;
        let c1_mid = to_cursor((c1.x0 + c1.x1) * 0.5, (c1.y0 + c1.y1) * 0.5);
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::Move(c1_mid)]));
        assert_eq!(state.menu.look.hover, Some(HoverTarget::Choice(1)));
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::LeftClick(c1_mid)]));
        assert_eq!(state.menu.look.choosing, None);
        assert_eq!(super::super::extra::active_quality_preset(&state), Some(1));

        // 5. Reopen picker by clicking active row 0; right-click dismisses it.
        let r0_label = to_cursor(r0.x0 + 40.0, (r0.y0 + r0.y1) * 0.5);
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::LeftClick(r0_label)]));
        assert!(state.menu.look.choosing.is_some());
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::RightClick(r0_label)]));
        assert_eq!(state.menu.look.choosing, None);

        // 6. Reopen picker; clicking outside modal dismisses it.
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::LeftClick(r0_label)]));
        assert!(state.menu.look.choosing.is_some());
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::LeftClick(t0_mid)]));
        assert_eq!(state.menu.look.choosing, None);
    }

    #[test]
    fn mouse_wheel_scrolls_option_list_and_choice_picker() {
        let mut state = fresh_state();
        // Find a tab with enough rows to overflow LIST_BOTTOM.
        let all_tabs = tabs(&state);
        let long_tab = all_tabs
            .iter()
            .position(|t| {
                let (ih, pl, _) = tab_line_kinds(t, 0);
                let lay = ListLayout::from_kinds(&ih, pl, 0.0);
                lay.bounds.last().map_or(0.0, |&(_, e)| e) > LIST_BOTTOM + ROW_H
            })
            .expect("at least one tab overflows viewport");
        state.menu.look.tab = long_tab;

        // Wheel down scrolls the viewport smoothly and view() preserves the scroll offset.
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::Wheel(-1)]));
        let after_down = view(&mut state);
        assert!(after_down.layout.scroll >= ROW_H - 0.5, "expected list to scroll down");

        // Wheel up returns to top.
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::Wheel(1)]));
        let after_up = view(&mut state);
        assert!(after_up.layout.scroll < after_down.layout.scroll);

        // Wheel inside choice picker moves cursor without wrapping.
        state.menu.look.tab = 0;
        state.menu.look.row[0] = 0; // QualityPreset (4 choices)
        state.menu.look.choosing = Some(1);
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::Wheel(-1)]));
        assert_eq!(state.menu.look.choosing, Some(2));
        assert!(handle_mouse(&mut state, &[mouse::MenuMouseEvent::Wheel(2)]));
        assert_eq!(state.menu.look.choosing, Some(0));
        // Clamps at 0 instead of wrapping.
        assert!(!handle_mouse(&mut state, &[mouse::MenuMouseEvent::Wheel(1)]));
        assert_eq!(state.menu.look.choosing, Some(0));
    }

    #[test]
    #[ignore = "writes a picture; run with LARP_MENU_SHOT"]
    fn look_picture() {
        let Some(path) = std::env::var_os("LARP_MENU_SHOT") else { return };
        let (w, h, px) = paint(&sample(false), 1920, 1080).unwrap();
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        for p in px {
            ppm.extend_from_slice(&p[..3]);
        }
        std::fs::write(path, ppm).unwrap();
    }
}
