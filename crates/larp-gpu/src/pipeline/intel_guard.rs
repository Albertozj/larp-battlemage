//! Intel Arc IGC compilation guard (`VendorId == 0x8086` only; AMD and NVIDIA
//! are untouched).
//!
//! Intel's `igc-default64.dll` can terminate the process abruptly with
//! `internal compiler error, abnormal program termination` (bypassing SEH and
//! `ucrtbase` `SIGABRT`) or fail with `DXGI_ERROR_DRIVER_INTERNAL_ERROR`
//! (`0x887A0020`) during uncached `Create*PipelineState` calls.
//!
//! This module provides two Intel-only protections on the cache-miss compile
//! path (`blobs::pipeline` -> `create(None)`), leaving cached blob loads and
//! shader translation fully parallel:
//! 1. Serialized uncached `Create*PipelineState` (`LARP_INTEL_SERIAL_COMPILE`,
//!    default `on` on Intel): avoids IGC multithreading races and guarantees
//!    that at most one pipeline is in flight if IGC aborts the process.
//! 2. Crash flight-recorder & driver-tagged auto-quarantine
//!    (`LARP_INTEL_QUARANTINE`, default `on` on Intel): writes the single
//!    in-flight pipeline to `<cache_dir>/pipelines/intel-inflight.txt` before
//!    calling the driver and deletes it on return. If IGC kills the process,
//!    the next launch records the culprit in `intel-quarantine.txt` (tagged
//!    with the driver version so driver updates retry automatically) and skips
//!    it in `make::left_out`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_DRIVER_INTERNAL_ERROR,
};
use windows::core::HRESULT;

use super::Shader;

const INFLIGHT_FILE: &str = "intel-inflight.txt";
const QUARANTINE_FILE: &str = "intel-quarantine.txt";

/// Set during clean shutdown (`save_pipeline_cache`, console close/Ctrl+C) so
/// normal exits never leave a stale flight-recorder file behind.
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// Set on the first fatal driver crash (`0x887A0020`, `0x887A0005`, etc.) so
/// cascading `DXGI_ERROR_DEVICE_REMOVED` errors on subsequent calls never
/// falsely quarantine innocent pipelines.
static DEVICE_LOST: AtomicBool = AtomicBool::new(false);

/// Whether a fatal driver crash has already removed the host D3D12 device.
pub(crate) fn device_lost() -> bool {
    DEVICE_LOST.load(Ordering::Acquire)
}

fn should_record_driver_crash(already_lost: bool, shutting_down: bool) -> bool {
    !already_lost && !shutting_down
}

/// Serializes uncached `Create*PipelineState` calls on Intel when enabled.
static COMPILE_LOCK: Mutex<()> = Mutex::new(());

/// Active Intel quarantine state (`None` on non-Intel GPUs, when disabled, or
/// when no pipeline cache directory is configured).
static STATE: OnceLock<Option<Mutex<GuardState>>> = OnceLock::new();

#[derive(Clone)]
struct Current {
    key: String,
    shaders: Vec<(&'static str, String)>,
}

thread_local! {
    static CURRENT: RefCell<Option<Current>> = const { RefCell::new(None) };
}

/// Restores the previous thread-local pipeline context on drop.
pub(crate) struct ContextGuard {
    prev: Option<Current>,
    active: bool,
}

impl Drop for ContextGuard {
    fn drop(&mut self) {
        if self.active {
            CURRENT.with(|c| *c.borrow_mut() = self.prev.take());
        }
    }
}

/// Sets the current thread's pipeline key and `(stage, hash)` list for
/// `blobs::pipeline` while `Pending::make` runs. Zero-allocation on non-Intel.
pub(crate) fn enter(key: &str, shaders: &[Arc<Shader>]) -> ContextGuard {
    if !crate::host::host().is_some_and(|h| h.is_intel()) {
        return ContextGuard { prev: None, active: false };
    }
    let next = Current {
        key: key.to_owned(),
        shaders: shaders.iter().map(|s| (s.stage, s.hash.clone())).collect(),
    };
    let prev = CURRENT.with(|c| c.borrow_mut().replace(next));
    ContextGuard { prev, active: true }
}

fn parse_bool_override(value: Option<&str>, default: bool) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false") => false,
        Some("1" | "on" | "true") => true,
        _ => default,
    }
}

fn serial_compile(_is_intel: bool) -> bool {
    static OVERRIDE: OnceLock<Option<String>> = OnceLock::new();
    let val = OVERRIDE.get_or_init(|| std::env::var("LARP_INTEL_SERIAL_COMPILE").ok());
    parse_bool_override(val.as_deref(), false)
}

fn quarantine_enabled(is_intel: bool) -> bool {
    static OVERRIDE: OnceLock<Option<String>> = OnceLock::new();
    let val = OVERRIDE.get_or_init(|| std::env::var("LARP_INTEL_QUARANTINE").ok());
    parse_bool_override(val.as_deref(), is_intel)
}

/// Pure quarantine state & deduction logic (filesystem-independent for tests).
struct Quarantine {
    driver: String,
    bad_keys: HashSet<String>,
    bad_shaders: HashSet<String>,
    crash_sets: Vec<Vec<String>>,
    good_shaders: HashSet<String>,
}

/// Outcome of recording a crash: newly appended file lines and newly deduced
/// culprit shader hashes.
struct CrashRecord {
    lines: Vec<String>,
    deduced_shaders: Vec<(String, &'static str)>,
}

impl Quarantine {
    fn new(driver: String) -> Self {
        Self {
            driver,
            bad_keys: HashSet::new(),
            bad_shaders: HashSet::new(),
            crash_sets: Vec::new(),
            good_shaders: HashSet::new(),
        }
    }

    fn load_text(&mut self, text: &str) {
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(kind) = parts.next() else { continue };
            let Some(driver) = parts.next() else { continue };
            if driver != self.driver {
                continue;
            }
            match kind {
                "key" => {
                    let Some(key) = parts.next() else { continue };
                    let shaders_tok = parts.next().unwrap_or("");
                    self.bad_keys.insert(key.to_ascii_lowercase());
                    let hashes: Vec<String> = shaders_tok
                        .split(',')
                        .filter_map(|item| item.split(':').nth(1))
                        .map(|h| h.to_ascii_lowercase())
                        .filter(|h| is_shader_hash(h))
                        .collect();
                    if !hashes.is_empty() {
                        self.crash_sets.push(hashes);
                    }
                }
                "shader" => {
                    let Some(hash) = parts.next() else { continue };
                    let hash = hash.to_ascii_lowercase();
                    if is_shader_hash(&hash) {
                        self.bad_shaders.insert(hash);
                    }
                }
                _ => {}
            }
        }
    }

    fn is_quarantined(&self, key: &str, shaders: &[Arc<Shader>]) -> bool {
        if self.bad_keys.contains(&key.to_ascii_lowercase()) {
            return true;
        }
        shaders
            .iter()
            .any(|s| self.bad_shaders.contains(&s.hash.to_ascii_lowercase()))
    }

    fn note_good<I, S>(&mut self, hashes: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for h in hashes {
            self.good_shaders.insert(h.as_ref().to_ascii_lowercase());
        }
    }

    fn is_good(&self, hash: &str) -> bool {
        self.good_shaders.contains(&hash.to_ascii_lowercase())
    }

    /// Records a crashed pipeline `(key, stages)` where each stage is
    /// `(stage_name, shader_hash, was_good_before_crash)`.
    fn record_crash(&mut self, key: &str, stages: &[(String, String, bool)]) -> CrashRecord {
        let key_lc = key.to_ascii_lowercase();
        let mut lines = Vec::new();
        let mut deduced_shaders = Vec::new();

        if self.bad_keys.insert(key_lc.clone()) {
            let stages_str = stages
                .iter()
                .map(|(st, h, _)| format!("{st}:{}", h.to_ascii_lowercase()))
                .collect::<Vec<_>>()
                .join(",");
            lines.push(format!("key {} {} {}", self.driver, key_lc, stages_str));
        }

        let mut add_bad_shader = |hash: &str, reason: &'static str| {
            let h = hash.to_ascii_lowercase();
            if is_shader_hash(&h) && self.bad_shaders.insert(h.clone()) {
                lines.push(format!("shader {} {} {}", self.driver, h, reason));
                deduced_shaders.push((h, reason));
            }
        };

        // Case 1: sole stage in pipeline.
        if stages.len() == 1 {
            add_bad_shader(&stages[0].1, "sole-stage");
        } else if stages.len() >= 2 {
            // Case 2: exactly one unverified (not previously known-good) stage.
            let unverified: Vec<&str> = stages
                .iter()
                .filter(|(_, _, good)| !*good)
                .map(|(_, h, _)| h.as_str())
                .collect();
            if unverified.len() == 1 {
                add_bad_shader(unverified[0], "only-unverified-stage");
            } else {
                // Case 3: cross-crash intersection with earlier crashed pipelines.
                for h in unverified {
                    let h_lc = h.to_ascii_lowercase();
                    if self.crash_sets.iter().any(|prev| prev.contains(&h_lc)) {
                        add_bad_shader(&h_lc, "repeated-in-crashes");
                    }
                }
            }
        }

        let hashes: Vec<String> = stages
            .iter()
            .map(|(_, h, _)| h.to_ascii_lowercase())
            .filter(|h| is_shader_hash(h))
            .collect();
        if !hashes.is_empty() {
            self.crash_sets.push(hashes);
        }

        CrashRecord {
            lines,
            deduced_shaders,
        }
    }
}

fn is_shader_hash(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn format_inflight(driver: &str, key: &str, stages: &[(String, String, bool)]) -> String {
    let stages_str = stages
        .iter()
        .map(|(st, h, good)| {
            format!(
                "{st}:{}:{}",
                h.to_ascii_lowercase(),
                if *good { "good" } else { "new" }
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("{driver} {} {stages_str}\n", key.to_ascii_lowercase())
}

fn parse_inflight(text: &str) -> Option<(String, String, Vec<(String, String, bool)>)> {
    let line = text.lines().find(|l| !l.trim().is_empty())?.trim();
    let mut parts = line.split_whitespace();
    let driver = parts.next()?.to_owned();
    let key = parts.next()?.to_ascii_lowercase();
    let stages_tok = parts.next()?;
    let mut stages = Vec::new();
    for item in stages_tok.split(',') {
        let mut fields = item.split(':');
        let stage = fields.next()?.to_owned();
        let hash = fields.next()?.to_ascii_lowercase();
        let flag = fields.next()?;
        if !is_shader_hash(&hash) {
            return None;
        }
        let was_good = match flag {
            "good" => true,
            "new" => false,
            _ => return None,
        };
        stages.push((stage, hash, was_good));
    }
    if stages.is_empty() {
        return None;
    }
    Some((driver, key, stages))
}

struct GuardState {
    dir: PathBuf,
    quarantine: Quarantine,
}

impl GuardState {
    fn inflight_path(&self) -> PathBuf {
        self.dir.join(INFLIGHT_FILE)
    }

    fn quarantine_path(&self) -> PathBuf {
        self.dir.join(QUARANTINE_FILE)
    }

    fn append_lines(&self, lines: &[String]) {
        if lines.is_empty() {
            return;
        }
        let _ = std::fs::create_dir_all(&self.dir);
        let path = self.quarantine_path();
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
            for line in lines {
                let _ = writeln!(f, "{line}");
            }
            let _ = f.flush();
        }
    }
}

unsafe extern "system" {
    fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> i32 {
    mark_clean_shutdown();
    0 // FALSE: let the default handler exit the process.
}

fn state() -> Option<&'static Mutex<GuardState>> {
    if let Some(cell) = STATE.get() {
        return cell.as_ref();
    }
    // Wait until the host device exists so we do not lock in `None` before
    // knowing the GPU vendor.
    let host = crate::host::host()?;
    STATE
        .get_or_init(|| {
            if !host.is_intel() {
                return None;
            }
            let driver = host.driver_version();
            let serial = serial_compile(true);
            let q_on = quarantine_enabled(true);
            if !q_on {
                tracing::info!(
                    driver = %driver,
                    serial_compile = serial,
                    "intel igc guard: auto-quarantine disabled (LARP_INTEL_QUARANTINE=off)"
                );
                return None;
            }
            let Some(dir) = super::blobs::dir().cloned() else {
                tracing::info!(
                    driver = %driver,
                    serial_compile = serial,
                    "intel igc guard: no pipeline cache dir; auto-quarantine inactive"
                );
                return None;
            };

            // SAFETY: standard Win32 console handler registration; callback is
            // lock-free/best-effort and returns FALSE to chain default exit.
            unsafe {
                SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
            }

            let mut guard = GuardState {
                dir,
                quarantine: Quarantine::new(driver.clone()),
            };

            if let Ok(text) = std::fs::read_to_string(guard.quarantine_path()) {
                guard.quarantine.load_text(&text);
            }

            let inflight = guard.inflight_path();
            if let Ok(text) = std::fs::read_to_string(&inflight) {
                let _ = std::fs::remove_file(&inflight);
                if let Some((prev_driver, key, stages)) = parse_inflight(&text) {
                    if prev_driver == guard.quarantine.driver {
                        let rec = guard.quarantine.record_crash(&key, &stages);
                        guard.append_lines(&rec.lines);
                        let shaders_desc = stages
                            .iter()
                            .map(|(st, h, g)| format!("{st}:{h}({})", if *g { "good" } else { "new" }))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let deduced_desc = if rec.deduced_shaders.is_empty() {
                            "none yet (pipeline key quarantined)".to_owned()
                        } else {
                            rec.deduced_shaders
                                .iter()
                                .map(|(h, r)| format!("{h} ({r})"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        tracing::warn!(
                            pipeline = %key,
                            shaders = %shaders_desc,
                            deduced = %deduced_desc,
                            "intel igc: previous run aborted inside driver compiler; auto-quarantined into {QUARANTINE_FILE}"
                        );
                    } else {
                        tracing::info!(
                            previous_driver = %prev_driver,
                            current_driver = %guard.quarantine.driver,
                            pipeline = %key,
                            "intel igc: ignoring stale {INFLIGHT_FILE} from another driver version"
                        );
                    }
                }
            }

            let mut bad_shaders_list: Vec<&str> =
                guard.quarantine.bad_shaders.iter().map(String::as_str).collect();
            bad_shaders_list.sort_unstable();
            tracing::info!(
                driver = %driver,
                serial_compile = serial,
                quarantined_keys = guard.quarantine.bad_keys.len(),
                quarantined_shaders = guard.quarantine.bad_shaders.len(),
                shaders = %bad_shaders_list.join(","),
                "intel igc guard: active (LARP_INTEL_SERIAL_COMPILE / LARP_INTEL_QUARANTINE)"
            );

            Some(Mutex::new(guard))
        })
        .as_ref()
}

/// Initializes the Intel IGC guard once (no-op on AMD/NVIDIA).
pub(crate) fn init() {
    let _ = state();
}

/// Marks a clean shutdown and removes any in-flight flight-recorder file so
/// normal exits never trigger false auto-quarantines on the next launch.
pub(crate) fn mark_clean_shutdown() {
    SHUTTING_DOWN.store(true, Ordering::Release);
    if let Some(dir) = super::blobs::dir() {
        let _ = std::fs::remove_file(dir.join(INFLIGHT_FILE));
    }
}

/// Returns a leave-out reason if `key` or any shader in `shaders` has been
/// auto-quarantined for the current Intel driver. Always `None` on AMD/NVIDIA.
pub(crate) fn quarantine_reason(key: &str, shaders: &[Arc<Shader>]) -> Option<&'static str> {
    let lock = state()?;
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.quarantine.is_quarantined(key, shaders).then_some(
        "Intel IGC: auto-quarantined after compiler crash (intel-quarantine.txt; LARP_INTEL_QUARANTINE=off retries)",
    )
}

/// Marks the current thread's shaders as known-good after a cached blob load
/// succeeds. No-op on AMD/NVIDIA.
pub(crate) fn note_good_current() {
    let Some(lock) = state() else { return };
    let hashes: Vec<String> = CURRENT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|cur| cur.shaders.iter().map(|(_, h)| h.clone()).collect())
            .unwrap_or_default()
    });
    if hashes.is_empty() {
        return;
    }
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.quarantine.note_good(&hashes);
}

fn is_device_lost_error(code: HRESULT) -> bool {
    code == DXGI_ERROR_DRIVER_INTERNAL_ERROR
        || code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_HUNG
        || code == DXGI_ERROR_DEVICE_RESET
}

/// Only `DXGI_ERROR_DRIVER_INTERNAL_ERROR` (`0x887A0020`) — either directly or
/// reported by `GetDeviceRemovedReason` on a `DXGI_ERROR_DEVICE_REMOVED`
/// (`0x887A0005`) — indicates an Intel IGC compiler crash. GPU execution hangs
/// (`0x887A0006`) and resets (`0x887A0007`) must never quarantine pipelines.
fn is_igc_compile_crash(code: HRESULT, removed_reason: Option<HRESULT>) -> bool {
    code == DXGI_ERROR_DRIVER_INTERNAL_ERROR
        || (code == DXGI_ERROR_DEVICE_REMOVED
            && removed_reason == Some(DXGI_ERROR_DRIVER_INTERNAL_ERROR))
}

/// RAII guard held across an uncached `Create*PipelineState` call (`create(None)`).
pub(crate) struct CompileGuard {
    inflight_path: Option<PathBuf>,
    entry: Option<(String, Vec<(String, String, bool)>)>,
    /// Held last so `inflight_path` is always removed before releasing the lock.
    _lock: Option<MutexGuard<'static, ()>>,
}

impl CompileGuard {
    fn remove_inflight(&mut self) {
        if let Some(path) = self.inflight_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Completes the guarded uncached compile, recording success or driver-crash
    /// quarantine and removing the flight-recorder file before releasing the lock.
    pub(crate) fn finish<T>(mut self, result: &windows::core::Result<T>) {
        match result {
            Ok(_) => {
                if let (Some(lock), Some((_, stages))) = (state(), &self.entry) {
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    guard.quarantine.note_good(stages.iter().map(|(_, h, _)| h.as_str()));
                }
            }
            Err(e) if is_device_lost_error(e.code()) => {
                // SAFETY: plain COM query on the live host device.
                let removed_reason = crate::host::host()
                    .and_then(|h| unsafe { h.device.GetDeviceRemovedReason() }.err())
                    .map(|r| r.code());
                let already_lost = DEVICE_LOST.swap(true, Ordering::AcqRel);
                let shutting_down = SHUTTING_DOWN.load(Ordering::Acquire);
                if should_record_driver_crash(already_lost, shutting_down) {
                    if is_igc_compile_crash(e.code(), removed_reason) {
                        if let (Some(lock), Some((key, stages))) = (state(), &self.entry) {
                            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            let rec = guard.quarantine.record_crash(key, stages);
                            guard.append_lines(&rec.lines);
                            let shaders_desc = stages
                                .iter()
                                .map(|(st, h, g)| format!("{st}:{h}({})", if *g { "good" } else { "new" }))
                                .collect::<Vec<_>>()
                                .join(", ");
                            let deduced_desc = if rec.deduced_shaders.is_empty() {
                                "none yet (pipeline key quarantined)".to_owned()
                            } else {
                                rec.deduced_shaders
                                    .iter()
                                    .map(|(h, r)| format!("{h} ({r})"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            };
                            tracing::error!(
                                pipeline = %key,
                                shaders = %shaders_desc,
                                deduced = %deduced_desc,
                                error = %e,
                                "intel igc: driver crashed while compiling pipeline; recorded in {QUARANTINE_FILE}"
                            );
                        }
                    } else {
                        tracing::warn!(
                            error = %e,
                            removed_reason = ?removed_reason,
                            "intel igc: device lost during pipeline compile due to GPU execution (not an IGC crash); not quarantining"
                        );
                    }
                }
            }
            Err(_) => {}
        }
        self.remove_inflight();
        // `_lock` drops here after `inflight_path` is removed.
    }
}

impl Drop for CompileGuard {
    fn drop(&mut self) {
        // Runs on panic unwind if `finish()` was not called. If Intel IGC
        // terminates the process abruptly, Drop does NOT run and the file stays
        // on disk for the next launch to quarantine.
        self.remove_inflight();
    }
}

/// Begins a guarded uncached `Create*PipelineState` call. Zero-overhead no-op
/// on AMD and NVIDIA.
pub(crate) fn begin_uncached_compile() -> CompileGuard {
    let is_intel = crate::host::host().is_some_and(|h| h.is_intel());
    if !is_intel {
        return CompileGuard {
            inflight_path: None,
            entry: None,
            _lock: None,
        };
    }

    let lock_guard = if serial_compile(true) {
        Some(COMPILE_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
    } else {
        None
    };

    if SHUTTING_DOWN.load(Ordering::Acquire) {
        return CompileGuard {
            inflight_path: None,
            entry: None,
            _lock: lock_guard,
        };
    }

    let Some(state_lock) = state() else {
        return CompileGuard {
            inflight_path: None,
            entry: None,
            _lock: lock_guard,
        };
    };

    let current = CURRENT.with(|c| c.borrow().clone());
    let Some(cur) = current else {
        return CompileGuard {
            inflight_path: None,
            entry: None,
            _lock: lock_guard,
        };
    };

    let (inflight_path, driver, stages) = {
        let guard = state_lock.lock().unwrap_or_else(|e| e.into_inner());
        let stages: Vec<(String, String, bool)> = cur
            .shaders
            .iter()
            .map(|(st, h)| ((*st).to_owned(), h.clone(), guard.quarantine.is_good(h)))
            .collect();
        (guard.inflight_path(), guard.quarantine.driver.clone(), stages)
    };

    let text = format_inflight(&driver, &cur.key, &stages);
    let written = write_inflight(&inflight_path, &text);

    CompileGuard {
        inflight_path: written.then_some(inflight_path),
        entry: Some((cur.key, stages)),
        _lock: lock_guard,
    }
}

fn write_inflight(path: &Path, text: &str) -> bool {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(mut f) = File::create(path) else {
        return false;
    };
    if f.write_all(text.as_bytes()).is_err() {
        return false;
    }
    let _ = f.flush();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bool_override_respects_defaults_and_flags() {
        assert!(parse_bool_override(None, true));
        assert!(!parse_bool_override(None, false));
        assert!(!parse_bool_override(Some("0"), true));
        assert!(!parse_bool_override(Some("off"), true));
        assert!(!parse_bool_override(Some(" FALSE "), true));
        assert!(parse_bool_override(Some("1"), false));
        assert!(parse_bool_override(Some("on"), false));
        assert!(parse_bool_override(Some(" true "), false));
        assert!(parse_bool_override(Some("unknown"), true));
    }

    #[test]
    fn inflight_round_trip_format_and_parse() {
        let stages = vec![
            ("mesh".to_owned(), "41f04527507d7f25".to_owned(), false),
            ("pixel".to_owned(), "8d6ba6a41f97cf0e".to_owned(), true),
        ];
        let text = format_inflight("32.0.101.9150", "ABCDEF0123456789ABCDEF0123456789", &stages);
        let parsed = parse_inflight(&text).expect("inflight parses");
        assert_eq!(parsed.0, "32.0.101.9150");
        assert_eq!(parsed.1, "abcdef0123456789abcdef0123456789");
        assert_eq!(parsed.2, stages);
    }

    #[test]
    fn quarantine_filters_by_driver_version() {
        let mut q = Quarantine::new("32.0.101.9150".to_owned());
        let file = "\
# comment
key 32.0.101.9150 11111111111111111111111111111111 mesh:aaaaaaaaaaaaaaaa,pixel:bbbbbbbbbbbbbbbb
shader 32.0.101.9150 aaaaaaaaaaaaaaaa sole-stage
key 32.0.101.8000 22222222222222222222222222222222 compute:cccccccccccccccc
shader 32.0.101.8000 cccccccccccccccc sole-stage
";
        q.load_text(file);
        assert!(q.bad_keys.contains("11111111111111111111111111111111"));
        assert!(q.bad_shaders.contains("aaaaaaaaaaaaaaaa"));
        assert!(!q.bad_keys.contains("22222222222222222222222222222222"));
        assert!(!q.bad_shaders.contains("cccccccccccccccc"));
    }

    #[test]
    fn deduces_sole_stage_shader_on_first_crash() {
        let mut q = Quarantine::new("32.0.101.9150".to_owned());
        let stages = vec![("compute".to_owned(), "1111222233334444".to_owned(), false)];
        let rec = q.record_crash("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &stages);
        assert!(q.bad_keys.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        assert!(q.bad_shaders.contains("1111222233334444"));
        assert_eq!(rec.deduced_shaders, vec![("1111222233334444".to_owned(), "sole-stage")]);
        assert_eq!(rec.lines.len(), 2);
    }

    #[test]
    fn deduces_only_unverified_stage_when_other_is_known_good() {
        let mut q = Quarantine::new("32.0.101.9150".to_owned());
        let stages = vec![
            ("mesh".to_owned(), "41f04527507d7f25".to_owned(), false),
            ("pixel".to_owned(), "8d6ba6a41f97cf0e".to_owned(), true),
        ];
        let rec = q.record_crash("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", &stages);
        assert!(q.bad_keys.contains("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
        assert!(q.bad_shaders.contains("41f04527507d7f25"));
        assert!(!q.bad_shaders.contains("8d6ba6a41f97cf0e"));
        assert_eq!(
            rec.deduced_shaders,
            vec![("41f04527507d7f25".to_owned(), "only-unverified-stage")]
        );
    }

    #[test]
    fn deduces_shared_shader_across_two_unverified_crashes() {
        let mut q = Quarantine::new("32.0.101.9150".to_owned());
        let crash1 = vec![
            ("mesh".to_owned(), "aaaa000000000001".to_owned(), false),
            ("pixel".to_owned(), "bbbb000000000002".to_owned(), false),
        ];
        let rec1 = q.record_crash("11111111111111111111111111111111", &crash1);
        assert!(q.bad_keys.contains("11111111111111111111111111111111"));
        assert!(rec1.deduced_shaders.is_empty());
        assert!(q.bad_shaders.is_empty());

        let crash2 = vec![
            ("mesh".to_owned(), "aaaa000000000001".to_owned(), false),
            ("pixel".to_owned(), "cccc000000000003".to_owned(), false),
        ];
        let rec2 = q.record_crash("22222222222222222222222222222222", &crash2);
        assert!(q.bad_keys.contains("22222222222222222222222222222222"));
        assert_eq!(
            rec2.deduced_shaders,
            vec![("aaaa000000000001".to_owned(), "repeated-in-crashes")]
        );
        assert!(q.bad_shaders.contains("aaaa000000000001"));
        assert!(!q.bad_shaders.contains("bbbb000000000002"));
        assert!(!q.bad_shaders.contains("cccc000000000003"));
    }

    #[test]
    fn records_only_first_driver_crash_before_device_lost() {
        assert!(should_record_driver_crash(false, false));
        assert!(!should_record_driver_crash(true, false));
        assert!(!should_record_driver_crash(false, true));
        assert!(!should_record_driver_crash(true, true));
    }

    #[test]
    fn serial_compile_defaults_off_and_respects_override() {
        assert!(!parse_bool_override(None, false));
        assert!(parse_bool_override(Some("1"), false));
        assert!(parse_bool_override(Some("on"), false));
        assert!(parse_bool_override(Some("true"), false));
        assert!(!parse_bool_override(Some("0"), false));
    }

    #[test]
    fn igc_compile_crash_excludes_gpu_execution_hangs() {
        assert!(is_igc_compile_crash(DXGI_ERROR_DRIVER_INTERNAL_ERROR, None));
        assert!(is_igc_compile_crash(
            DXGI_ERROR_DEVICE_REMOVED,
            Some(DXGI_ERROR_DRIVER_INTERNAL_ERROR),
        ));
        assert!(!is_igc_compile_crash(DXGI_ERROR_DEVICE_HUNG, None));
        assert!(!is_igc_compile_crash(DXGI_ERROR_DEVICE_RESET, None));
        assert!(!is_igc_compile_crash(
            DXGI_ERROR_DEVICE_REMOVED,
            Some(DXGI_ERROR_DEVICE_HUNG),
        ));
        assert!(!is_igc_compile_crash(DXGI_ERROR_DEVICE_REMOVED, None));
    }
}
