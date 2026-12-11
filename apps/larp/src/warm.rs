//! `larp warm`: crash-resilient offline pipeline warmer.
//!
//! Supervisor mode spawns `larp warm --worker` in an isolated child process.
//! If the GPU driver compiler aborts (Intel IGC ICE / `0xc0000005`), loses the
//! device (`EXIT_DEVICE_LOST`), or hangs longer than `--timeout` seconds on a
//! single in-flight pipeline, the supervisor restarts a fresh worker process.
//! Each restarted worker automatically quarantines the offending pipeline from
//! `intel-inflight.txt` into `intel-quarantine.txt` and resumes immediately.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use larp_hle::modules::d3d12x::{shader_replace, warm};

pub fn run(
    worker: bool,
    jobs: Option<usize>,
    timeout_secs: u64,
    max_restarts: usize,
    only_hashes: Option<PathBuf>,
) -> Result<()> {
    if worker {
        return run_worker(jobs, only_hashes);
    }
    run_supervisor(jobs, timeout_secs, max_restarts, only_hashes)
}

fn run_worker(jobs: Option<usize>, only_hashes: Option<PathBuf>) -> Result<()> {
    let filter = only_hashes
        .as_deref()
        .map(warm::load_only_hashes)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let cfg = larp_core::Config::load()?;
    larp_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    shader_replace::open().map_err(anyhow::Error::msg)?;
    let stats = warm::run_worker(jobs, filter.as_ref()).map_err(anyhow::Error::msg)?;
    println!(
        "warm worker: total={} compiled={} cached={} skipped={} failed={} seconds={:.1} device_lost={}",
        stats.total,
        stats.compiled,
        stats.cached,
        stats.skipped,
        stats.failed,
        stats.seconds,
        stats.device_lost
    );
    if stats.device_lost {
        std::process::exit(warm::EXIT_DEVICE_LOST);
    }
    Ok(())
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

fn count_blobs_in_dir(blobs_dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(blobs_dir) else {
        return 0;
    };
    let mut total = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && let Ok(sub) = std::fs::read_dir(&path)
        {
            total += sub.flatten().filter(|e| e.path().is_file()).count();
        }
    }
    total
}

fn count_blobs(pipelines_dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(pipelines_dir) else {
        return 0;
    };
    let mut total = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if (name == "blobs" || name.starts_with("blobs-"))
            && entry.file_type().is_ok_and(|t| t.is_dir())
        {
            total += count_blobs_in_dir(&entry.path());
        }
    }
    total
}

fn run_supervisor(
    jobs: Option<usize>,
    timeout_secs: u64,
    max_restarts: usize,
    only_hashes: Option<PathBuf>,
) -> Result<()> {
    if let Some(ref path) = only_hashes {
        warm::load_only_hashes(path).map_err(anyhow::Error::msg)?;
    }
    let began = Instant::now();
    let cfg = larp_core::Config::load()?;
    let pipelines_dir = cfg.cache_subdir("pipelines")?;
    let inflight_path = pipelines_dir.join("intel-inflight.txt");
    let quarantine_path = pipelines_dir.join("intel-quarantine.txt");
    let exe = std::env::current_exe().context("locating current larp.exe")?;
    let initial_blobs = count_blobs(&pipelines_dir);

    eprintln!(
        "warm supervisor: cache={} initial_blobs={} timeout={}s max_restarts={}",
        pipelines_dir.display(),
        initial_blobs,
        timeout_secs,
        max_restarts
    );

    let quarantine_off = std::env::var("LARP_INTEL_QUARANTINE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"));

    let mut stalled = 0usize;
    for attempt in 1..=max_restarts.max(1) {
        let before_q = file_len(&quarantine_path);
        let before_blobs = count_blobs(&pipelines_dir);

        let mut cmd = Command::new(&exe);
        cmd.arg("warm").arg("--worker");
        if let Some(j) = jobs {
            cmd.arg("--jobs").arg(j.to_string());
        }
        if let Some(ref path) = only_hashes {
            cmd.arg("--only-hashes").arg(path);
        }
        cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());

        let mut child = cmd.spawn().with_context(|| format!("spawning {}", exe.display()))?;

        let mut last_inflight: Option<String> = None;
        let mut last_changed = Instant::now();
        let hang_limit = Duration::from_secs(timeout_secs.max(10));

        let status = loop {
            if let Some(status) = child.try_wait().context("polling warm worker")? {
                break status;
            }
            if !quarantine_off {
                let current_inflight = std::fs::read_to_string(&inflight_path)
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                if current_inflight != last_inflight {
                    last_inflight = current_inflight;
                    last_changed = Instant::now();
                } else if let Some(ref text) = last_inflight
                    && last_changed.elapsed() >= hang_limit
                {
                    eprintln!(
                        "warm supervisor: worker hung for {}s on `{text}`; terminating worker so next pass quarantines it",
                        timeout_secs
                    );
                    let _ = child.kill();
                    break child.wait().context("waiting for terminated warm worker")?;
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        };

        if status.success() {
            let final_blobs = count_blobs(&pipelines_dir);
            let elapsed = began.elapsed().as_secs_f64();
            println!(
                "warm complete: restarts={} elapsed={:.1}s blobs={} (+{})",
                attempt - 1,
                elapsed,
                final_blobs,
                final_blobs.saturating_sub(initial_blobs)
            );
            if let Ok(q) = std::fs::read_to_string(&quarantine_path) {
                let lines: Vec<&str> = q.lines().filter(|l| !l.trim().is_empty()).collect();
                println!("warm quarantine: {} entries in {}", lines.len(), quarantine_path.display());
                if lines.len() <= 100 {
                    for line in &lines {
                        println!("  {line}");
                    }
                }
            } else {
                println!("warm quarantine: 0 entries");
            }
            return Ok(());
        }

        let had_inflight = inflight_path.is_file();
        let after_q = file_len(&quarantine_path);
        let after_blobs = count_blobs(&pipelines_dir);
        if had_inflight || after_q > before_q || after_blobs > before_blobs {
            stalled = 0;
        } else {
            stalled += 1;
            if stalled >= 5 {
                bail!(
                    "warm: 5 consecutive worker failures with zero progress (last exit: {status:?}, blobs={after_blobs})"
                );
            }
        }

        eprintln!(
            "warm supervisor: worker exited ({status:?}), blobs={after_blobs} (+{}), restarting ({attempt}/{max_restarts})...",
            after_blobs.saturating_sub(before_blobs)
        );
        std::thread::sleep(Duration::from_millis(500));
    }

    bail!("warm: exceeded max_restarts ({max_restarts}) without finishing")
}
