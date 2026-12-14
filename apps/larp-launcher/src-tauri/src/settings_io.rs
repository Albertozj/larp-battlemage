//! 3-file comment-preserving atomic INI engine (`settings.ini`, `menu_style.ini`, `controls.ini`),
//! D4 live-process write lock (`CreateToolhelp32Snapshot`), and 4 honest FPS presets.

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
        snap.controls = doc.to_map();
    }

    Ok(snap)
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
        for (k, v) in &patch.settings {
            let canonical = schema::renamed_key(k).unwrap_or(k.as_str());
            let sec = section_for_settings_key(canonical);
            let val = if v.trim().is_empty() { "default" } else { v.trim() };
            doc.set(canonical, val, Some(sec));
        }
        for (k, v) in &patch.layer {
            if !LAYER_KEYS.contains(&k.as_str()) {
                return Err(format!("Unknown [layer] key '{k}'."));
            }
            if v.trim().is_empty() {
                doc.remove(k);
            } else {
                doc.set(k, v.trim(), Some("layer"));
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
            if trimmed.is_empty() || (k == "stream_budget" && (trimmed == "0" || trimmed == "default"))
                || (k == "card_budget" && (trimmed == "0" || trimmed == "default"))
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
        for (k, v) in &patch.controls {
            if v.trim().is_empty() {
                doc.remove(k);
            } else {
                doc.set(k, v.trim(), None);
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
            patch.layer.insert(k, v);
            continue;
        }
        let Some(def) = schema::find_setting(&k) else {
            warnings.push(format!("Ignored unknown setting key '{k}'."));
            continue;
        };
        let valid_value = v.eq_ignore_ascii_case("default")
            || def.choices.iter().any(|c| c.text.eq_ignore_ascii_case(&v));
        if !valid_value {
            warnings.push(format!("Ignored invalid value '{v}' for '{k}'."));
            continue;
        }
        let normalized = if v.eq_ignore_ascii_case("default") {
            "default".to_owned()
        } else {
            def.choices
                .iter()
                .find(|c| c.text.eq_ignore_ascii_case(&v))
                .map(|c| c.text.to_owned())
                .unwrap_or(v)
        };
        patch.settings.insert(k, normalized);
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
    Quality30,
    SmoothFg,
    MaxFps,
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

fn vendor_upscaler(vendor: GpuVendor) -> &'static str {
    match vendor {
        GpuVendor::Intel => "xess",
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

/// Computes the exact target patch for one of the 4 honest, zero-downgrade FPS presets.
/// Never writes `FAST_FP`, `AimVignette=off`, or any B580 trap.
pub fn compute_preset_patch(
    id: PresetId,
    hw: &HardwareInfo,
    xess_fg_installed: bool,
) -> SettingsPatch {
    let mut patch = SettingsPatch::default();
    let upscaler = vendor_upscaler(hw.vendor);
    let tier = vram_tier(hw);
    let low_vram = !matches!(tier, VramTier::High);
    let tex_detail = safe_texture_detail(hw);

    let fg_choice = || -> (&'static str, &'static str) {
        match hw.vendor {
            GpuVendor::Intel => {
                if xess_fg_installed {
                    ("xess", "2x")
                } else {
                    ("xess", "off")
                }
            }
            GpuVendor::Nvidia => ("dlss", "2x"),
            GpuVendor::Amd => ("fsr", "2x"),
            GpuVendor::Unknown => ("mvfg", "2x"),
        }
    };

    match id {
        PresetId::Recommended => {
            if hw.vendor == GpuVendor::Intel && hw.vram_mb >= 10_000 {
                // Intel Arc B580 12 GB recommended profile
                patch.menu.insert("console".into(), "series-s".into());
                patch.menu.insert("stream_budget".into(), String::new()); // auto
                patch.settings.insert("upscaler".into(), "xess".into());
                patch.settings.insert("upscaler_mode".into(), "balanced".into());
                patch.settings.insert("frame_generator".into(), "xess".into());
                patch.settings.insert(
                    "frame_generation".into(),
                    if xess_fg_installed { "2x" } else { "off" }.into(),
                );
                patch.settings.insert("texture_detail".into(), tex_detail.into());
            } else if low_vram {
                // 6 GB (`<= 6656` -> 2 levels down), 8 GB (`6657..=9216`), or unknown VRAM (`0`, fail-closed -> 1 level down).
                // Leave `stream_budget` empty (Auto) so `pager.rs`'s safe 1/3 formula applies without oversubscription.
                patch.menu.insert("console".into(), "series-s".into());
                patch.menu.insert("stream_budget".into(), String::new());
                patch.settings.insert("texture_detail".into(), tex_detail.into());
                patch.settings.insert("upscaler".into(), upscaler.into());
                patch.settings.insert("upscaler_mode".into(), "balanced".into());
                patch.settings.insert("frame_generation".into(), "off".into());
            } else {
                patch.menu.insert(
                    "console".into(),
                    if hw.vram_mb >= 15_000 {
                        "series-x"
                    } else {
                        "series-s"
                    }
                    .into(),
                );
                patch.menu.insert("stream_budget".into(), String::new());
                patch.settings.insert("upscaler".into(), upscaler.into());
                patch.settings.insert("upscaler_mode".into(), "quality".into());
                patch.settings.insert("texture_detail".into(), tex_detail.into());
            }
        }
        PresetId::Quality30 => {
            patch.menu.insert(
                "console".into(),
                if low_vram { "series-s" } else { "series-x" }.into(),
            );
            patch.menu.insert("stream_budget".into(), String::new());
            patch.settings.insert("upscaler".into(), upscaler.into());
            patch.settings.insert("upscaler_mode".into(), "quality".into());
            patch.settings.insert("frame_rate".into(), "30".into());
            patch.settings.insert("frame_generation".into(), "off".into());
            patch.settings.insert("texture_detail".into(), tex_detail.into());
        }
        PresetId::SmoothFg => {
            let (fg_gen, fg) = fg_choice();
            patch.menu.insert("console".into(), "series-s".into());
            patch.menu.insert("stream_budget".into(), String::new());
            patch.settings.insert("upscaler".into(), upscaler.into());
            patch.settings.insert("upscaler_mode".into(), "balanced".into());
            patch.settings.insert("frame_generator".into(), fg_gen.into());
            patch.settings.insert("frame_generation".into(), fg.into());
            patch.settings.insert("texture_detail".into(), tex_detail.into());
        }
        PresetId::MaxFps => {
            let (fg_gen, fg) = fg_choice();
            patch.menu.insert("console".into(), "series-s".into());
            patch.menu.insert("stream_budget".into(), String::new());
            patch.settings.insert("upscaler".into(), upscaler.into());
            patch.settings.insert("upscaler_mode".into(), "performance".into());
            patch.settings.insert("frame_rate".into(), "60".into());
            patch.settings.insert("frame_generator".into(), fg_gen.into());
            patch.settings.insert("frame_generation".into(), fg.into());
            patch.settings.insert("texture_detail".into(), tex_detail.into());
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
    xess_fg_installed: bool,
) -> Vec<PresetDiffRow> {
    let patch = compute_preset_patch(id, hw, xess_fg_installed);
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

        // B580 12 GB with XeSS-FG installed
        let b580 = mock_hw(GpuVendor::Intel, 12288);
        let diff_fg = preset_preview(PresetId::Recommended, &cur, &b580, true);
        fn get<'a>(rows: &'a [PresetDiffRow], k: &str) -> Option<&'a str> {
            rows.iter()
                .find(|r| r.key == k)
                .map(|r| r.target.as_str())
        }
        assert_eq!(get(&diff_fg, "console"), Some("series-s"));
        assert_eq!(get(&diff_fg, "upscaler"), Some("xess"));
        assert_eq!(get(&diff_fg, "upscaler_mode"), Some("balanced"));
        assert_eq!(get(&diff_fg, "frame_generator"), Some("xess"));
        assert_eq!(get(&diff_fg, "frame_generation"), Some("2x"));
        assert_eq!(get(&diff_fg, "stream_budget"), Some(""));

        // B580 12 GB without XeSS-FG DLLs -> frame_generation = off
        let diff_nofg = preset_preview(PresetId::Recommended, &cur, &b580, false);
        assert_eq!(get(&diff_nofg, "frame_generation"), Some("off"));

        // 8 GB NVIDIA GPU -> Series S, auto stream_budget (""), texture_detail 1 level down, dlss, FG off
        let nv8 = mock_hw(GpuVendor::Nvidia, 8192);
        let diff_nv8 = preset_preview(PresetId::Recommended, &cur, &nv8, false);
        assert_eq!(get(&diff_nv8, "console"), Some("series-s"));
        assert_eq!(get(&diff_nv8, "stream_budget"), Some(""));
        assert_eq!(get(&diff_nv8, "texture_detail"), Some("1 level down"));
        assert_eq!(get(&diff_nv8, "frame_generation"), Some("off"));
        assert_eq!(get(&diff_nv8, "upscaler"), Some("dlss"));

        // AMD GPU -> antilag2 = off (#113)
        let amd = mock_hw(GpuVendor::Amd, 16384);
        let diff_amd = preset_preview(PresetId::Recommended, &cur, &amd, false);
        assert_eq!(get(&diff_amd, "antilag2"), Some("off"));
        assert_eq!(get(&diff_amd, "upscaler"), Some("fsr"));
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
        let diff_zero = preset_preview(PresetId::Recommended, &cur, &unknown_vram, true);
        assert_eq!(get(&diff_zero, "console"), Some("series-s"));
        assert_eq!(get(&diff_zero, "stream_budget"), Some(""));
        assert_eq!(get(&diff_zero, "texture_detail"), Some("1 level down"));
        assert_eq!(get(&diff_zero, "frame_generation"), Some("off"));

        // 6 GB GPU (<= 6656 MiB) -> 2 levels down, auto stream_budget, FG off
        let gpu6 = mock_hw(GpuVendor::Nvidia, 6144);
        let diff_6gb = preset_preview(PresetId::Recommended, &cur, &gpu6, true);
        assert_eq!(get(&diff_6gb, "console"), Some("series-s"));
        assert_eq!(get(&diff_6gb, "stream_budget"), Some(""));
        assert_eq!(get(&diff_6gb, "texture_detail"), Some("2 levels down"));
        assert_eq!(get(&diff_6gb, "frame_generation"), Some("off"));

        // 8 GB GPU (6657..=9216 MiB) -> 1 level down, auto stream_budget, FG off
        let gpu8 = mock_hw(GpuVendor::Amd, 8192);
        let diff_8gb = preset_preview(PresetId::Recommended, &cur, &gpu8, true);
        assert_eq!(get(&diff_8gb, "stream_budget"), Some(""));
        assert_eq!(get(&diff_8gb, "texture_detail"), Some("1 level down"));
        assert_eq!(get(&diff_8gb, "frame_generation"), Some("off"));

        // 16 GB system RAM (<= 18_432 MiB) caps even a 12 GB / 16 GB GPU to at most "1 level down"
        let mut b580_16gb_ram = mock_hw(GpuVendor::Intel, 12288);
        b580_16gb_ram.total_ram_mb = 16384;
        let diff_b580_ram = preset_preview(PresetId::Recommended, &cur, &b580_16gb_ram, true);
        assert_eq!(get(&diff_b580_ram, "texture_detail"), Some("1 level down"));

        let mut high_vram_16gb_ram = mock_hw(GpuVendor::Nvidia, 16384);
        high_vram_16gb_ram.total_ram_mb = 18432;
        let diff_hi_ram = preset_preview(PresetId::Recommended, &cur, &high_vram_16gb_ram, true);
        assert_eq!(get(&diff_hi_ram, "texture_detail"), Some("1 level down"));

        // 6 GB GPU + 16 GB RAM keeps strictest "2 levels down"
        let mut gpu6_16gb_ram = mock_hw(GpuVendor::Nvidia, 6144);
        gpu6_16gb_ram.total_ram_mb = 16384;
        let diff_6_ram = preset_preview(PresetId::Recommended, &cur, &gpu6_16gb_ram, false);
        assert_eq!(get(&diff_6_ram, "texture_detail"), Some("2 levels down"));

        // Quality30 / SmoothFg / MaxFps also never write "3000" for stream_budget
        for preset in [PresetId::Quality30, PresetId::SmoothFg, PresetId::MaxFps] {
            let rows = preset_preview(preset, &cur, &gpu8, true);
            assert_eq!(get(&rows, "stream_budget"), Some(""));
        }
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
