//! Game process lifecycle: Win32 Job Object (`KILL_ON_JOB_CLOSE`), env hygiene,
//! `play.log` (`FILE_SHARE_READ`) streaming, live 2 s XGameSave watcher,
//! Carbon C3 `WM_SYSCOMMAND` + `SC_CLOSE` clean stop, PresentMon capture,
//! `larp zip-logs`, and `larp recommend`.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::doctor::hidden_command;
use crate::paths::{ResolvedPaths, validate_larp_exe};
use crate::saves::{self, SnapshotInfo, save_history_root};
use crate::settings_io::{AllSettingsSnapshot, is_any_larp_running, load_all_settings};
use crate::state::{LauncherState, SessionTelemetry, save_state};

pub const EVENT_STATUS: &str = "larp://status";
pub const EVENT_LOG: &str = "larp://log";
pub const EVENT_SESSION_ENDED: &str = "larp://session-ended";
pub const EVENT_CLOSE_REQUESTED: &str = "larp://close-requested";
pub const EVENT_SAVE_SNAPSHOT: &str = "larp://save-snapshot";
pub const EVENT_WARM_PROGRESS: &str = "larp://warm-progress";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WarmStageKind {
    Idle,
    Shaders,
    Pipelines,
    Done,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmProgressPayload {
    pub running: bool,
    pub stage: WarmStageKind,
    pub done: usize,
    pub total: usize,
    pub cached: usize,
    pub built: usize,
    pub failed: usize,
    pub elapsed_ms: Option<u64>,
    pub message: String,
}

impl Default for WarmProgressPayload {
    fn default() -> Self {
        Self {
            running: false,
            stage: WarmStageKind::Idle,
            done: 0,
            total: 0,
            cached: 0,
            built: 0,
            failed: 0,
            elapsed_ms: None,
            message: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarmLineEvent {
    Stage {
        stage: WarmStageKind,
        done: usize,
        total: usize,
        cached: usize,
        built: usize,
        failed: usize,
    },
    Done {
        shaders_done: usize,
        shaders_total: usize,
        pipelines_done: usize,
        pipelines_total: usize,
        elapsed_ms: u64,
    },
    NoCatalog {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LaunchMode {
    Normal,
    CardTimes,
    DebugDred30s,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameStatusPayload {
    pub running: bool,
    pub pid: Option<u32>,
    pub mode: Option<LaunchMode>,
    pub started_epoch: Option<u64>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogLinePayload {
    pub stream: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEndedPayload {
    pub exit_code: Option<i32>,
    pub duration_secs: u64,
    pub last_session_fps: Option<f64>,
    pub telemetry: SessionTelemetry,
    pub settings: Option<AllSettingsSnapshot>,
    pub after_exit_snapshot: Option<SnapshotInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZipLogsResult {
    pub archive_path: Option<String>,
    pub exit_code: Option<i32>,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecommendResult {
    pub exit_code: Option<i32>,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresentMonResult {
    pub output_csv: String,
    pub pid: u32,
}

#[cfg(windows)]
struct JobHandle(usize);

#[cfg(windows)]
impl JobHandle {
    fn create_kill_on_close() -> Result<Self, String> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        let job = unsafe { CreateJobObjectW(None, None) }
            .map_err(|e| format!("CreateJobObjectW failed: {e}"))?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let res = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if let Err(e) = res {
            unsafe {
                let _ = CloseHandle(job);
            }
            return Err(format!("SetInformationJobObject failed: {e}"));
        }
        Ok(Self(job.0 as usize))
    }

    fn assign_pid(&self, pid: u32) -> Result<(), String> {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };

        let proc = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) }
            .map_err(|e| format!("OpenProcess({pid}) failed: {e}"))?;
        let assign =
            unsafe { AssignProcessToJobObject(HANDLE(self.0 as *mut std::ffi::c_void), proc) };
        unsafe {
            let _ = CloseHandle(proc);
        }
        assign.map_err(|e| format!("AssignProcessToJobObject failed: {e}"))
    }

    fn terminate(&self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            let _ = TerminateJobObject(HANDLE(self.0 as *mut std::ffi::c_void), 1);
        }
    }
}

#[cfg(windows)]
impl Drop for JobHandle {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        if self.0 != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(self.0 as *mut std::ffi::c_void));
            }
        }
    }
}

struct RunningSession {
    pid: u32,
    mode: LaunchMode,
    started_epoch: u64,
    #[cfg(windows)]
    job: Option<JobHandle>,
    watcher_stop: Arc<AtomicBool>,
}

struct RunningWarm {
    pid: u32,
    cancel_requested: Arc<AtomicBool>,
    #[cfg(windows)]
    job: Option<JobHandle>,
}

#[derive(Clone, Default)]
pub struct GameRunner {
    active: Arc<Mutex<Option<RunningSession>>>,
    warm: Arc<Mutex<Option<RunningWarm>>>,
    warm_progress: Arc<Mutex<WarmProgressPayload>>,
}

impl GameRunner {
    pub fn is_tracked_running(&self) -> bool {
        self.active.lock().unwrap().is_some()
    }

    pub fn is_warm_running(&self) -> bool {
        self.warm.lock().unwrap().is_some()
    }

    pub fn is_tracked_busy(&self) -> bool {
        self.is_tracked_running() || self.is_warm_running()
    }

    pub fn is_busy(&self) -> bool {
        is_any_larp_running(self.is_tracked_busy())
    }

    pub fn status(&self) -> GameStatusPayload {
        let guard = self.active.lock().unwrap();
        match guard.as_ref() {
            Some(sess) => GameStatusPayload {
                running: true,
                pid: Some(sess.pid),
                mode: Some(sess.mode),
                started_epoch: Some(sess.started_epoch),
                message: format!("larp.exe running (PID {})", sess.pid),
            },
            None => GameStatusPayload {
                running: false,
                pid: None,
                mode: None,
                started_epoch: None,
                message: "Idle".to_owned(),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_game(
        &self,
        app: AppHandle,
        mode: LaunchMode,
        resolved: ResolvedPaths,
        launcher_data_dir: PathBuf,
        state_lock: Arc<Mutex<LauncherState>>,
        settings_io_lock: Arc<Mutex<()>>,
    ) -> Result<GameStatusPayload, String> {
        if self.is_busy() {
            return Err("Cannot start game while larp.exe or shader pre-compilation is running.".to_owned());
        }

        let larp_exe = resolved
            .larp_exe
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| "larp.exe path is not configured.".to_owned())?;
        validate_larp_exe(&larp_exe)?;
        if !larp_exe.is_file() {
            return Err(format!("larp.exe not found at {}", larp_exe.display()));
        }

        let game_exe = resolved
            .game_exe
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| {
                "Game executable not found. Select the ...\\Game\\ subfolder containing MicrosoftGame.config (not the outer parent folder)."
                    .to_owned()
            })?;
        if !game_exe.is_file() {
            return Err(format!("Game executable not found at {}", game_exe.display()));
        }

        let launch_prefs = state_lock.lock().unwrap().launch.clone();

        // 1. Run `before_launch` Save History snapshot
        if let (Some(saves_str), Some(tid)) =
            (resolved.saves_dir.as_deref(), resolved.title_id.as_deref())
        {
            let hist_root = save_history_root(&launcher_data_dir);
            if let Ok(Some(snap)) =
                saves::create_snapshot(Path::new(saves_str), &hist_root, tid, "before_launch")
            {
                let _ = app.emit(EVENT_SAVE_SNAPSHOT, &snap);
            }
        }

        // 2. Build argv
        let args = build_larp_run_args(
            &game_exe,
            launch_prefs.console_override.as_deref(),
            launch_prefs.stream_budget_override,
            launch_prefs.card_budget_override,
            launch_prefs.skip_to_iis,
        );

        let mut cmd = Command::new(&larp_exe);
        if let Some(root) = resolved.larp_root.as_deref() {
            cmd.current_dir(root);
        }
        cmd.args(&args);

        // 3. Env hygiene: scrub all existing `LARP_*`, set ONLY sanctioned vars + one-shot mode.
        scrub_larp_env(&mut cmd);
        if let Some(cache) = resolved.cache_dir.as_deref() {
            cmd.env("LARP_CACHE_DIR", cache);
        }
        if let Some(data) = resolved.data_dir.as_deref() {
            cmd.env("LARP_DATA_DIR", data);
        }
        if let Some(root) = resolved.larp_root.as_deref() {
            let sr = Path::new(root).join("shader-replace");
            if sr.is_dir() {
                cmd.env("LARP_SHADER_REPLACE", sr);
            }
        }
        if let Some(exe_dir) = larp_exe.parent() {
            let fsr = exe_dir.join("fsr");
            if fsr.is_dir() {
                cmd.env("LARP_FSR_PATH", fsr);
            }
        }
        match mode {
            LaunchMode::Normal => {}
            LaunchMode::CardTimes => {
                cmd.env("LARP_CARD_TIMES", "1");
            }
            LaunchMode::DebugDred30s => {
                cmd.env("LARP_D3D12_DEBUG", "1");
                cmd.env("LARP_D3D12_DRED", "1");
            }
        }

        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        // 4. Open play.log with FILE_SHARE_READ
        let logs_dir = resolved
            .logs_dir
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| launcher_data_dir.join("logs"));
        fs::create_dir_all(&logs_dir)
            .map_err(|e| format!("Failed creating logs dir {}: {e}", logs_dir.display()))?;
        let play_log_path = logs_dir.join("play.log");
        let log_file = open_shared_log(&play_log_path)?;
        let shared_log = Arc::new(Mutex::new(log_file));

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn {}: {e}", larp_exe.display()))?;
        let pid = child.id();

        #[cfg(windows)]
        let job = match JobHandle::create_kill_on_close() {
            Ok(j) => {
                let _ = j.assign_pid(pid);
                Some(j)
            }
            Err(_) => None,
        };

        let started_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let started_instant = Instant::now();
        let watcher_stop = Arc::new(AtomicBool::new(false));

        {
            let mut guard = self.active.lock().unwrap();
            *guard = Some(RunningSession {
                pid,
                mode,
                started_epoch,
                #[cfg(windows)]
                job,
                watcher_stop: watcher_stop.clone(),
            });
        }

        let status_payload = self.status();
        let _ = app.emit(EVENT_STATUS, &status_payload);

        // 5. Stream stdout & stderr to play.log + frontend `larp://log`
        if let Some(stdout) = child.stdout.take() {
            spawn_log_pump(stdout, "stdout", shared_log.clone(), app.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_log_pump(stderr, "stderr", shared_log.clone(), app.clone());
        }

        // 6. Live 2 s XGameSave watcher (debounced 3 s after last commit)
        if let (Some(saves_str), Some(tid)) =
            (resolved.saves_dir.clone(), resolved.title_id.clone())
        {
            spawn_live_save_watcher(
                PathBuf::from(saves_str),
                save_history_root(&launcher_data_dir),
                tid,
                watcher_stop.clone(),
                app.clone(),
            );
        }

        // 7. Auto-stop timer for 30 s D3D12 Debug + DRED diagnostic mode
        if mode == LaunchMode::DebugDred30s {
            let runner_clone = self.clone();
            let app_clone = app.clone();
            thread::spawn(move || {
                for remaining in (1..=30).rev() {
                    if !runner_clone.is_tracked_running() {
                        return;
                    }
                    if remaining % 10 == 0 || remaining <= 5 {
                        let _ = app_clone.emit(
                            EVENT_LOG,
                            LogLinePayload {
                                stream: "launcher".to_owned(),
                                text: format!("Debug+DRED capture auto-stop in {remaining}s..."),
                            },
                        );
                    }
                    thread::sleep(Duration::from_secs(1));
                }
                let _ = runner_clone.stop_game();
            });
        }

        // 8. Monitor child exit
        let runner_wait = self.clone();
        thread::spawn(move || {
            wait_for_session_end(
                child,
                runner_wait,
                app,
                resolved,
                launcher_data_dir,
                play_log_path,
                started_epoch,
                started_instant,
                watcher_stop,
                state_lock,
                settings_io_lock,
            );
        });

        Ok(status_payload)
    }

    /// Carbon C3 graceful stop: posts `WM_SYSCOMMAND` + `SC_CLOSE` (`0xF060`) to the child's
    /// window, waits up to 6 s for clean exit, then escalates to `TerminateJobObject`.
    pub fn stop_game(&self) -> Result<bool, String> {
        let pid = {
            let guard = self.active.lock().unwrap();
            match guard.as_ref() {
                Some(sess) => sess.pid,
                None => return Ok(false),
            }
        };

        #[cfg(windows)]
        {
            post_syscommand_sc_close(pid);
        }

        // Wait up to 6 seconds for graceful exit
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            if !self.is_tracked_running() {
                return Ok(true);
            }
            thread::sleep(Duration::from_millis(100));
        }

        // Escalate to Job Object termination
        let guard = self.active.lock().unwrap();
        if let Some(sess) = guard.as_ref()
            && sess.pid == pid
        {
            sess.watcher_stop.store(true, Ordering::Relaxed);
            #[cfg(windows)]
            if let Some(job) = &sess.job {
                job.terminate();
            }
        }
        Ok(true)
    }

    /// Spawns `<larp.exe> warm [--shaders-only] [--jobs N]` inside a Win32 Job Object
    /// (`CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`) and streams progress over
    /// `larp://warm-progress` and `larp://log`.
    pub fn start_warm(
        &self,
        app: AppHandle,
        resolved: ResolvedPaths,
        shaders_only: Option<bool>,
        jobs: Option<u32>,
    ) -> Result<WarmProgressPayload, String> {
        if self.is_busy() {
            return Err(
                "Cannot pre-compile shaders while larp.exe or another pre-compilation is running."
                    .to_owned(),
            );
        }

        let larp_exe = resolved
            .larp_exe
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| "larp.exe path is not configured.".to_owned())?;
        validate_larp_exe(&larp_exe)?;
        if !larp_exe.is_file() {
            return Err(format!("larp.exe not found at {}", larp_exe.display()));
        }

        let effective_jobs = jobs.filter(|&j| j > 0).or_else(|| {
            let hw = crate::doctor::detect_hardware();
            Some(recommended_warm_jobs(
                hw.total_ram_mb,
                hw.logical_cores.min(u32::MAX as usize) as u32,
            ))
        });
        let args = build_larp_warm_args(shaders_only.unwrap_or(false), effective_jobs);
        let mut cmd = Command::new(&larp_exe);
        if let Some(root) = resolved.larp_root.as_deref() {
            cmd.current_dir(root);
        }
        cmd.args(&args);

        scrub_larp_env(&mut cmd);
        if let Some(cache) = resolved.cache_dir.as_deref() {
            cmd.env("LARP_CACHE_DIR", cache);
        }
        if let Some(data) = resolved.data_dir.as_deref() {
            cmd.env("LARP_DATA_DIR", data);
        }
        if let Some(game) = resolved.game_dir.as_deref() {
            cmd.env("LARP_GAME_DIR", game);
        }
        if let Some(sr) = detect_shader_replace_dir(&larp_exe, resolved.larp_root.as_deref()) {
            cmd.env("LARP_SHADER_REPLACE", sr);
        }

        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn {} warm: {e}", larp_exe.display()))?;
        let pid = child.id();

        #[cfg(windows)]
        let job = match JobHandle::create_kill_on_close() {
            Ok(j) => {
                let _ = j.assign_pid(pid);
                Some(j)
            }
            Err(_) => None,
        };

        let cancel_requested = Arc::new(AtomicBool::new(false));
        let started_instant = Instant::now();

        let initial = WarmProgressPayload {
            running: true,
            stage: WarmStageKind::Shaders,
            done: 0,
            total: 0,
            cached: 0,
            built: 0,
            failed: 0,
            elapsed_ms: None,
            message: "Starting shader pre-compilation…".to_owned(),
        };

        {
            let mut warm_guard = self.warm.lock().unwrap();
            *warm_guard = Some(RunningWarm {
                pid,
                cancel_requested: cancel_requested.clone(),
                #[cfg(windows)]
                job,
            });
            *self.warm_progress.lock().unwrap() = initial.clone();
        }
        let _ = app.emit(EVENT_WARM_PROGRESS, &initial);

        let stdout_handle = child.stdout.take().map(|stdout| {
            let runner_p = self.clone();
            let app_p = app.clone();
            thread::spawn(move || pump_warm_stdout(stdout, runner_p, app_p))
        });

        let stderr_handle = child.stderr.take().map(|stderr| {
            let app_e = app.clone();
            thread::spawn(move || pump_warm_stderr(stderr, app_e))
        });

        let runner_wait = self.clone();
        thread::spawn(move || {
            wait_for_warm_end(
                child,
                runner_wait,
                app,
                started_instant,
                cancel_requested,
                stdout_handle,
                stderr_handle,
            );
        });

        Ok(initial)
    }

    /// Gracefully stops an active `larp.exe warm` run: sends `CTRL_BREAK_EVENT` first so
    /// queued shader/pipeline caches flush atomically, escalating to Job termination after 4 s.
    pub fn stop_warm(&self) -> Result<bool, String> {
        let pid = {
            let guard = self.warm.lock().unwrap();
            match guard.as_ref() {
                Some(w) => {
                    w.cancel_requested.store(true, Ordering::SeqCst);
                    w.pid
                }
                None => return Ok(false),
            }
        };

        #[cfg(windows)]
        {
            let _ = send_ctrl_break(pid);
        }

        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if !self.is_warm_running() {
                return Ok(true);
            }
            thread::sleep(Duration::from_millis(100));
        }

        let guard = self.warm.lock().unwrap();
        if let Some(w) = guard.as_ref()
            && w.pid == pid
        {
            #[cfg(windows)]
            if let Some(job) = &w.job {
                job.terminate();
            }
        }
        Ok(true)
    }
}

/// Computes a RAM-safe default `--jobs` worker count for `larp.exe warm`
/// following `docs/environment-variables.md:134`, clamped to `1..=logical_cores.max(1)`.
pub fn recommended_warm_jobs(total_ram_mb: u64, logical_cores: u32) -> u32 {
    let ram_cap = if total_ram_mb <= 18_432 {
        4
    } else if total_ram_mb <= 26_624 {
        6
    } else if total_ram_mb <= 34_816 {
        12
    } else {
        16
    };
    ram_cap.clamp(1, logical_cores.max(1))
}

/// Builds the `larp.exe warm` argument list.
pub fn build_larp_warm_args(shaders_only: bool, jobs: Option<u32>) -> Vec<String> {
    let mut args = vec!["warm".to_owned()];
    if shaders_only {
        args.push("--shaders-only".to_owned());
    }
    if let Some(n) = jobs
        && n > 0
    {
        args.push("--jobs".to_owned());
        args.push(n.to_string());
    }
    args
}

/// Auto-detects the `shader-replace` directory beside `larp.exe` (`<larp_exe_dir>\shader-replace`,
/// `<larp_root>\bin\shader-replace`, or `<larp_root>\shader-replace`).
fn detect_shader_replace_dir(larp_exe: &Path, larp_root: Option<&str>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(exe_dir) = larp_exe.parent() {
        candidates.push(exe_dir.join("shader-replace"));
    }
    if let Some(root) = larp_root {
        let root_path = Path::new(root);
        candidates.push(root_path.join("bin").join("shader-replace"));
        candidates.push(root_path.join("shader-replace"));
    }
    candidates.into_iter().find(|p| p.is_dir())
}

fn parse_slash_pair(token: &str) -> Option<(usize, usize)> {
    let (a, b) = token.split_once('/')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// Parses machine-readable stdout lines emitted by `apps/larp/src/warm.rs`:
/// - `WARM_STAGE shaders {done}/{total} (cached={cached} translated={translated} failed={failed})`
/// - `WARM_STAGE pipelines {done}/{total} (cached={cached} compiled={compiled} failed={failed})`
/// - `WARM_DONE shaders={sd}/{st} pipelines={pd}/{pt} elapsed_ms={ms}`
/// - `No shader catalog found yet — run the game once to record shaders.`
pub fn parse_warm_line(line: &str) -> Option<WarmLineEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with("No shader catalog found yet") {
        return Some(WarmLineEvent::NoCatalog {
            message: trimmed.to_owned(),
        });
    }

    if let Some(rest) = trimmed.strip_prefix("WARM_STAGE ") {
        let mut parts = rest.splitn(3, ' ');
        let stage_tok = parts.next()?;
        let ratio_tok = parts.next()?;
        let detail_tok = parts.next()?.trim();

        let (stage, built_key) = match stage_tok {
            "shaders" => (WarmStageKind::Shaders, "translated"),
            "pipelines" => (WarmStageKind::Pipelines, "compiled"),
            _ => return None,
        };
        let (done, total) = parse_slash_pair(ratio_tok)?;
        let inner = detail_tok.strip_prefix('(')?.strip_suffix(')')?;

        let mut cached = None;
        let mut built = None;
        let mut failed = None;
        for kv in inner.split_whitespace() {
            let (k, v) = kv.split_once('=')?;
            let num = v.parse::<usize>().ok()?;
            match k {
                "cached" => cached = Some(num),
                key if key == built_key => built = Some(num),
                "failed" => failed = Some(num),
                _ => {}
            }
        }
        return Some(WarmLineEvent::Stage {
            stage,
            done,
            total,
            cached: cached?,
            built: built?,
            failed: failed?,
        });
    }

    if let Some(rest) = trimmed.strip_prefix("WARM_DONE ") {
        let mut shaders = None;
        let mut pipelines = None;
        let mut elapsed_ms = None;
        for kv in rest.split_whitespace() {
            let (k, v) = kv.split_once('=')?;
            match k {
                "shaders" => shaders = parse_slash_pair(v),
                "pipelines" => pipelines = parse_slash_pair(v),
                "elapsed_ms" => elapsed_ms = v.parse::<u64>().ok(),
                _ => {}
            }
        }
        let (shaders_done, shaders_total) = shaders?;
        let (pipelines_done, pipelines_total) = pipelines?;
        return Some(WarmLineEvent::Done {
            shaders_done,
            shaders_total,
            pipelines_done,
            pipelines_total,
            elapsed_ms: elapsed_ms?,
        });
    }

    None
}

#[derive(Default)]
struct WarmStdoutSummary {
    no_catalog: Option<String>,
    done: Option<(usize, usize, usize, usize, u64)>,
    last_stage: Option<(usize, usize, usize, usize, usize)>,
}

fn pump_warm_stdout<R: std::io::Read>(
    reader: R,
    runner: GameRunner,
    app: AppHandle,
) -> WarmStdoutSummary {
    let mut summary = WarmStdoutSummary::default();
    let mut buf = BufReader::new(reader);
    let mut line = String::new();
    while let Ok(n) = buf.read_line(&mut line) {
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_owned();
        let _ = app.emit(
            EVENT_LOG,
            LogLinePayload {
                stream: "warm".to_owned(),
                text: trimmed.clone(),
            },
        );
        if let Some(ev) = parse_warm_line(&trimmed) {
            match ev {
                WarmLineEvent::Stage {
                    stage,
                    done,
                    total,
                    cached,
                    built,
                    failed,
                } => {
                    summary.last_stage = Some((done, total, cached, built, failed));
                    let label = match stage {
                        WarmStageKind::Shaders => format!(
                            "Translating shaders ({done}/{total} · {cached} cached, {built} new)"
                        ),
                        WarmStageKind::Pipelines => format!(
                            "Compiling GPU pipelines ({done}/{total} · {cached} cached, {built} new)"
                        ),
                        _ => trimmed.clone(),
                    };
                    let payload = WarmProgressPayload {
                        running: true,
                        stage,
                        done,
                        total,
                        cached,
                        built,
                        failed,
                        elapsed_ms: None,
                        message: label,
                    };
                    *runner.warm_progress.lock().unwrap() = payload.clone();
                    let _ = app.emit(EVENT_WARM_PROGRESS, &payload);
                }
                WarmLineEvent::NoCatalog { message } => {
                    summary.no_catalog = Some(message);
                }
                WarmLineEvent::Done {
                    shaders_done,
                    shaders_total,
                    pipelines_done,
                    pipelines_total,
                    elapsed_ms,
                } => {
                    summary.done = Some((
                        shaders_done,
                        shaders_total,
                        pipelines_done,
                        pipelines_total,
                        elapsed_ms,
                    ));
                }
            }
        }
        line.clear();
    }
    summary
}

fn pump_warm_stderr<R: std::io::Read>(reader: R, app: AppHandle) -> Option<String> {
    let mut last_non_empty: Option<String> = None;
    let mut buf = BufReader::new(reader);
    let mut line = String::new();
    while let Ok(n) = buf.read_line(&mut line) {
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_owned();
        if !trimmed.trim().is_empty() {
            last_non_empty = Some(trimmed.clone());
        }
        let _ = app.emit(
            EVENT_LOG,
            LogLinePayload {
                stream: "warm-err".to_owned(),
                text: trimmed,
            },
        );
        line.clear();
    }
    last_non_empty
}

fn wait_for_warm_end(
    mut child: Child,
    runner: GameRunner,
    app: AppHandle,
    started_instant: Instant,
    cancel_requested: Arc<AtomicBool>,
    stdout_handle: Option<thread::JoinHandle<WarmStdoutSummary>>,
    stderr_handle: Option<thread::JoinHandle<Option<String>>>,
) {
    let wait_res = child.wait();
    let stdout_summary = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let last_stderr = stderr_handle.and_then(|h| h.join().ok()).flatten();

    let (exit_code, wait_err) = match wait_res {
        Ok(status) => (status.code(), None),
        Err(e) => (None, Some(format!("Failed waiting on larp warm: {e}"))),
    };
    let was_cancelled = cancel_requested.load(Ordering::SeqCst);
    let wall_ms = started_instant.elapsed().as_millis() as u64;

    // Clear active warm handle BEFORE emitting final state so D4 lock & UI unlock cleanly.
    {
        let mut guard = runner.warm.lock().unwrap();
        *guard = None;
    }

    let (last_done, last_total, last_cached, last_built, last_failed) =
        stdout_summary.last_stage.unwrap_or((0, 0, 0, 0, 0));

    let final_payload = if was_cancelled {
        WarmProgressPayload {
            running: false,
            stage: WarmStageKind::Cancelled,
            done: last_done,
            total: last_total,
            cached: last_cached,
            built: last_built,
            failed: last_failed,
            elapsed_ms: Some(stdout_summary.done.map_or(wall_ms, |d| d.4)),
            message: "Shader pre-compilation cancelled — partial progress was saved to cache."
                .to_owned(),
        }
    } else if wait_err.is_some() || exit_code != Some(0) {
        let msg = wait_err
            .or(last_stderr)
            .unwrap_or_else(|| {
                format!(
                    "larp warm exited with code {}",
                    exit_code.map_or_else(|| "?".to_owned(), |c| c.to_string())
                )
            });
        WarmProgressPayload {
            running: false,
            stage: WarmStageKind::Error,
            done: last_done,
            total: last_total,
            cached: last_cached,
            built: last_built,
            failed: last_failed,
            elapsed_ms: Some(wall_ms),
            message: msg,
        }
    } else if let Some(no_cat) = stdout_summary.no_catalog {
        WarmProgressPayload {
            running: false,
            stage: WarmStageKind::Done,
            done: 0,
            total: 0,
            cached: 0,
            built: 0,
            failed: 0,
            elapsed_ms: Some(0),
            message: no_cat,
        }
    } else if let Some((sd, st, pd, pt, elapsed_ms)) = stdout_summary.done {
        let (done, total) = if pt > 0 { (pd, pt) } else { (sd, st) };
        WarmProgressPayload {
            running: false,
            stage: WarmStageKind::Done,
            done,
            total,
            cached: last_cached,
            built: last_built,
            failed: last_failed,
            elapsed_ms: Some(elapsed_ms),
            message: format!(
                "Shaders {sd}/{st} · Pipelines {pd}/{pt} ({:.1}s)",
                (elapsed_ms as f64) / 1000.0
            ),
        }
    } else {
        WarmProgressPayload {
            running: false,
            stage: WarmStageKind::Done,
            done: last_done,
            total: last_total,
            cached: last_cached,
            built: last_built,
            failed: last_failed,
            elapsed_ms: Some(wall_ms),
            message: format!(
                "Shader pre-compilation complete ({:.1}s)",
                (wall_ms as f64) / 1000.0
            ),
        }
    };

    *runner.warm_progress.lock().unwrap() = final_payload.clone();
    let _ = app.emit(EVENT_WARM_PROGRESS, &final_payload);
}

#[cfg(windows)]
fn send_ctrl_break(pid: u32) -> bool {
    const CTRL_BREAK_EVENT: u32 = 1;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GenerateConsoleCtrlEvent(dw_ctrl_event: u32, dw_process_group_id: u32) -> i32;
    }
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0 }
}

/// Builds the exact `larp.exe run` argument list.
/// NEVER passes `--stream-budget 0` or `--card-budget 0`.
pub fn build_larp_run_args(
    game_exe: &Path,
    console_override: Option<&str>,
    stream_budget_override: Option<u64>,
    card_budget_override: Option<u64>,
    skip_to_iis: bool,
) -> Vec<String> {
    let mut args = vec![
        "run".to_owned(),
        game_exe.to_string_lossy().into_owned(),
        "--execute".to_owned(),
    ];
    if let Some(console) = console_override
        && matches!(console, "series-s" | "series-x")
    {
        args.push("--console".to_owned());
        args.push(console.to_owned());
    }
    if let Some(mb) = stream_budget_override
        && mb > 0
    {
        args.push("--stream-budget".to_owned());
        args.push(mb.to_string());
    }
    if let Some(mb) = card_budget_override
        && mb > 0
    {
        args.push("--card-budget".to_owned());
        args.push(mb.to_string());
    }
    if skip_to_iis {
        args.push("--".to_owned());
        args.push("-skipToIIS".to_owned());
    }
    args
}

fn scrub_larp_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if let Some(s) = k.to_str()
            && s.to_ascii_uppercase().starts_with("LARP_")
        {
            cmd.env_remove(&k);
        }
    }
}

fn open_shared_log(path: &Path) -> Result<fs::File, String> {
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        opts.share_mode(FILE_SHARE_READ);
    }
    opts.open(path)
        .map_err(|e| format!("Failed opening {}: {e}", path.display()))
}

fn spawn_log_pump<R: std::io::Read + Send + 'static>(
    reader: R,
    stream_name: &'static str,
    log_file: Arc<Mutex<fs::File>>,
    app: AppHandle,
) {
    thread::spawn(move || {
        let mut buf = BufReader::new(reader);
        let mut line = String::new();
        while let Ok(n) = buf.read_line(&mut line) {
            if n == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_owned();
            if let Ok(mut f) = log_file.lock() {
                let _ = writeln!(f, "{trimmed}");
            }
            let _ = app.emit(
                EVENT_LOG,
                LogLinePayload {
                    stream: stream_name.to_owned(),
                    text: trimmed,
                },
            );
            line.clear();
        }
    });
}

fn spawn_live_save_watcher(
    saves_dir: PathBuf,
    history_root: PathBuf,
    title_id: String,
    stop_flag: Arc<AtomicBool>,
    app: AppHandle,
) {
    thread::spawn(move || {
        let mut baseline = saves::scan_live_sarc_versions(&saves_dir);
        let mut pending_since: Option<Instant> = None;

        while !stop_flag.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(2));
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            let current = saves::scan_live_sarc_versions(&saves_dir);
            let advanced = current.iter().any(|(k, &v)| baseline.get(k).copied().unwrap_or(0) < v);
            if advanced {
                baseline = current;
                pending_since = Some(Instant::now());
            } else if let Some(since) = pending_since
                && since.elapsed() >= Duration::from_secs(3)
            {
                pending_since = None;
                if let Ok(Some(snap)) =
                    saves::create_snapshot(&saves_dir, &history_root, &title_id, "live_commit")
                {
                    let _ = app.emit(EVENT_SAVE_SNAPSHOT, &snap);
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn wait_for_session_end(
    mut child: Child,
    runner: GameRunner,
    app: AppHandle,
    resolved: ResolvedPaths,
    launcher_data_dir: PathBuf,
    play_log_path: PathBuf,
    started_epoch: u64,
    started_instant: Instant,
    watcher_stop: Arc<AtomicBool>,
    state_lock: Arc<Mutex<LauncherState>>,
    settings_io_lock: Arc<Mutex<()>>,
) {
    let wait_res = child.wait();
    watcher_stop.store(true, Ordering::Relaxed);

    let (exit_code, wait_err) = match wait_res {
        Ok(status) => (status.code(), None),
        Err(e) => (None, Some(format!("Failed waiting on larp.exe: {e}"))),
    };

    // Clear active session BEFORE emitting/reloading so D4 lock unlocks cleanly.
    {
        let mut guard = runner.active.lock().unwrap();
        *guard = None;
    }

    let duration_secs = started_instant.elapsed().as_secs();
    let last_fps = parse_last_fps_from_log(&play_log_path);

    let after_exit_snapshot = if exit_code == Some(0) {
        match (resolved.saves_dir.as_deref(), resolved.title_id.as_deref()) {
            (Some(s), Some(tid)) => saves::create_snapshot(
                Path::new(s),
                &save_history_root(&launcher_data_dir),
                tid,
                "after_clean_exit",
            )
            .ok()
            .flatten(),
            _ => None,
        }
    } else {
        None
    };

    if let Some(snap) = &after_exit_snapshot {
        let _ = app.emit(EVENT_SAVE_SNAPSHOT, snap);
    }

    let telemetry = {
        let mut st = state_lock.lock().unwrap();
        st.telemetry.launches = st.telemetry.launches.saturating_add(1);
        st.telemetry.total_play_secs = st.telemetry.total_play_secs.saturating_add(duration_secs);
        st.telemetry.last_played_epoch = Some(started_epoch);
        st.telemetry.last_exit_code = exit_code;
        st.telemetry.last_error = wait_err.clone().or_else(|| {
            exit_code
                .filter(|&c| c != 0)
                .map(|c| format!("larp.exe exited with code {c}"))
        });
        if last_fps.is_some() {
            st.telemetry.last_session_fps = last_fps;
        }
        let _ = save_state(&launcher_data_dir, &st);
        st.telemetry.clone()
    };

    // Automatically reload all 3 INI files so F10 in-game edits are never clobbered.
    let reloaded_settings = {
        let _io = settings_io_lock.lock().unwrap();
        load_all_settings(
            resolved.settings_ini.as_deref().map(Path::new),
            resolved.menu_style_ini.as_deref().map(Path::new),
            resolved.controls_ini.as_deref().map(Path::new),
        )
        .ok()
    };

    let _ = app.emit(EVENT_STATUS, runner.status());
    let _ = app.emit(
        EVENT_SESSION_ENDED,
        SessionEndedPayload {
            exit_code,
            duration_secs,
            last_session_fps: last_fps,
            telemetry,
            settings: reloaded_settings,
            after_exit_snapshot,
            error: wait_err,
        },
    );
}

/// Parses the last FPS readout from `play.log` (matches `larp_gpu::host: <N.N> fps, ...`).
pub fn parse_last_fps_from_log(path: &Path) -> Option<f64> {
    let text = fs::read_to_string(path).ok()?;
    parse_last_fps_from_text(&text)
}

pub fn parse_last_fps_from_text(text: &str) -> Option<f64> {
    let mut last: Option<f64> = None;
    for line in text.lines() {
        if let Some((before, _)) = line.split_once(" fps, ")
            && let Some(token) = before.split_whitespace().last()
            && let Ok(val) = token.parse::<f64>()
            && val.is_finite()
            && val > 0.0
            && val < 2000.0
        {
            last = Some(val);
        }
    }
    last
}

/// Posts `WM_SYSCOMMAND` with `SC_CLOSE` (`0xF060`) to every visible/top-level window owned by `pid`.
#[cfg(windows)]
fn post_syscommand_sc_close(target_pid: u32) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, PostMessageW, SC_CLOSE, WM_SYSCOMMAND,
    };
    use windows::core::BOOL;

    struct Ctx {
        pid: u32,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &*(lparam.0 as *const Ctx) };
        let mut win_pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
        }
        if win_pid == ctx.pid {
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_SYSCOMMAND,
                    WPARAM(SC_CLOSE as usize),
                    LPARAM(0),
                );
            }
        }
        BOOL(1)
    }

    let ctx = Ctx { pid: target_pid };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&ctx as *const Ctx as isize));
    }
}

#[cfg(windows)]
fn spawn_presentmon_elevated_windows(
    presentmon_exe: &Path,
    output_csv: &Path,
) -> Result<u32, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError};
    use windows::Win32::System::Threading::GetProcessId;
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::PCWSTR;

    let csv_escaped = output_csv.to_string_lossy().replace('"', "\\\"");
    let params = format!(
        "--process_name larp.exe --timed 30 --output_file \"{csv_escaped}\" --terminate_after_timed"
    );

    let verb_w: Vec<u16> = OsStr::new("runas").encode_wide().chain(Some(0)).collect();
    let file_w: Vec<u16> = presentmon_exe
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let params_w: Vec<u16> = OsStr::new(&params).encode_wide().chain(Some(0)).collect();
    let dir_w: Option<Vec<u16>> = presentmon_exe
        .parent()
        .map(|p| p.as_os_str().encode_wide().chain(Some(0)).collect());

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        lpDirectory: dir_w
            .as_ref()
            .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
        let last = unsafe { GetLastError() };
        if last == ERROR_CANCELLED || (err.code().0 as u32 & 0xFFFF) == ERROR_CANCELLED.0 {
            return Err("PresentMon elevation was cancelled by the user.".to_owned());
        }
        return Err(format!("Failed starting PresentMon elevated: {err}"));
    }

    let pid = if !sei.hProcess.is_invalid() {
        let p = unsafe { GetProcessId(sei.hProcess) };
        unsafe {
            let _ = CloseHandle(sei.hProcess);
        }
        p
    } else {
        0
    };
    Ok(pid)
}

/// Starts a timed 30-second PresentMon capture targeting `larp.exe`.
/// On Windows, launches elevated via `ShellExecuteExW` (`runas`) so ETW present capture succeeds.
pub fn start_presentmon_capture(
    presentmon_exe: &Path,
    logs_dir: &Path,
) -> Result<PresentMonResult, String> {
    if !presentmon_exe.is_file() {
        return Err(format!(
            "PresentMon executable not found at {}",
            presentmon_exe.display()
        ));
    }
    fs::create_dir_all(logs_dir)
        .map_err(|e| format!("Failed creating logs dir {}: {e}", logs_dir.display()))?;
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let output_csv = logs_dir.join(format!("presentmon-{epoch}.csv"));

    #[cfg(windows)]
    let pid = spawn_presentmon_elevated_windows(presentmon_exe, &output_csv)?;

    #[cfg(not(windows))]
    let pid = {
        let child = hidden_command(presentmon_exe)
            .args([
                "--process_name",
                "larp.exe",
                "--timed",
                "30",
                "--output_file",
                &output_csv.to_string_lossy(),
                "--terminate_after_timed",
            ])
            .spawn()
            .map_err(|e| format!("Failed starting PresentMon: {e}"))?;
        child.id()
    };

    Ok(PresentMonResult {
        output_csv: output_csv.to_string_lossy().into_owned(),
        pid,
    })
}

/// Runs `larp.exe zip-logs` and returns the created archive path.
pub fn run_zip_logs(resolved: &ResolvedPaths) -> Result<ZipLogsResult, String> {
    let larp_exe = resolved
        .larp_exe
        .as_deref()
        .map(PathBuf::from)
        .ok_or_else(|| "larp.exe path is not configured.".to_owned())?;
    validate_larp_exe(&larp_exe)?;
    if !larp_exe.is_file() {
        return Err(format!("larp.exe not found at {}", larp_exe.display()));
    }

    let mut cmd = hidden_command(&larp_exe);
    if let Some(root) = resolved.larp_root.as_deref() {
        cmd.current_dir(root);
    }
    scrub_larp_env(&mut cmd);
    if let Some(cache) = resolved.cache_dir.as_deref() {
        cmd.env("LARP_CACHE_DIR", cache);
    }
    if let Some(data) = resolved.data_dir.as_deref() {
        cmd.env("LARP_DATA_DIR", data);
    }
    if let Some(game) = resolved.game_dir.as_deref() {
        cmd.env("LARP_GAME_DIR", game);
    }
    cmd.arg("zip-logs");

    let out = cmd
        .output()
        .map_err(|e| format!("Failed running larp zip-logs: {e}"))?;
    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&err);
    }

    let archive_path = extract_zip_path_from_output(&combined);
    Ok(ZipLogsResult {
        archive_path,
        exit_code: out.status.code(),
        output: combined,
    })
}

fn extract_zip_path_from_output(output: &str) -> Option<String> {
    for line in output.lines().rev() {
        let trimmed = line.trim();
        if let Some(idx) = trimmed.to_ascii_lowercase().rfind(".zip") {
            let candidate = trimmed[..idx + 4].trim();
            // Strip any leading prose up to drive letter or path start if present.
            if let Some(colon) = candidate.find(":\\")
                && colon >= 1
            {
                return Some(candidate[colon - 1..].trim_matches('"').to_owned());
            }
            if let Some(tok) = candidate.split_whitespace().last() {
                return Some(tok.trim_matches('"').to_owned());
            }
        }
    }
    None
}

/// Runs `larp.exe recommend` (read-only, without `--apply`) and returns output.
pub fn run_larp_recommend(resolved: &ResolvedPaths) -> Result<RecommendResult, String> {
    let larp_exe = resolved
        .larp_exe
        .as_deref()
        .map(PathBuf::from)
        .ok_or_else(|| "larp.exe path is not configured.".to_owned())?;
    validate_larp_exe(&larp_exe)?;
    if !larp_exe.is_file() {
        return Err(format!("larp.exe not found at {}", larp_exe.display()));
    }

    let mut cmd = hidden_command(&larp_exe);
    if let Some(root) = resolved.larp_root.as_deref() {
        cmd.current_dir(root);
    }
    scrub_larp_env(&mut cmd);
    if let Some(cache) = resolved.cache_dir.as_deref() {
        cmd.env("LARP_CACHE_DIR", cache);
    }
    if let Some(data) = resolved.data_dir.as_deref() {
        cmd.env("LARP_DATA_DIR", data);
    }
    if let Some(game) = resolved.game_dir.as_deref() {
        cmd.env("LARP_GAME_DIR", game);
    }
    cmd.arg("recommend");
    if let Some(game_exe) = resolved.game_exe.as_deref() {
        cmd.arg(game_exe);
    }

    let out = cmd
        .output()
        .map_err(|e| format!("Failed running larp recommend: {e}"))?;
    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&err);
    }
    Ok(RecommendResult {
        exit_code: out.status.code(),
        output: combined,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_args_never_emit_zero_stream_budget() {
        let exe = Path::new(r"D:\Games\Title\game.exe");
        let args_uncapped = build_larp_run_args(exe, Some("series-s"), Some(0), None, true);
        assert!(!args_uncapped.contains(&"--stream-budget".to_owned()));
        assert!(args_uncapped.contains(&"--console".to_owned()));
        assert!(args_uncapped.contains(&"series-s".to_owned()));
        assert!(args_uncapped.contains(&"-skipToIIS".to_owned()));

        let args_capped = build_larp_run_args(exe, None, Some(3000), Some(8192), false);
        assert!(args_capped.contains(&"--stream-budget".to_owned()));
        assert!(args_capped.contains(&"3000".to_owned()));
        assert!(args_capped.contains(&"--card-budget".to_owned()));
        assert!(args_capped.contains(&"8192".to_owned()));
    }

    #[test]
    fn parses_last_fps_from_play_log() {
        let log = "\
2026-12-08T12:05:21Z INFO larp_gpu::host: 30.0 fps, 33.3 ms/frame (0.0 ms preparing)\n\
2026-12-08T12:05:29Z INFO larp_gpu::host: 48.6 fps, 20.5 ms/frame (4.2 ms preparing)\n";
        assert_eq!(parse_last_fps_from_text(log), Some(48.6));
    }

    #[test]
    fn parses_all_warm_stdout_formats() {
        assert_eq!(
            parse_warm_line("WARM_STAGE shaders 120/450 (cached=100 translated=18 failed=2)"),
            Some(WarmLineEvent::Stage {
                stage: WarmStageKind::Shaders,
                done: 120,
                total: 450,
                cached: 100,
                built: 18,
                failed: 2,
            })
        );

        assert_eq!(
            parse_warm_line("WARM_STAGE pipelines 500/1200 (cached=350 compiled=145 failed=5)"),
            Some(WarmLineEvent::Stage {
                stage: WarmStageKind::Pipelines,
                done: 500,
                total: 1200,
                cached: 350,
                built: 145,
                failed: 5,
            })
        );

        assert_eq!(
            parse_warm_line("WARM_DONE shaders=450/450 pipelines=1200/1200 elapsed_ms=14230"),
            Some(WarmLineEvent::Done {
                shaders_done: 450,
                shaders_total: 450,
                pipelines_done: 1200,
                pipelines_total: 1200,
                elapsed_ms: 14230,
            })
        );

        assert_eq!(
            parse_warm_line("No shader catalog found yet — run the game once to record shaders."),
            Some(WarmLineEvent::NoCatalog {
                message: "No shader catalog found yet — run the game once to record shaders."
                    .to_owned(),
            })
        );

        assert_eq!(parse_warm_line("   "), None);
        assert_eq!(parse_warm_line("INFO larp_gpu: unrelated log line"), None);
    }

    #[test]
    fn warm_args_builder_respects_optional_flags() {
        assert_eq!(build_larp_warm_args(false, None), vec!["warm"]);
        assert_eq!(
            build_larp_warm_args(true, Some(0)),
            vec!["warm", "--shaders-only"]
        );
        assert_eq!(
            build_larp_warm_args(false, Some(8)),
            vec!["warm", "--jobs", "8"]
        );
        assert_eq!(
            build_larp_warm_args(true, Some(4)),
            vec!["warm", "--shaders-only", "--jobs", "4"]
        );
    }

    #[test]
    fn recommended_warm_jobs_scales_with_ram_and_clamps_to_cores() {
        // 16 GB (<= 18_432 MiB) -> 4
        assert_eq!(recommended_warm_jobs(16_384, 16), 4);
        assert_eq!(recommended_warm_jobs(18_432, 16), 4);
        // Unknown RAM (0) fails closed -> 4
        assert_eq!(recommended_warm_jobs(0, 16), 4);
        // 24 GB (<= 26_624 MiB) -> 6
        assert_eq!(recommended_warm_jobs(24_576, 16), 6);
        assert_eq!(recommended_warm_jobs(26_624, 16), 6);
        // 32 GB (<= 34_816 MiB) -> 12
        assert_eq!(recommended_warm_jobs(32_768, 16), 12);
        assert_eq!(recommended_warm_jobs(34_816, 16), 12);
        // 64 GB (> 34_816 MiB) -> 16
        assert_eq!(recommended_warm_jobs(65_536, 32), 16);
        // Clamping to logical cores (including 0 -> 1)
        assert_eq!(recommended_warm_jobs(65_536, 8), 8);
        assert_eq!(recommended_warm_jobs(32_768, 4), 4);
        assert_eq!(recommended_warm_jobs(16_384, 2), 2);
        assert_eq!(recommended_warm_jobs(65_536, 0), 1);
    }
}
