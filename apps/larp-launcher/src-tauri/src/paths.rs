//! Path discovery, `SavesGuard` + `.larp-root` safety validation,
//! `MicrosoftGame.config` manifest parsing, and safe local splash/logo reading.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::state::ConfiguredPaths;

const MAX_SPLASH_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplashKind {
    Splash,
    Logo,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleManifest {
    pub title_id: Option<String>,
    pub display_name: Option<String>,
    pub publisher: Option<String>,
    pub executable: Option<String>,
    pub has_splash: bool,
    pub has_logo: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPaths {
    pub game_dir: Option<String>,
    pub game_exe: Option<String>,
    pub larp_exe: Option<String>,
    pub larp_root: Option<String>,
    pub data_dir: Option<String>,
    pub cache_dir: Option<String>,
    pub presentmon_exe: Option<String>,
    pub title_id: Option<String>,
    pub title_data_dir: Option<String>,
    pub settings_ini: Option<String>,
    pub menu_style_ini: Option<String>,
    pub controls_ini: Option<String>,
    pub saves_dir: Option<String>,
    pub logs_dir: Option<String>,
    pub manifest: TitleManifest,
}

pub fn strip_outer_quotes(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn non_empty_path(opt: &Option<String>) -> Option<PathBuf> {
    opt.as_deref()
        .map(strip_outer_quotes)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn env_path(name: &str) -> Option<PathBuf> {
    let val = std::env::var(name).ok()?;
    let cleaned = strip_outer_quotes(&val);
    (!cleaned.is_empty()).then(|| PathBuf::from(cleaned))
}

/// Reads the first non-empty UTF-8 line (stripping optional UTF-8 BOM) from `game-dir.txt`.
pub fn read_game_dir_txt(candidates: &[PathBuf]) -> Option<PathBuf> {
    for dir in candidates {
        let path = dir.join("game-dir.txt");
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let text = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
        if let Some(first) = text.lines().map(strip_outer_quotes).find(|l| !l.is_empty()) {
            return Some(PathBuf::from(first));
        }
    }
    None
}

/// Derives the logical root directory of a `larp.exe` binary.
/// If `larp.exe` sits in a `bin/` folder, returns its parent; otherwise returns its directory.
pub fn larp_root_from_exe(larp_exe: &Path) -> Option<PathBuf> {
    let parent = larp_exe.parent()?;
    if parent
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("bin"))
    {
        parent.parent().map(Path::to_path_buf).or_else(|| Some(parent.to_path_buf()))
    } else {
        Some(parent.to_path_buf())
    }
}

fn localappdata_larp() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        return PathBuf::from(local).join("larp");
    }
    PathBuf::from("larp")
}

/// Auto-discovers launcher paths in strict priority order:
/// 1. saved state -> 2. `game-dir.txt` -> 3. env (`LARP_GAME_DIR`/`LARP_CACHE_DIR`/`LARP_DATA_DIR`)
/// -> 4. beside `larp.exe` (`bin\` parent) -> 5. `%LOCALAPPDATA%\larp`.
pub fn resolve_paths(saved: &ConfiguredPaths) -> ResolvedPaths {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let cwd = std::env::current_dir().ok();

    let larp_exe = non_empty_path(&saved.larp_exe).or_else(|| discover_larp_exe(exe_dir.as_deref(), cwd.as_deref()));
    let larp_root = larp_exe.as_deref().and_then(larp_root_from_exe);

    let mut game_txt_dirs = Vec::new();
    if let Some(root) = &larp_root {
        game_txt_dirs.push(root.clone());
    }
    if let Some(exe) = &larp_exe
        && let Some(p) = exe.parent()
    {
        game_txt_dirs.push(p.to_path_buf());
    }
    if let Some(d) = &exe_dir {
        game_txt_dirs.push(d.clone());
    }
    if let Some(d) = &cwd {
        game_txt_dirs.push(d.clone());
    }

    let game_dir = non_empty_path(&saved.game_dir)
        .or_else(|| read_game_dir_txt(&game_txt_dirs))
        .or_else(|| env_path("LARP_GAME_DIR"));

    let fallback_larp = localappdata_larp();

    let data_dir = non_empty_path(&saved.data_dir)
        .or_else(|| env_path("LARP_DATA_DIR"))
        .or_else(|| larp_root.as_ref().map(|r| r.join("data")).filter(|d| d.is_dir()))
        .or_else(|| Some(fallback_larp.join("data")));

    let cache_dir = non_empty_path(&saved.cache_dir)
        .or_else(|| env_path("LARP_CACHE_DIR"))
        .or_else(|| larp_root.as_ref().map(|r| r.join("cache")).filter(|d| d.is_dir()))
        .or_else(|| Some(fallback_larp.join("cache")));

    let saved_presentmon = non_empty_path(&saved.presentmon_exe);
    let presentmon_exe = saved_presentmon
        .as_ref()
        .filter(|p| p.is_file())
        .cloned()
        .or_else(|| discover_presentmon_exe(larp_root.as_deref()))
        .or(saved_presentmon);

    let (manifest, game_exe) = match &game_dir {
        Some(dir) => {
            let parsed = parse_microsoft_game_config(dir);
            let exe = resolve_game_executable(dir, &parsed.0);
            (parsed.0, exe)
        }
        None => (TitleManifest::default(), None),
    };

    let title_id = manifest.title_id.clone();
    let title_data_dir = match (&data_dir, &title_id) {
        (Some(d), Some(tid)) => Some(d.join(tid)),
        _ => None,
    };

    let settings_ini = title_data_dir.as_ref().map(|d| d.join("settings.ini"));
    let menu_style_ini = title_data_dir.as_ref().map(|d| d.join("menu_style.ini"));
    let saves_dir = title_data_dir.as_ref().map(|d| d.join("saves"));
    let controls_ini = resolve_controls_ini_path(
        larp_root.as_deref(),
        larp_exe.as_deref().and_then(Path::parent),
        data_dir.as_deref(),
        title_data_dir.as_deref(),
    );
    let logs_dir = larp_root
        .as_ref()
        .map(|r| r.join("logs"))
        .or_else(|| Some(fallback_larp.join("logs")));

    ResolvedPaths {
        game_dir: game_dir.map(path_to_string),
        game_exe: game_exe.map(path_to_string),
        larp_exe: larp_exe.map(path_to_string),
        larp_root: larp_root.map(path_to_string),
        data_dir: data_dir.map(path_to_string),
        cache_dir: cache_dir.map(path_to_string),
        presentmon_exe: presentmon_exe.map(path_to_string),
        title_id,
        title_data_dir: title_data_dir.map(path_to_string),
        settings_ini: settings_ini.map(path_to_string),
        menu_style_ini: menu_style_ini.map(path_to_string),
        controls_ini: controls_ini.map(path_to_string),
        saves_dir: saves_dir.map(path_to_string),
        logs_dir: logs_dir.map(path_to_string),
        manifest,
    }
}

fn is_presentmon_exe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("presentmon") && lower.ends_with(".exe")
}

/// Scans `dirs` in priority order for `PresentMon*.exe` (checking direct files and
/// immediate subdirectories containing "presentmon"), returning the newest matching file
/// from the first directory that contains a match.
pub fn find_presentmon_in_dirs(dirs: &[PathBuf]) -> Option<PathBuf> {
    use std::time::UNIX_EPOCH;

    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        let mut matches: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_file() && is_presentmon_exe_name(&name) {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                matches.push((mtime, name.to_ascii_lowercase(), path));
            } else if path.is_dir() && name.to_ascii_lowercase().contains("presentmon") {
                if let Ok(sub_entries) = fs::read_dir(&path) {
                    for sub in sub_entries.flatten() {
                        let sub_path = sub.path();
                        let sub_name = sub.file_name().to_string_lossy().into_owned();
                        if sub_path.is_file() && is_presentmon_exe_name(&sub_name) {
                            let mtime = sub
                                .metadata()
                                .and_then(|m| m.modified())
                                .unwrap_or(UNIX_EPOCH);
                            matches.push((mtime, sub_name.to_ascii_lowercase(), sub_path));
                        }
                    }
                }
            }
        }
        if !matches.is_empty() {
            matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            return Some(matches.remove(0).2);
        }
    }
    None
}

fn discover_presentmon_exe(larp_root: Option<&Path>) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(path_env) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&path_env) {
            if !p.as_os_str().is_empty() {
                dirs.push(p);
            }
        }
    }
    if let Some(root) = larp_root {
        dirs.push(root.to_path_buf());
        dirs.push(root.join("bin"));
    }
    dirs.push(PathBuf::from(r"D:\Software"));
    dirs.push(PathBuf::from(r"C:\Program Files\Intel\PresentMon"));
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        dirs.push(PathBuf::from(local).join("Programs"));
    }
    find_presentmon_in_dirs(&dirs)
}

fn discover_larp_exe(exe_dir: Option<&Path>, cwd: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(d) = exe_dir {
        candidates.push(d.join("larp.exe"));
        candidates.push(d.join("bin").join("larp.exe"));
        if let Some(p) = d.parent() {
            candidates.push(p.join("bin").join("larp.exe"));
            candidates.push(p.join("larp.exe"));
        }
    }
    if let Some(c) = cwd {
        candidates.push(c.join("bin").join("larp.exe"));
        candidates.push(c.join("larp.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub fn resolve_controls_ini_path(
    larp_root: Option<&Path>,
    bin_dir: Option<&Path>,
    data_dir: Option<&Path>,
    title_data_dir: Option<&Path>,
) -> Option<PathBuf> {
    let ordered: Vec<PathBuf> = [
        larp_root.map(|d| d.join("controls.ini")),
        title_data_dir.map(|d| d.join("controls.ini")),
        bin_dir.map(|d| d.join("controls.ini")),
        data_dir.map(|d| d.join("controls.ini")),
    ]
    .into_iter()
    .flatten()
    .collect();

    if let Some(existing) = ordered.iter().find(|p| p.is_file()) {
        return Some(existing.clone());
    }
    larp_root
        .map(|d| d.join("controls.ini"))
        .or_else(|| data_dir.map(|d| d.join("controls.ini")))
}

fn path_to_string(p: PathBuf) -> String {
    p.to_string_lossy().into_owned()
}

pub fn is_hex_xuid(segment: &str) -> bool {
    segment.len() == 16 && segment.bytes().all(|b| b.is_ascii_hexdigit())
}

fn normalize_for_compare(path: &Path) -> String {
    let s = path.to_string_lossy().replace('/', "\\");
    s.trim_end_matches('\\').to_ascii_lowercase()
}

fn is_same_or_inside(candidate: &Path, base: &Path) -> bool {
    let c = normalize_for_compare(candidate);
    let b = normalize_for_compare(base);
    if b.is_empty() {
        return false;
    }
    c == b || c.starts_with(&format!("{b}\\"))
}

/// Rejects any `larp_exe` pointing at `larp-launcher.exe`.
pub fn validate_larp_exe(path: &Path) -> Result<(), String> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Err("Executable path must point to a file.".to_owned());
    };
    let lower = name.to_ascii_lowercase();
    if lower == "larp-launcher.exe" || lower.starts_with("larp-launcher") {
        return Err("larp.exe path cannot point to larp-launcher.exe.".to_owned());
    }
    if !lower.ends_with(".exe") {
        return Err(format!("Expected a .exe file, got '{name}'."));
    }
    Ok(())
}

/// `SavesGuard` + `.larp-root` guard:
/// Rejects any `data_dir` pointing at or inside `<TitleId>`, `saves`, a 16-hex XUID dir,
/// `cache_dir`, or any directory containing `.larp-root` (walking ancestors).
pub fn validate_data_dir(
    candidate: &Path,
    title_id: Option<&str>,
    cache_dir: Option<&Path>,
) -> Result<(), String> {
    let raw = candidate.to_string_lossy();
    if raw.trim().is_empty() {
        return Err("Data folder path cannot be empty.".to_owned());
    }

    if let Some(cache) = cache_dir
        && is_same_or_inside(candidate, cache)
    {
        return Err(
            "Data folder cannot be the Cache folder or inside it; saves must never live in cache."
                .to_owned(),
        );
    }

    for component in candidate.components() {
        let Component::Normal(seg) = component else {
            continue;
        };
        let seg_str = seg.to_string_lossy();
        if let Some(tid) = title_id
            && !tid.is_empty()
            && seg_str.eq_ignore_ascii_case(tid)
        {
            return Err(format!(
                "Not taken: that folder is or lies inside the title's own folder ({tid}). Pick the parent Data folder that holds {tid}."
            ));
        }
        if seg_str.eq_ignore_ascii_case("saves") {
            return Err(
                "Not taken: Data folder cannot be a 'saves' folder or inside one (issue #350)."
                    .to_owned(),
            );
        }
        if is_hex_xuid(&seg_str) {
            return Err(format!(
                "Not taken: Data folder cannot be or lie inside a player XUID save folder ({seg_str})."
            ));
        }
    }

    // Walk ancestors for `.larp-root` sentinel.
    for ancestor in candidate.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        if ancestor.join(".larp-root").exists() {
            return Err(format!(
                "Not taken: '{}' lies inside a directory marked with '.larp-root' ({}).",
                candidate.display(),
                ancestor.display()
            ));
        }
    }

    Ok(())
}

/// Parses `<game_dir>\MicrosoftGame.config` at runtime. Never hardcodes any TitleId.
pub fn parse_microsoft_game_config(game_dir: &Path) -> (TitleManifest, Option<PathBuf>, Option<PathBuf>) {
    let config_path = find_case_insensitive(game_dir, "MicrosoftGame.config");
    let Some(config_path) = config_path else {
        return (TitleManifest::default(), None, None);
    };
    let Ok(bytes) = fs::read(&config_path) else {
        return (TitleManifest::default(), None, None);
    };
    let text = String::from_utf8_lossy(&bytes);
    parse_microsoft_game_config_str(&text, game_dir)
}

pub fn parse_microsoft_game_config_str(
    text: &str,
    game_dir: &Path,
) -> (TitleManifest, Option<PathBuf>, Option<PathBuf>) {
    let elements = parse_xml_elements(text);
    let get_elem = |path: &str| -> Option<&str> {
        elements
            .iter()
            .find(|(p, _)| p.eq_ignore_ascii_case(path))
            .map(|(_, v)| v.as_str())
    };

    let title_id = get_elem("Game/TitleId")
        .and_then(|v| {
            let clean = v.trim().trim_start_matches("0x").trim_start_matches("0X");
            u32::from_str_radix(clean, 16).ok()
        })
        .map(|id| format!("{id:08X}"));

    let display_name = xml_attr(text, "DefaultDisplayName").or_else(|| xml_attr(text, "DisplayName"));
    let publisher = xml_attr(text, "PublisherDisplayName");
    let executable = extract_executable_attr(text);

    let splash_path = xml_attr(text, "SplashScreenImage")
        .and_then(|rel| safe_join_inside(game_dir, &rel))
        .filter(|p| is_plain_file(p));
    let logo_path = ["Square480x480Logo", "Square150x150Logo"]
        .iter()
        .filter_map(|a| xml_attr(text, a))
        .filter_map(|rel| safe_join_inside(game_dir, &rel))
        .find(|p| is_plain_file(p));

    let manifest = TitleManifest {
        title_id,
        display_name,
        publisher,
        executable,
        has_splash: splash_path.is_some(),
        has_logo: logo_path.is_some(),
    };
    (manifest, splash_path, logo_path)
}

fn find_case_insensitive(dir: &Path, target: &str) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(target))
        })
}

fn resolve_game_executable(game_dir: &Path, manifest: &TitleManifest) -> Option<PathBuf> {
    if let Some(rel) = &manifest.executable
        && let Some(p) = safe_join_inside(game_dir, rel)
        && is_plain_file(&p)
    {
        return Some(p);
    }
    // Fallback: pick first non-launcher .exe directly in game_dir if uniquely present.
    let mut exes: Vec<PathBuf> = fs::read_dir(game_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                && !p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().starts_with("larp"))
        })
        .collect();
    exes.sort();
    exes.into_iter().next()
}

fn safe_join_inside(base: &Path, rel: &str) -> Option<PathBuf> {
    let clean = rel.replace('/', "\\");
    let rel_path = Path::new(&clean);
    if rel_path.is_absolute() {
        return None;
    }
    for comp in rel_path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            _ => return None,
        }
    }
    Some(base.join(rel_path))
}

pub fn is_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn is_plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !is_reparse_point(&m))
}

/// Reads backend-resolved `SplashScreenImage` or logo from `<game_dir>` as a base64 `data:` URI.
/// Enforces `<= 2 MiB` and PNG/JPEG magic-byte validation.
pub fn read_splash_data_uri(game_dir: &Path, kind: SplashKind) -> Result<Option<String>, String> {
    let (_, splash_path, logo_path) = parse_microsoft_game_config(game_dir);
    let target = match kind {
        SplashKind::Splash => splash_path.or(logo_path),
        SplashKind::Logo => logo_path.or(splash_path),
    };
    let Some(path) = target else {
        return Ok(None);
    };
    let meta = fs::symlink_metadata(&path)
        .map_err(|e| format!("Failed to stat {}: {e}", path.display()))?;
    if !meta.is_file() || is_reparse_point(&meta) {
        return Err("Refusing non-regular or symlinked splash asset.".to_owned());
    }
    if meta.len() > MAX_SPLASH_BYTES {
        return Err(format!(
            "Splash asset exceeds 2 MiB safety limit ({} bytes).",
            meta.len()
        ));
    }
    let bytes = fs::read(&path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let mime = detect_image_mime(&bytes)
        .ok_or_else(|| "Unsupported image format (only PNG and JPEG are allowed).".to_owned())?;
    let encoded = base64_encode(&bytes);
    Ok(Some(format!("data:{mime};base64,{encoded}")))
}

fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("image/jpeg")
    } else {
        None
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_xml_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn xml_attr(text: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = text.find(&needle)? + needle.len();
    let end = text[start..].find('"')?;
    let val = text[start..start + end].trim();
    (!val.is_empty()).then(|| decode_xml_entities(val))
}

fn extract_executable_attr(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(idx) = rest.find("<Executable") {
        rest = &rest[idx + "<Executable".len()..];
        let Some(end) = rest.find('>') else { break };
        let tag_body = &rest[..end];
        // Skip `<ExecutableList>` by checking whitespace after `<Executable`
        if tag_body.starts_with(char::is_whitespace)
            && let Some(name) = xml_attr(tag_body, "Name")
        {
            return Some(name);
        }
        rest = &rest[end + 1..];
    }
    None
}

fn parse_xml_elements(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut path: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        let end = if rest.starts_with("<!--") {
            rest.find("-->").map(|e| e + 3)
        } else if rest.starts_with("<![CDATA[") {
            rest.find("]]>").map(|e| e + 3)
        } else {
            rest.find('>').map(|e| e + 1)
        };
        let Some(end) = end else { break };
        let tag = &rest[1..end - 1];
        rest = &rest[end..];
        if tag.starts_with(['!', '?']) {
            continue;
        }
        if let Some(closing) = tag.strip_prefix('/') {
            let name = closing.trim();
            if path.last().is_some_and(|p| p == name) {
                path.pop();
            }
            continue;
        }
        let self_closing = tag.ends_with('/');
        let name = tag
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        path.push(name.to_owned());
        if !self_closing {
            if let Some(next_tag) = rest.find('<') {
                let value = rest[..next_tag].trim();
                if !value.is_empty() {
                    out.push((path.join("/"), decode_xml_entities(value)));
                }
            }
        } else {
            path.pop();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "larp-launcher-paths-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn saves_guard_rejects_title_id_saves_xuid_cache_and_larp_root() {
        let root = temp_dir("guard");
        let cache = root.join("cache");
        let good_data = root.join("data");
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&good_data).unwrap();

        assert!(validate_data_dir(&good_data, Some("1234ABCD"), Some(&cache)).is_ok());

        // Reject TitleId folder and child
        assert!(
            validate_data_dir(&good_data.join("1234abcd"), Some("1234ABCD"), Some(&cache)).is_err()
        );
        assert!(
            validate_data_dir(
                &good_data.join("1234ABCD").join("sub"),
                Some("1234ABCD"),
                Some(&cache)
            )
            .is_err()
        );

        // Reject saves folder
        assert!(validate_data_dir(&root.join("saves"), Some("1234ABCD"), Some(&cache)).is_err());

        // Reject 16-hex XUID folder
        assert!(
            validate_data_dir(
                &good_data.join("0123456789ABCDEF"),
                Some("1234ABCD"),
                Some(&cache)
            )
            .is_err()
        );

        // Reject cache_dir or child of cache_dir
        assert!(validate_data_dir(&cache, Some("1234ABCD"), Some(&cache)).is_err());
        assert!(validate_data_dir(&cache.join("nested"), Some("1234ABCD"), Some(&cache)).is_err());

        // Reject `.larp-root` in self or ancestor
        let guarded = root.join("install");
        let nested = guarded.join("sub").join("data");
        fs::create_dir_all(&nested).unwrap();
        fs::write(guarded.join(".larp-root"), b"").unwrap();
        assert!(validate_data_dir(&nested, Some("1234ABCD"), Some(&cache)).is_err());

        // Reject larp-launcher.exe as larp_exe
        assert!(validate_larp_exe(Path::new(r"C:\larp\larp-launcher.exe")).is_err());
        assert!(validate_larp_exe(Path::new(r"C:\larp\bin\larp.exe")).is_ok());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn microsoft_game_config_extracts_title_id_and_splash() {
        let dir = temp_dir("manifest");
        // Write valid minimal PNG header
        fs::write(dir.join("Splash.png"), b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Game configVersion="1">
  <TitleId>0A1B2C3D</TitleId>
  <ExecutableList>
    <Executable Name="SampleGame.exe" Id="Game" />
  </ExecutableList>
  <ShellVisuals DefaultDisplayName="Sample &amp; Title"
                PublisherDisplayName="Studio"
                SplashScreenImage="Splash.png" />
</Game>"#;
        fs::write(dir.join("MicrosoftGame.config"), xml).unwrap();

        let (manifest, splash, _) = parse_microsoft_game_config(&dir);
        assert_eq!(manifest.title_id.as_deref(), Some("0A1B2C3D"));
        assert_eq!(manifest.display_name.as_deref(), Some("Sample & Title"));
        assert_eq!(manifest.publisher.as_deref(), Some("Studio"));
        assert_eq!(manifest.executable.as_deref(), Some("SampleGame.exe"));
        assert!(manifest.has_splash);
        assert!(splash.is_some());

        let uri = read_splash_data_uri(&dir, SplashKind::Splash)
            .expect("read splash")
            .expect("data uri present");
        assert!(uri.starts_with("data:image/png;base64,"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn presentmon_auto_detect_picks_matching_exe_and_preserves_valid_override() {
        let dir = temp_dir("presentmon");
        let empty_dir = dir.join("empty");
        let tools_dir = dir.join("tools");
        let custom_dir = dir.join("custom");
        fs::create_dir_all(&empty_dir).unwrap();
        fs::create_dir_all(&tools_dir).unwrap();
        fs::create_dir_all(&custom_dir).unwrap();

        fs::write(tools_dir.join("other-tool.exe"), b"MZ").unwrap();
        let pm_old = tools_dir.join("PresentMon-2.1.0-x64.exe");
        let pm_new = tools_dir.join("PresentMon-2.4.1-x64.exe");
        fs::write(&pm_old, b"MZ").unwrap();
        fs::write(&pm_new, b"MZ").unwrap();

        let found = find_presentmon_in_dirs(&[empty_dir.clone(), tools_dir.clone()])
            .expect("should find PresentMon*.exe");
        assert_eq!(found, pm_new);

        // Nested PresentMon subfolder discovery works too.
        let nested_root = dir.join("software");
        let nested_pm = nested_root.join("PresentMon").join("PresentMon-2.3.0-x64.exe");
        fs::create_dir_all(nested_pm.parent().unwrap()).unwrap();
        fs::write(&nested_pm, b"MZ").unwrap();
        let found_nested =
            find_presentmon_in_dirs(&[nested_root]).expect("should find nested PresentMon");
        assert_eq!(found_nested, nested_pm);

        // Valid user-configured path in resolve_paths is preserved verbatim.
        let custom_pm = custom_dir.join("MyCustomPresentMon.exe");
        fs::write(&custom_pm, b"MZ").unwrap();
        let saved = ConfiguredPaths {
            presentmon_exe: Some(custom_pm.to_string_lossy().into_owned()),
            ..ConfiguredPaths::default()
        };
        let resolved = resolve_paths(&saved);
        assert_eq!(
            resolved.presentmon_exe.as_deref(),
            Some(custom_pm.to_string_lossy().as_ref())
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
