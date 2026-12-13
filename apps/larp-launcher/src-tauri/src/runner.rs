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

#[derive(Clone, Default)]
pub struct GameRunner {
    active: Arc<Mutex<Option<RunningSession>>>,
}

impl GameRunner {
    pub fn is_tracked_running(&self) -> bool {
        self.active.lock().unwrap().is_some()
    }

    pub fn is_any_running(&self) -> bool {
        is_any_larp_running(self.is_tracked_running())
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
        if self.is_any_running() {
            return Err("larp.exe is already running.".to_owned());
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
                "Game executable not found. Configure the Game folder containing MicrosoftGame.config."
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

/// Starts a timed 30-second PresentMon capture targeting `larp.exe`.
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

    Ok(PresentMonResult {
        output_csv: output_csv.to_string_lossy().into_owned(),
        pid: child.id(),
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
}
