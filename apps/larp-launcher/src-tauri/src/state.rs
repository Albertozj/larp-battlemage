//! Persistent launcher state under `%LOCALAPPDATA%\larp-launcher\state.json`
//! with same-directory atomic writes (`tmp` + `sync_all` + atomic replace).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfiguredPaths {
    pub game_dir: Option<String>,
    pub larp_exe: Option<String>,
    pub data_dir: Option<String>,
    pub cache_dir: Option<String>,
    pub presentmon_exe: Option<String>,
}

fn default_theme() -> String {
    "auto".to_owned()
}

fn default_font() -> String {
    "jakarta".to_owned()
}

fn default_ui_scale() -> f64 {
    1.0
}

fn default_locale() -> String {
    "auto".to_owned()
}

pub fn normalize_theme(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" | "dark" | "emerald" | "obsidian-emerald" | "" => "auto".to_owned(),
        "graphite" => "graphite".to_owned(),
        "daylight" => "daylight".to_owned(),
        "high-contrast" | "colorblind" => "high-contrast".to_owned(),
        _ => "auto".to_owned(),
    }
}

pub fn normalize_font(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "geist" => "geist".to_owned(),
        _ => "jakarta".to_owned(),
    }
}

pub fn clamp_ui_scale(scale: f64) -> f64 {
    if scale.is_finite() {
        scale.clamp(0.75, 1.75)
    } else {
        1.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UiPrefs {
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_font")]
    pub font: String,
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f64,
    #[serde(default = "default_locale")]
    pub locale: String,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            font: default_font(),
            ui_scale: default_ui_scale(),
            locale: default_locale(),
        }
    }
}

impl UiPrefs {
    pub fn normalize(&mut self) {
        self.theme = normalize_theme(&self.theme);
        self.font = normalize_font(&self.font);
        self.ui_scale = clamp_ui_scale(self.ui_scale);
        if self.locale.trim().is_empty() {
            self.locale = default_locale();
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LaunchPrefs {
    pub skip_to_iis: bool,
    pub console_override: Option<String>,
    pub stream_budget_override: Option<u64>,
    pub card_budget_override: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionTelemetry {
    pub launches: u64,
    pub total_play_secs: u64,
    pub last_played_epoch: Option<u64>,
    pub last_exit_code: Option<i32>,
    pub last_error: Option<String>,
    pub last_session_fps: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LauncherState {
    pub paths: ConfiguredPaths,
    pub ui: UiPrefs,
    pub launch: LaunchPrefs,
    pub active_profile: String,
    pub telemetry: SessionTelemetry,
}

impl Default for LauncherState {
    fn default() -> Self {
        Self {
            paths: ConfiguredPaths::default(),
            ui: UiPrefs::default(),
            launch: LaunchPrefs::default(),
            active_profile: "default".to_owned(),
            telemetry: SessionTelemetry::default(),
        }
    }
}

/// Returns `%LOCALAPPDATA%\larp-launcher` (falling back to temp dir only if env is absent).
pub fn launcher_data_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        return PathBuf::from(local).join("larp-launcher");
    }
    if let Some(home) = std::env::var_os("USERPROFILE")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join("AppData")
            .join("Local")
            .join("larp-launcher");
    }
    std::env::temp_dir().join("larp-launcher")
}

pub fn state_file_path(base_dir: &Path) -> PathBuf {
    base_dir.join("state.json")
}

pub fn load_state(base_dir: &Path) -> (LauncherState, Option<String>) {
    let path = state_file_path(base_dir);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (LauncherState::default(), None);
        }
        Err(e) => {
            return (
                LauncherState::default(),
                Some(format!("Could not read {}: {e}", path.display())),
            );
        }
    };
    match serde_json::from_slice::<LauncherState>(&bytes) {
        Ok(mut state) => {
            state.ui.normalize();
            if state.active_profile.trim().is_empty() {
                state.active_profile = "default".to_owned();
            }
            (state, None)
        }
        Err(e) => (
            LauncherState::default(),
            Some(format!("Corrupt state.json reset to defaults: {e}")),
        ),
    }
}

pub fn save_state(base_dir: &Path, state: &LauncherState) -> Result<(), String> {
    let mut normalized = state.clone();
    normalized.ui.normalize();
    if normalized.active_profile.trim().is_empty() {
        normalized.active_profile = "default".to_owned();
    }
    let json = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| format!("Failed to serialize launcher state: {e}"))?;
    atomic_write(&state_file_path(base_dir), &json)
}

/// Atomically writes `bytes` to `target` using a same-directory temporary file,
/// `sync_all`, and atomic rename/replace.
pub fn atomic_write(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("Target path has no parent: {}", target.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp_path = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed writing temp file {}: {e}", tmp_path.display()));
    }

    if let Err(e) = replace_file(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed replacing {} from {}: {e}",
            target.display(),
            tmp_path.display()
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::core::PCWSTR;

    let from_w: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to_w: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(from_w.as_ptr()),
            PCWSTR(to_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))
}

#[cfg(not(windows))]
fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "larp-launcher-state-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn atomic_state_round_trip() {
        let dir = temp_dir("rt");
        let mut st = LauncherState::default();
        st.paths.game_dir = Some(r"D:\Games\SampleTitle".to_owned());
        st.ui.theme = "graphite".to_owned();
        st.ui.font = "geist".to_owned();
        st.ui.ui_scale = 1.65;
        st.telemetry.launches = 3;
        save_state(&dir, &st).expect("save succeeds");
        let (loaded, notice) = load_state(&dir);
        assert!(notice.is_none());
        assert_eq!(loaded, st);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_ui_prefs_normalize_and_scale_clamps_to_175() {
        let dir = temp_dir("legacy");
        let legacy_json = r#"{
            "ui": {
                "theme": "obsidian-emerald",
                "uiScale": 2.2,
                "locale": "en"
            }
        }"#;
        atomic_write(&state_file_path(&dir), legacy_json.as_bytes()).unwrap();
        let (loaded, notice) = load_state(&dir);
        assert!(notice.is_none());
        assert_eq!(loaded.ui.theme, "auto");
        assert_eq!(loaded.ui.font, "jakarta");
        assert_eq!(loaded.ui.ui_scale, 1.75);
        assert_eq!(loaded.ui.locale, "en");

        let colorblind_json = r#"{ "ui": { "theme": "colorblind", "font": "unknown", "uiScale": 0.5 } }"#;
        atomic_write(&state_file_path(&dir), colorblind_json.as_bytes()).unwrap();
        let (loaded2, _) = load_state(&dir);
        assert_eq!(loaded2.ui.theme, "high-contrast");
        assert_eq!(loaded2.ui.font, "jakarta");
        assert_eq!(loaded2.ui.ui_scale, 0.75);

        assert_eq!(normalize_theme("dark"), "auto");
        assert_eq!(normalize_theme("emerald"), "auto");
        assert_eq!(normalize_theme("daylight"), "daylight");
        assert_eq!(normalize_font("geist"), "geist");
        assert_eq!(clamp_ui_scale(f64::NAN), 1.0);

        let _ = fs::remove_dir_all(&dir);
    }
}
