//! Offline pipeline warmer worker (`larp warm --worker`).
//!
//! Compiles every pipeline listed in `created-pipelines.bin` into the blob
//! cache (`blobs/`) outside the game, skipping already-cached and quarantined
//! pipelines, releasing each host PSO immediately, and writing new blobs
//! synchronously so zero progress is lost if the driver compiler crashes.

use std::collections::HashSet;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use super::Shader;
use super::make::{Pending, WarmOutcome};

/// Process exit code returned by a warm worker when the D3D12 device is lost
/// (`0x887A0020` / `0x887A0005` / etc.) after recording the offending pipeline.
pub const EXIT_DEVICE_LOST: i32 = 42;

/// Summary of one warm worker pass.
pub struct WarmStats {
    pub total: usize,
    pub compiled: u64,
    pub cached: u64,
    pub skipped: u64,
    pub failed: u64,
    pub seconds: f64,
    pub device_lost: bool,
}

/// Parses newline-separated 16-hex-char Xbox shader hashes (ignoring blank lines
/// and `#` comments, case-insensitive).
pub fn parse_only_hashes(text: &str) -> Result<HashSet<String>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut hashes = HashSet::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        let tok = trimmed.to_ascii_lowercase();
        if tok.len() != 16 || !tok.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "invalid 16-hex-char shader hash on line {}: {tok:?}",
                idx + 1
            ));
        }
        hashes.insert(tok);
    }
    if hashes.is_empty() {
        return Err("no shader hashes found in --only-hashes file".to_owned());
    }
    Ok(hashes)
}

/// Loads and validates a `--only-hashes` filter file.
pub fn load_only_hashes(path: &Path) -> Result<HashSet<String>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("reading --only-hashes file {}: {e}", path.display()))?;
    parse_only_hashes(&text)
}

/// Runs one offline warming worker pass over `created-pipelines.bin`.
pub fn run_worker(jobs: Option<usize>, only_hashes: Option<&HashSet<String>>) -> Result<WarmStats, String> {
    let began = Instant::now();
    let host = crate::host::host().ok_or_else(|| "no host D3D12 device".to_owned())?;
    // Match gameplay's view-heap clamp before any shader translation so the
    // shader cache key is identical to `larp run`.
    crate::descriptor::host::probe_view_limit();
    // Recover any `intel-inflight.txt` left by a previously crashed worker.
    super::intel_guard::init();
    super::blobs::set_warm_mode(true);

    let list = super::created::list();
    if list.is_empty() {
        return Err(
            "no created-pipelines.bin found in pipeline cache directory (run the game once first)"
                .to_owned(),
        );
    }

    let bytes = super::created::container_bytes();
    let mut stored = super::created::ListedShaders::new(&bytes);
    let with_variant = super::created::quads();
    let target_sets: HashSet<String> = list
        .iter()
        .filter(|listed| with_variant.contains(&listed.key()))
        .filter_map(|listed| Some(listed.graphics()?.target_set()))
        .collect();

    // Order compute pipelines first (stable within each group), then graphics/mesh.
    let mut order: Vec<usize> = (0..list.len()).collect();
    order.sort_by_key(|&i| {
        let is_compute = list[i].shaders.iter().all(|(stage, _)| *stage == "compute");
        (!is_compute, i)
    });

    let mut matched_hashes: HashSet<String> = HashSet::new();
    let mut seen: HashSet<String> = HashSet::with_capacity(list.len());
    let mut todo: Vec<Arc<Pending>> = Vec::with_capacity(list.len());
    for i in order {
        let listed = &list[i];
        if let Some(filter) = only_hashes {
            let mut matched_any = false;
            for (_, hash) in &listed.shaders {
                if filter.contains(hash.as_str()) {
                    matched_any = true;
                    matched_hashes.insert(hash.clone());
                }
            }
            if !matched_any {
                continue;
            }
        }
        let shaders: Option<Vec<Arc<Shader>>> = listed
            .shaders
            .iter()
            .map(|(stage, hash)| stored.resolve(stage, hash))
            .collect();
        let Some(shaders) = shaders else { continue };
        let graphics = listed.graphics();
        let variant = graphics
            .as_ref()
            .is_some_and(|g| target_sets.contains(&g.target_set()));
        let p = Arc::new(Pending::new(shaders, graphics));
        if seen.insert(p.key().to_owned()) {
            if variant {
                let q = Arc::new(Pending::quad_of(&p));
                if seen.insert(q.key().to_owned()) {
                    todo.push(q);
                }
            }
            todo.push(p);
        }
    }
    if let Some(filter) = only_hashes {
        eprintln!(
            "warm: --only-hashes matched {} pipelines ({}/{} requested hashes)",
            todo.len(),
            matched_hashes.len(),
            filter.len()
        );
        if matched_hashes.len() < filter.len() {
            let mut missing: Vec<&str> = filter
                .iter()
                .filter(|h| !matched_hashes.contains(h.as_str()))
                .map(String::as_str)
                .collect();
            missing.sort_unstable();
            eprintln!("warm: --only-hashes unmatched hashes: {}", missing.join(", "));
        }
    }
    drop(stored);
    drop(bytes);

    let threads = jobs
        .unwrap_or_else(|| {
            if host.is_intel() {
                4
            } else {
                std::thread::available_parallelism().map_or(4, |n| n.get())
            }
        })
        .clamp(1, 32);

    let total = todo.len();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let compiled = AtomicU64::new(0);
    let cached = AtomicU64::new(0);
    let skipped = AtomicU64::new(0);
    let failed = AtomicU64::new(0);
    let finished = AtomicBool::new(false);

    eprintln!("warm: {total} pipelines queued across {threads} worker threads");

    std::thread::scope(|s| {
        s.spawn(|| {
            let mut last_done = usize::MAX;
            loop {
                let is_end = finished.load(Relaxed);
                let cur = done.load(Relaxed).min(total);
                if is_end || cur != last_done {
                    last_done = cur;
                    let secs = began.elapsed().as_secs_f64();
                    eprintln!(
                        "warm: {cur}/{total}  compiled={} cached={} skipped={} failed={}  ({secs:.1}s)",
                        compiled.load(Relaxed),
                        cached.load(Relaxed),
                        skipped.load(Relaxed),
                        failed.load(Relaxed),
                    );
                    let _ = std::io::stderr().flush();
                }
                if is_end {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });

        let workers: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    while !super::intel_guard::device_lost() {
                        let idx = next.fetch_add(1, Relaxed);
                        let Some(p) = todo.get(idx) else { break };
                        match p.warm() {
                            WarmOutcome::Compiled => {
                                compiled.fetch_add(1, Relaxed);
                            }
                            WarmOutcome::Cached => {
                                cached.fetch_add(1, Relaxed);
                            }
                            WarmOutcome::Skipped => {
                                skipped.fetch_add(1, Relaxed);
                            }
                            WarmOutcome::Failed => {
                                failed.fetch_add(1, Relaxed);
                            }
                        }
                        done.fetch_add(1, Relaxed);
                    }
                })
            })
            .collect();

        for w in workers {
            let _ = w.join();
        }
        finished.store(true, Relaxed);
    });

    super::blobs::flush();
    let device_lost = super::intel_guard::device_lost();
    if !device_lost {
        super::intel_guard::mark_clean_shutdown();
    }

    Ok(WarmStats {
        total,
        compiled: compiled.into_inner(),
        cached: cached.into_inner(),
        skipped: skipped.into_inner(),
        failed: failed.into_inner(),
        seconds: began.elapsed().as_secs_f64(),
        device_lost,
    })
}

#[cfg(test)]
mod diag_tests {
    use std::path::PathBuf;

    use larp_shader::emit::validator::Validator;
    use larp_shader::{Container, FourCC};

    const CRASH1_MS: &str = "0bb44737edb10f44";
    const CRASH1_PS: &str = "fffba1d9f9ca7306";
    const WORK1_MS: &str = "94e556bd891ddd88";
    const WORK1_PS: &str = "61221a3ae1846396";

    fn diag_dir() -> PathBuf {
        std::env::var_os("LARP_DIAG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"d:\Runners\larp-amd-fix-4.5.1\cache\pipelines"))
    }

    fn diag_out() -> PathBuf {
        std::env::var_os("LARP_DIAG_OUT")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(
                    r"C:\Users\Fuad\.gemini\antigravity\brain\45330c04-c44b-4844-b430-4cb352f01d08\scratch\diag",
                )
            })
    }

    fn init_host_and_lists() -> (
        &'static crate::host::Host,
        Vec<super::super::created::Listed>,
        Vec<u8>,
    ) {
        let dir = diag_dir();
        super::super::blobs::use_pipeline_cache(dir);
        let host = crate::host::host().expect("host D3D12 device");
        crate::descriptor::host::probe_view_limit();
        let list = super::super::created::list();
        let bytes = super::super::created::container_bytes();
        (host, list, bytes)
    }

    fn psv_summary(dxil: &[u8]) -> String {
        let Ok(c) = Container::parse(dxil) else {
            return "invalid-dxbc".to_owned();
        };
        let Some(psv) = c.part(FourCC(*b"PSV0")).map(|p| p.data) else {
            return "no-PSV0".to_owned();
        };
        if psv.len() < 4 + 48 {
            return format!("short-PSV0({})", psv.len());
        }
        let info = &psv[4..52];
        let u32_at = |o: usize| u32::from_le_bytes(info[o..o + 4].try_into().unwrap());
        let u16_at = |o: usize| u16::from_le_bytes(info[o..o + 2].try_into().unwrap());
        let shared = u32_at(0);
        let max_v = u16_at(12);
        let max_p = u16_at(14);
        let wave_min = u32_at(16);
        let wave_max = u32_at(20);
        let stage = info[24];
        let prim_vecs = info[26];
        let in_els = info[28];
        let out_els = info[29];
        let prim_els = info[30];
        let in_vecs = info[31];
        let out_vecs = info[32];
        let t0 = u32_at(36);
        format!(
            "stage={stage} shared={shared} max_v={max_v} max_p={max_p} wave=({wave_min},{wave_max}) threads={t0} in={in_els}/{in_vecs}v out={out_els}/{out_vecs}v prim={prim_els}/{prim_vecs}v"
        )
    }

    fn find_pair(
        list: &[super::super::created::Listed],
        ms_hash: &str,
        ps_hash: &str,
    ) -> super::super::host::GraphicsState {
        let found = list
            .iter()
            .find(|l| {
                l.shaders.iter().any(|(s, h)| *s == "mesh" && h == ms_hash)
                    && l.shaders.iter().any(|(s, h)| *s == "pixel" && h == ps_hash)
            })
            .unwrap_or_else(|| panic!("pipeline [{ms_hash}, {ps_hash}] not found in created-pipelines.bin"));
        *found.graphics().expect("graphics state for mesh+pixel")
    }

    #[test]
    #[ignore = "offline diag: inspects crashing vs working mesh+pixel DXIL"]
    fn diag_1_inspect_and_validate() {
        let (_host, list, bytes) = init_host_and_lists();
        let mut stored = super::super::created::ListedShaders::new(&bytes);
        let mut validator = Validator::load(Validator::default_path().as_deref())
            .expect("load dxil.dll validator");

        let targets: &[(&str, &str, &str)] = &[
            ("CRASH_MS", "mesh", CRASH1_MS),
            ("CRASH_MS", "mesh", "ba90043bfe5dd0e0"),
            ("CRASH_MS", "mesh", "e2bfb4680f41ceec"),
            ("CRASH_PS", "pixel", CRASH1_PS),
            ("CRASH_PS", "pixel", "3c62430c3db42328"),
            ("CRASH_PS", "pixel", "32ecd968076143af"),
            ("CRASH_PS", "pixel", "a268574d5bed72bc"),
            ("CRASH_PS", "pixel", "267f19371ed172d2"),
            ("CRASH_PS", "pixel", "6821bf15149e85b5"),
            ("CRASH_PS", "pixel", "1ed90cf229c8dd50"),
            ("CRASH_PS", "pixel", "133b3fdf1892290a"),
            ("CRASH_PS", "pixel", "40fd76696a3b392f"),
            ("WORK_MS", "mesh", WORK1_MS),
            ("WORK_MS", "mesh", "5baf690caa9fffd7"),
            ("WORK_PS", "pixel", WORK1_PS),
            ("WORK_PS", "pixel", "f7ba36fc1a64edfe"),
        ];

        let out_dir = diag_out();
        let _ = std::fs::create_dir_all(&out_dir);

        for &(tag, stage, hash) in targets {
            let Some(shader) = stored.resolve(stage, hash) else {
                println!("{tag} {stage} {hash}: NOT FOUND in created-shaders.bin");
                continue;
            };
            let kills = larp_shader::emit::live_quad_kills(&shader.container);
            match larp_shader::emit::translate(&shader.container) {
                Ok(mut host_sh) => {
                    let lq = larp_shader::emit::live_quads_lowered();
                    let val = match validator.validate(&mut host_sh.dxil) {
                        Ok(()) => "VALID".to_owned(),
                        Err(e) => format!("INVALID: {e}"),
                    };
                    let mesh_info = if stage == "mesh" {
                        format!(" mesh_out={:?}", super::super::host::mesh_output_info_for_diag(&host_sh.dxil))
                    } else {
                        String::new()
                    };
                    println!(
                        "{tag} {stage} {hash}: dxil={}B kills={kills} lq={lq:?} half={} {}{} val={val}",
                        host_sh.dxil.len(),
                        host_sh.half_accesses,
                        psv_summary(&host_sh.dxil),
                        mesh_info
                    );
                    if hash == CRASH1_MS {
                        let _ = std::fs::write(out_dir.join("crash1_ms.dxil"), &host_sh.dxil);
                    } else if hash == CRASH1_PS {
                        let _ = std::fs::write(out_dir.join("crash1_ps.dxil"), &host_sh.dxil);
                        if let Ok(mut nq) = larp_shader::emit::translate_leaving_at_kills(&shader.container) {
                            let nq_val = validator.validate(&mut nq.dxil);
                            println!("  crash1_ps no_live_quads: dxil={}B val={nq_val:?}", nq.dxil.len());
                            let _ = std::fs::write(out_dir.join("crash1_ps_nolivequad.dxil"), &nq.dxil);
                        }
                    } else if hash == WORK1_MS {
                        let _ = std::fs::write(out_dir.join("work1_ms.dxil"), &host_sh.dxil);
                    } else if hash == WORK1_PS {
                        let _ = std::fs::write(out_dir.join("work1_ps.dxil"), &host_sh.dxil);
                    }
                }
                Err(e) => {
                    println!("{tag} {stage} {hash}: TRANSLATE ERR: {e}");
                }
            }
        }

        let g_crash = find_pair(&list, CRASH1_MS, CRASH1_PS);
        let g_work = find_pair(&list, WORK1_MS, WORK1_PS);
        println!("CRASH1 GraphicsState: {}", g_crash.describe());
        println!("WORK1  GraphicsState: {}", g_work.describe());
    }

    #[test]
    #[ignore = "offline diag: compiles crashing MS alone (null PS)"]
    fn diag_2_ab_mesh_only() {
        let (host, list, bytes) = init_host_and_lists();
        let mut stored = super::super::created::ListedShaders::new(&bytes);
        let g = find_pair(&list, CRASH1_MS, CRASH1_PS);
        let ms_sh = stored.resolve("mesh", CRASH1_MS).expect("ms");
        let ms = larp_shader::emit::translate(&ms_sh.container).expect("translate ms");
        let res = super::super::host::raw_mesh_pso_for_diag(host, &ms, None, &g);
        host.log_messages();
        println!("diag_2_ab_mesh_only (MS={CRASH1_MS}, PS=None): {:?}", res.as_ref().map(|_| "OK"));
    }

    #[test]
    #[ignore = "offline diag: compiles crashing MS+PS baseline"]
    fn diag_3_ab_crash_pair_baseline() {
        let (host, list, bytes) = init_host_and_lists();
        let mut stored = super::super::created::ListedShaders::new(&bytes);
        let g = find_pair(&list, CRASH1_MS, CRASH1_PS);
        let ms_sh = stored.resolve("mesh", CRASH1_MS).expect("ms");
        let ps_sh = stored.resolve("pixel", CRASH1_PS).expect("ps");
        let ms = larp_shader::emit::translate(&ms_sh.container).expect("translate ms");
        let ps = larp_shader::emit::translate(&ps_sh.container).expect("translate ps");
        let res = super::super::host::raw_mesh_pso_for_diag(host, &ms, Some(&ps), &g);
        host.log_messages();
        println!(
            "diag_3_ab_crash_pair_baseline (MS={CRASH1_MS}, PS={CRASH1_PS}, opt={:#x}): {:?}",
            larp_shader::emit::shader_opt(),
            res.as_ref().map(|_| "OK")
        );
    }

    #[test]
    #[ignore = "offline diag: compiles crashing MS + PS translated leaving at kills"]
    fn diag_4_ab_no_live_quads() {
        let (host, list, bytes) = init_host_and_lists();
        let mut stored = super::super::created::ListedShaders::new(&bytes);
        let g = find_pair(&list, CRASH1_MS, CRASH1_PS);
        let ms_sh = stored.resolve("mesh", CRASH1_MS).expect("ms");
        let ps_sh = stored.resolve("pixel", CRASH1_PS).expect("ps");
        let ms = larp_shader::emit::translate(&ms_sh.container).expect("translate ms");
        let ps = larp_shader::emit::translate_leaving_at_kills(&ps_sh.container).expect("translate ps no_live_quads");
        let res = super::super::host::raw_mesh_pso_for_diag(host, &ms, Some(&ps), &g);
        host.log_messages();
        println!(
            "diag_4_ab_no_live_quads (MS={CRASH1_MS}, PS={CRASH1_PS} no_live_quads): {:?}",
            res.as_ref().map(|_| "OK")
        );
    }

    #[test]
    #[ignore = "offline diag: compiles working MS + crashing PS"]
    fn diag_5_ab_working_ms_with_crashing_ps() {
        let (host, list, bytes) = init_host_and_lists();
        let mut stored = super::super::created::ListedShaders::new(&bytes);
        let g = find_pair(&list, CRASH1_MS, CRASH1_PS);
        let ms_sh = stored.resolve("mesh", WORK1_MS).expect("ms");
        let ps_sh = stored.resolve("pixel", CRASH1_PS).expect("ps");
        let ms = larp_shader::emit::translate(&ms_sh.container).expect("translate ms");
        let ps = larp_shader::emit::translate(&ps_sh.container).expect("translate ps");
        let res = super::super::host::raw_mesh_pso_for_diag(host, &ms, Some(&ps), &g);
        host.log_messages();
        println!(
            "diag_5_ab_working_ms_with_crashing_ps (MS={WORK1_MS}, PS={CRASH1_PS}): {:?}",
            res.as_ref().map(|_| "OK")
        );
    }

    #[test]
    #[ignore = "offline diag: compiles crashing MS + working PS"]
    fn diag_6_ab_crashing_ms_with_working_ps() {
        let (host, list, bytes) = init_host_and_lists();
        let mut stored = super::super::created::ListedShaders::new(&bytes);
        let g = find_pair(&list, WORK1_MS, WORK1_PS);
        let ms_sh = stored.resolve("mesh", CRASH1_MS).expect("ms");
        let ps_sh = stored.resolve("pixel", WORK1_PS).expect("ps");
        let ms = larp_shader::emit::translate(&ms_sh.container).expect("translate ms");
        let ps = larp_shader::emit::translate(&ps_sh.container).expect("translate ps");
        let res = super::super::host::raw_mesh_pso_for_diag(host, &ms, Some(&ps), &g);
        host.log_messages();
        println!(
            "diag_6_ab_crashing_ms_with_working_ps (MS={CRASH1_MS}, PS={WORK1_PS}): {:?}",
            res.as_ref().map(|_| "OK")
        );
    }

    fn psv_out_els(dxil: &[u8]) -> Option<u8> {
        let c = Container::parse(dxil).ok()?;
        let psv = c.part(FourCC(*b"PSV0")).map(|p| p.data)?;
        if psv.len() < 4 + 48 {
            return None;
        }
        Some(psv[4 + 29])
    }

    #[test]
    #[ignore = "offline diag: probes out > 0 live-quad pixel pipelines from drawn-pipelines.txt on B580"]
    fn diag_7_probe_out_gt_zero_live_quads() {
        use std::collections::{HashMap, HashSet};
        use std::io::Write;

        let dir = diag_dir();
        let host = crate::host::host().expect("host D3D12 device");
        crate::descriptor::host::probe_view_limit();

        println!(
            "adapter={:?} ids={:?} LARP_NO_LIVE_QUADS={:?} key={:?}",
            host.adapter_name(),
            host.adapter_ids(),
            std::env::var("LARP_NO_LIVE_QUADS").ok(),
            larp_shader::emit::no_live_quads_key(),
        );

        let list = super::super::created::list_from_dir_for_diag(&dir);
        let bytes = std::fs::read(dir.join("created-shaders.bin")).expect("read created-shaders.bin");
        let drawn_text = std::fs::read_to_string(dir.join("drawn-pipelines.txt")).expect("read drawn-pipelines.txt");
        let drawn_keys: HashSet<String> = drawn_text
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .map(str::to_owned)
            .collect();
        let mut stored = super::super::created::ListedShaders::new(&bytes);

        // First pass: check cheap `live_quad_kills` per unique pixel shader, then filter to `drawn_keys`
        // BEFORE calling `translate` so we only translate drawn live-quad candidates.
        let mut ps_has_kills: HashMap<String, usize> = HashMap::new();
        for l in &list {
            let Some((_, ps_hash)) = l.shaders.iter().find(|(s, _)| *s == "pixel") else { continue };
            if ps_has_kills.contains_key(ps_hash) {
                continue;
            }
            let kills = stored
                .resolve("pixel", ps_hash)
                .map_or(0, |sh| larp_shader::emit::live_quad_kills(&sh.container));
            ps_has_kills.insert(ps_hash.clone(), kills);
        }

        let mut drawn_candidates: Vec<(&super::super::created::Listed, String, usize)> = Vec::new();
        for l in &list {
            let Some((_, ps_hash)) = l.shaders.iter().find(|(s, _)| *s == "pixel") else { continue };
            let kills = ps_has_kills.get(ps_hash).copied().unwrap_or(0);
            if kills == 0 {
                continue;
            }
            if drawn_keys.contains(&l.key()) {
                drawn_candidates.push((l, ps_hash.clone(), kills));
            }
        }
        println!(
            "list={} drawn_keys={} drawn_candidates_with_live_quad_kills={}",
            list.len(),
            drawn_keys.len(),
            drawn_candidates.len()
        );
        let _ = std::io::stdout().flush();

        struct PsInfo {
            host_sh: larp_shader::emit::HostShader,
            kills: usize,
            lq: [u32; 2],
            psv_out: u8,
        }
        let mut ps_cache: HashMap<String, Option<PsInfo>> = HashMap::new();
        for (_, ps_hash, kills) in &drawn_candidates {
            if ps_cache.contains_key(ps_hash) {
                continue;
            }
            let info = stored.resolve("pixel", ps_hash).and_then(|sh| {
                let host_sh = larp_shader::emit::translate(&sh.container).ok()?;
                let lq = larp_shader::emit::live_quads_lowered();
                if lq[0] + lq[1] == 0 {
                    return None;
                }
                let psv_out = psv_out_els(&host_sh.dxil).unwrap_or(0);
                Some(PsInfo { host_sh, kills: *kills, lq, psv_out })
            });
            ps_cache.insert(ps_hash.clone(), info);
        }

        struct Candidate {
            is_mesh: bool,
            stage0_stage: &'static str,
            stage0_hash: String,
            ps_hash: String,
            rt: u32,
            psv_out: u8,
            kills: usize,
            lq: [u32; 2],
            g: Box<super::super::host::GraphicsState>,
        }

        let [mut drawn_lq_total, mut drawn_out0, mut drawn_out_gt0] = [0usize; 3];
        let [mut drawn_mesh_out0, mut drawn_mesh_out_gt0] = [0usize; 2];
        let [mut drawn_vs_out0, mut drawn_vs_out_gt0] = [0usize; 2];
        let mut ps_out0: HashSet<String> = HashSet::new();
        let mut ps_out_gt0: HashSet<String> = HashSet::new();
        let mut out_gt0_candidates: Vec<Candidate> = Vec::new();
        let mut skipped_non_simple = 0usize;

        for (l, ps_hash, _) in &drawn_candidates {
            let Some(Some(ps_info)) = ps_cache.get(ps_hash) else { continue };
            let Some(g) = l.graphics() else { continue };
            let rt = g.targets.NumRenderTargets;
            let psv_out = ps_info.psv_out;
            let is_out_gt0 = psv_out > 0 || rt > 0;

            let mesh = l.shaders.iter().find(|(s, _)| *s == "mesh");
            let vert = l.shaders.iter().find(|(s, _)| *s == "vertex");
            let (is_mesh, stage0_stage, stage0_hash) = match (mesh, vert) {
                (Some((_, h)), _) => (true, "mesh", h.clone()),
                (None, Some((_, h))) => (false, "vertex", h.clone()),
                _ => {
                    skipped_non_simple += 1;
                    continue;
                }
            };

            drawn_lq_total += 1;
            if is_out_gt0 {
                drawn_out_gt0 += 1;
                if is_mesh { drawn_mesh_out_gt0 += 1; } else { drawn_vs_out_gt0 += 1; }
                ps_out_gt0.insert(ps_hash.clone());
                out_gt0_candidates.push(Candidate {
                    is_mesh,
                    stage0_stage,
                    stage0_hash,
                    ps_hash: ps_hash.clone(),
                    rt,
                    psv_out,
                    kills: ps_info.kills,
                    lq: ps_info.lq,
                    g,
                });
            } else {
                drawn_out0 += 1;
                if is_mesh { drawn_mesh_out0 += 1; } else { drawn_vs_out0 += 1; }
                ps_out0.insert(ps_hash.clone());
            }
        }

        println!(
            "drawn-pipelines.txt live-quad tally: total={drawn_lq_total} (skipped_other={skipped_non_simple}) | out==0: {drawn_out0} (mesh={drawn_mesh_out0}, vs={drawn_vs_out0}, unique_ps={}) | out>0: {drawn_out_gt0} (mesh={drawn_mesh_out_gt0}, vs={drawn_vs_out_gt0}, unique_ps={})",
            ps_out0.len(),
            ps_out_gt0.len()
        );

        // Select one representative per unique (is_mesh, ps_hash) first, then extra distinct (stage0, ps) pairs up to limit.
        let limit: usize = std::env::var("LARP_PROBE_LIMIT")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(80);
        let skip: usize = std::env::var("LARP_PROBE_SKIP")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);

        let mut selected: Vec<usize> = Vec::new();
        let mut seen_kind_ps: HashSet<(bool, String)> = HashSet::new();
        let mut seen_pair: HashSet<(bool, String, String)> = HashSet::new();
        for (idx, c) in out_gt0_candidates.iter().enumerate() {
            if seen_kind_ps.insert((c.is_mesh, c.ps_hash.clone())) {
                seen_pair.insert((c.is_mesh, c.stage0_hash.clone(), c.ps_hash.clone()));
                selected.push(idx);
            }
        }
        for (idx, c) in out_gt0_candidates.iter().enumerate() {
            if selected.len() >= limit {
                break;
            }
            if seen_pair.insert((c.is_mesh, c.stage0_hash.clone(), c.ps_hash.clone())) {
                selected.push(idx);
            }
        }
        selected.truncate(limit);

        println!(
            "selected batch size={} (unique_kind_ps={}, skip={}, limit={})",
            selected.len(),
            seen_kind_ps.len(),
            skip,
            limit
        );
        let _ = std::io::stdout().flush();

        let mut stage0_cache: HashMap<(&'static str, String), Option<larp_shader::emit::HostShader>> = HashMap::new();
        let [mut ok_mesh, mut ok_vs, mut err_mesh, mut err_vs, mut translate_err] = [0usize; 5];
        let mut failed_hashes: Vec<String> = Vec::new();

        for (n, &idx) in selected.iter().enumerate().skip(skip) {
            let c = &out_gt0_candidates[idx];
            let ps_info = ps_cache.get(&c.ps_hash).and_then(|o| o.as_ref()).unwrap();
            let s0 = stage0_cache
                .entry((c.stage0_stage, c.stage0_hash.clone()))
                .or_insert_with(|| {
                    stored
                        .resolve(c.stage0_stage, &c.stage0_hash)
                        .and_then(|sh| larp_shader::emit::translate(&sh.container).ok())
                })
                .as_ref();
            let Some(s0_sh) = s0 else {
                translate_err += 1;
                println!(
                    "[{}/{n}] SKIP translate_err kind={} {}={} ps={}",
                    selected.len(),
                    if c.is_mesh { "mesh" } else { "graphics" },
                    c.stage0_stage,
                    c.stage0_hash,
                    c.ps_hash
                );
                continue;
            };
            let kind_str = if c.is_mesh { "mesh" } else { "graphics" };
            print!(
                "[{}/{}] PROBE kind={kind_str} rt={} psv_out={} {}={} ps={} kills={} lq={:?} ... ",
                n + 1,
                selected.len(),
                c.rt,
                c.psv_out,
                c.stage0_stage,
                c.stage0_hash,
                c.ps_hash,
                c.kills,
                c.lq,
            );
            let _ = std::io::stdout().flush();

            let began = std::time::Instant::now();
            let res = if c.is_mesh {
                super::super::host::raw_mesh_pso_for_diag(host, s0_sh, Some(&ps_info.host_sh), &c.g)
            } else {
                super::super::host::raw_graphics_pso_for_diag(host, s0_sh, Some(&ps_info.host_sh), &c.g)
            };
            let ms = began.elapsed().as_secs_f64() * 1e3;
            match res {
                Ok(pso) => {
                    drop(pso);
                    if c.is_mesh { ok_mesh += 1; } else { ok_vs += 1; }
                    println!("OK ({ms:.1} ms)");
                }
                Err(e) => {
                    host.log_messages();
                    if c.is_mesh { err_mesh += 1; } else { err_vs += 1; }
                    failed_hashes.push(format!("{kind_str}:{}:{}", c.stage0_hash, c.ps_hash));
                    println!("ERR ({ms:.1} ms): {e}");
                }
            }
            let _ = std::io::stdout().flush();
        }

        println!(
            "PROBE SUMMARY: ok_mesh={ok_mesh} ok_vs={ok_vs} err_mesh={err_mesh} err_vs={err_vs} translate_err={translate_err} failed={failed_hashes:?}"
        );
    }

    #[test]
    #[ignore = "offline diag: validates and compiles Wave16 compute shaders from dispatched-pipelines.txt on B580"]
    fn diag_8_probe_wave16_compute() {
        use std::collections::HashSet;
        use std::io::Write;

        let dir = diag_dir();
        let host = crate::host::host().expect("host D3D12 device");
        crate::descriptor::host::probe_view_limit();

        println!(
            "adapter={:?} ids={:?} intel_wave16_key={}",
            host.adapter_name(),
            host.adapter_ids(),
            larp_shader::emit::intel_wave16_key(),
        );

        let list = super::super::created::list_from_dir_for_diag(&dir);
        let bytes = std::fs::read(dir.join("created-shaders.bin")).expect("read created-shaders.bin");
        let dispatched_keys: HashSet<String> = std::fs::read_to_string(dir.join("dispatched-pipelines.txt"))
            .ok()
            .map(|text| {
                text.lines()
                    .filter_map(|l| l.split_whitespace().next())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut stored = super::super::created::ListedShaders::new(&bytes);
        let mut validator = Validator::load(Validator::default_path().as_deref())
            .expect("load dxil.dll validator");

        let limit: usize = std::env::var("LARP_PROBE_LIMIT")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(30);

        let mut seen_cs: HashSet<String> = HashSet::new();
        let [mut total_cs, mut wave16_cs, mut ok, mut val_err, mut pso_err, mut translate_err] = [0usize; 6];
        let mut failed: Vec<String> = Vec::new();

        for l in &list {
            if !dispatched_keys.is_empty() && !dispatched_keys.contains(&l.key()) {
                continue;
            }
            let Some((_, cs_hash)) = l.shaders.iter().find(|(s, _)| *s == "compute") else {
                continue;
            };
            if !seen_cs.insert(cs_hash.clone()) {
                continue;
            }
            total_cs += 1;
            let Some(sh) = stored.resolve("compute", cs_hash) else {
                continue;
            };
            let mut host_sh = match larp_shader::emit::translate(&sh.container) {
                Ok(s) => s,
                Err(_) => {
                    translate_err += 1;
                    continue;
                }
            };
            let Ok(c) = Container::parse(&host_sh.dxil) else { continue };
            let Some(psv) = c.part(FourCC(*b"PSV0")).map(|p| p.data) else { continue };
            if psv.len() < 4 + 48 {
                continue;
            }
            let wave_min = u32::from_le_bytes(psv[4 + 16..4 + 20].try_into().unwrap());
            let wave_max = u32::from_le_bytes(psv[4 + 20..4 + 24].try_into().unwrap());
            if (wave_min, wave_max) != (16, 16) {
                continue;
            }
            wave16_cs += 1;
            print!("[{wave16_cs}/{limit}] PROBE compute={cs_hash} dxil={}B ... ", host_sh.dxil.len());
            let _ = std::io::stdout().flush();

            if let Err(e) = validator.validate(&mut host_sh.dxil) {
                val_err += 1;
                failed.push(format!("val:{cs_hash}:{e}"));
                println!("VAL ERR: {e}");
            } else {
                let began = std::time::Instant::now();
                match super::super::host::raw_compute_pso_for_diag(host, &host_sh) {
                    Ok(pso) => {
                        drop(pso);
                        ok += 1;
                        println!("OK ({:.1} ms)", began.elapsed().as_secs_f64() * 1e3);
                    }
                    Err(e) => {
                        host.log_messages();
                        pso_err += 1;
                        failed.push(format!("pso:{cs_hash}:{e}"));
                        println!("PSO ERR: {e}");
                    }
                }
            }
            let _ = std::io::stdout().flush();
            if wave16_cs >= limit {
                break;
            }
        }

        println!(
            "WAVE16 SUMMARY: dispatched_cs_seen={total_cs} wave16_probed={wave16_cs} ok={ok} val_err={val_err} pso_err={pso_err} translate_err={translate_err} failed={failed:?}"
        );
        assert!(wave16_cs > 0, "expected at least one Wave16 compute shader to be probed");
        assert_eq!(val_err + pso_err, 0, "Wave16 compute probe had failures: {failed:?}");
    }

    #[test]
    #[ignore = "offline diag: compares native_f16 off vs on for 3 hot Prison shaders"]
    fn diag_native_f16_prison_shaders() {
        const TARGETS: &[&str] = &["f8425d3c03df62a0", "e4576c6eca0f8ce3", "0709e8356abd9082"];
        let path = diag_dir().join("created-shaders.bin");
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let mut stored = super::super::created::ListedShaders::new(&bytes);
        let mut validator = Validator::load(Validator::default_path().as_deref())
            .expect("load dxil.dll validator");
        let dxc = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\dxc.exe");
        assert!(dxc.exists(), "dxc.exe not found at {}", dxc.display());

        let prev_intel = larp_shader::emit::host_is_intel();
        let prev_native_f16 = larp_shader::emit::native_f16_enabled();
        larp_shader::emit::set_host_amd(false);
        larp_shader::emit::set_host_intel(true);
        larp_shader::emit::set_host_max_wave(32);

        let dump_stats = |dxil: &[u8], tag: &str| -> (usize, usize, usize) {
            let tmp = std::env::temp_dir().join(format!("larp_prison_{tag}.dxil"));
            std::fs::write(&tmp, dxil).expect("write temp dxil");
            let out = std::process::Command::new(dxc)
                .arg("-dumpbin")
                .arg(&tmp)
                .output()
                .expect("run dxc -dumpbin");
            let _ = std::fs::remove_file(&tmp);
            assert!(out.status.success(), "dxc -dumpbin failed for {tag}");
            let text = String::from_utf8_lossy(&out.stdout);
            let total_lines = text.lines().count();
            let mut in_main = false;
            let mut main_lines = 0usize;
            let mut fptrunc_count = 0usize;
            for line in text.lines() {
                if line.starts_with("define void @main()") {
                    in_main = true;
                    continue;
                }
                if in_main {
                    if line.trim() == "}" {
                        in_main = false;
                        continue;
                    }
                    if !line.trim().is_empty() {
                        main_lines += 1;
                    }
                    if line.contains("fptrunc float") {
                        fptrunc_count += 1;
                    }
                }
            }
            (total_lines, main_lines, fptrunc_count)
        };

        for &hash in TARGETS {
            let shader = ["compute", "pixel", "mesh", "vertex", "geometry"]
                .into_iter()
                .find_map(|st| stored.resolve(st, hash))
                .unwrap_or_else(|| panic!("shader {hash} not found in {}", path.display()));

            larp_shader::emit::set_host_native_f16(false);
            let mut off = larp_shader::emit::translate(&shader.container)
                .unwrap_or_else(|e| panic!("translate off {hash}: {e}"));
            let off_val = validator.validate(&mut off.dxil);
            let (off_total, off_main, off_fptrunc) = dump_stats(&off.dxil, &format!("{hash}_off"));

            larp_shader::emit::set_host_native_f16(true);
            let mut on = larp_shader::emit::translate(&shader.container)
                .unwrap_or_else(|e| panic!("translate on {hash}: {e}"));
            let on_val = validator.validate(&mut on.dxil);
            let (on_total, on_main, on_fptrunc) = dump_stats(&on.dxil, &format!("{hash}_on"));

            println!(
                "PRISON {hash} ({:?}): off={}B main_ir={} total={} fptrunc={} val={:?} | on={}B main_ir={} total={} fptrunc={} val={:?}",
                on.stage,
                off.dxil.len(),
                off_main,
                off_total,
                off_fptrunc,
                off_val,
                on.dxil.len(),
                on_main,
                on_total,
                on_fptrunc,
                on_val
            );
            assert!(off_val.is_ok(), "off {hash} failed dxil.dll validation: {off_val:?}");
            assert!(on_val.is_ok(), "on {hash} failed dxil.dll validation: {on_val:?}");
        }

        larp_shader::emit::set_host_native_f16(prev_native_f16);
        larp_shader::emit::set_host_intel(prev_intel);
    }
}

#[cfg(test)]
mod unit_tests {
    use super::parse_only_hashes;

    #[test]
    fn parse_only_hashes_accepts_comments_blanks_bom_and_case() {
        let input = "\u{feff}\n# header comment\n  4A05640EC16718AD  \n\n5b6eed17c131f881 # inline comment\n098fc28e44347a00\nf8425d3c03df62a0\n4a05640ec16718ad\n";
        let got = parse_only_hashes(input).expect("valid hash list");
        assert_eq!(got.len(), 4);
        assert!(got.contains("4a05640ec16718ad"));
        assert!(got.contains("5b6eed17c131f881"));
        assert!(got.contains("098fc28e44347a00"));
        assert!(got.contains("f8425d3c03df62a0"));
    }

    #[test]
    fn parse_only_hashes_rejects_empty_and_malformed() {
        assert!(parse_only_hashes("").is_err());
        assert!(parse_only_hashes("# only comments\n   \n").is_err());
        assert!(parse_only_hashes("4a05640ec16718a\n").is_err());
        assert!(parse_only_hashes("4a05640ec16718az\n").is_err());
    }

    #[test]
    fn blobs_name_isolates_distinct_dxil_code() {
        let wave32 = super::super::blobs::name("compute", b"root", &[b"wave32"], "");
        let wave16 = super::super::blobs::name("compute", b"root", &[b"wave16"], "");
        assert_eq!(wave32.len(), 32);
        assert_eq!(wave16.len(), 32);
        assert_ne!(wave32, wave16);
    }
}
