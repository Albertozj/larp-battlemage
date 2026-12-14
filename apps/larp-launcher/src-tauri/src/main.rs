#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod doctor;
mod paths;
mod runner;
mod saves;
mod schema;
mod sdk;
mod settings_io;
mod state;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent, async_runtime};

use doctor::{
    CacheInfo, DevModeResult, DoctorReport, HardwareInfo, NvProfileResult, OpenFolderKind,
    TesterBundleResult, TesterReportInput,
};
use paths::{ResolvedPaths, SplashKind, resolve_paths, validate_data_dir, validate_larp_exe};
use runner::{
    EVENT_CLOSE_REQUESTED, GameRunner, GameStatusPayload, LaunchMode, PresentMonResult,
    RecommendResult, WarmProgressPayload, ZipLogsResult,
};
use saves::{
    ImportSavesResult, PlayerProfileInfo, RestoreResult, SaveSlotInfo, SnapshotInfo,
    SnapshotVerifyResult, save_history_root,
};
use schema::SchemaBundle;
use sdk::{HashCache, SdkImportResult, SdkScanResult, SdkVendor};
use settings_io::{AllSettingsSnapshot, PresetDiffRow, PresetId, SettingsPatch};
use state::{ConfiguredPaths, LaunchPrefs, LauncherState, UiPrefs, launcher_data_dir, load_state, save_state};

type Reply<T> = Result<T, String>;

#[derive(Clone)]
struct AppState {
    data_dir: PathBuf,
    state: Arc<Mutex<LauncherState>>,
    settings_io: Arc<Mutex<()>>,
    hash_cache: HashCache,
    runner: GameRunner,
    force_quit: Arc<AtomicBool>,
    startup_notice: Option<String>,
}

impl AppState {
    fn snapshot_state(&self) -> LauncherState {
        self.state.lock().unwrap().clone()
    }

    fn resolved_paths(&self) -> ResolvedPaths {
        let st = self.snapshot_state();
        resolve_paths(&st.paths)
    }
}

async fn blocking<T, F>(f: F) -> Reply<T>
where
    T: Send + 'static,
    F: FnOnce() -> Reply<T> + Send + 'static,
{
    async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("Background task failed: {e}"))?
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapPayload {
    app_version: String,
    state: LauncherState,
    resolved_paths: ResolvedPaths,
    schema: SchemaBundle,
    game_status: GameStatusPayload,
    active_env: BTreeMap<String, String>,
    notice: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SavePathsResult {
    state: LauncherState,
    resolved_paths: ResolvedPaths,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum PathValidationKind {
    LarpExe,
    DataDir,
    GameDir,
    CacheDir,
    PresentmonExe,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PathValidationResult {
    ok: bool,
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportSettingsIniResult {
    warnings: Vec<String>,
    settings: AllSettingsSnapshot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SwitchProfileResult {
    active_profile: String,
    backup_snapshot_id: Option<String>,
    profiles: Vec<PlayerProfileInfo>,
    slots: Vec<SaveSlotInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportSavesResult {
    file_count: usize,
    total_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CloseRequestedPayload {
    running: bool,
    pid: Option<u32>,
    message: String,
}

fn collect_active_larp_env() -> BTreeMap<String, String> {
    std::env::vars()
        .filter(|(k, v)| k.starts_with("LARP_") && !v.trim().is_empty())
        .collect()
}

#[cfg(windows)]
fn apply_dwm_chrome(window: &tauri::WebviewWindow, dark: bool, caption_rgb: Option<[u8; 3]>) {
    use std::ffi::c_void;

    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_CAPTION_COLOR: u32 = 35;

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    let raw_hwnd = hwnd.0 as *mut c_void;
    let use_dark: i32 = if dark { 1 } else { 0 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            raw_hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const use_dark).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        );
        if let Some([r, g, b]) = caption_rgb {
            let colorref: u32 = (r as u32) | ((g as u32) << 8) | ((b as u32) << 16);
            let _ = DwmSetWindowAttribute(
                raw_hwnd,
                DWMWA_CAPTION_COLOR,
                (&raw const colorref).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

#[cfg(not(windows))]
fn apply_dwm_chrome(_window: &tauri::WebviewWindow, _dark: bool, _caption_rgb: Option<[u8; 3]>) {}

fn startup_chrome_for_theme(theme: &str) -> (bool, [u8; 3]) {
    match theme {
        "daylight" => (false, [0xF8, 0xFA, 0xFC]),
        "high-contrast" => (true, [0x00, 0x00, 0x00]),
        _ => (true, [0x0B, 0x0D, 0x10]),
    }
}

#[tauri::command]
fn set_window_chrome(
    window: tauri::WebviewWindow,
    dark: bool,
    caption_rgb: Option<[u8; 3]>,
) -> Reply<()> {
    apply_dwm_chrome(&window, dark, caption_rgb);
    Ok(())
}

#[tauri::command]
async fn bootstrap(app: State<'_, AppState>) -> Reply<BootstrapPayload> {
    let st = app.inner().clone();
    blocking(move || {
        let state_val = st.snapshot_state();
        let resolved_paths = resolve_paths(&state_val.paths);
        let schema_bundle = schema::build_schema_bundle()?;
        let game_status = st.runner.status();
        let active_env = collect_active_larp_env();
        Ok(BootstrapPayload {
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            state: state_val,
            resolved_paths,
            schema: schema_bundle,
            game_status,
            active_env,
            notice: st.startup_notice.clone(),
        })
    })
    .await
}

#[tauri::command]
fn get_state(app: State<'_, AppState>) -> LauncherState {
    app.snapshot_state()
}

#[tauri::command]
async fn save_paths(app: State<'_, AppState>, paths: ConfiguredPaths) -> Reply<SavePathsResult> {
    let st = app.inner().clone();
    blocking(move || {
        if let Some(exe) = paths.larp_exe.as_deref().filter(|s| !s.trim().is_empty()) {
            validate_larp_exe(Path::new(exe.trim()))?;
        }
        let preview_resolved = resolve_paths(&paths);
        if let Some(data) = paths.data_dir.as_deref().filter(|s| !s.trim().is_empty()) {
            let cache_p = preview_resolved.cache_dir.as_deref().map(Path::new);
            validate_data_dir(
                Path::new(data.trim()),
                preview_resolved.title_id.as_deref(),
                cache_p,
            )?;
        }

        let updated = {
            let mut guard = st.state.lock().unwrap();
            guard.paths = paths;
            save_state(&st.data_dir, &guard)?;
            guard.clone()
        };
        let resolved_paths = resolve_paths(&updated.paths);
        Ok(SavePathsResult {
            state: updated,
            resolved_paths,
        })
    })
    .await
}

#[tauri::command]
async fn save_ui_prefs(app: State<'_, AppState>, mut ui: UiPrefs) -> Reply<LauncherState> {
    let st = app.inner().clone();
    blocking(move || {
        ui.normalize();
        let mut guard = st.state.lock().unwrap();
        guard.ui = ui;
        save_state(&st.data_dir, &guard)?;
        Ok(guard.clone())
    })
    .await
}

#[tauri::command]
async fn save_launch_prefs(app: State<'_, AppState>, launch: LaunchPrefs) -> Reply<LauncherState> {
    let st = app.inner().clone();
    blocking(move || {
        let mut guard = st.state.lock().unwrap();
        guard.launch = launch;
        save_state(&st.data_dir, &guard)?;
        Ok(guard.clone())
    })
    .await
}

#[tauri::command]
async fn validate_path_input(
    app: State<'_, AppState>,
    kind: PathValidationKind,
    path: String,
) -> Reply<PathValidationResult> {
    let st = app.inner().clone();
    blocking(move || {
        let trimmed = path.trim();
        let res: Result<(), String> = match kind {
            PathValidationKind::LarpExe => validate_larp_exe(Path::new(trimmed)),
            PathValidationKind::DataDir => {
                let resolved = st.resolved_paths();
                validate_data_dir(
                    Path::new(trimmed),
                    resolved.title_id.as_deref(),
                    resolved.cache_dir.as_deref().map(Path::new),
                )
            }
            PathValidationKind::GameDir => {
                let p = Path::new(trimmed);
                if !p.is_dir() {
                    Err("Game folder does not exist.".to_owned())
                } else {
                    let (manifest, _, _) = paths::parse_microsoft_game_config(p);
                    if manifest.title_id.is_none() {
                        Err("MicrosoftGame.config with <TitleId> not found in this folder — pick the ...\\Game\\ subfolder (not the outer parent folder).".to_owned())
                    } else {
                        Ok(())
                    }
                }
            }
            PathValidationKind::CacheDir => {
                if trimmed.is_empty() {
                    Err("Cache folder cannot be empty.".to_owned())
                } else {
                    Ok(())
                }
            }
            PathValidationKind::PresentmonExe => {
                let p = Path::new(trimmed);
                if trimmed.is_empty() || p.is_file() {
                    Ok(())
                } else {
                    Err("PresentMon executable file not found.".to_owned())
                }
            }
        };
        Ok(match res {
            Ok(()) => PathValidationResult {
                ok: true,
                error: None,
            },
            Err(e) => PathValidationResult {
                ok: false,
                error: Some(e),
            },
        })
    })
    .await
}

#[tauri::command]
async fn read_splash(app: State<'_, AppState>, kind: SplashKind) -> Reply<Option<String>> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let Some(game_dir) = resolved.game_dir.as_deref() else {
            return Ok(None);
        };
        paths::read_splash_data_uri(Path::new(game_dir), kind)
    })
    .await
}

#[tauri::command]
async fn load_all_settings(app: State<'_, AppState>) -> Reply<AllSettingsSnapshot> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let resolved = st.resolved_paths();
        if !st.runner.is_busy()
            && let Some(sp) = resolved.settings_ini.as_deref()
        {
            let _ = settings_io::scrub_settings_ini(Path::new(sp), false);
        }
        settings_io::load_all_settings(
            resolved.settings_ini.as_deref().map(Path::new),
            resolved.menu_style_ini.as_deref().map(Path::new),
            resolved.controls_ini.as_deref().map(Path::new),
        )
    })
    .await
}

#[tauri::command]
async fn reload_all_settings(app: State<'_, AppState>) -> Reply<AllSettingsSnapshot> {
    load_all_settings(app).await
}

#[tauri::command]
async fn save_settings_patch(
    app: State<'_, AppState>,
    patch: SettingsPatch,
) -> Reply<AllSettingsSnapshot> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let resolved = st.resolved_paths();
        let running = st.runner.is_busy();
        settings_io::save_settings_patch(
            resolved.settings_ini.as_deref().map(Path::new),
            resolved.menu_style_ini.as_deref().map(Path::new),
            resolved.controls_ini.as_deref().map(Path::new),
            &patch,
            running,
        )
    })
    .await
}

#[tauri::command]
async fn apply_controls_profile(
    app: State<'_, AppState>,
    profile: String,
) -> Reply<AllSettingsSnapshot> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let resolved = st.resolved_paths();
        let running = st.runner.is_busy();
        let path = resolved
            .controls_ini
            .as_deref()
            .ok_or_else(|| "controls.ini path is not resolved.".to_owned())?;
        settings_io::apply_controls_profile(Path::new(path), &profile, running)?;
        settings_io::load_all_settings(
            resolved.settings_ini.as_deref().map(Path::new),
            resolved.menu_style_ini.as_deref().map(Path::new),
            resolved.controls_ini.as_deref().map(Path::new),
        )
    })
    .await
}

#[tauri::command]
async fn preset_preview(app: State<'_, AppState>, preset_id: PresetId) -> Reply<Vec<PresetDiffRow>> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let resolved = st.resolved_paths();
        let current = settings_io::load_all_settings(
            resolved.settings_ini.as_deref().map(Path::new),
            resolved.menu_style_ini.as_deref().map(Path::new),
            resolved.controls_ini.as_deref().map(Path::new),
        )?;
        let hw = doctor::detect_hardware();
        let scan = sdk::sdk_scan(resolved.larp_exe.as_deref().map(Path::new), &st.hash_cache);
        Ok(settings_io::preset_preview(
            preset_id,
            &current,
            &hw,
            scan.xess_sr_ready,
            scan.xess_fg_ready,
        ))
    })
    .await
}

#[tauri::command]
async fn apply_preset(app: State<'_, AppState>, preset_id: PresetId) -> Reply<AllSettingsSnapshot> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let resolved = st.resolved_paths();
        let running = st.runner.is_busy();
        let hw = doctor::detect_hardware();
        let scan = sdk::sdk_scan(resolved.larp_exe.as_deref().map(Path::new), &st.hash_cache);
        let patch = settings_io::compute_preset_patch(
            preset_id,
            &hw,
            scan.xess_sr_ready,
            scan.xess_fg_ready,
        );
        settings_io::save_settings_patch(
            resolved.settings_ini.as_deref().map(Path::new),
            resolved.menu_style_ini.as_deref().map(Path::new),
            resolved.controls_ini.as_deref().map(Path::new),
            &patch,
            running,
        )
    })
    .await
}

#[tauri::command]
async fn export_settings_ini(app: State<'_, AppState>, dest_path: String) -> Reply<()> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let resolved = st.resolved_paths();
        let src = resolved
            .settings_ini
            .as_deref()
            .ok_or_else(|| "settings.ini path is not resolved.".to_owned())?;
        settings_io::export_settings_ini(Path::new(src), Path::new(dest_path.trim()))
    })
    .await
}

#[tauri::command]
async fn import_settings_ini(
    app: State<'_, AppState>,
    source_path: String,
) -> Reply<ImportSettingsIniResult> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let resolved = st.resolved_paths();
        let running = st.runner.is_busy();
        let dst = resolved
            .settings_ini
            .as_deref()
            .ok_or_else(|| "settings.ini path is not resolved.".to_owned())?;
        let warnings =
            settings_io::import_settings_ini(Path::new(source_path.trim()), Path::new(dst), running)?;
        let settings = settings_io::load_all_settings(
            resolved.settings_ini.as_deref().map(Path::new),
            resolved.menu_style_ini.as_deref().map(Path::new),
            resolved.controls_ini.as_deref().map(Path::new),
        )?;
        Ok(ImportSettingsIniResult { warnings, settings })
    })
    .await
}

#[tauri::command]
async fn list_save_slots(app: State<'_, AppState>) -> Reply<Vec<SaveSlotInfo>> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let Some(saves_dir) = resolved.saves_dir.as_deref() else {
            return Ok(Vec::new());
        };
        Ok(saves::list_save_slots(Path::new(saves_dir)))
    })
    .await
}

#[tauri::command]
async fn list_profiles(app: State<'_, AppState>) -> Reply<Vec<PlayerProfileInfo>> {
    let st = app.inner().clone();
    blocking(move || {
        let active = st.snapshot_state().active_profile;
        let resolved = st.resolved_paths();
        let Some(tdir) = resolved.title_data_dir.as_deref() else {
            return Ok(Vec::new());
        };
        Ok(saves::list_profiles(Path::new(tdir), &active))
    })
    .await
}

#[tauri::command]
async fn create_profile(app: State<'_, AppState>, name: String) -> Reply<Vec<PlayerProfileInfo>> {
    let st = app.inner().clone();
    blocking(move || {
        let active = st.snapshot_state().active_profile;
        let resolved = st.resolved_paths();
        let tdir = resolved
            .title_data_dir
            .as_deref()
            .ok_or_else(|| "Title data directory is not resolved.".to_owned())?;
        saves::create_profile(Path::new(tdir), &name)?;
        Ok(saves::list_profiles(Path::new(tdir), &active))
    })
    .await
}

#[tauri::command]
async fn switch_profile(
    app: State<'_, AppState>,
    target_profile: String,
) -> Reply<SwitchProfileResult> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let running = st.runner.is_busy();
        let resolved = st.resolved_paths();
        let tdir = resolved
            .title_data_dir
            .as_deref()
            .ok_or_else(|| "Title data directory is not resolved.".to_owned())?;
        let tid = resolved
            .title_id
            .as_deref()
            .ok_or_else(|| "TitleId is not resolved from MicrosoftGame.config.".to_owned())?;
        let from_profile = st.snapshot_state().active_profile;
        let backup_id = saves::switch_profile(
            Path::new(tdir),
            &save_history_root(&st.data_dir),
            tid,
            &from_profile,
            &target_profile,
            running,
        )?;
        let clean_target = saves::validate_profile_name(&target_profile)?;
        {
            let mut guard = st.state.lock().unwrap();
            guard.active_profile = clean_target.clone();
            save_state(&st.data_dir, &guard)?;
        }
        let profiles = saves::list_profiles(Path::new(tdir), &clean_target);
        let slots = saves::list_save_slots(&Path::new(tdir).join("saves"));
        Ok(SwitchProfileResult {
            active_profile: clean_target,
            backup_snapshot_id: backup_id,
            profiles,
            slots,
        })
    })
    .await
}

#[tauri::command]
async fn list_snapshots(app: State<'_, AppState>) -> Reply<Vec<SnapshotInfo>> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let Some(tid) = resolved.title_id.as_deref() else {
            return Ok(Vec::new());
        };
        saves::list_snapshots(&save_history_root(&st.data_dir), tid)
    })
    .await
}

#[tauri::command]
async fn create_manual_snapshot(
    app: State<'_, AppState>,
    label: Option<String>,
) -> Reply<Option<SnapshotInfo>> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let saves_dir = resolved
            .saves_dir
            .as_deref()
            .ok_or_else(|| "Saves directory is not resolved.".to_owned())?;
        let tid = resolved
            .title_id
            .as_deref()
            .ok_or_else(|| "TitleId is not resolved.".to_owned())?;
        let trigger = label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("manual");
        saves::create_snapshot(
            Path::new(saves_dir),
            &save_history_root(&st.data_dir),
            tid,
            trigger,
        )
    })
    .await
}

#[tauri::command]
async fn verify_snapshot(
    app: State<'_, AppState>,
    snapshot_id: String,
) -> Reply<SnapshotVerifyResult> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let tid = resolved
            .title_id
            .as_deref()
            .ok_or_else(|| "TitleId is not resolved.".to_owned())?;
        saves::verify_snapshot(&save_history_root(&st.data_dir), tid, &snapshot_id)
    })
    .await
}

#[tauri::command]
async fn restore_snapshot(app: State<'_, AppState>, snapshot_id: String) -> Reply<RestoreResult> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let running = st.runner.is_busy();
        let resolved = st.resolved_paths();
        let saves_dir = resolved
            .saves_dir
            .as_deref()
            .ok_or_else(|| "Saves directory is not resolved.".to_owned())?;
        let tid = resolved
            .title_id
            .as_deref()
            .ok_or_else(|| "TitleId is not resolved.".to_owned())?;
        saves::restore_snapshot(
            Path::new(saves_dir),
            &save_history_root(&st.data_dir),
            tid,
            &snapshot_id,
            running,
        )
    })
    .await
}

#[tauri::command]
async fn import_saves_zip(app: State<'_, AppState>, zip_path: String) -> Reply<ImportSavesResult> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let running = st.runner.is_busy();
        let resolved = st.resolved_paths();
        let saves_dir = resolved
            .saves_dir
            .as_deref()
            .ok_or_else(|| "Saves directory is not resolved.".to_owned())?;
        let tid = resolved
            .title_id
            .as_deref()
            .ok_or_else(|| "TitleId is not resolved.".to_owned())?;
        saves::import_saves_zip(
            Path::new(zip_path.trim()),
            Path::new(saves_dir),
            &save_history_root(&st.data_dir),
            tid,
            running,
        )
    })
    .await
}

#[tauri::command]
async fn import_saves_folder(
    app: State<'_, AppState>,
    source_dir: String,
) -> Reply<ImportSavesResult> {
    let st = app.inner().clone();
    blocking(move || {
        let _io = st.settings_io.lock().unwrap();
        let running = st.runner.is_busy();
        let resolved = st.resolved_paths();
        let saves_dir = resolved
            .saves_dir
            .as_deref()
            .ok_or_else(|| "Saves directory is not resolved.".to_owned())?;
        let tid = resolved
            .title_id
            .as_deref()
            .ok_or_else(|| "TitleId is not resolved.".to_owned())?;
        saves::import_saves_folder(
            Path::new(source_dir.trim()),
            Path::new(saves_dir),
            &save_history_root(&st.data_dir),
            tid,
            running,
        )
    })
    .await
}

#[tauri::command]
async fn export_saves_zip(app: State<'_, AppState>, dest_zip: String) -> Reply<ExportSavesResult> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let saves_dir = resolved
            .saves_dir
            .as_deref()
            .ok_or_else(|| "Saves directory is not resolved.".to_owned())?;
        let (file_count, total_bytes) =
            saves::export_saves_zip(Path::new(saves_dir), Path::new(dest_zip.trim()))?;
        Ok(ExportSavesResult {
            file_count,
            total_bytes,
        })
    })
    .await
}

#[tauri::command]
async fn hardware_info() -> Reply<HardwareInfo> {
    blocking(|| Ok(doctor::detect_hardware())).await
}

#[tauri::command]
async fn doctor_run(app: State<'_, AppState>) -> Reply<DoctorReport> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        Ok(doctor::run_doctor(&resolved))
    })
    .await
}

#[tauri::command]
async fn enable_dev_mode() -> Reply<DevModeResult> {
    blocking(|| Ok(doctor::enable_dev_mode())).await
}

#[tauri::command]
async fn fix_nv_profile(app: State<'_, AppState>, mb: u32) -> Reply<NvProfileResult> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let exe = resolved
            .larp_exe
            .as_deref()
            .ok_or_else(|| "larp.exe path is not configured.".to_owned())?;
        Ok(doctor::fix_nv_profile(Path::new(exe), mb))
    })
    .await
}

#[tauri::command]
async fn cache_info(app: State<'_, AppState>) -> Reply<CacheInfo> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let pipe_dir = {
            let _io = st.settings_io.lock().unwrap();
            settings_io::load_all_settings(
                resolved.settings_ini.as_deref().map(Path::new),
                None,
                None,
            )
            .ok()
            .and_then(|s| s.layer.get("pipeline_cache_dir").cloned())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        };
        Ok(doctor::collect_cache_info(
            resolved.cache_dir.as_deref().map(Path::new),
            pipe_dir.as_deref().map(Path::new),
        ))
    })
    .await
}

#[tauri::command]
async fn open_folder(app: State<'_, AppState>, kind: OpenFolderKind) -> Reply<String> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let snapshots_dir = save_history_root(&st.data_dir);
        doctor::open_folder(kind, &resolved, &snapshots_dir)
    })
    .await
}

#[tauri::command]
async fn sdk_scan(app: State<'_, AppState>) -> Reply<SdkScanResult> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        Ok(sdk::sdk_scan(
            resolved.larp_exe.as_deref().map(Path::new),
            &st.hash_cache,
        ))
    })
    .await
}

#[tauri::command]
async fn sdk_import_folder(
    app: State<'_, AppState>,
    vendor: SdkVendor,
    source_dir: String,
) -> Reply<SdkImportResult> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let larp_exe = resolved
            .larp_exe
            .as_deref()
            .ok_or_else(|| "larp.exe path is not configured.".to_owned())?;
        sdk::sdk_import_folder(
            vendor,
            Path::new(source_dir.trim()),
            Path::new(larp_exe),
            resolved.game_dir.as_deref().map(Path::new),
        )
    })
    .await
}

#[tauri::command]
async fn sdk_open_official_page(vendor: SdkVendor) -> Reply<String> {
    blocking(move || sdk::sdk_open_official_page(vendor)).await
}

#[tauri::command]
fn game_status(app: State<'_, AppState>) -> GameStatusPayload {
    app.runner.status()
}

#[tauri::command]
async fn start_game(
    app_handle: AppHandle,
    app: State<'_, AppState>,
    mode: LaunchMode,
) -> Reply<GameStatusPayload> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        st.runner.start_game(
            app_handle,
            mode,
            resolved,
            st.data_dir.clone(),
            st.state.clone(),
            st.settings_io.clone(),
        )
    })
    .await
}

#[tauri::command]
async fn stop_game(app: State<'_, AppState>) -> Reply<bool> {
    let st = app.inner().clone();
    blocking(move || st.runner.stop_game()).await
}

#[tauri::command]
async fn start_warm(
    app_handle: AppHandle,
    app: State<'_, AppState>,
    shaders_only: Option<bool>,
    jobs: Option<u32>,
) -> Reply<WarmProgressPayload> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let effective_jobs = jobs.filter(|&j| j > 0).or_else(|| {
            let hw = doctor::detect_hardware();
            Some(runner::recommended_warm_jobs(
                hw.total_ram_mb,
                hw.logical_cores.min(u32::MAX as usize) as u32,
            ))
        });
        st.runner
            .start_warm(app_handle, resolved, shaders_only, effective_jobs)
    })
    .await
}

#[tauri::command]
async fn stop_warm(app: State<'_, AppState>) -> Reply<bool> {
    let st = app.inner().clone();
    blocking(move || st.runner.stop_warm()).await
}

#[tauri::command]
async fn force_quit_app(
    app_handle: AppHandle,
    app: State<'_, AppState>,
    stop_running_game: bool,
) -> Reply<()> {
    let st = app.inner().clone();
    if stop_running_game {
        blocking(move || {
            let _ = st.runner.stop_game();
            let _ = st.runner.stop_warm();
            st.force_quit.store(true, Ordering::Relaxed);
            Ok(())
        })
        .await?;
    } else {
        st.force_quit.store(true, Ordering::Relaxed);
    }
    app_handle.exit(0);
    Ok(())
}

#[tauri::command]
async fn start_presentmon_capture(app: State<'_, AppState>) -> Reply<PresentMonResult> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        let pm = resolved
            .presentmon_exe
            .as_deref()
            .ok_or_else(|| "PresentMon path is not configured.".to_owned())?;
        let logs = resolved
            .logs_dir
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| st.data_dir.join("logs"));
        runner::start_presentmon_capture(Path::new(pm), &logs)
    })
    .await
}

#[tauri::command]
async fn run_zip_logs(app: State<'_, AppState>) -> Reply<ZipLogsResult> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        runner::run_zip_logs(&resolved)
    })
    .await
}

#[tauri::command]
async fn run_larp_recommend(app: State<'_, AppState>) -> Reply<RecommendResult> {
    let st = app.inner().clone();
    blocking(move || {
        let resolved = st.resolved_paths();
        runner::run_larp_recommend(&resolved)
    })
    .await
}

fn assemble_tester_report(st: &AppState) -> (ResolvedPaths, String) {
    let state_val = st.snapshot_state();
    let resolved = resolve_paths(&state_val.paths);
    let doctor_report = doctor::run_doctor(&resolved);
    let settings = {
        let _io = st.settings_io.lock().unwrap();
        settings_io::load_all_settings(
            resolved.settings_ini.as_deref().map(Path::new),
            resolved.menu_style_ini.as_deref().map(Path::new),
            resolved.controls_ini.as_deref().map(Path::new),
        )
        .unwrap_or_default()
    };
    let pipe_dir = settings
        .layer
        .get("pipeline_cache_dir")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let cache = doctor::collect_cache_info(
        resolved.cache_dir.as_deref().map(Path::new),
        pipe_dir.as_deref().map(Path::new),
    );
    let scan = sdk::sdk_scan(resolved.larp_exe.as_deref().map(Path::new), &st.hash_cache);
    let report_md = doctor::build_tester_report(&TesterReportInput {
        app_version: env!("CARGO_PKG_VERSION"),
        larp_exe: resolved.larp_exe.as_deref().map(Path::new),
        doctor: &doctor_report,
        settings: &settings,
        launch: &state_val.launch,
        telemetry: &state_val.telemetry,
        cache: &cache,
        xess_sr_installed: scan.xess_sr_ready,
        xess_fg_installed: scan.xess_fg_ready,
    });
    (resolved, report_md)
}

#[tauri::command]
async fn build_tester_report(app: State<'_, AppState>) -> Reply<String> {
    let st = app.inner().clone();
    blocking(move || {
        let (_, report_md) = assemble_tester_report(&st);
        Ok(report_md)
    })
    .await
}

#[tauri::command]
async fn export_tester_bundle(app: State<'_, AppState>) -> Reply<TesterBundleResult> {
    let st = app.inner().clone();
    blocking(move || {
        let (resolved, report_md) = assemble_tester_report(&st);
        let logs = resolved
            .logs_dir
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| st.data_dir.join("logs"));
        doctor::export_tester_bundle(&resolved, &logs, &report_md)
    })
    .await
}

fn main() {
    tauri::Builder::default()
        // Register single-instance FIRST so duplicate launches focus the existing window.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data_dir = launcher_data_dir();
            let webview_dir = data_dir.join("webview2");
            fs::create_dir_all(&webview_dir)?;

            let (loaded_state, startup_notice) = load_state(&data_dir);
            let startup_theme = loaded_state.ui.theme.clone();
            app.manage(AppState {
                data_dir,
                state: Arc::new(Mutex::new(loaded_state)),
                settings_io: Arc::new(Mutex::new(())),
                hash_cache: HashCache::default(),
                runner: GameRunner::default(),
                force_quit: Arc::new(AtomicBool::new(false)),
                startup_notice,
            });

            let win_cfg = &app.config().app.windows[0];
            let window = tauri::WebviewWindowBuilder::from_config(app, win_cfg)?
                .data_directory(webview_dir)
                .build()?;
            let (dark, rgb) = startup_chrome_for_theme(&startup_theme);
            apply_dwm_chrome(&window, dark, Some(rgb));
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppState>();
                if !state.force_quit.load(Ordering::Relaxed) && state.runner.is_tracked_busy() {
                    api.prevent_close();
                    let status = state.runner.status();
                    let message = if state.runner.is_warm_running() {
                        "Shader pre-compilation is currently running. Stop it cleanly before quitting, or cancel."
                            .to_owned()
                    } else {
                        "larp.exe is currently running. Stop the game before quitting, or cancel."
                            .to_owned()
                    };
                    let _ = window.emit(
                        EVENT_CLOSE_REQUESTED,
                        CloseRequestedPayload {
                            running: true,
                            pid: status.pid,
                            message,
                        },
                    );
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            get_state,
            save_paths,
            save_ui_prefs,
            set_window_chrome,
            save_launch_prefs,
            validate_path_input,
            read_splash,
            load_all_settings,
            reload_all_settings,
            save_settings_patch,
            apply_controls_profile,
            preset_preview,
            apply_preset,
            export_settings_ini,
            import_settings_ini,
            list_save_slots,
            list_profiles,
            create_profile,
            switch_profile,
            list_snapshots,
            create_manual_snapshot,
            verify_snapshot,
            restore_snapshot,
            import_saves_zip,
            import_saves_folder,
            export_saves_zip,
            hardware_info,
            doctor_run,
            enable_dev_mode,
            fix_nv_profile,
            cache_info,
            open_folder,
            sdk_scan,
            sdk_import_folder,
            sdk_open_official_page,
            game_status,
            start_game,
            stop_game,
            start_warm,
            stop_warm,
            force_quit_app,
            start_presentmon_capture,
            run_zip_logs,
            run_larp_recommend,
            build_tester_report,
            export_tester_bundle,
        ])
        .run(tauri::generate_context!())
        .expect("Battlemage Unified failed to start");
}
