//! Compiled host pipelines kept on disk, one cached blob each.
//!
//! Each host pipeline's own cache, `GetCachedBlob`, is kept in a file of
//! its own, named by a hash of all that its host description holds
//! ([`name`]: kind, root signature, the translated shaders' code, which
//! changes when a translation does, and the graphics state), and handed
//! back at creation as `D3D12_CACHED_PIPELINE_STATE`. A pipeline is
//! written once, when it is made, and nothing written is written again.
//!
//! The host's pipeline library, which this replaced, is written whole at
//! every save: 5.35 GB with the pipelines of earlier translations in it,
//! over 79 s under Proton, and a run that ended before a save did lost all
//! it had compiled (two runs compiled the same 2,500 one after
//! the other).
//!
//! - An entry is `blobs/<first two hex digits>/<the rest>` beside the
//!   library's file: a header of ours (a tag, the blob's length and a hash
//!   of it), then the host's blob. A file that is short, of another tag or
//!   whose hash does not match is counted as damaged and taken as absent.
//! - Entries are written once, by one writer thread below normal priority
//!   fed by a channel, to a temporary name and renamed when complete: a
//!   file under an entry's name is always whole. The one lock shared with
//!   creation is the map of blobs still queued, held for a lookup, an
//!   insert or a removal and never over a disk call. What the queue holds
//!   when the process is killed is lost and compiled again by the next run.
//! - The host refuses a blob of another adapter, driver or vkd3d-proton
//!   build (`D3D12_ERROR_ADAPTER_NOT_FOUND`, `D3D12_ERROR_DRIVER_VERSION_MISMATCH`,
//!   also for a blob it finds damaged) or of another description
//!   (`E_INVALIDARG`): vkd3d-proton's `d3d12_cached_pipeline_state_validate`.
//!   The pipeline is then created without it, the code counted, and the
//!   entry replaced.
//!   Under vkd3d-proton each such host has a folder of its own
//!   ([`vkd3d_host`]), so only a blob it finds damaged is refused there.
//! - Under vkd3d-proton a pipeline made without a library has a
//!   `VkPipelineCache` of its own, and its blob holds that cache's data and
//!   the pipeline's SPIR-V, while vkd3d-proton keeps no cache of its own
//!   ([`prepare_host`]); with its own cache a blob holds no driver data.
//! - The list of the title's creations (`created`) is appended to by the
//!   writer (at most every 20 s, from the sweep), and at the end.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

/// The cache's folder for pipelines: the entries in `blobs/` under it, the
/// lists of the title's creations (`super::created`) beside them.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps compiled pipelines and the lists of the title's creations in
/// `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder they are kept in, if any.
pub(crate) fn dir() -> Option<&'static PathBuf> {
    DIR.get()
}

/// The entries' folder: one of its own with the GPU capture library in
/// the process, which the host takes no other run's pipelines with
/// (`crate::pix`), under vkd3d-proton one for each host the blobs are
/// made for ([`vkd3d_host`]), and on Windows one scoped by adapter and
/// driver version (adopting a matching legacy `blobs/` cache in place).
fn entries() -> Option<PathBuf> {
    static ENTRIES: OnceLock<PathBuf> = OnceLock::new();
    if let Some(dir) = ENTRIES.get() {
        return Some(dir.clone());
    }
    let dir = DIR.get()?;
    if crate::pix::capturing() {
        return Some(ENTRIES.get_or_init(|| dir.join("blobs-pix")).clone());
    }
    if crate::host::on_wine() {
        return Some(
            ENTRIES
                .get_or_init(|| match vkd3d_host() {
                    Some(host) => dir.join(format!("blobs-{host}")),
                    None => dir.join("blobs"),
                })
                .clone(),
        );
    }
    let Some(win) = windows_host() else {
        return Some(dir.join("blobs"));
    };
    Some(ENTRIES.get_or_init(|| resolve_windows_entries(dir, &win)).clone())
}

const INTEL_VENDOR: u32 = 0x8086;
const DRIVER_MARKER: &str = ".driver";
// Intel D3D12 GetCachedBlob() payload starts at file offset `HEADER` (0x20):
// payload +0x10 (file +0x30) holds the u64 LE driver build (e.g. 9175 = 0x23d7),
// payload +0x24 (file +0x44) holds PCI vendor ID, and +0x28 (file +0x48) device ID.
const INTEL_BLOB_BUILD_OFFSET: usize = HEADER + 0x10;
const INTEL_BLOB_VENDOR_OFFSET: usize = HEADER + 0x24;
const INTEL_BLOB_DEVICE_OFFSET: usize = HEADER + 0x28;
const INTEL_BLOB_PEEK_LEN: usize = INTEL_BLOB_DEVICE_OFFSET + 4;
const LEGACY_PEEK_MAX_SAMPLES: usize = 16;
const LEGACY_PEEK_PER_SHARD: usize = 2;

struct WindowsHost {
    vendor: u32,
    device: u32,
    driver: String,
}

impl WindowsHost {
    fn tag(&self) -> String {
        format!("{:04x}-{:04x}-{}", self.vendor, self.device, self.driver)
    }

    fn driver_build(&self) -> Option<u64> {
        self.driver.rsplit('.').next()?.parse::<u64>().ok()
    }
}

fn windows_host() -> Option<WindowsHost> {
    if crate::host::on_wine() {
        return None;
    }
    let host = crate::host::host()?;
    let (vendor, device) = host.adapter_ids()?;
    let driver = host.driver_version();
    if driver.is_empty() || driver == "unknown" {
        return None;
    }
    Some(WindowsHost { vendor, device, driver })
}

enum LegacyProbe {
    Empty,
    Adopt,
    Mismatch(String),
}

fn read_prefix(path: &Path, buf: &mut [u8]) -> std::io::Result<usize> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

fn peek_legacy_blobs(legacy: &Path, host: &WindowsHost) -> LegacyProbe {
    let Ok(entries) = std::fs::read_dir(legacy) else {
        return LegacyProbe::Empty;
    };
    let mut shards: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if name.len() == 2
                && name.bytes().all(|b| b.is_ascii_hexdigit())
                && entry.file_type().is_ok_and(|t| t.is_dir())
            {
                Some(entry.path())
            } else {
                None
            }
        })
        .collect();
    shards.sort();

    let mut saw_any_blob = false;
    let mut matching = 0usize;
    let mut mismatching = 0usize;
    let mut best_mismatch: Option<(u32, u32, u64)> = None;
    let mut buf = [0u8; INTEL_BLOB_PEEK_LEN];

    'outer: for shard in shards {
        let Ok(files) = std::fs::read_dir(shard) else {
            continue;
        };
        let mut shard_samples = 0usize;
        for entry in files.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "tmp") {
                continue;
            }
            let Ok(n) = read_prefix(&path, &mut buf) else {
                continue;
            };
            if n < HEADER || &buf[..8] != TAG {
                continue;
            }
            saw_any_blob = true;
            shard_samples += 1;
            if host.vendor != INTEL_VENDOR {
                return LegacyProbe::Adopt;
            }
            if n == INTEL_BLOB_PEEK_LEN {
                let build = u64::from_le_bytes(
                    buf[INTEL_BLOB_BUILD_OFFSET..INTEL_BLOB_BUILD_OFFSET + 8].try_into().unwrap(),
                );
                let vid = u32::from_le_bytes(
                    buf[INTEL_BLOB_VENDOR_OFFSET..INTEL_BLOB_VENDOR_OFFSET + 4].try_into().unwrap(),
                );
                let did = u32::from_le_bytes(
                    buf[INTEL_BLOB_DEVICE_OFFSET..INTEL_BLOB_DEVICE_OFFSET + 4].try_into().unwrap(),
                );
                if vid == INTEL_VENDOR && build > 0 && build <= u64::from(u16::MAX) {
                    if vid == host.vendor && did == host.device && host.driver_build() == Some(build) {
                        matching += 1;
                    } else {
                        mismatching += 1;
                        if best_mismatch.is_none_or(|(_, _, prev)| build > prev) {
                            best_mismatch = Some((vid, did, build));
                        }
                    }
                    if matching + mismatching >= LEGACY_PEEK_MAX_SAMPLES {
                        break 'outer;
                    }
                }
            }
            if shard_samples >= LEGACY_PEEK_PER_SHARD {
                break;
            }
        }
    }

    if !saw_any_blob {
        LegacyProbe::Empty
    } else if matching + mismatching == 0 || (matching > 0 && matching >= mismatching) {
        LegacyProbe::Adopt
    } else if let Some((vid, did, build)) = best_mismatch {
        LegacyProbe::Mismatch(format!("{vid:04x}-{did:04x}-build{build}"))
    } else {
        LegacyProbe::Adopt
    }
}

fn write_driver_marker(legacy: &Path, marker: &Path, tag: &str) {
    let tmp = legacy.join(".driver.tmp");
    if std::fs::write(&tmp, format!("{tag}\n")).is_ok()
        && std::fs::rename(&tmp, marker).is_err()
    {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn resolve_windows_entries(dir: &Path, host: &WindowsHost) -> PathBuf {
    let tag = host.tag();
    let legacy = dir.join("blobs");
    let marker = legacy.join(DRIVER_MARKER);
    let scoped = dir.join(format!("blobs-{tag}"));

    if legacy.is_dir() {
        if let Ok(text) = std::fs::read_to_string(&marker) {
            let recorded = text.trim();
            if recorded == tag {
                tracing::info!(
                    folder = "blobs",
                    driver = %tag,
                    "pipeline blobs: using legacy cache matching current driver/adapter"
                );
                return legacy;
            }
            tracing::info!(
                folder = %format!("blobs-{tag}"),
                current = %tag,
                legacy_driver = %recorded,
                "pipeline blobs: isolating new-driver entries from legacy `blobs` so warm and deferred compute compile fresh blobs"
            );
            return scoped;
        }

        match peek_legacy_blobs(&legacy, host) {
            LegacyProbe::Adopt => {
                write_driver_marker(&legacy, &marker, &tag);
                tracing::info!(
                    folder = "blobs",
                    driver = %tag,
                    "pipeline blobs: adopted legacy `blobs` cache for current driver/adapter and wrote .driver marker"
                );
                return legacy;
            }
            LegacyProbe::Mismatch(found) => {
                tracing::info!(
                    folder = %format!("blobs-{tag}"),
                    current = %tag,
                    legacy_blobs = %found,
                    "pipeline blobs: isolating new-driver entries from stale legacy `blobs` so warm and deferred compute compile fresh blobs"
                );
                return scoped;
            }
            LegacyProbe::Empty => {}
        }
    }

    tracing::info!(
        folder = %format!("blobs-{tag}"),
        driver = %tag,
        "pipeline blobs: using driver-scoped cache directory"
    );
    scoped
}

/// Under vkd3d-proton, what it takes a cached blob by, as 16 hex digits:
/// a hash of the blob header's version, vendor and device, its build, its
/// shader interface key and the driver's cache UUID
/// (`struct vkd3d_pipeline_blob`, `d3d12_cached_pipeline_state_validate`:
/// a blob that differs in one of them is refused), read from the blob of
/// a pipeline of our own (`crate::indirect::own_pipeline`). `None` on
/// Windows, where a blob's layout is the driver's own, and if that
/// pipeline or its blob is not to be had.
///
/// The entries of each such host are in a folder of their own, so a run
/// of one neither is refused the other's nor writes its own over them:
/// the interface key differs by `VKD3D_CONFIG` (`fault`,
/// `descriptor_qa_checks`) and by the extensions left to vkd3d-proton
/// (`VKD3D_DISABLE_EXTENSIONS`), the UUID by driver version. In one folder,
/// 818 compute pipelines of one run were refused the blobs an earlier run
/// of another interface key had written under their names, and compiled
/// for 5 s each at the load.
fn vkd3d_host() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        if !crate::host::on_wine() {
            return None;
        }
        let Some(pso) = crate::indirect::own_pipeline() else {
            tracing::warn!("pipeline blobs: no pipeline of ours to read the host from, the entries are in `blobs`");
            return None;
        };
        // SAFETY: a live pipeline; the header is copied out before the blob is let go.
        let header = unsafe { pso.GetCachedBlob() }.ok().and_then(|blob| {
            // SAFETY: the blob's own bytes, alive until it is released.
            let bytes =
                unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
            // Version, vendor, device (12 bytes), a checksum of the
            // contents (4), then build, interface key and UUID (32).
            (bytes.len() >= 48).then(|| [&bytes[..12], &bytes[16..48]].concat())
        });
        let Some(header) = header else {
            tracing::warn!("pipeline blobs: no cached blob of our own pipeline to read the host from, the entries are in `blobs`");
            return None;
        };
        // FNV-1a, 64 bits.
        let hash = header.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let word = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap_or_default());
        let host = format!("{hash:016x}");
        tracing::info!(
            folder = %format!("blobs-{host}"),
            build = %format!("{:x}", word(12)),
            interface_key = %format!("{:x}", word(20)),
            cache_uuid = %header[28..44].iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "pipeline blobs: this host's entries (vkd3d-proton's build, its shader interface key and the driver's cache UUID)"
        );
        Some(host)
    })
    .as_deref()
}

/// Appends the title's creations the list on disk lacks
/// (`super::created::save`), and says so.
pub(crate) fn save_created() {
    match super::created::save() {
        Some(Ok((new, listed))) if new > 0 => {
            tracing::debug!(new, listed, "pipeline creations: listed for the next start")
        }
        Some(Err(e)) => tracing::warn!(error = %e, "pipeline creations: the list for the next start is not saved"),
        _ => {}
    }
}

/// The option of vkd3d-proton's `VKD3D_CONFIG` that has it keep compiled
/// pipelines in the application's library.
const APP_CACHE: &str = "pipeline_library_app_cache";

/// Called before the host device is made: under Wine (vkd3d-proton), with
/// pipelines kept on disk, asks vkd3d-proton to keep no cache of its own,
/// so that a pipeline's cached blob holds what it is made from.
///
/// vkd3d-proton keeps a shader cache of its own (`vkd3d-proton.cache` in
/// the working folder) and then gives the application a library of names
/// only: it enforces `global_pipeline_cache` (`device_workarounds.c`,
/// "shader_cache is used, global_pipeline_cache is enforced"), with which
/// `CreatePipelineLibrary` stores neither the SPIR-V nor the driver's
/// compiled pipeline (`d3d12_device_CreatePipelineLibrary`). Its own cache
/// on an NVIDIA card holds shader module identifiers only (2,407 entries of
/// 200 bytes in one), which answer only while the driver's cache
/// still has the pipeline; else the DXIL is converted and compiled again.
/// Measured offline under Proton on the RTX 5090 with the driver's cache
/// off, 11 compute pipelines, made by one process and loaded by the next:
/// as before, a library of 1,816 bytes and every load as slow as a compile
/// (1.7-2.6 s for the 300 KB programs); with this option, 4.2 MB and each
/// load 1-23 ms. A pipeline made without a library then has a
/// `VkPipelineCache` of its own, and its cached blob holds that cache's
/// data and the pipeline's SPIR-V (`vkd3d_serialize_pipeline_state`).
/// vkd3d-proton reads `VKD3D_CONFIG` once, when the first
/// device is made, from this process's environment.
pub(crate) fn prepare_host() {
    if DIR.get().is_none() || !crate::host::on_wine() {
        return;
    }
    let config = std::env::var("VKD3D_CONFIG").unwrap_or_default();
    if config.split([',', ';']).any(|o| o.trim() == APP_CACHE) {
        return;
    }
    let config = if config.trim().is_empty() { APP_CACHE.to_owned() } else { format!("{config},{APP_CACHE}") };
    // SAFETY: on Windows the standard library sets the variable under its
    // own lock with SetEnvironmentVariableW, which is safe to call while
    // other threads run; nothing holds a pointer into the environment.
    unsafe { std::env::set_var("VKD3D_CONFIG", &config) };
    tracing::info!(
        config,
        "vkd3d-proton: keeps compiled pipelines in their cached blobs, not in a cache of its own"
    );
}

/// Host pipelines made, and created from their blobs, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);

/// The pipeline creations running now: thread, what (load, make), the
/// pipeline, and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Names the pipeline this thread makes next: its shaders.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// The pipeline this thread is making ([`label`]).
fn label_now() -> String {
    LABEL.with(|l| l.borrow().clone())
}

/// A creation of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64, #[allow(dead_code)] larp_tracy::Zone);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    let zone = larp_tracy::Zone::at(match what {
        "load" => larp_tracy::location!("pipeline: load"),
        _ => larp_tracy::location!("pipeline: create"),
    });
    zone.text(format_args!("{label}"));
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since, zone)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

/// For the report when the host device is removed: the pipeline creations
/// running at that moment.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipelines: ");
    let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    if calls.is_empty() {
        text.push_str("no creation running");
    }
    for (i, (thread, what, name, since)) in calls.iter().enumerate() {
        let _ = write!(
            text,
            "{}{what} of {name} running for {:.1} ms on thread {thread}",
            if i == 0 { "" } else { ", " },
            now.saturating_sub(*since) as f64 / 1000.0
        );
    }
    text
}

/// A pipeline's name on disk: the hash of what its host
/// description holds.
pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root].into_iter().chain(code.iter().copied()).chain([state.as_bytes()]) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().to_hex()[..32].to_owned()
}

/// The entry's file for the pipeline named `name` ([`name`], 32 hex
/// digits).
fn path_of(dir: &Path, name: &str) -> PathBuf {
    let split = name.len().min(2);
    dir.join(&name[..split]).join(&name[split..])
}

/// An entry's header: [`TAG`], the blob's length (u64, little-endian) and
/// the first 16 bytes of its blake3 hash; the blob follows.
const TAG: &[u8; 8] = b"VICBLOB1";
const HEADER: usize = 8 + 8 + 16;

fn header(blob: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(TAG);
    header[8..16].copy_from_slice(&(blob.len() as u64).to_le_bytes());
    header[16..].copy_from_slice(&blake3::hash(blob).as_bytes()[..16]);
    header
}

thread_local! {
    /// This thread makes a pipeline only for its blob ([`unless_on_disk`]),
    /// and whether [`pipeline`] passed one over because it had one.
    static WARMING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// `make`'s result and whether it was passed over: with `warming`, a
/// pipeline [`pipeline`] is asked for on this thread meanwhile is not
/// created if its entry is on disk or queued for the writer ([`on_disk`]);
/// `make` then sees the creation fail, and says nothing of it
/// ([`passed_over`]). Used at the menu for graphics pipelines nothing has
/// asked for yet, for deferred cached compute pipelines (`make::defer_cached_compute`),
/// and during `larp warm`.
pub(crate) fn unless_on_disk<T>(warming: bool, make: impl FnOnce() -> T) -> (T, bool) {
    WARMING.set((warming, false));
    let made = make();
    let (_, passed) = WARMING.replace((false, false));
    (made, passed)
}

/// Whether [`pipeline`] passed over the creation it was last asked for on
/// this thread ([`unless_on_disk`]): not a failure, and not to be tried
/// another way.
pub(crate) fn passed_over() -> bool {
    WARMING.get().1
}

fn on_disk_in(dir: &Path, name: &str) -> bool {
    std::fs::metadata(path_of(dir, name)).is_ok_and(|m| m.len() > HEADER as u64)
}

/// Whether the entry named `name` is queued for the writer or on disk at
/// its full header's length (a damaged one is found when it is read).
fn on_disk(name: &str) -> bool {
    if QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|q| q.contains_key(name)) {
        return true;
    }
    entries().is_some_and(|dir| on_disk_in(&dir, name))
}

/// What [`read`] found for a pipeline.
enum Found {
    /// The host's blob.
    Blob(Arc<[u8]>),
    /// No entry.
    Absent,
    /// An entry that is short, of another tag or whose hash does not match.
    Damaged,
}

/// The entry named `name`: still in the writer's queue, or on disk.
fn read(name: &str) -> Found {
    if let Some(blob) = QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|q| q.get(name)) {
        return Found::Blob(blob.clone());
    }
    let Some(dir) = entries() else { return Found::Absent };
    let _zone = larp_tracy::zone!("pipeline blob: read");
    let began = Instant::now();
    let bytes = std::fs::read(path_of(&dir, name));
    let found = match bytes {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Absent,
        Err(_) => Found::Damaged,
        Ok(bytes) => {
            let whole = bytes.len() >= HEADER
                && &bytes[..8] == TAG
                && u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default()) == (bytes.len() - HEADER) as u64
                && bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16];
            if whole { Found::Blob(Arc::from(&bytes[HEADER..])) } else { Found::Damaged }
        }
    };
    COUNTS.read.add(began.elapsed());
    found
}

/// A time measured many times: how many, the total and the longest, in
/// microseconds.
struct Timed([AtomicU64; 3]);

impl Timed {
    const fn new() -> Timed {
        Timed([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.0[0].fetch_add(1, Relaxed);
        self.0[1].fetch_add(us, Relaxed);
        self.0[2].fetch_max(us, Relaxed);
    }

    fn n(&self) -> u64 {
        self.0[0].load(Relaxed)
    }

    /// "<n> in <total> ms, longest <longest> ms".
    fn text(&self) -> String {
        let ms = |i: usize| self.0[i].load(Relaxed) as f64 / 1e3;
        format!("{} in {:.1} ms, longest {:.1} ms", self.n(), ms(1), ms(2))
    }
}

/// The kinds of pipeline [`pipeline`] is given.
const KINDS: [&str; 3] = ["compute", "graphics", "mesh"];

struct Counts {
    /// Pipelines whose entry was not on disk, was damaged, or was refused
    /// by the host (and created without it).
    absent: AtomicU64,
    damaged: AtomicU64,
    /// Entries written, and their bytes (header included); writes that
    /// failed; `GetCachedBlob` calls that failed.
    written: AtomicU64,
    written_bytes: AtomicU64,
    write_failed: AtomicU64,
    blob_failed: AtomicU64,
    /// Entries in the writer's queue now, and the most at once.
    queue: AtomicU64,
    queue_peak: AtomicU64,
    write: Timed,
    get_blob: Timed,
    read: Timed,
    /// Creation by kind ([`KINDS`]): with a blob (accepted), and without.
    with_blob: [Timed; 3],
    without: [Timed; 3],
    /// The bytes of the blobs pipelines were created with, by kind: what a
    /// pipeline kept alive holds on the host's side is about its blob.
    blob_bytes: [AtomicU64; 3],
}

static COUNTS: Counts = Counts {
    absent: AtomicU64::new(0),
    damaged: AtomicU64::new(0),
    written: AtomicU64::new(0),
    written_bytes: AtomicU64::new(0),
    write_failed: AtomicU64::new(0),
    blob_failed: AtomicU64::new(0),
    queue: AtomicU64::new(0),
    queue_peak: AtomicU64::new(0),
    write: Timed::new(),
    get_blob: Timed::new(),
    read: Timed::new(),
    with_blob: [const { Timed::new() }; 3],
    without: [const { Timed::new() }; 3],
    blob_bytes: [const { AtomicU64::new(0) }; 3],
};

/// Blobs the host refused at creation, by result code.
static REFUSED: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

/// Pipelines not created because their entry was there ([`unless_on_disk`]).
pub(crate) static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

/// Blobs handed to the writer and not on disk yet, by name: a second
/// pipeline of the same name meanwhile is given this one.
static QUEUED: Mutex<Option<HashMap<String, Arc<[u8]>>>> = Mutex::new(None);

/// Offline `larp warm` mode: skips all on-disk kinds (including compute),
/// marks skipped blobs' shaders known-good for `intel_guard`, and writes
/// newly compiled blobs synchronously so zero progress is lost on IGC crash.
static WARM_MODE: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_warm_mode(on: bool) {
    WARM_MODE.store(on, Relaxed);
}

pub(crate) fn warm_mode() -> bool {
    WARM_MODE.load(Relaxed)
}

/// The pipeline named `name`, of `kind`: by `create` with its cached blob
/// if there is one, else (or if the host refuses it) by `create(None)`,
/// its blob then queued for the writer. Returned at once in every case.
pub(crate) fn pipeline(
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    let warm = warm_mode();
    if WARMING.get().0 && on_disk(name) {
        if warm {
            super::intel_guard::note_good_current();
        }
        WARMING.set((true, true));
        PASSED_OVER.fetch_add(1, Relaxed);
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }
    let kind = KINDS.iter().position(|&k| k == kind).unwrap_or(KINDS.len() - 1);
    let began = Instant::now();
    let (found, replace) = match read(name) {
        Found::Blob(blob) => {
            let created = Instant::now();
            let made = {
                let _call = call("load", name);
                create(Some(&blob))
            };
            match made {
                Ok(pso) => {
                    super::intel_guard::note_good_current();
                    COUNTS.with_blob[kind].add(created.elapsed());
                    COUNTS.blob_bytes[kind].fetch_add(blob.len() as u64, Relaxed);
                    LOADED.fetch_add(1, Relaxed);
                    crate::host::trail(|| {
                        format!(
                            "pipeline blobs: created {} from its blob in {:.1} ms",
                            label_now(),
                            began.elapsed().as_secs_f64() * 1e3
                        )
                    });
                    return Ok(pso);
                }
                Err(e) => {
                    let first = {
                        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
                        let first = refused.is_empty();
                        *refused.entry(e.code().0).or_default() += 1;
                        first
                    };
                    if first {
                        tracing::debug!(
                            error = %e,
                            "pipeline blobs: the host refused a cached blob (another driver, adapter or vkd3d-proton \
                             build, or a damaged blob), the pipeline is made without it and its entry replaced; the \
                             counts line has them by code"
                        );
                    }
                    (format!("its blob refused: {e}"), true)
                }
            }
        }
        Found::Absent => {
            COUNTS.absent.fetch_add(1, Relaxed);
            ("no blob".to_owned(), false)
        }
        Found::Damaged => {
            COUNTS.damaged.fetch_add(1, Relaxed);
            ("its blob damaged".to_owned(), true)
        }
    };
    let created = Instant::now();
    let pso = {
        if super::intel_guard::device_lost() {
            return Err(windows::core::Error::from(
                windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED,
            ));
        }
        let _call = call("make", name);
        let guard = super::intel_guard::begin_uncached_compile();
        let res = create(None);
        guard.finish(&res);
        res?
    };
    COUNTS.without[kind].add(created.elapsed());
    MADE.fetch_add(1, Relaxed);
    crate::host::trail(|| {
        format!(
            "pipeline blobs: made {} in {:.1} ms ({found})",
            label_now(),
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    if DIR.get().is_none() {
        return Ok(pso);
    }
    let asked = Instant::now();
    let getting = larp_tracy::zone!("pipeline blob: get from the host");
    // SAFETY: a live pipeline; the blob is copied out before it is let go.
    let blob = unsafe { pso.GetCachedBlob() }.map(|blob| {
        // SAFETY: the blob's own bytes, alive until it is released.
        let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        Arc::<[u8]>::from(bytes)
    });
    drop(getting);
    COUNTS.get_blob.add(asked.elapsed());
    match blob {
        Ok(blob) if !blob.is_empty() => {
            if warm_mode() {
                write(name, &blob, replace);
            } else {
                queue(name, blob, replace);
            }
        }
        Ok(_) => {
            COUNTS.blob_failed.fetch_add(1, Relaxed);
        }
        Err(e) => {
            if COUNTS.blob_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, "pipeline blobs: the host gave none for a pipeline, it is compiled again by the next run");
            }
        }
    }
    Ok(pso)
}

/// What the writer is given.
enum Job {
    /// An entry: written unless one is there already, or over it
    /// (`replace`: the one there was refused or damaged).
    Entry { name: String, blob: Arc<[u8]>, replace: bool },
    /// The list of the title's creations, and the counts' line after it.
    Created,
}

/// Hands `blob` to the writer.
fn queue(name: &str, blob: Arc<[u8]>, replace: bool) {
    QUEUED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(name.to_owned(), blob.clone());
    COUNTS.queue_peak.fetch_max(COUNTS.queue.fetch_add(1, Relaxed) + 1, Relaxed);
    if !send(Job::Entry { name: name.to_owned(), blob, replace }) {
        forget(name);
    }
}

/// The entry named `name` is no longer in the queue.
fn forget(name: &str) {
    if let Some(queued) = QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        queued.remove(name);
    }
    COUNTS.queue.fetch_sub(1, Relaxed);
}

/// Sends `job` to the writer, started on first use; whether it went.
fn send(job: Job) -> bool {
    static WRITER: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (sender, jobs) = channel::<Job>();
        let spawned = std::thread::Builder::new().name("larp-pipeline-blobs".into()).spawn(move || {
            // Below the title's threads and ours that it waits for.
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::*;
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            for job in jobs {
                match job {
                    Job::Entry { name, blob, replace } => {
                        write(&name, &blob, replace);
                        forget(&name);
                    }
                    Job::Created => {
                        save_created();
                        say("a save of the list");
                    }
                }
            }
        });
        match spawned {
            Ok(_) => Some(Mutex::new(sender)),
            Err(e) => {
                tracing::warn!(error = %e, "pipeline blobs: no thread to write them, pipelines are not kept");
                None
            }
        }
    });
    writer
        .as_ref()
        .is_some_and(|sender| sender.lock().unwrap_or_else(|e| e.into_inner()).send(job).is_ok())
}

/// Writes the entry named `name` (the writer's thread): to a temporary
/// name beside it, renamed over it when whole.
fn write(name: &str, blob: &[u8], replace: bool) {
    let Some(dir) = entries() else { return };
    let _zone = larp_tracy::zone!("pipeline blob: write");
    let path = path_of(&dir, name);
    if !replace && path.is_file() {
        return;
    }
    let began = Instant::now();
    let tmp = path.with_extension("tmp");
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            use std::io::Write;
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&header(blob))?;
            file.write_all(blob)
        })
        .and_then(|()| std::fs::rename(&tmp, &path));
    COUNTS.write.add(began.elapsed());
    match written {
        Ok(()) => {
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS.written_bytes.fetch_add((HEADER + blob.len()) as u64, Relaxed);
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, path = %path.display(), "pipeline blobs: an entry was not written");
            }
        }
    }
}

/// Called once a second by the host's sweep: at most
/// every 20 s, when the title created pipelines the list lacks or
/// entries were written since the last time, the writer appends to the
/// list and says the counts.
pub(crate) fn save_soon() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now < LAST.load(Relaxed) + 20_000 {
        return;
    }
    let written = COUNTS.written.load(Relaxed);
    if !super::created::waiting() && WRITTEN.load(Relaxed) == written {
        return;
    }
    LAST.store(now, Relaxed);
    WRITTEN.store(written, Relaxed);
    send(Job::Created);
}

/// Waits until the writer's queue is written, however long (`larp warm`),
/// and says the counts.
pub(crate) fn flush() {
    while COUNTS.queue.load(Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(20));
    }
    say("the end of a warm");
}

/// At the end (`end_title`): waits up to 2 s for the
/// writer's queue to be written, then says the counts.
pub(crate) fn end() {
    let began = Instant::now();
    while COUNTS.queue.load(Relaxed) > 0 && began.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    say("the end");
}

/// The counts' line, said `at` a save of the list, the end, or the
/// diagnostics report.
fn say(at: &str) {
    let refused = {
        let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        let n: u64 = refused.values().sum();
        let codes: Vec<String> = refused.iter().map(|(code, n)| format!("{n} with {:#x}", *code as u32)).collect();
        if codes.is_empty() { "0".to_owned() } else { format!("{n} ({})", codes.join(", ")) }
    };
    let by_kind = |timed: &[Timed; 3]| {
        KINDS.iter().zip(timed).map(|(kind, t)| format!("{kind} {}", t.text())).collect::<Vec<_>>().join("; ")
    };
    let blob_mb = KINDS
        .iter()
        .zip(&COUNTS.blob_bytes)
        .map(|(kind, b)| format!("{kind} {:.0}", b.load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join("; ");
    let loaded: u64 = COUNTS.with_blob.iter().map(Timed::n).sum();
    let made: u64 = COUNTS.without.iter().map(Timed::n).sum();
    tracing::debug!(
        at,
        loaded_with_blob = loaded,
        made_without = made,
        no_entry = COUNTS.absent.load(Relaxed),
        damaged = COUNTS.damaged.load(Relaxed),
        refused = %refused,
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        no_blob_from_host = COUNTS.blob_failed.load(Relaxed),
        queue_now = COUNTS.queue.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        writes = %COUNTS.write.text(),
        get_cached_blob = %COUNTS.get_blob.text(),
        reads = %COUNTS.read.text(),
        create_with_blob = %by_kind(&COUNTS.with_blob),
        create_without = %by_kind(&COUNTS.without),
        blob_mb = %blob_mb,
        "pipeline blobs since the start: pipelines created with their blob and made without one (no entry \
         on disk, a damaged entry, or a blob the host refused, by result code), entries written by the writer \
         thread and their MB, its queue now and at most, and the times: writes, GetCachedBlob, reads, creation \
         with a blob and without by kind, and the MB of the blobs created with by kind"
    );
}

/// The diagnostics report's line (`copystat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    say("the diagnostics report");
}

#[cfg(test)]
mod tests {
    use super::*;

    struct QueuedEntryGuard(&'static str);

    impl Drop for QueuedEntryGuard {
        fn drop(&mut self) {
            if let Ok(mut q) = QUEUED.lock()
                && let Some(map) = q.as_mut()
            {
                map.remove(self.0);
            }
        }
    }

    #[test]
    fn deferred_cached_compute_skips_startup_when_not_warm_mode_and_loads_on_first_dispatch() {
        const KEY: &str = "test_deferred_cached_compute_key_01";
        let blob: Arc<[u8]> = Arc::from([1u8, 2, 3, 4].as_slice());
        let _guard = QueuedEntryGuard(KEY);
        {
            let mut q = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
            q.get_or_insert_with(HashMap::new).insert(KEY.to_owned(), blob.clone());
        }
        assert!(!warm_mode(), "normal runtime must not be in warm_mode");

        // Startup preload (`warming = true`): must skip eager creation even when !warm_mode().
        let (res, passed) = unless_on_disk(true, || {
            pipeline(KEY, "compute", |_| {
                panic!("must not eagerly create deferred cached compute PSO");
            })
        });
        assert!(res.is_err());
        assert!(passed, "deferred cached compute pipeline must be passed over at startup");

        // First dispatch (`warming = false`): must load from cached blob instead of passing over.
        let seen_blobs = std::cell::RefCell::new(Vec::new());
        let (res, passed) = unless_on_disk(false, || {
            pipeline(KEY, "compute", |cached| {
                seen_blobs.borrow_mut().push(cached.map(|b| b.to_vec()));
                Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
            })
        });
        assert!(res.is_err());
        assert!(!passed, "first dispatch must not be passed over");
        assert_eq!(seen_blobs.into_inner(), vec![Some(vec![1, 2, 3, 4]), None]);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Relaxed);
            let path = std::env::temp_dir().join(format!(
                "larp-blobs-test-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp test dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_intel_blob(blobs_dir: &Path, name: &str, vendor: u32, device: u32, build: u64) {
        let mut payload = vec![0u8; 0x38];
        payload[0x10..0x18].copy_from_slice(&build.to_le_bytes());
        payload[0x24..0x28].copy_from_slice(&vendor.to_le_bytes());
        payload[0x28..0x2c].copy_from_slice(&device.to_le_bytes());
        let path = path_of(blobs_dir, name);
        std::fs::create_dir_all(path.parent().unwrap()).expect("create shard dir");
        let mut file_bytes = Vec::with_capacity(HEADER + payload.len());
        file_bytes.extend_from_slice(&header(&payload));
        file_bytes.extend_from_slice(&payload);
        std::fs::write(&path, file_bytes).expect("write test blob");
    }

    fn intel_host(driver: &str) -> WindowsHost {
        WindowsHost {
            vendor: 0x8086,
            device: 0xe20b,
            driver: driver.to_owned(),
        }
    }

    #[test]
    fn legacy_intel_9175_blobs_adopted_without_invalidation() {
        let root = TempDir::new("adopt-9175");
        let legacy = root.0.join("blobs");
        let key_9150 = "00aabbccddeeff001122334455667788";
        let key_9175 = "01aabbccddeeff001122334455667788";
        write_intel_blob(&legacy, key_9150, 0x8086, 0xe20b, 9150);
        write_intel_blob(&legacy, key_9175, 0x8086, 0xe20b, 9175);

        let host = intel_host("32.0.101.9175");
        let resolved = resolve_windows_entries(&root.0, &host);
        assert_eq!(resolved, legacy);
        assert!(on_disk_in(&resolved, key_9175));
        let marker = std::fs::read_to_string(legacy.join(DRIVER_MARKER)).expect(".driver marker written");
        assert_eq!(marker.trim(), "8086-e20b-32.0.101.9175");
    }

    #[test]
    fn driver_upgrade_routes_to_versioned_dir_and_misses_stale_blobs() {
        // Case A: upgrade after `.driver` was already written.
        let root_a = TempDir::new("upgrade-marked");
        let legacy_a = root_a.0.join("blobs");
        let key = "ab000000000000000000000000000001";
        write_intel_blob(&legacy_a, key, 0x8086, 0xe20b, 9175);
        assert_eq!(resolve_windows_entries(&root_a.0, &intel_host("32.0.101.9175")), legacy_a);

        let upgraded = resolve_windows_entries(&root_a.0, &intel_host("32.0.101.9261"));
        assert_eq!(upgraded, root_a.0.join("blobs-8086-e20b-32.0.101.9261"));
        assert!(!on_disk_in(&upgraded, key));
        assert_eq!(
            std::fs::read_to_string(legacy_a.join(DRIVER_MARKER)).unwrap().trim(),
            "8086-e20b-32.0.101.9175"
        );

        // Case B: direct upgrade from unmarked legacy `.9175` `blobs/` directory.
        let root_b = TempDir::new("upgrade-unmarked");
        let legacy_b = root_b.0.join("blobs");
        write_intel_blob(&legacy_b, key, 0x8086, 0xe20b, 9175);
        let upgraded_b = resolve_windows_entries(&root_b.0, &intel_host("32.0.101.9261"));
        assert_eq!(upgraded_b, root_b.0.join("blobs-8086-e20b-32.0.101.9261"));
        assert!(!on_disk_in(&upgraded_b, key));
        assert!(!legacy_b.join(DRIVER_MARKER).exists(), "must not stamp .9261 onto legacy .9175 cache");
    }

    #[test]
    fn driver_rollback_to_9175_finds_preserved_blobs() {
        let root = TempDir::new("rollback");
        let legacy = root.0.join("blobs");
        let key_9175 = "cd000000000000000000000000000002";
        write_intel_blob(&legacy, key_9175, 0x8086, 0xe20b, 9175);

        // Upgrade to .9261 and write a .9261 blob in the versioned directory.
        let dir_9261 = resolve_windows_entries(&root.0, &intel_host("32.0.101.9261"));
        assert_eq!(dir_9261, root.0.join("blobs-8086-e20b-32.0.101.9261"));
        let key_9261 = "ef000000000000000000000000000003";
        write_intel_blob(&dir_9261, key_9261, 0x8086, 0xe20b, 9261);

        // Roll back to .9175: legacy `blobs/` is still intact and adopted cleanly.
        let dir_9175 = resolve_windows_entries(&root.0, &intel_host("32.0.101.9175"));
        assert_eq!(dir_9175, legacy);
        assert!(on_disk_in(&dir_9175, key_9175));
        assert!(!on_disk_in(&dir_9175, key_9261));
    }

    #[test]
    fn fresh_cache_uses_driver_scoped_dir() {
        let root = TempDir::new("fresh");
        let resolved = resolve_windows_entries(&root.0, &intel_host("32.0.101.9261"));
        assert_eq!(resolved, root.0.join("blobs-8086-e20b-32.0.101.9261"));
    }

    #[test]
    fn non_intel_legacy_blobs_adopted_and_isolated_on_upgrade() {
        let root = TempDir::new("non-intel");
        let legacy = root.0.join("blobs");
        let key = "12000000000000000000000000000004";
        write_intel_blob(&legacy, key, 0x1002, 0x7550, 0);

        let amd_old = WindowsHost {
            vendor: 0x1002,
            device: 0x7550,
            driver: "32.0.21045.29003".to_owned(),
        };
        assert_eq!(resolve_windows_entries(&root.0, &amd_old), legacy);
        assert_eq!(
            std::fs::read_to_string(legacy.join(DRIVER_MARKER)).unwrap().trim(),
            "1002-7550-32.0.21045.29003"
        );

        let amd_new = WindowsHost {
            vendor: 0x1002,
            device: 0x7550,
            driver: "32.0.32029.2010".to_owned(),
        };
        let upgraded = resolve_windows_entries(&root.0, &amd_new);
        assert_eq!(upgraded, root.0.join("blobs-1002-7550-32.0.32029.2010"));
        assert!(!on_disk_in(&upgraded, key));
    }

    #[test]
    fn mixed_stale_legacy_blobs_with_few_new_driver_blobs_isolate() {
        let root = TempDir::new("mixed-stale");
        let legacy = root.0.join("blobs");
        let stale_keys = [
            "00000000000000000000000000000001",
            "01000000000000000000000000000002",
            "02000000000000000000000000000003",
            "03000000000000000000000000000004",
            "04000000000000000000000000000005",
            "05000000000000000000000000000006",
        ];
        for key in stale_keys {
            write_intel_blob(&legacy, key, 0x8086, 0xe20b, 9175);
        }
        write_intel_blob(&legacy, "0000000000000000000000000000000a", 0x8086, 0xe20b, 9261);
        write_intel_blob(&legacy, "0600000000000000000000000000000b", 0x8086, 0xe20b, 9261);

        let resolved = resolve_windows_entries(&root.0, &intel_host("32.0.101.9261"));
        assert_eq!(resolved, root.0.join("blobs-8086-e20b-32.0.101.9261"));
        assert!(
            !legacy.join(DRIVER_MARKER).exists(),
            "must not stamp .9261 onto legacy .9175 cache when stale blobs dominate"
        );
        assert!(!on_disk_in(&resolved, stale_keys[0]));
    }
}
