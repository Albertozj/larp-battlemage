//! Offline shader translation and D3D12 PSO blob warming (`larp warm`).
//!
//! Reuses the exact host D3D12 device initialization (`crate::host::host`),
//! view-limit probing (`crate::descriptor::host::probe_view_limit`), shader
//! cache (`crate::shader_cache`), PR #376 scoped blob store (`super::blobs`),
//! warm manifest (`super::manifest`), and catalog readers (`super::created`)
//! used by `larp run`, so every cached shader and PSO blob matches `larp run`
//! byte-for-byte.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::Shader;
use super::make::Pending;

/// Interval between progress callback notifications while workers run.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// Options controlling offline warming.
#[derive(Clone, Copy, Debug, Default)]
pub struct WarmOptions {
    /// Explicit worker thread count (`--jobs`), or `None` for the default
    /// matching `pipeline::make::worker_count`.
    pub jobs: Option<usize>,
    /// Skip D3D12 PSO blob compilation and only warm translated shaders.
    pub shaders_only: bool,
}

/// Which stage of offline warming a progress update describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WarmStage {
    Shaders,
    Pipelines,
}

/// A progress snapshot emitted during [`warm_offline`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WarmProgress {
    pub stage: WarmStage,
    pub done: usize,
    pub total: usize,
    pub cached: usize,
    /// Freshly translated shaders (when `stage == WarmStage::Shaders`) or
    /// freshly compiled PSO blobs (when `stage == WarmStage::Pipelines`).
    pub built: usize,
    pub failed: usize,
}

/// Summary returned by [`warm_offline`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WarmSummary {
    /// Whether either `created-shaders.bin` or `created-pipelines.bin` existed.
    pub catalog_found: bool,
    pub shaders_done: usize,
    pub shaders_total: usize,
    pub shaders_cached: usize,
    pub shaders_translated: usize,
    pub shaders_failed: usize,
    pub pipelines_done: usize,
    pub pipelines_total: usize,
    pub pipelines_cached: usize,
    pub pipelines_compiled: usize,
    pub pipelines_failed: usize,
    pub cancelled: bool,
    pub elapsed_ms: u64,
}

/// Returns whether `pipelines_dir` contains either `created-shaders.bin` or
/// `created-pipelines.bin`.
pub fn has_catalog(pipelines_dir: &Path) -> bool {
    pipelines_dir.join(super::created::SHADERS_FILE).is_file()
        || pipelines_dir.join(super::created::FILE).is_file()
}

/// Offline warm entry point: translates missing shaders into `shader_cache` and
/// compiles missing D3D12 PSO blobs into the PR #376 scoped `pipeline::blobs`
/// store.
///
/// If neither catalog file exists in `pipelines_dir`, returns immediately with
/// `catalog_found = false` without initializing D3D12.
pub fn warm_offline(
    pipelines_dir: &Path,
    options: WarmOptions,
    cancel: &AtomicBool,
    on_progress: impl Fn(WarmProgress) + Sync,
) -> Result<WarmSummary, String> {
    let began = Instant::now();
    if !has_catalog(pipelines_dir) {
        return Ok(WarmSummary {
            catalog_found: false,
            elapsed_ms: began.elapsed().as_millis() as u64,
            ..WarmSummary::default()
        });
    }

    // Read the catalog files first, resolving every pipeline's shaders to their
    // real stages so Stage 1 populates `Shader::translated` in place for Stage 2.
    let (shaders, mut pipelines, without_shader) = load_catalog(pipelines_dir)
        .map_err(|e| format!("reading pipeline catalog in {}: {e}", pipelines_dir.display()))?;
    if without_shader > 0 {
        tracing::warn!(
            without_shader,
            "warm: some listed pipelines reference shader containers missing from created-shaders.bin"
        );
    }

    // Initialize the exact host D3D12 device and translator host flags used by
    // `larp run` (wave lanes, vendor flags, no_live_quads, static sampler order,
    // PR #376 Windows adapter/driver/PIX identity, vkd3d-proton app cache).
    let Some(_host) = crate::host::host() else {
        return Err("could not initialize host D3D12 device".to_owned());
    };
    // Probe the host view heap limit identically to `larp run`.
    crate::descriptor::host::probe_view_limit();

    let jobs = options
        .jobs
        .unwrap_or_else(|| super::make::worker_count().1)
        .max(1);
    tracing::info!(
        jobs,
        shaders = shaders.len(),
        pipelines = pipelines.len(),
        shaders_only = options.shaders_only,
        "warm: starting offline warmup"
    );

    // Stage 1: Shader translation into `shader_cache`.
    let shader_stats = warm_shaders(&shaders, jobs, cancel, &on_progress);

    // Stage 2: D3D12 PSO blob compilation into PR #376 scoped `pipeline::blobs`.
    let pipeline_stats = if options.shaders_only || cancel.load(Ordering::Relaxed) {
        StageStats::default()
    } else {
        super::manifest::load();
        if super::blobs::entries_dir().is_none() {
            tracing::warn!(
                "warm: pipeline blobs are not persisted on disk (LARP_PIPELINE_BLOBS=0 or native adapter/driver identity unavailable)"
            );
        }
        // Group pipelines by their primary shader hash so state variants sharing
        // a heavy shader compile back-to-back with warm driver ISA caches.
        pipelines.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
        let stats = warm_pipelines(&pipelines, jobs, cancel, &on_progress);
        // Drain every queued blob write to disk BEFORE flushing the warm
        // manifest so the manifest never names an unwritten blob.
        super::blobs::flush_writes();
        if let Some(Err(e)) = super::manifest::flush() {
            tracing::warn!(error = %e, "warm: failed to write pipeline warm manifest");
        }
        stats
    };

    Ok(WarmSummary {
        catalog_found: true,
        shaders_done: shader_stats.done,
        shaders_total: shader_stats.total,
        shaders_cached: shader_stats.cached,
        shaders_translated: shader_stats.built,
        shaders_failed: shader_stats.failed,
        pipelines_done: pipeline_stats.done,
        pipelines_total: pipeline_stats.total,
        pipelines_cached: pipeline_stats.cached,
        pipelines_compiled: pipeline_stats.built,
        pipelines_failed: pipeline_stats.failed,
        cancelled: cancel.load(Ordering::Relaxed),
        elapsed_ms: began.elapsed().as_millis() as u64,
    })
}

enum WarmShader {
    /// Referenced by at least one pipeline in `created-pipelines.bin` (carries
    /// its real stage and caches `Translated` in memory for Stage 2).
    Resolved(Arc<Shader>),
    /// Present in `created-shaders.bin` but not referenced by any pipeline.
    Unreferenced(Arc<[u8]>),
}

#[derive(Default)]
struct StageStats {
    done: usize,
    total: usize,
    cached: usize,
    built: usize,
    failed: usize,
}

fn load_catalog(pipelines_dir: &Path) -> std::io::Result<(Vec<WarmShader>, Vec<Arc<Pending>>, u64)> {
    let shader_bytes = super::created::read_or_empty(&pipelines_dir.join(super::created::SHADERS_FILE))?;
    let (mut stored, _) = super::created::ListedShaders::new(&shader_bytes);

    let list_bytes = super::created::read_or_empty(&pipelines_dir.join(super::created::FILE))?;
    let with_variant = super::created::quads();
    let quad_all = super::make::quad_prewarm();

    let mut states = super::created::GraphicsStates::default();
    let mut seen_keys = HashSet::new();
    let mut pipelines = Vec::new();
    let mut without_shader = 0u64;

    super::created::visit_listed(&list_bytes, |listed| {
        let shaders: Option<Vec<Arc<Shader>>> = listed
            .shaders()
            .iter()
            .map(|&(stage, hash)| stored.resolve(stage, hash))
            .collect();
        let (graphics, described) = listed.graphics_cached(&mut states);
        let Some(shaders) = shaders else {
            without_shader += 1;
            return;
        };
        let base = Arc::new(Pending::new_described(shaders, graphics, described));
        if seen_keys.insert(base.key().to_owned()) {
            let add_quad = base.graphics.as_deref().is_some_and(|g| {
                with_variant.contains(base.key()) || (quad_all && g.takes_quad_mask())
            });
            if add_quad {
                let variant = Arc::new(Pending::quad_of(&base));
                if seen_keys.insert(variant.key().to_owned()) {
                    pipelines.push(variant);
                }
            }
            pipelines.push(base);
        }
    });

    let shaders = stored
        .into_warm_entries()
        .into_iter()
        .filter_map(|(resolved, raw)| match (resolved, raw) {
            (Some(shader), _) => Some(WarmShader::Resolved(shader)),
            (None, Some(bytes)) => Some(WarmShader::Unreferenced(bytes)),
            (None, None) => None,
        })
        .collect();

    Ok((shaders, pipelines, without_shader))
}

fn warm_shaders(
    shaders: &[WarmShader],
    jobs: usize,
    cancel: &AtomicBool,
    on_progress: &(impl Fn(WarmProgress) + Sync),
) -> StageStats {
    let total = shaders.len();
    let (hits_start, _misses_start) = crate::shader_cache::counts();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);

    let snapshot = || -> WarmProgress {
        let d = done.load(Ordering::Relaxed);
        let f = failed.load(Ordering::Relaxed);
        let (hits_now, _) = crate::shader_cache::counts();
        let ok = d.saturating_sub(f);
        let cached = (hits_now.saturating_sub(hits_start) as usize).min(ok);
        let translated = ok.saturating_sub(cached);
        WarmProgress {
            stage: WarmStage::Shaders,
            done: d,
            total,
            cached,
            built: translated,
            failed: f,
        }
    };

    on_progress(snapshot());
    if total == 0 {
        return StageStats::default();
    }

    let worker_count = jobs.min(total);
    let remaining = Mutex::new(worker_count);
    let finished = Condvar::new();

    std::thread::scope(|scope| {
        for i in 0..worker_count {
            let next = &next;
            let done = &done;
            let failed = &failed;
            let remaining = &remaining;
            let finished = &finished;
            let mut builder = std::thread::Builder::new().name(format!("larp-warm-sh-{i}"));
            if let Some(stack) = super::make::worker_stack() {
                builder = builder.stack_size(stack);
            }
            let spawned = builder.spawn_scoped(scope, move || {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = shaders.get(idx) else { break };
                    let ok = match item {
                        WarmShader::Resolved(shader) => shader.translated().is_some(),
                        WarmShader::Unreferenced(bytes) => crate::shader_cache::host_shader(bytes).is_ok(),
                    };
                    if !ok {
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                    done.fetch_add(1, Ordering::Relaxed);
                }
                let mut left = remaining.lock().unwrap_or_else(|e| e.into_inner());
                *left -= 1;
                if *left == 0 {
                    finished.notify_all();
                }
            });
            if spawned.is_err() {
                let mut left = remaining.lock().unwrap_or_else(|e| e.into_inner());
                *left -= 1;
                if *left == 0 {
                    finished.notify_all();
                }
            }
        }

        let mut last_done = 0usize;
        let mut left = remaining.lock().unwrap_or_else(|e| e.into_inner());
        while *left > 0 {
            let (guard, _) = finished
                .wait_timeout(left, PROGRESS_INTERVAL)
                .unwrap_or_else(|e| e.into_inner());
            left = guard;
            let snap = snapshot();
            if snap.done != last_done {
                last_done = snap.done;
                on_progress(snap);
            }
        }
    });

    let final_snap = snapshot();
    on_progress(final_snap);
    StageStats {
        done: final_snap.done,
        total: final_snap.total,
        cached: final_snap.cached,
        built: final_snap.built,
        failed: final_snap.failed,
    }
}

enum PipelineOutcome {
    Cached,
    Compiled,
    Failed,
}

fn warm_one_pipeline(p: &Pending) -> PipelineOutcome {
    if super::make::is_bad_key(p.key()) || super::make::left_out(p.shaders()).is_some() {
        return PipelineOutcome::Failed;
    }

    let expected = super::manifest::expected(p.key());
    let decision = super::manifest::warm_decision(
        super::manifest::mode(),
        true,
        expected.is_some(),
        expected.as_deref().is_some_and(super::blobs::on_disk),
    );
    if decision == super::manifest::Warm::Skip {
        return PipelineOutcome::Cached;
    }

    let (graphics, quad) = match p.base() {
        None => (p.graphics.as_deref(), false),
        Some(base) => (base.graphics.as_deref(), true),
    };

    super::make::forget_described();
    let (made, passed) = super::blobs::unless_on_disk_any(|| {
        super::host::HostPipeline::new(p.shaders(), graphics, quad)
    });
    let name = super::blobs::take_last_name();
    let checked = match (decision, expected.as_deref()) {
        (super::manifest::Warm::Verify, Some(expected)) => {
            super::manifest::verified(p.key(), expected, name.as_deref())
        }
        _ => true,
    };

    if passed {
        super::manifest::note(p.key(), name, super::samplers::take_run_own());
        return PipelineOutcome::Cached;
    }
    if let Some(pso) = made {
        super::manifest::note(p.key(), name, super::samplers::take_run_own());
        drop(pso);
        return PipelineOutcome::Compiled;
    }
    if !checked {
        super::manifest::forget(p.key());
    }
    PipelineOutcome::Failed
}

fn warm_pipelines(
    pipelines: &[Arc<Pending>],
    jobs: usize,
    cancel: &AtomicBool,
    on_progress: &(impl Fn(WarmProgress) + Sync),
) -> StageStats {
    let total = pipelines.len();
    let next = AtomicUsize::new(0);
    let cached = AtomicUsize::new(0);
    let compiled = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);

    let snapshot = || -> WarmProgress {
        let c = cached.load(Ordering::Relaxed);
        let m = compiled.load(Ordering::Relaxed);
        let f = failed.load(Ordering::Relaxed);
        let d = (c + m + f).min(total);
        WarmProgress {
            stage: WarmStage::Pipelines,
            done: d,
            total,
            cached: c,
            built: m,
            failed: f,
        }
    };

    on_progress(snapshot());
    if total == 0 {
        return StageStats::default();
    }

    let worker_count = jobs.min(total);
    let remaining = Mutex::new(worker_count);
    let finished = Condvar::new();

    std::thread::scope(|scope| {
        for i in 0..worker_count {
            let next = &next;
            let cached = &cached;
            let compiled = &compiled;
            let failed = &failed;
            let remaining = &remaining;
            let finished = &finished;
            let mut builder = std::thread::Builder::new().name(format!("larp-warm-pso-{i}"));
            if let Some(stack) = super::make::worker_stack() {
                builder = builder.stack_size(stack);
            }
            let spawned = builder.spawn_scoped(scope, move || {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(p) = pipelines.get(idx) else { break };
                    match warm_one_pipeline(p) {
                        PipelineOutcome::Cached => {
                            cached.fetch_add(1, Ordering::Relaxed);
                        }
                        PipelineOutcome::Compiled => {
                            compiled.fetch_add(1, Ordering::Relaxed);
                        }
                        PipelineOutcome::Failed => {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                let mut left = remaining.lock().unwrap_or_else(|e| e.into_inner());
                *left -= 1;
                if *left == 0 {
                    finished.notify_all();
                }
            });
            if spawned.is_err() {
                let mut left = remaining.lock().unwrap_or_else(|e| e.into_inner());
                *left -= 1;
                if *left == 0 {
                    finished.notify_all();
                }
            }
        }

        let mut last_done = 0usize;
        let mut left = remaining.lock().unwrap_or_else(|e| e.into_inner());
        while *left > 0 {
            let (guard, _) = finished
                .wait_timeout(left, PROGRESS_INTERVAL)
                .unwrap_or_else(|e| e.into_inner());
            left = guard;
            let snap = snapshot();
            if snap.done != last_done {
                last_done = snap.done;
                on_progress(snap);
            }
        }
    });

    let final_snap = snapshot();
    on_progress(final_snap);
    StageStats {
        done: final_snap.done,
        total: final_snap.total,
        cached: final_snap.cached,
        built: final_snap.built,
        failed: final_snap.failed,
    }
}

/// Groups pipelines by primary shader (`pixel` > `compute` > `mesh` > `vertex`)
/// so state variants sharing one heavy shader compile consecutively.
fn sort_key(p: &Pending) -> (&str, &str) {
    let primary = ["pixel", "compute", "mesh", "vertex"]
        .into_iter()
        .find_map(|stage| p.shaders().iter().find(|s| s.stage == stage))
        .or_else(|| p.shaders().first())
        .map_or("", |s| s.hash.as_str());
    (primary, p.key())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_empty_catalog_dir_return_clean_zero_work_summary() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("larp-warm-empty-test-{}-{nonce}", std::process::id()));

        let cancel = AtomicBool::new(false);
        let updates = AtomicUsize::new(0);

        // Non-existent directory
        assert!(!has_catalog(&root));
        let summary = warm_offline(&root, WarmOptions::default(), &cancel, |_| {
            updates.fetch_add(1, Ordering::Relaxed);
        })
        .expect("missing catalog dir should succeed cleanly");
        assert!(!summary.catalog_found);
        assert_eq!(summary.shaders_done, 0);
        assert_eq!(summary.shaders_total, 0);
        assert_eq!(summary.pipelines_done, 0);
        assert_eq!(summary.pipelines_total, 0);
        assert_eq!(updates.load(Ordering::Relaxed), 0);

        // Existing empty directory
        std::fs::create_dir_all(&root).unwrap();
        assert!(!has_catalog(&root));
        let summary = warm_offline(&root, WarmOptions::default(), &cancel, |_| {
            updates.fetch_add(1, Ordering::Relaxed);
        })
        .expect("empty catalog dir should succeed cleanly");
        let _ = std::fs::remove_dir_all(&root);
        assert!(!summary.catalog_found);
        assert_eq!(summary.shaders_done, 0);
        assert_eq!(summary.pipelines_done, 0);
        assert_eq!(updates.load(Ordering::Relaxed), 0);
    }
}
