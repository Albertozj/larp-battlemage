//! 3-file comment-preserving atomic INI engine (`settings.ini`, `menu_style.ini`, `controls.ini`),
//! D4 live-process write lock (`CreateToolhelp32Snapshot`), and shared AAA presets.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::doctor::{GpuVendor, HardwareInfo};
use crate::schema::{self, LAYER_KEYS, SettingPageDto, SettingWhenDto};
use crate::state::atomic_write;

/// Decodes INI bytes tolerating UTF-16LE BOM, UTF-16BE BOM, and UTF-8 BOM
/// (mirroring `crates/larp-hle/src/modules/gameinput/mouse.rs::decode_controls`).
pub fn decode_ini_bytes(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| -> String {
        let words = rest.chunks_exact(2).map(|c| word([c[0], c[1]]));
        char::decode_utf16(words)
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect()
    };
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    text.strip_prefix('\u{FEFF}').unwrap_or(&text).to_owned()
}

/// Checks whether ANY `larp.exe` process is running (either our tracked child or an external instance).
pub fn is_any_larp_running(tracked_running: bool) -> bool {
    if tracked_running {
        return true;
    }
    detect_external_larp_process()
}

#[cfg(windows)]
pub fn detect_external_larp_process() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return false;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = false;
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            if name.eq_ignore_ascii_case("larp.exe") {
                found = true;
                break;
            }
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    found
}

#[cfg(not(windows))]
pub fn detect_external_larp_process() -> bool {
    false
}

/// Enforces D4 write lock: refuses INI/save writes while `larp.exe` is running.
pub fn ensure_write_unlocked(larp_running: bool) -> Result<(), String> {
    if larp_running {
        Err(
            "Settings and saves are locked while larp.exe is running to avoid clobbering F10 menu changes or live saves."
                .to_owned(),
        )
    } else {
        Ok(())
    }
}

/// Quote-aware `;` / `#` value splitter mirroring `crates/larp-hle/src/settings/file.rs`.
fn split_value(value: &str) -> (&str, Option<usize>) {
    let start = value.len() - value.trim_start().len();
    if let Some(rest) = value[start..].strip_prefix('"') {
        let mut quotes = rest.match_indices('"').map(|(at, _)| at);
        let end = quotes
            .clone()
            .find(|&at| rest[at + 1..].trim_start().starts_with([';', '#']))
            .or_else(|| {
                quotes
                    .next_back()
                    .filter(|&at| rest[at + 1..].trim().is_empty())
            });
        if let Some(end) = end {
            let after = start + 1 + end + 1;
            let comment = value[after..].find([';', '#']).map(|at| after + at);
            return (&rest[..end], comment);
        }
    }
    let comment = value.find([';', '#']);
    (value[..comment.unwrap_or(value.len())].trim(), comment)
}

fn written_value(value: &str) -> Cow<'_, str> {
    if value.contains([';', '#']) || value.trim() != value || value.starts_with('"') {
        format!("\"{value}\"").into()
    } else {
        value.into()
    }
}

fn parse_entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    Some((key.trim(), split_value(value).0))
}

fn inline_comment(line: &str) -> Option<&str> {
    let (_, value) = line.split_once('=')?;
    let at = split_value(value).1?;
    Some(value[at..].trim_end())
}

/// Parses a `controls.ini` line matching `crates/larp-hle/src/modules/gameinput/mouse.rs::parse_ini_text`:
/// strips inline `;` / `#` comments unconditionally and splits on `=`.
fn parse_controls_entry(line: &str) -> Option<(&str, &str)> {
    let code = line.split([';', '#']).next().unwrap_or("").trim();
    if code.is_empty() || code.starts_with('[') {
        return None;
    }
    let (key, val) = code.split_once('=')?;
    let key = key.trim().trim_start_matches('\u{FEFF}');
    let val = val.trim();
    if key.is_empty() || val.is_empty() {
        return None;
    }
    Some((key, val))
}

fn inline_comment_plain(line: &str) -> Option<&str> {
    let (_, rest) = line.split_once('=')?;
    let at = rest.find([';', '#'])?;
    Some(rest[at..].trim_end())
}

/// Classic PC layout table matching `crates/larp-hle/src/modules/gameinput/mouse.rs::CLASSIC_PRESET` 1:1.
pub const CLASSIC_CONTROLS_PRESET: &[(&str, &str)] = &[
    ("move_up", "W"),
    ("move_down", "S"),
    ("move_left", "A"),
    ("move_right", "D"),
    ("walk", "G"),
    ("sprint", "SPACE"),
    ("jump", "B"),
    ("crouch", "SHIFT"),
    ("reload", "CTRL"),
    ("enter_vehicle", "F, E"),
    ("interact", "none"),
    ("weapon_wheel", "TAB"),
    ("cover", "Q, MOUSE3"),
    ("look_behind", "C"),
    ("focus", "CAPSLOCK"),
    ("confirm", "ENTER"),
    ("cancel", "BACKSPACE"),
    ("view", "V, M"),
    ("menu", "ESC"),
    ("pause", "P"),
    ("map", "none"),
    ("dpad_up", "UP, T"),
    ("dpad_down", "DOWN"),
    ("dpad_left", "LEFT"),
    ("dpad_right", "RIGHT"),
    ("aim_key", "Z"),
    ("shoot_key", "X"),
    ("handbrake", "SPACE"),
    ("right_stick_mouse", "ALT"),
    ("horn", "G"),
    ("radio_wheel", "Q"),
    ("headlights", "H"),
    ("left_stick_drag", "MOUSE4"),
    ("right_stick_drag", "R, MOUSE5"),
    ("flight_throttle_up", "W, NUMADD"),
    ("flight_throttle_down", "S, NUMSUBTRACT"),
    ("flight_yaw_left", "A, NUM7"),
    ("flight_yaw_right", "D, NUM9"),
    ("flight_pitch_down", "NUM8, I"),
    ("flight_pitch_up", "NUM5, K"),
    ("flight_roll_left", "NUM4, J"),
    ("flight_roll_right", "NUM6, L"),
    ("flight_fire", "SPACE, NUM0"),
    ("flight_gear", "G"),
];

/// Every `controls.ini` binding key and alias matching
/// `crates/larp-hle/src/modules/gameinput/mouse.rs::binding_key_names()` 1:1.
pub const CONTROLS_BINDING_KEY_NAMES: &[&str] = &[
    "move_up",
    "moveup",
    "move_down",
    "movedown",
    "move_left",
    "moveleft",
    "move_right",
    "moveright",
    "sprint",
    "a",
    "jump",
    "x",
    "reload",
    "b",
    "enter_vehicle",
    "y",
    "interact",
    "weapon_wheel",
    "lb",
    "cover",
    "rb",
    "crouch",
    "ls",
    "look_behind",
    "rs",
    "focus",
    "menu",
    "start",
    "view",
    "back",
    "select",
    "dpad_up",
    "dpadup",
    "dpad_down",
    "dpaddown",
    "dpad_left",
    "dpadleft",
    "dpad_right",
    "dpadright",
    "shoot_key",
    "rt",
    "aim_key",
    "lt",
    "handbrake",
    "right_stick_mouse",
    "rightstickmouse",
    "right_stick_up",
    "rightstickup",
    "right_stick_down",
    "rightstickdown",
    "right_stick_left",
    "rightstickleft",
    "right_stick_right",
    "rightstickright",
    "walk",
    "horn",
    "radio_wheel",
    "headlights",
    "left_stick_drag",
    "right_stick_drag",
    "flight_throttle_up",
    "flightthrottleup",
    "flight_throttle_down",
    "flightthrottledown",
    "flight_yaw_left",
    "flightyawleft",
    "flight_yaw_right",
    "flightyawright",
    "flight_pitch_down",
    "flightpitchdown",
    "flight_pitch_up",
    "flightpitchup",
    "flight_roll_left",
    "flightrollleft",
    "flight_roll_right",
    "flightrollright",
    "flight_fire",
    "flightfire",
    "flight_gear",
    "flightgear",
    "melee",
    "confirm",
    "cancel",
    "pause",
    "map",
];

/// Comment-preserving INI document for `settings.ini` and `controls.ini`.
#[derive(Debug, Clone)]
pub struct IniDocument {
    lines: Vec<String>,
}

impl IniDocument {
    pub fn parse_settings(text: &str) -> Self {
        let lines = text
            .trim_start_matches('\u{FEFF}')
            .lines()
            .map(|l| {
                match parse_entry(l)
                    .and_then(|(k, _)| schema::renamed_key(k).map(|new| (k, new)))
                {
                    Some((old, new)) => l.replacen(old, new, 1),
                    None => l.to_owned(),
                }
            })
            .collect();
        Self { lines }
    }

    pub fn parse_plain(text: &str) -> Self {
        let lines = text
            .trim_start_matches('\u{FEFF}')
            .lines()
            .map(str::to_owned)
            .collect();
        Self { lines }
    }

    pub fn to_map(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for l in &self.lines {
            if let Some((k, v)) = parse_entry(l) {
                map.insert(k.to_owned(), v.to_owned());
            }
        }
        map
    }

    /// Parses `controls.ini` lines matching `mouse.rs::parse_ini_text` (inline `;`/`#` comment
    /// stripping and ASCII-lowercased keys).
    pub fn to_controls_map(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for l in &self.lines {
            if let Some((k, v)) = parse_controls_entry(l) {
                map.insert(k.to_ascii_lowercase(), v.to_owned());
            }
        }
        map
    }

    /// Case-insensitive upsert for `controls.ini` preserving trailing inline comments.
    pub fn set_controls(&mut self, key: &str, value: &str) {
        let canonical = key.to_ascii_lowercase();
        let line = format!("{canonical} = {value}");
        if let Some(i) = self
            .lines
            .iter()
            .rposition(|l| parse_controls_entry(l).is_some_and(|(k, _)| k.eq_ignore_ascii_case(&canonical)))
        {
            self.lines[i] = match inline_comment_plain(&self.lines[i]) {
                Some(comment) => format!("{line} {comment}"),
                None => line,
            };
            return;
        }
        self.lines.push(line);
    }

    /// Case-insensitive removal of all `controls.ini` lines matching any key in `keys`.
    pub fn remove_controls_keys(&mut self, keys: &[&str]) {
        self.lines.retain(|l| {
            !parse_controls_entry(l)
                .is_some_and(|(k, _)| keys.iter().any(|target| k.eq_ignore_ascii_case(target)))
        });
    }

    /// Replaces the key's last line preserving inline comments, or inserts under `[section]`
    /// (or at end of file if `section` is `None`).
    pub fn set(&mut self, key: &str, value: &str, section: Option<&str>) {
        let line = format!("{key} = {}", written_value(value));
        if let Some(i) = self
            .lines
            .iter()
            .rposition(|l| parse_entry(l).is_some_and(|(k, _)| k == key))
        {
            self.lines[i] = match inline_comment(&self.lines[i]) {
                Some(comment) => format!("{line} {comment}"),
                None => line,
            };
            return;
        }
        if let Some(sec) = section {
            let header = format!("[{sec}]");
            if let Some(start) = self.lines.iter().position(|l| l.trim() == header) {
                let end = self.lines[start + 1..]
                    .iter()
                    .position(|l| l.trim().starts_with('['))
                    .map_or(self.lines.len(), |n| start + 1 + n);
                let after = (start + 1..end)
                    .rev()
                    .find(|&i| parse_entry(&self.lines[i]).is_some())
                    .unwrap_or(start);
                self.lines.insert(after + 1, line);
                return;
            }
            if !self.lines.is_empty() && !self.lines.last().is_some_and(|l| l.is_empty()) {
                self.lines.push(String::new());
            }
            self.lines.push(header);
            self.lines.push(line);
        } else {
            self.lines.push(line);
        }
    }

    pub fn remove(&mut self, key: &str) {
        self.lines
            .retain(|l| !parse_entry(l).is_some_and(|(k, _)| k == key));
    }

    pub fn to_text(&self) -> String {
        if self.lines.is_empty() {
            return String::new();
        }
        let mut out = self.lines.join("\n");
        out.push('\n');
        out
    }
}

pub fn section_for_settings_key(key: &str) -> &'static str {
    if LAYER_KEYS.contains(&key) {
        return "layer";
    }
    match schema::find_setting(key).map(|s| SettingPageDto::from(s.page)) {
        Some(SettingPageDto::Untested) => "untested",
        _ => "picture",
    }
}

/// Parses `menu_style.ini` as sorted `key = value` pairs (empty values skipped).
pub fn parse_menu_style(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.trim_start_matches('\u{FEFF}').lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with([';', '#']) {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if !k.is_empty() && !v.is_empty() {
                map.insert(k.to_owned(), v.to_owned());
            }
        }
    }
    map
}

pub fn format_menu_style(map: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    for (k, v) in map {
        let v_trimmed = v.trim();
        // Empty string (e.g. uncapped `stream_budget = ""`) is omitted from menu_style.ini.
        if k.trim().is_empty() || v_trimmed.is_empty() {
            continue;
        }
        // Never write stream_budget = 0.
        if k == "stream_budget" && v_trimmed == "0" {
            continue;
        }
        out.push_str(&format!("{k} = {v_trimmed}\n"));
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllSettingsSnapshot {
    pub settings: BTreeMap<String, String>,
    pub layer: BTreeMap<String, String>,
    pub menu: BTreeMap<String, String>,
    pub controls: BTreeMap<String, String>,
    pub settings_exists: bool,
    pub menu_exists: bool,
    pub controls_exists: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub layer: BTreeMap<String, String>,
    #[serde(default)]
    pub menu: BTreeMap<String, String>,
    #[serde(default)]
    pub controls: BTreeMap<String, String>,
}

pub fn load_all_settings(
    settings_path: Option<&Path>,
    menu_path: Option<&Path>,
    controls_path: Option<&Path>,
) -> Result<AllSettingsSnapshot, String> {
    let mut snap = AllSettingsSnapshot::default();

    if let Some(path) = settings_path
        && path.is_file()
    {
        snap.settings_exists = true;
        let bytes = fs::read(path)
            .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
        let text = decode_ini_bytes(&bytes);
        let doc = IniDocument::parse_settings(&text);
        for (k, v) in doc.to_map() {
            if LAYER_KEYS.contains(&k.as_str()) {
                snap.layer.insert(k, v);
            } else {
                snap.settings.insert(k, v);
            }
        }
    }

    if let Some(path) = menu_path
        && path.is_file()
    {
        snap.menu_exists = true;
        let bytes = fs::read(path)
            .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
        let text = decode_ini_bytes(&bytes);
        snap.menu = parse_menu_style(&text);
    }

    if let Some(path) = controls_path
        && path.is_file()
    {
        snap.controls_exists = true;
        let bytes = fs::read(path)
            .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
        let text = decode_ini_bytes(&bytes);
        let doc = IniDocument::parse_plain(&text);
        snap.controls = doc.to_controls_map();
    }

    Ok(snap)
}

/// Replaces any corrupt/display-label values already written to `settings.ini`
/// for known `SETTINGS` keys with `"default"` so `play.log` emits 0 invalid-setting warnings.
pub fn scrub_invalid_settings_doc(doc: &mut IniDocument) -> Vec<String> {
    let mut scrubbed = Vec::new();
    for (k, v) in doc.to_map() {
        if LAYER_KEYS.contains(&k.as_str()) {
            continue;
        }
        let canonical = schema::renamed_key(&k).unwrap_or(k.as_str());
        if schema::find_setting(canonical).is_none() {
            continue;
        }
        if schema::validate_setting_value(canonical, &v).is_err() {
            let sec = section_for_settings_key(canonical);
            doc.set(canonical, "default", Some(sec));
            scrubbed.push(canonical.to_owned());
        }
    }
    scrubbed
}

/// Scrubs any legacy corrupt display-label values in `settings.ini` on disk to `"default"`.
pub fn scrub_settings_ini(settings_path: &Path, larp_running: bool) -> Result<Vec<String>, String> {
    if !settings_path.is_file() {
        return Ok(Vec::new());
    }
    let bytes = fs::read(settings_path)
        .map_err(|e| format!("Failed reading {}: {e}", settings_path.display()))?;
    let mut doc = IniDocument::parse_settings(&decode_ini_bytes(&bytes));
    let scrubbed = scrub_invalid_settings_doc(&mut doc);
    if !scrubbed.is_empty() {
        ensure_write_unlocked(larp_running)?;
        atomic_write(settings_path, doc.to_text().as_bytes())?;
    }
    Ok(scrubbed)
}

/// Validates a custom `stream_budget` MiB value (`1..=1_048_576` MiB, or blank/`0`/`auto`/`default` -> `None`).
pub fn validate_stream_budget(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "0"
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed.eq_ignore_ascii_case("auto")
    {
        return Ok(None);
    }
    let parsed = trimmed.parse::<u64>().map_err(|_| {
        format!(
            "Invalid stream_budget '{trimmed}': enter Auto/blank or a whole number between 1 and 1048576 MiB."
        )
    })?;
    if !(1..=1_048_576).contains(&parsed) {
        return Err(format!(
            "Invalid stream_budget '{trimmed}': must be between 1 and 1048576 MiB (or blank for Auto)."
        ));
    }
    Ok(Some(parsed.to_string()))
}

/// Applies `profile` (`classic`, `modern`, `custom`) to a `controls.ini` document identically to
/// `crates/larp-hle/src/modules/gameinput/mouse.rs::apply_profile_to`:
/// - `classic`: strips all binding keys, writes `CLASSIC_CONTROLS_PRESET`, sets `profile = classic`
/// - `modern`: strips all binding keys (built-in Modern defaults), sets `profile = modern`
/// - `custom`: updates only `profile = custom`
/// Non-binding scalars (`sensitivity`, `invert_y`, `enabled`, etc.) are always preserved.
pub fn apply_controls_profile_to_doc(
    doc: &mut IniDocument,
    profile: &str,
) -> Result<&'static str, String> {
    let p = profile.trim().to_ascii_lowercase();
    match p.as_str() {
        "classic" => {
            doc.remove_controls_keys(CONTROLS_BINDING_KEY_NAMES);
            for &(k, v) in CLASSIC_CONTROLS_PRESET {
                doc.set_controls(k, v);
            }
            doc.set_controls("profile", "classic");
            Ok("classic")
        }
        "modern" => {
            doc.remove_controls_keys(CONTROLS_BINDING_KEY_NAMES);
            doc.set_controls("profile", "modern");
            Ok("modern")
        }
        "custom" => {
            doc.set_controls("profile", "custom");
            Ok("custom")
        }
        other => Err(format!(
            "Unknown controls profile '{other}' (expected 'classic', 'modern', or 'custom')."
        )),
    }
}

/// Switches `controls.ini` to `classic`, `modern`, or `custom` atomically.
pub fn apply_controls_profile(
    controls_path: &Path,
    profile: &str,
    larp_running: bool,
) -> Result<(), String> {
    ensure_write_unlocked(larp_running)?;
    let mut doc = if controls_path.is_file() {
        let bytes = fs::read(controls_path)
            .map_err(|e| format!("Failed reading {}: {e}", controls_path.display()))?;
        IniDocument::parse_plain(&decode_ini_bytes(&bytes))
    } else {
        IniDocument::parse_plain("")
    };
    apply_controls_profile_to_doc(&mut doc, profile)?;
    atomic_write(controls_path, doc.to_text().as_bytes())
}

pub fn save_settings_patch(
    settings_path: Option<&Path>,
    menu_path: Option<&Path>,
    controls_path: Option<&Path>,
    patch: &SettingsPatch,
    larp_running: bool,
) -> Result<AllSettingsSnapshot, String> {
    ensure_write_unlocked(larp_running)?;

    // 1. settings.ini (settings + [layer])
    if !patch.settings.is_empty() || !patch.layer.is_empty() {
        let path = settings_path
            .ok_or_else(|| "settings.ini path is not resolved (configure Game and Data folders).".to_owned())?;
        let mut doc = if path.is_file() {
            let bytes = fs::read(path)
                .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
            IniDocument::parse_settings(&decode_ini_bytes(&bytes))
        } else {
            IniDocument::parse_settings("")
        };
        // Auto-scrub any legacy corrupt display-label values already on disk (M1).
        let _ = scrub_invalid_settings_doc(&mut doc);

        for (k, v) in &patch.settings {
            let canonical = schema::renamed_key(k).unwrap_or(k.as_str());
            let validated = schema::validate_setting_value(canonical, v)?;
            let sec = section_for_settings_key(canonical);
            doc.set(canonical, &validated, Some(sec));
        }
        for (k, v) in &patch.layer {
            if !LAYER_KEYS.contains(&k.as_str()) {
                return Err(format!("Unknown [layer] key '{k}'."));
            }
            let trimmed = v.trim();
            if k == "keep_graphics_pipelines" {
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") {
                    doc.remove(k);
                } else if trimmed == "on" {
                    doc.set(k, "on", Some("layer"));
                } else {
                    return Err(format!(
                        "Invalid value '{trimmed}' for [layer] keep_graphics_pipelines (engine only accepts exact 'on' or empty/removed)."
                    ));
                }
            } else if trimmed.is_empty() {
                doc.remove(k);
            } else {
                doc.set(k, trimmed, Some("layer"));
            }
        }
        atomic_write(path, doc.to_text().as_bytes())?;
    }

    // 2. menu_style.ini
    if !patch.menu.is_empty() {
        let path = menu_path
            .ok_or_else(|| "menu_style.ini path is not resolved (configure Game and Data folders).".to_owned())?;
        let mut map = if path.is_file() {
            let bytes = fs::read(path)
                .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
            parse_menu_style(&decode_ini_bytes(&bytes))
        } else {
            BTreeMap::new()
        };
        for (k, v) in &patch.menu {
            let trimmed = v.trim();
            if k == "stream_budget" {
                match validate_stream_budget(trimmed)? {
                    Some(mib) => {
                        map.insert(k.clone(), mib);
                    }
                    None => {
                        map.remove(k);
                    }
                }
            } else if trimmed.is_empty()
                || (k == "card_budget" && (trimmed == "0" || trimmed.eq_ignore_ascii_case("default")))
            {
                map.remove(k);
            } else {
                map.insert(k.clone(), trimmed.to_owned());
            }
        }
        atomic_write(path, format_menu_style(&map).as_bytes())?;
    }

    // 3. controls.ini
    if !patch.controls.is_empty() {
        let path = controls_path
            .ok_or_else(|| "controls.ini path is not resolved.".to_owned())?;
        let mut doc = if path.is_file() {
            let bytes = fs::read(path)
                .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
            IniDocument::parse_plain(&decode_ini_bytes(&bytes))
        } else {
            IniDocument::parse_plain("")
        };
        // If switching to classic/modern profile, rewrite bindings 1:1 with mouse.rs first (M3).
        let profile_req = patch
            .controls
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("profile"))
            .map(|(_, v)| v.trim().to_ascii_lowercase());
        if let Some(ref prof) = profile_req
            && (prof == "classic" || prof == "modern")
        {
            apply_controls_profile_to_doc(&mut doc, prof)?;
        }
        for (k, v) in &patch.controls {
            if k.eq_ignore_ascii_case("profile")
                && matches!(profile_req.as_deref(), Some("classic") | Some("modern"))
            {
                continue;
            }
            if v.trim().is_empty() {
                doc.remove_controls_keys(&[k.as_str()]);
            } else {
                doc.set_controls(k, v.trim());
            }
        }
        atomic_write(path, doc.to_text().as_bytes())?;
    }

    load_all_settings(settings_path, menu_path, controls_path)
}

/// Exports the current `settings.ini` text to a user-chosen destination file.
pub fn export_settings_ini(settings_path: &Path, dest_path: &Path) -> Result<(), String> {
    let text = if settings_path.is_file() {
        let bytes = fs::read(settings_path)
            .map_err(|e| format!("Failed reading {}: {e}", settings_path.display()))?;
        decode_ini_bytes(&bytes)
    } else {
        "[picture]\n".to_owned()
    };
    atomic_write(dest_path, text.as_bytes())
}

/// Validates an external `settings.ini` against `SETTINGS` / `RENAMED_KEYS` / `LAYER_KEYS`
/// and applies validated keys into the active `settings.ini` atomically.
pub fn import_settings_ini(
    source_path: &Path,
    settings_path: &Path,
    larp_running: bool,
) -> Result<Vec<String>, String> {
    ensure_write_unlocked(larp_running)?;
    let bytes = fs::read(source_path)
        .map_err(|e| format!("Failed reading {}: {e}", source_path.display()))?;
    let text = decode_ini_bytes(&bytes);
    let parsed = IniDocument::parse_settings(&text);

    let mut patch = SettingsPatch::default();
    let mut warnings = Vec::new();
    for (k, v) in parsed.to_map() {
        if LAYER_KEYS.contains(&k.as_str()) {
            let trimmed = v.trim();
            if k == "keep_graphics_pipelines" {
                if trimmed == "on" {
                    patch.layer.insert(k, "on".to_owned());
                } else if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") {
                    patch.layer.insert(k, String::new());
                } else {
                    warnings.push(format!(
                        "Ignored invalid [layer] keep_graphics_pipelines value '{trimmed}' (engine only accepts exact 'on')."
                    ));
                }
            } else {
                patch.layer.insert(k, v);
            }
            continue;
        }
        let canonical = schema::renamed_key(&k).unwrap_or(k.as_str());
        if schema::find_setting(canonical).is_none() {
            warnings.push(format!("Ignored unknown setting key '{k}'."));
            continue;
        }
        match schema::validate_setting_value(canonical, &v) {
            Ok(normalized) => {
                patch.settings.insert(canonical.to_owned(), normalized);
            }
            Err(_) => {
                warnings.push(format!("Ignored invalid value '{v}' for '{canonical}'."));
            }
        }
    }

    if patch.settings.is_empty() && patch.layer.is_empty() {
        return Err("No valid settings entries found in the imported file.".to_owned());
    }

    save_settings_patch(Some(settings_path), None, None, &patch, larp_running)?;
    Ok(warnings)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PresetId {
    Recommended,
    Low,
    Medium,
    High,
    Ultra,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetDiffRow {
    pub file: String,
    pub key: String,
    pub current: String,
    pub target: String,
    pub when: String,
}

fn vendor_upscaler(vendor: GpuVendor, xess_sr_installed: bool) -> &'static str {
    match vendor {
        GpuVendor::Intel => {
            if xess_sr_installed {
                "xess"
            } else {
                "fsr"
            }
        }
        GpuVendor::Nvidia => "dlss",
        GpuVendor::Amd | GpuVendor::Unknown => "fsr",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VramTier {
    /// 6 GB GPUs (`1..=6656` MiB): strictest texture reduction, FG off.
    Vram6Gb,
    /// 8 GB GPUs (`6657..=9216` MiB) or unknown VRAM (`0` MiB, fail-closed).
    Vram8GbOrUnknown,
    /// > 9216 MiB (10 GB / 12 GB / 16 GB+ GPUs).
    High,
}

fn vram_tier(hw: &HardwareInfo) -> VramTier {
    if hw.vram_mb == 0 {
        VramTier::Vram8GbOrUnknown
    } else if hw.vram_mb <= 6656 {
        VramTier::Vram6Gb
    } else if hw.vram_mb <= 9216 {
        VramTier::Vram8GbOrUnknown
    } else {
        VramTier::High
    }
}

fn is_low_ram(hw: &HardwareInfo) -> bool {
    hw.total_ram_mb > 0 && hw.total_ram_mb <= 18_432
}

fn safe_texture_detail(hw: &HardwareInfo) -> &'static str {
    let base = match vram_tier(hw) {
        VramTier::Vram6Gb => "2 levels down",
        VramTier::Vram8GbOrUnknown => "1 level down",
        VramTier::High => "full",
    };
    if base == "full" && is_low_ram(hw) {
        "1 level down"
    } else {
        base
    }
}

fn texture_drop_rank(v: &str) -> u8 {
    match v {
        "2 levels down" => 2,
        "1 level down" => 1,
        _ => 0,
    }
}

/// Ensures `texture_detail` is never less safe (higher quality / lower drop) than `hw_ceiling`.
fn clamp_texture_detail<'a>(tier_val: &'a str, hw_ceiling: &'a str) -> &'a str {
    if texture_drop_rank(hw_ceiling) > texture_drop_rank(tier_val) {
        hw_ceiling
    } else {
        tier_val
    }
}

fn apply_shared_quality_tier(patch: &mut SettingsPatch, tier_id: &str) {
    if let Some(preset) = schema::find_quality_preset(tier_id) {
        for &(k, v) in preset.entries {
            patch.settings.insert(k.to_owned(), v.to_owned());
        }
    }
}

fn when_label_for(file: &str, key: &str) -> String {
    if file == "menu_style.ini" {
        return "start".to_owned();
    }
    match schema::find_setting(key).map(|s| SettingWhenDto::from(s.when)) {
        Some(SettingWhenDto::Now) => "now".to_owned(),
        Some(SettingWhenDto::Reset) => "reset".to_owned(),
        Some(SettingWhenDto::Start(_)) => "start".to_owned(),
        None => "start".to_owned(),
    }
}

/// Computes the exact target patch for one of the 5 shared AAA presets
/// (`Recommended`, `Low`, `Medium`, `High`, `Ultra`) backed by `raw::QUALITY_PRESETS`.
/// Never sets `frame_rate = "30"`, never writes `UNUSED_BY_TITLE_KEYS`, and respects
/// hardware ceilings (`safe_texture_detail`, `libxess.dll` SR gate, XeSS-FG gate, AMD Anti-Lag 2 off).
pub fn compute_preset_patch(
    id: PresetId,
    hw: &HardwareInfo,
    xess_sr_installed: bool,
    xess_fg_installed: bool,
) -> SettingsPatch {
    let mut patch = SettingsPatch::default();
    let upscaler = vendor_upscaler(hw.vendor, xess_sr_installed);
    let tier = vram_tier(hw);
    let tex_detail = safe_texture_detail(hw);

    match id {
        PresetId::Recommended => {
            if hw.vendor == GpuVendor::Intel && hw.vram_mb >= 9_500 {
                // Intel Arc >= 9.5 GiB (B570 10 GB / B580 12 GB): shared Low base (keeps
                // rt_dynamic_shadows=off and low grass/tessellation/trees to avoid 10k-draw stalls)
                // + Series-S-stable Medium lighting/GI/shadows/volumetrics/water/hair tiers
                // (prevents RTGI flicker) + Balanced upscaling with sharpening + Auto stream_budget
                // (keeps native 3977 MB pool) + XeSS gated on actual DLL presence.
                apply_shared_quality_tier(&mut patch, "low");
                patch.settings.insert("global_illumination_quality".into(), "medium".into());
                patch.settings.insert("directional_shadow_quality".into(), "medium".into());
                patch.settings.insert("local_shadow_quality".into(), "medium".into());
                patch.settings.insert("lighting_quality".into(), "medium".into());
                patch.settings.insert("reflection_quality".into(), "medium".into());
                patch.settings.insert("subsurface_scatter_quality".into(), "medium".into());
                patch.settings.insert("volumetrics_quality".into(), "medium".into());
                patch.settings.insert("volumetrics_lighting_quality".into(), "medium".into());
                patch.settings.insert("water_quality".into(), "medium".into());
                patch.settings.insert("water_lighting_quality".into(), "medium".into());
                patch.settings.insert("water_reflection_ssr".into(), "on".into());
                patch.settings.insert("hair_simulation_quality".into(), "medium".into());
                patch.settings.insert("shadow_soft_shadows".into(), "medium".into());
                patch.settings.insert("motion_blur".into(), "off".into());
                patch.settings.insert("water_reflection_res_x".into(), "1024".into());
                patch.settings.insert("water_reflection_res_y".into(), "512".into());
                patch.menu.insert("console".into(), "series-s".into());
                patch.menu.insert("stream_budget".into(), String::new());
                patch.settings.insert("texture_detail".into(), tex_detail.into());
                patch.settings.insert("upscaler".into(), upscaler.into());
                patch.settings.insert("upscaler_mode".into(), "balanced".into());
                patch.settings.insert("upscaler_sharpening".into(), "0.5".into());
                patch.settings.insert(
                    "frame_generator".into(),
                    if xess_fg_installed { "xess" } else { "default" }.into(),
                );
                patch.settings.insert(
                    "frame_generation".into(),
                    if xess_fg_installed { "2x" } else { "off" }.into(),
                );
            } else if tier == VramTier::Vram6Gb {
                // 6 GB (`<= 6656` MiB): shared Low base + 2 levels down + FG off.
                apply_shared_quality_tier(&mut patch, "low");
                patch.menu.insert("console".into(), "series-s".into());
                patch.menu.insert("stream_budget".into(), String::new());
                patch.settings.insert("texture_detail".into(), "2 levels down".into());
                patch.settings.insert("upscaler".into(), upscaler.into());
                patch.settings.insert("upscaler_mode".into(), "balanced".into());
                patch.settings.insert("frame_generation".into(), "off".into());
            } else if tier == VramTier::Vram8GbOrUnknown {
                // 8 GB (`6657..=9216` MiB) or unknown (`0` MiB fail-closed): shared Medium base + 1 level down + FG off.
                apply_shared_quality_tier(&mut patch, "medium");
                patch.menu.insert("console".into(), "series-s".into());
                patch.menu.insert("stream_budget".into(), String::new());
                patch.settings.insert("texture_detail".into(), "1 level down".into());
                patch.settings.insert("upscaler".into(), upscaler.into());
                patch.settings.insert("upscaler_mode".into(), "balanced".into());
                patch.settings.insert("frame_generation".into(), "off".into());
            } else {
                // > 9216 MiB non-Intel: >= 15 GiB -> High + Series X + quality; else Medium + Series S + quality.
                if hw.vram_mb >= 15_000 {
                    apply_shared_quality_tier(&mut patch, "high");
                    patch.menu.insert("console".into(), "series-x".into());
                } else {
                    apply_shared_quality_tier(&mut patch, "medium");
                    patch.menu.insert("console".into(), "series-s".into());
                }
                patch.menu.insert("stream_budget".into(), String::new());
                patch.settings.insert("upscaler".into(), upscaler.into());
                patch.settings.insert("upscaler_mode".into(), "quality".into());
                patch.settings.insert("texture_detail".into(), tex_detail.into());
            }
            patch.settings.insert("frame_rate".into(), "default".into());
        }
        PresetId::Low | PresetId::Medium | PresetId::High | PresetId::Ultra => {
            let tier_id = match id {
                PresetId::Low => "low",
                PresetId::Medium => "medium",
                PresetId::High => "high",
                PresetId::Ultra => "ultra",
                PresetId::Recommended => unreachable!(),
            };
            apply_shared_quality_tier(&mut patch, tier_id);
            let tier_tex = patch
                .settings
                .get("texture_detail")
                .map(String::as_str)
                .unwrap_or("full");
            let safe_tex = clamp_texture_detail(tier_tex, tex_detail).to_owned();
            patch.settings.insert("texture_detail".into(), safe_tex);
        }
    }

    // AMD Anti-Lag 2 must be off (#113).
    if hw.vendor == GpuVendor::Amd {
        patch.settings.insert("antilag2".into(), "off".into());
    }

    patch
}

pub fn preset_preview(
    id: PresetId,
    current: &AllSettingsSnapshot,
    hw: &HardwareInfo,
    xess_sr_installed: bool,
    xess_fg_installed: bool,
) -> Vec<PresetDiffRow> {
    let patch = compute_preset_patch(id, hw, xess_sr_installed, xess_fg_installed);
    let mut rows = Vec::new();

    for (key, target) in &patch.menu {
        let cur = current
            .menu
            .get(key)
            .cloned()
            .unwrap_or_else(|| {
                if key == "console" {
                    "series-x".to_owned()
                } else {
                    String::new()
                }
            });
        rows.push(PresetDiffRow {
            file: "menu_style.ini".to_owned(),
            key: key.clone(),
            current: cur,
            target: target.clone(),
            when: when_label_for("menu_style.ini", key),
        });
    }
    for (key, target) in &patch.settings {
        let cur = current
            .settings
            .get(key)
            .cloned()
            .unwrap_or_else(|| "default".to_owned());
        rows.push(PresetDiffRow {
            file: "settings.ini".to_owned(),
            key: key.clone(),
            current: cur,
            target: target.clone(),
            when: when_label_for("settings.ini", key),
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "larp-launcher-ini-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mock_hw(vendor: GpuVendor, vram_mb: u64) -> HardwareInfo {
        HardwareInfo {
            gpu_name: Some("Mock GPU".into()),
            vendor,
            vendor_id: match vendor {
                GpuVendor::Intel => 0x8086,
                GpuVendor::Nvidia => 0x10DE,
                GpuVendor::Amd => 0x1002,
                GpuVendor::Unknown => 0,
            },
            device_id: 0x1234,
            vram_mb,
            driver_version: "1.0".into(),
            rebar_status: "on".into(),
            logical_cores: 16,
            total_ram_mb: 32768,
            commit_limit_mb: 65536,
            os_version: "Windows 11".into(),
        }
    }

    #[test]
    fn settings_ini_quote_aware_comment_preserving_round_trip() {
        let dir = temp_dir("settings");
        let settings_path = dir.join("settings.ini");
        let initial = "\u{FEFF}; header comment\n[picture]\nupscaler = fsr ; keep inline\n\n[layer]\npipeline_cache_dir = \"D:\\My #1 Cache\\pso\" ; quoted hash\n";
        fs::write(&settings_path, initial).unwrap();

        let snap = load_all_settings(Some(&settings_path), None, None).unwrap();
        assert_eq!(snap.settings.get("upscaler").map(String::as_str), Some("fsr"));
        assert_eq!(
            snap.layer.get("pipeline_cache_dir").map(String::as_str),
            Some(r"D:\My #1 Cache\pso")
        );

        let mut patch = SettingsPatch::default();
        patch.settings.insert("upscaler".into(), "xess".into());
        patch
            .layer
            .insert("pipeline_cache_dir".into(), r"E:\Cache #2\pso".into());
        save_settings_patch(Some(&settings_path), None, None, &patch, false).unwrap();

        let raw = fs::read_to_string(&settings_path).unwrap();
        assert!(!raw.starts_with('\u{FEFF}'));
        assert!(raw.contains("; header comment"));
        assert!(raw.contains("upscaler = xess ; keep inline"));
        assert!(raw.contains("pipeline_cache_dir = \"E:\\Cache #2\\pso\" ; quoted hash"));

        let snap2 = load_all_settings(Some(&settings_path), None, None).unwrap();
        assert_eq!(
            snap2.layer.get("pipeline_cache_dir").map(String::as_str),
            Some(r"E:\Cache #2\pso")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn menu_style_omits_uncapped_stream_budget_and_never_writes_zero() {
        let dir = temp_dir("menu");
        let menu_path = dir.join("menu_style.ini");
        fs::write(&menu_path, "console = series-s\nstream_budget = 3000\n").unwrap();

        let mut patch = SettingsPatch::default();
        patch.menu.insert("stream_budget".into(), String::new());
        patch.menu.insert("panel_color".into(), "emerald".into());
        save_settings_patch(None, Some(&menu_path), None, &patch, false).unwrap();

        let raw = fs::read_to_string(&menu_path).unwrap();
        assert!(raw.contains("console = series-s"));
        assert!(raw.contains("panel_color = emerald"));
        assert!(!raw.contains("stream_budget"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn controls_ini_decodes_utf16le_and_utf8_bom_and_preserves_comments() {
        let dir = temp_dir("controls");
        let controls_path = dir.join("controls.ini");

        // Write UTF-16LE with BOM
        let text = "; mouse comment\nsensitivity = 1.5 ; keep\ninvert_y = 0\n";
        let mut bytes = vec![0xFFu8, 0xFEu8];
        for u in text.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&controls_path, &bytes).unwrap();

        let snap = load_all_settings(None, None, Some(&controls_path)).unwrap();
        assert_eq!(snap.controls.get("sensitivity").map(String::as_str), Some("1.5"));

        let mut patch = SettingsPatch::default();
        patch.controls.insert("sensitivity".into(), "2".into());
        save_settings_patch(None, None, Some(&controls_path), &patch, false).unwrap();

        let updated = fs::read_to_string(&controls_path).unwrap();
        assert!(updated.contains("; mouse comment"));
        assert!(updated.contains("sensitivity = 2 ; keep"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preset_preview_matches_b580_8gb_and_amd_rules() {
        let cur = AllSettingsSnapshot::default();
        fn get<'a>(rows: &'a [PresetDiffRow], k: &str) -> Option<&'a str> {
            rows.iter()
                .find(|r| r.key == k)
                .map(|r| r.target.as_str())
        }

        // B580 12 GB with XeSS SR + XeSS-FG installed
        let b580 = mock_hw(GpuVendor::Intel, 12288);
        let diff_fg = preset_preview(PresetId::Recommended, &cur, &b580, true, true);
        assert_eq!(get(&diff_fg, "console"), Some("series-s"));
        assert_eq!(get(&diff_fg, "stream_budget"), Some(""));
        assert_eq!(get(&diff_fg, "rt_dynamic_shadows"), Some("off"));
        assert_eq!(get(&diff_fg, "global_illumination_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "directional_shadow_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "local_shadow_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "lighting_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "reflection_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "subsurface_scatter_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "volumetrics_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "volumetrics_lighting_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "water_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "water_lighting_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "water_reflection_ssr"), Some("on"));
        assert_eq!(get(&diff_fg, "hair_simulation_quality"), Some("medium"));
        assert_eq!(get(&diff_fg, "shadow_soft_shadows"), Some("medium"));
        assert_eq!(get(&diff_fg, "motion_blur"), Some("off"));
        assert_eq!(get(&diff_fg, "water_reflection_res_x"), Some("1024"));
        assert_eq!(get(&diff_fg, "water_reflection_res_y"), Some("512"));
        assert_eq!(get(&diff_fg, "upscaler"), Some("xess"));
        assert_eq!(get(&diff_fg, "upscaler_mode"), Some("balanced"));
        assert_eq!(get(&diff_fg, "upscaler_sharpening"), Some("0.5"));
        assert_eq!(get(&diff_fg, "frame_generator"), Some("xess"));
        assert_eq!(get(&diff_fg, "frame_generation"), Some("2x"));
        assert_eq!(get(&diff_fg, "texture_detail"), Some("full"));
        assert_eq!(get(&diff_fg, "frame_rate"), Some("default"));

        // B570 10 GB (~9,800 MiB reported VRAM) also receives the Intel B-series preset cleanly
        let b570 = mock_hw(GpuVendor::Intel, 9_800);
        let diff_b570 = preset_preview(PresetId::Recommended, &cur, &b570, true, true);
        assert_eq!(get(&diff_b570, "console"), Some("series-s"));
        assert_eq!(get(&diff_b570, "rt_dynamic_shadows"), Some("off"));
        assert_eq!(get(&diff_b570, "water_quality"), Some("medium"));
        assert_eq!(get(&diff_b570, "water_lighting_quality"), Some("medium"));
        assert_eq!(get(&diff_b570, "water_reflection_ssr"), Some("on"));
        assert_eq!(get(&diff_b570, "hair_simulation_quality"), Some("medium"));
        assert_eq!(get(&diff_b570, "shadow_soft_shadows"), Some("medium"));
        assert_eq!(get(&diff_b570, "motion_blur"), Some("off"));
        assert_eq!(get(&diff_b570, "upscaler"), Some("xess"));
        assert_eq!(get(&diff_b570, "upscaler_mode"), Some("balanced"));

        // B580 12 GB without libxess.dll (SR absent) and without XeSS-FG DLLs -> falls back to fsr + fg off
        let diff_nosdk = preset_preview(PresetId::Recommended, &cur, &b580, false, false);
        assert_eq!(get(&diff_nosdk, "upscaler"), Some("fsr"));
        assert_eq!(get(&diff_nosdk, "frame_generator"), Some("default"));
        assert_eq!(get(&diff_nosdk, "frame_generation"), Some("off"));
        assert_eq!(get(&diff_nosdk, "stream_budget"), Some(""));

        // 8 GB NVIDIA GPU -> Series S, auto stream_budget (""), texture_detail 1 level down, dlss, FG off
        let nv8 = mock_hw(GpuVendor::Nvidia, 8192);
        let diff_nv8 = preset_preview(PresetId::Recommended, &cur, &nv8, false, false);
        assert_eq!(get(&diff_nv8, "console"), Some("series-s"));
        assert_eq!(get(&diff_nv8, "stream_budget"), Some(""));
        assert_eq!(get(&diff_nv8, "texture_detail"), Some("1 level down"));
        assert_eq!(get(&diff_nv8, "frame_generation"), Some("off"));
        assert_eq!(get(&diff_nv8, "upscaler"), Some("dlss"));

        // AMD 16 GB GPU -> high + series-x + quality + fsr + antilag2 = off (#113)
        let amd = mock_hw(GpuVendor::Amd, 16384);
        let diff_amd = preset_preview(PresetId::Recommended, &cur, &amd, false, false);
        assert_eq!(get(&diff_amd, "console"), Some("series-x"));
        assert_eq!(get(&diff_amd, "upscaler_mode"), Some("quality"));
        assert_eq!(get(&diff_amd, "antilag2"), Some("off"));
        assert_eq!(get(&diff_amd, "upscaler"), Some("fsr"));
        assert_eq!(get(&diff_amd, "global_illumination_quality"), Some("high"));
    }

    #[test]
    fn preset_hardening_6gb_8gb_unknown_vram_and_16gb_ram_guard() {
        let cur = AllSettingsSnapshot::default();
        fn get<'a>(rows: &'a [PresetDiffRow], k: &str) -> Option<&'a str> {
            rows.iter()
                .find(|r| r.key == k)
                .map(|r| r.target.as_str())
        }

        // vram_mb == 0 fails closed to 8 GB conservative tier (never uncapped full textures)
        let unknown_vram = mock_hw(GpuVendor::Nvidia, 0);
        let diff_zero = preset_preview(PresetId::Recommended, &cur, &unknown_vram, true, true);
        assert_eq!(get(&diff_zero, "console"), Some("series-s"));
        assert_eq!(get(&diff_zero, "stream_budget"), Some(""));
        assert_eq!(get(&diff_zero, "texture_detail"), Some("1 level down"));
        assert_eq!(get(&diff_zero, "frame_generation"), Some("off"));

        // 6 GB GPU (<= 6656 MiB) -> low base, 2 levels down, auto stream_budget, FG off
        let gpu6 = mock_hw(GpuVendor::Nvidia, 6144);
        let diff_6gb = preset_preview(PresetId::Recommended, &cur, &gpu6, true, true);
        assert_eq!(get(&diff_6gb, "console"), Some("series-s"));
        assert_eq!(get(&diff_6gb, "stream_budget"), Some(""));
        assert_eq!(get(&diff_6gb, "texture_detail"), Some("2 levels down"));
        assert_eq!(get(&diff_6gb, "frame_generation"), Some("off"));
        assert_eq!(get(&diff_6gb, "lighting_quality"), Some("low"));

        // 8 GB GPU (6657..=9216 MiB) -> 1 level down, auto stream_budget, FG off
        let gpu8 = mock_hw(GpuVendor::Amd, 8192);
        let diff_8gb = preset_preview(PresetId::Recommended, &cur, &gpu8, true, true);
        assert_eq!(get(&diff_8gb, "stream_budget"), Some(""));
        assert_eq!(get(&diff_8gb, "texture_detail"), Some("1 level down"));
        assert_eq!(get(&diff_8gb, "frame_generation"), Some("off"));

        // 16 GB system RAM (<= 18_432 MiB) caps even a 12 GB / 16 GB GPU to at most "1 level down"
        let mut b580_16gb_ram = mock_hw(GpuVendor::Intel, 12288);
        b580_16gb_ram.total_ram_mb = 16384;
        let diff_b580_ram = preset_preview(PresetId::Recommended, &cur, &b580_16gb_ram, true, true);
        assert_eq!(get(&diff_b580_ram, "texture_detail"), Some("1 level down"));

        let mut high_vram_16gb_ram = mock_hw(GpuVendor::Nvidia, 16384);
        high_vram_16gb_ram.total_ram_mb = 18432;
        let diff_hi_ram = preset_preview(PresetId::Recommended, &cur, &high_vram_16gb_ram, true, true);
        assert_eq!(get(&diff_hi_ram, "texture_detail"), Some("1 level down"));

        // 6 GB GPU + 16 GB RAM keeps strictest "2 levels down" even on High / Ultra
        let mut gpu6_16gb_ram = mock_hw(GpuVendor::Nvidia, 6144);
        gpu6_16gb_ram.total_ram_mb = 16384;
        for preset in [PresetId::Recommended, PresetId::Low, PresetId::Medium, PresetId::High, PresetId::Ultra] {
            let rows = preset_preview(preset, &cur, &gpu6_16gb_ram, false, false);
            assert_eq!(get(&rows, "texture_detail"), Some("2 levels down"));
        }
    }

    #[test]
    fn all_five_presets_pass_invariants_and_schema_validation() {
        let hardware_cases = [
            mock_hw(GpuVendor::Intel, 9_800),
            mock_hw(GpuVendor::Intel, 12288),
            mock_hw(GpuVendor::Nvidia, 6144),
            mock_hw(GpuVendor::Nvidia, 8192),
            mock_hw(GpuVendor::Nvidia, 12288),
            mock_hw(GpuVendor::Nvidia, 16384),
            mock_hw(GpuVendor::Amd, 16384),
            mock_hw(GpuVendor::Unknown, 0),
        ];
        for hw in &hardware_cases {
            for xess_sr in [false, true] {
                for xess_fg in [false, true] {
                    for preset in [
                        PresetId::Recommended,
                        PresetId::Low,
                        PresetId::Medium,
                        PresetId::High,
                        PresetId::Ultra,
                    ] {
                        let patch = compute_preset_patch(preset, hw, xess_sr, xess_fg);
                        assert!(
                            !patch.settings.is_empty(),
                            "{preset:?} must populate settings"
                        );
                        // Zero frame_rate = "30", and Recommended always resets frame_rate = "default"
                        assert_ne!(
                            patch.settings.get("frame_rate").map(String::as_str),
                            Some("30"),
                            "{preset:?} must never force frame_rate=30"
                        );
                        if preset == PresetId::Recommended {
                            assert_eq!(
                                patch.settings.get("frame_rate").map(String::as_str),
                                Some("default"),
                                "Recommended must always set frame_rate=default for {hw:?}"
                            );
                        }
                        // Zero UNUSED_BY_TITLE_KEYS
                        for key in schema::raw::UNUSED_BY_TITLE_KEYS {
                            assert!(
                                !patch.settings.contains_key(*key),
                                "{preset:?} must not write dead key {key}"
                            );
                        }
                        // Safety caps: rt_local_shadows <= low, global_illumination_quality <= high
                        if let Some(rt) = patch.settings.get("rt_local_shadows") {
                            assert!(
                                matches!(rt.as_str(), "off" | "low"),
                                "{preset:?} violated rt_local_shadows <= low: {rt}"
                            );
                        }
                        if let Some(gi) = patch.settings.get("global_illumination_quality") {
                            assert!(
                                matches!(gi.as_str(), "low" | "medium" | "high"),
                                "{preset:?} violated global_illumination_quality <= high: {gi}"
                            );
                        }
                        // Every setting value must pass schema::validate_setting_value
                        for (k, v) in &patch.settings {
                            schema::validate_setting_value(k, v).unwrap_or_else(|e| {
                                panic!("{preset:?} emitted invalid {k}={v}: {e}")
                            });
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn m1_save_rejects_display_labels_and_scrubs_legacy_corrupt_ini() {
        let dir = temp_dir("m1-scrub");
        let settings_path = dir.join("settings.ini");

        // Pre-populate corrupt display-label values written by older launcher versions
        fs::write(
            &settings_path,
            "[picture]\nexposure = 0.0 EV\nhdr_paper_white = 150 nits\nfov_third_on_foot = the title's own\nupscaler = xess\n",
        )
        .unwrap();

        // Attempting to save a display label fails cleanly
        let mut bad = SettingsPatch::default();
        bad.settings.insert("exposure".into(), "0.0 EV".into());
        assert!(save_settings_patch(Some(&settings_path), None, None, &bad, false).is_err());

        let mut bad_fov = SettingsPatch::default();
        bad_fov
            .settings
            .insert("fov_third_on_foot".into(), "the title's own".into());
        assert!(save_settings_patch(Some(&settings_path), None, None, &bad_fov, false).is_err());

        // Auto-scrub replaces corrupt display labels with "default" while preserving valid entries
        let scrubbed = scrub_settings_ini(&settings_path, false).unwrap();
        assert!(scrubbed.contains(&"exposure".to_owned()));
        assert!(scrubbed.contains(&"hdr_paper_white".to_owned()));
        assert!(scrubbed.contains(&"fov_third_on_foot".to_owned()));

        let snap = load_all_settings(Some(&settings_path), None, None).unwrap();
        assert_eq!(snap.settings.get("exposure").map(String::as_str), Some("default"));
        assert_eq!(
            snap.settings.get("hdr_paper_white").map(String::as_str),
            Some("default")
        );
        assert_eq!(
            snap.settings.get("fov_third_on_foot").map(String::as_str),
            Some("default")
        );
        assert_eq!(snap.settings.get("upscaler").map(String::as_str), Some("xess"));

        // Saving "default" and valid wire values works
        let mut good = SettingsPatch::default();
        good.settings.insert("exposure".into(), "0.5".into());
        good.settings.insert("upscaler".into(), "default".into());
        let snap2 = save_settings_patch(Some(&settings_path), None, None, &good, false).unwrap();
        assert_eq!(snap2.settings.get("exposure").map(String::as_str), Some("+0.5"));
        assert_eq!(snap2.settings.get("upscaler").map(String::as_str), Some("default"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn m3_controls_profile_switch_rewrites_bindings_and_preserves_scalars() {
        let dir = temp_dir("m3-profile");
        let controls_path = dir.join("controls.ini");
        fs::write(
            &controls_path,
            "# user header\nenabled = 1\nsensitivity = 1.75 ; keep scalar\ninvert_y = 1\nmove_up = I\nsprint = K\na = J\n",
        )
        .unwrap();

        // Switch to classic -> strips old bindings (including alias `a`), writes CLASSIC_CONTROLS_PRESET, keeps scalars
        apply_controls_profile(&controls_path, "classic", false).unwrap();
        let snap_classic = load_all_settings(None, None, Some(&controls_path)).unwrap();
        assert_eq!(snap_classic.controls.get("profile").map(String::as_str), Some("classic"));
        assert_eq!(snap_classic.controls.get("sensitivity").map(String::as_str), Some("1.75"));
        assert_eq!(snap_classic.controls.get("invert_y").map(String::as_str), Some("1"));
        assert_eq!(snap_classic.controls.get("enabled").map(String::as_str), Some("1"));
        assert!(!snap_classic.controls.contains_key("a"));
        for &(k, v) in CLASSIC_CONTROLS_PRESET {
            assert_eq!(
                snap_classic.controls.get(k).map(String::as_str),
                Some(v),
                "classic preset mismatch for {k}"
            );
        }

        // Switch to modern -> strips all binding keys, keeps scalars, sets profile = modern
        apply_controls_profile(&controls_path, "modern", false).unwrap();
        let snap_modern = load_all_settings(None, None, Some(&controls_path)).unwrap();
        assert_eq!(snap_modern.controls.get("profile").map(String::as_str), Some("modern"));
        assert_eq!(snap_modern.controls.get("sensitivity").map(String::as_str), Some("1.75"));
        assert_eq!(snap_modern.controls.get("invert_y").map(String::as_str), Some("1"));
        assert!(!snap_modern.controls.contains_key("move_up"));
        assert!(!snap_modern.controls.contains_key("sprint"));
        assert!(!snap_modern.controls.contains_key("flight_fire"));

        // Switch to custom -> updates only profile = custom, preserves bindings & scalars
        let mut custom_edit = SettingsPatch::default();
        custom_edit.controls.insert("move_up".into(), "T".into());
        save_settings_patch(None, None, Some(&controls_path), &custom_edit, false).unwrap();
        apply_controls_profile(&controls_path, "custom", false).unwrap();
        let snap_custom = load_all_settings(None, None, Some(&controls_path)).unwrap();
        assert_eq!(snap_custom.controls.get("profile").map(String::as_str), Some("custom"));
        assert_eq!(snap_custom.controls.get("move_up").map(String::as_str), Some("T"));
        assert_eq!(snap_custom.controls.get("sensitivity").map(String::as_str), Some("1.75"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn m4_controls_ini_strips_inline_comments_and_reads_case_insensitively() {
        let dir = temp_dir("m4-controls");
        let controls_path = dir.join("controls.ini");
        fs::write(
            &controls_path,
            "Sensitivity = 2.25 ; inline semicolon\nMOVE_UP = W # inline hash\nProfile = CLASSIC ; preset\n",
        )
        .unwrap();

        let snap = load_all_settings(None, None, Some(&controls_path)).unwrap();
        assert_eq!(snap.controls.get("sensitivity").map(String::as_str), Some("2.25"));
        assert_eq!(snap.controls.get("move_up").map(String::as_str), Some("W"));
        assert_eq!(snap.controls.get("profile").map(String::as_str), Some("CLASSIC"));

        let mut patch = SettingsPatch::default();
        patch.controls.insert("sensitivity".into(), "1.5".into());
        save_settings_patch(None, None, Some(&controls_path), &patch, false).unwrap();
        let raw = fs::read_to_string(&controls_path).unwrap();
        assert!(raw.contains("sensitivity = 1.5 ; inline semicolon"));
        assert_eq!(
            raw.lines().filter(|l| l.to_ascii_lowercase().contains("sensitivity")).count(),
            1
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn m6_keep_graphics_pipelines_requires_exact_on_or_removed() {
        let dir = temp_dir("m6-layer");
        let settings_path = dir.join("settings.ini");

        // Reject "1" and "true"
        for bad_val in ["1", "true", "ON", "yes"] {
            let mut bad = SettingsPatch::default();
            bad.layer
                .insert("keep_graphics_pipelines".into(), bad_val.into());
            assert!(
                save_settings_patch(Some(&settings_path), None, None, &bad, false).is_err(),
                "must reject keep_graphics_pipelines={bad_val}"
            );
        }

        // Exact "on" succeeds
        let mut on = SettingsPatch::default();
        on.layer
            .insert("keep_graphics_pipelines".into(), "on".into());
        let snap = save_settings_patch(Some(&settings_path), None, None, &on, false).unwrap();
        assert_eq!(
            snap.layer.get("keep_graphics_pipelines").map(String::as_str),
            Some("on")
        );

        // Blank removes the key
        let mut off = SettingsPatch::default();
        off.layer
            .insert("keep_graphics_pipelines".into(), String::new());
        let snap2 = save_settings_patch(Some(&settings_path), None, None, &off, false).unwrap();
        assert!(!snap2.layer.contains_key("keep_graphics_pipelines"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn m7_import_tolerates_engine_aliases_and_custom_stream_budget_validation() {
        let dir = temp_dir("m7-budget");
        let src_path = dir.join("import.ini");
        let dst_path = dir.join("settings.ini");
        let menu_path = dir.join("menu_style.ini");

        fs::write(
            &src_path,
            "[picture]\nresolution = 1440p\nexposure = 0.5\nframe_generator = auto\nupscaler = XeSS\n",
        )
        .unwrap();

        let warnings = import_settings_ini(&src_path, &dst_path, false).unwrap();
        assert!(warnings.is_empty(), "expected 0 warnings, got {warnings:?}");
        let snap = load_all_settings(Some(&dst_path), None, None).unwrap();
        assert_eq!(snap.settings.get("resolution").map(String::as_str), Some("2560x1440"));
        assert_eq!(snap.settings.get("exposure").map(String::as_str), Some("+0.5"));
        assert_eq!(
            snap.settings.get("frame_generator").map(String::as_str),
            Some("default")
        );
        assert_eq!(snap.settings.get("upscaler").map(String::as_str), Some("xess"));

        // Custom stream_budget validation: 3400 writes "3400", "0" / blank removes key, out-of-range errors
        let mut p3400 = SettingsPatch::default();
        p3400.menu.insert("stream_budget".into(), "3400".into());
        let snap_m = save_settings_patch(None, Some(&menu_path), None, &p3400, false).unwrap();
        assert_eq!(snap_m.menu.get("stream_budget").map(String::as_str), Some("3400"));

        let mut p0 = SettingsPatch::default();
        p0.menu.insert("stream_budget".into(), "0".into());
        let snap_m0 = save_settings_patch(None, Some(&menu_path), None, &p0, false).unwrap();
        assert!(!snap_m0.menu.contains_key("stream_budget"));

        let mut p_bad = SettingsPatch::default();
        p_bad.menu.insert("stream_budget".into(), "2000000".into());
        assert!(save_settings_patch(None, Some(&menu_path), None, &p_bad, false).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn d4_write_lock_refuses_writes_while_larp_is_running() {
        let dir = temp_dir("lock");
        let settings_path = dir.join("settings.ini");
        let mut patch = SettingsPatch::default();
        patch.settings.insert("upscaler".into(), "xess".into());
        let err = save_settings_patch(Some(&settings_path), None, None, &patch, true)
            .expect_err("must refuse while running");
        assert!(err.contains("locked"));
        assert!(!settings_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
