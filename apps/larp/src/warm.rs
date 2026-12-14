//! `larp warm`: offline pre-translation of cached shaders and pre-compilation
//! of D3D12 PSO blobs onto disk before launching the game.
//!
//! Reuses the exact `larp-gpu` host device initialization, translator flags,
//! `shader_replace`, `shader_cache`, and PR #376 scoped `pipeline::blobs`
//! store used by `larp run` so cached outputs match `larp run` byte-for-byte.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use larp_gpu::pipeline::{WarmOptions, WarmProgress, WarmStage, WarmSummary};

const NO_CATALOG_MESSAGE: &str = "No shader catalog found yet — run the game once to record shaders.";

static CANCELLED: AtomicBool = AtomicBool::new(false);

/// Formats a `WARM_STAGE` progress line for `larp-launcher` and console users.
pub(crate) fn format_progress(p: WarmProgress) -> String {
    match p.stage {
        WarmStage::Shaders => format_shaders_progress(p.done, p.total, p.cached, p.built, p.failed),
        WarmStage::Pipelines => {
            format_pipelines_progress(p.done, p.total, p.cached, p.built, p.failed)
        }
    }
}

/// Formats the shaders-stage progress line.
pub(crate) fn format_shaders_progress(
    done: usize,
    total: usize,
    cached: usize,
    translated: usize,
    failed: usize,
) -> String {
    format!(
        "WARM_STAGE shaders {done}/{total} (cached={cached} translated={translated} failed={failed})"
    )
}

/// Formats the pipelines-stage progress line.
pub(crate) fn format_pipelines_progress(
    done: usize,
    total: usize,
    cached: usize,
    compiled: usize,
    failed: usize,
) -> String {
    format!(
        "WARM_STAGE pipelines {done}/{total} (cached={cached} compiled={compiled} failed={failed})"
    )
}

/// Formats the final `WARM_DONE` summary line.
pub(crate) fn format_done(
    shaders_done: usize,
    shaders_total: usize,
    pipelines_done: usize,
    pipelines_total: usize,
    elapsed_ms: u64,
) -> String {
    format!(
        "WARM_DONE shaders={shaders_done}/{shaders_total} pipelines={pipelines_done}/{pipelines_total} elapsed_ms={elapsed_ms}"
    )
}

fn emit_stdout(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Resolves the title's `settings.ini` when available: from `LARP_GAME_DIR`'s
/// `MicrosoftGame.config`, else the single 8-hex-digit title folder under
/// `cfg.data_dir`.
fn find_settings(cfg: &larp_core::Config) -> Option<PathBuf> {
    if let Some(manifest) = cfg
        .game_dir
        .as_deref()
        .and_then(|d| std::fs::read_to_string(d.join("MicrosoftGame.config")).ok())
    {
        let title = larp_hle::runtime::Title::from_manifest(&manifest);
        if title.id != 0 {
            return Some(cfg.data_dir.join(format!("{:08X}", title.id)).join("settings.ini"));
        }
    }
    let mut titles: Vec<PathBuf> = std::fs::read_dir(&cfg.data_dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name().is_some_and(|n| {
                            n.len() == 8 && n.to_string_lossy().chars().all(|c| c.is_ascii_hexdigit())
                        })
                })
                .collect()
        })
        .unwrap_or_default();
    match (titles.pop(), titles.is_empty()) {
        (Some(one), true) => Some(one.join("settings.ini")),
        _ => None,
    }
}

/// Resolves the pipelines folder matching `apps/larp/src/run.rs`:
/// `LARP_PIPELINE_CACHE_DIR`, else `pipeline_cache_dir` in `settings.ini`,
/// else `<cache_dir>/pipelines`.
fn resolve_pipelines_dir(cfg: &larp_core::Config, settings: Option<&Path>) -> PathBuf {
    use larp_core::config::{PipelinesFrom, pipelines_override};

    let setting = settings.and_then(|s| larp_hle::settings::layer_value(s, "pipeline_cache_dir"));
    let env = std::env::var_os("LARP_PIPELINE_CACHE_DIR");
    if let Some((dir, from)) = pipelines_override(env.as_deref(), setting.as_deref()) {
        let by = match from {
            PipelinesFrom::Env => "LARP_PIPELINE_CACHE_DIR".to_owned(),
            PipelinesFrom::Settings => format!(
                "pipeline_cache_dir in {}",
                settings.map_or_else(|| "settings.ini".to_owned(), |p| p.display().to_string())
            ),
        };
        match std::path::absolute(&dir).and_then(|abs| {
            larp_core::ensure_outside_repo(&abs)
                .map(|()| abs)
                .map_err(std::io::Error::other)
        }) {
            Ok(abs) => return abs,
            Err(e) => tracing::warn!(
                "pipeline cache: {} (from {by}) cannot be used ({e}); the cache's pipelines folder is used",
                dir.display()
            ),
        }
    }
    cfg.cache_dir.join("pipelines")
}

#[cfg(windows)]
fn install_ctrl_handler() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    unsafe extern "system" fn on_ctrl(ctrl_type: u32) -> i32 {
        // CTRL_C_EVENT (0), CTRL_BREAK_EVENT (1), CTRL_CLOSE_EVENT (2).
        if ctrl_type <= 2 {
            let already = CANCELLED.swap(true, Ordering::SeqCst);
            // First Ctrl+C / Break / Close: handle cleanly so workers stop
            // claiming work and queued blobs/manifest flush atomically.
            // Second signal: fall through to default OS termination.
            return i32::from(!already);
        }
        0
    }
    INSTALLED.call_once(|| {
        // SAFETY: valid process-lifetime console control handler.
        unsafe {
            SetConsoleCtrlHandler(Some(on_ctrl), 1);
        }
    });
}

#[cfg(not(windows))]
fn install_ctrl_handler() {}

/// Runs offline warming against `pipelines_dir` (assuming caches and
/// replacements are configured whenever a catalog is present) and emits
/// progress lines via `emit`.
fn run_in_dir(
    pipelines_dir: &Path,
    options: WarmOptions,
    cancel: &AtomicBool,
    emit: &(impl Fn(&str) + Sync),
) -> Result<WarmSummary> {
    if !larp_gpu::pipeline::has_catalog(pipelines_dir) {
        emit(NO_CATALOG_MESSAGE);
        emit(&format_done(0, 0, 0, 0, 0));
        return Ok(WarmSummary {
            catalog_found: false,
            ..WarmSummary::default()
        });
    }

    let summary = larp_gpu::pipeline::warm_offline(pipelines_dir, options, cancel, |progress| {
        emit(&format_progress(progress));
    })
    .map_err(anyhow::Error::msg)?;

    emit(&format_done(
        summary.shaders_done,
        summary.shaders_total,
        summary.pipelines_done,
        summary.pipelines_total,
        summary.elapsed_ms,
    ));
    Ok(summary)
}

pub fn run(jobs: Option<usize>, shaders_only: bool) -> Result<()> {
    CANCELLED.store(false, Ordering::SeqCst);
    install_ctrl_handler();
    larp_hle::modules::placement::opt_out_ecoqos();

    let cfg = larp_core::Config::load()?;
    let settings = find_settings(&cfg);
    let pipelines_dir = resolve_pipelines_dir(&cfg, settings.as_deref());

    if !larp_gpu::pipeline::has_catalog(&pipelines_dir) {
        let _ = run_in_dir(
            &pipelines_dir,
            WarmOptions { jobs, shaders_only },
            &CANCELLED,
            &emit_stdout,
        )?;
        return Ok(());
    }

    let shaders_dir = cfg.cache_subdir("shaders")?;
    let pipelines_dir = larp_core::config::cache_dir_at(&pipelines_dir)?;

    // Configure shader cache, PR #376 scoped pipeline blob cache, and shader
    // replacements identically to `apps/larp/src/run.rs`.
    larp_hle::modules::d3d12x::use_shader_cache(shaders_dir, pipelines_dir.clone());
    larp_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;

    let _ = run_in_dir(
        &pipelines_dir,
        WarmOptions { jobs, shaders_only },
        &CANCELLED,
        &emit_stdout,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn progress_line_helpers_match_machine_parseable_format() {
        assert_eq!(
            format_shaders_progress(120, 450, 100, 18, 2),
            "WARM_STAGE shaders 120/450 (cached=100 translated=18 failed=2)"
        );
        assert_eq!(
            format_pipelines_progress(500, 1200, 350, 145, 5),
            "WARM_STAGE pipelines 500/1200 (cached=350 compiled=145 failed=5)"
        );
        assert_eq!(
            format_progress(WarmProgress {
                stage: WarmStage::Shaders,
                done: 10,
                total: 20,
                cached: 7,
                built: 2,
                failed: 1,
            }),
            "WARM_STAGE shaders 10/20 (cached=7 translated=2 failed=1)"
        );
        assert_eq!(
            format_progress(WarmProgress {
                stage: WarmStage::Pipelines,
                done: 30,
                total: 40,
                cached: 12,
                built: 17,
                failed: 1,
            }),
            "WARM_STAGE pipelines 30/40 (cached=12 compiled=17 failed=1)"
        );
        assert_eq!(
            format_done(450, 450, 1200, 1200, 9876),
            "WARM_DONE shaders=450/450 pipelines=1200/1200 elapsed_ms=9876"
        );
    }

    #[test]
    fn empty_or_missing_catalog_dir_returns_clean_zero_work_summary() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("larp-cli-warm-empty-{}-{nonce}", std::process::id()));
        let cancel = AtomicBool::new(false);

        // Missing directory
        let lines = Mutex::new(Vec::<String>::new());
        let summary = run_in_dir(&dir, WarmOptions::default(), &cancel, &|line| {
            lines.lock().unwrap().push(line.to_owned());
        })
        .expect("missing catalog dir should return Ok");
        assert!(!summary.catalog_found);
        assert_eq!(summary.shaders_done, 0);
        assert_eq!(summary.shaders_total, 0);
        assert_eq!(summary.pipelines_done, 0);
        assert_eq!(summary.pipelines_total, 0);
        let emitted = lines.into_inner().unwrap();
        assert_eq!(emitted[0], NO_CATALOG_MESSAGE);
        assert_eq!(emitted[1], "WARM_DONE shaders=0/0 pipelines=0/0 elapsed_ms=0");

        // Existing empty directory
        std::fs::create_dir_all(&dir).unwrap();
        let lines = Mutex::new(Vec::<String>::new());
        let summary = run_in_dir(&dir, WarmOptions::default(), &cancel, &|line| {
            lines.lock().unwrap().push(line.to_owned());
        })
        .expect("empty catalog dir should return Ok");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!summary.catalog_found);
        assert_eq!(summary.shaders_done, 0);
        assert_eq!(summary.pipelines_done, 0);
        let emitted = lines.into_inner().unwrap();
        assert_eq!(emitted[0], NO_CATALOG_MESSAGE);
        assert_eq!(emitted[1], "WARM_DONE shaders=0/0 pipelines=0/0 elapsed_ms=0");
    }
}
