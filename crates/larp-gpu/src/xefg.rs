//! Native Windows Intel XeSS Frame Generation + XeLL Low Latency
//! (`libxess_fg.dll` + `libxell.dll`, XeSS SDK 3.0.2 C ABI).
//!
//! Hardened invariants:
//! - **Hazard B5 (Hard Vendor/Platform Gate):** Strictly gated to native Windows Intel
//!   GPUs (`crate::host::is_intel() && !crate::host::on_wine()`). On NVIDIA, AMD, or
//!   Linux/Wine this module never loads any DLL and never wraps the swap chain, even if
//!   `bin\xess\` contains `libxess_fg.dll` and `libxell.dll`.
//! - **Hazard B3 (Legacy-Only Inputs):** `xefgSwapChainD3D12TagFrameResource` records
//!   legacy D3D12 `ResourceBarrier` transitions internally. Callers MUST NEVER pass an
//!   Enhanced-Barrier title texture (`shown.texture`); only legacy-state layer textures
//!   (depth and motion-vector copies) are tagged, with `UI_MODE_AUTO` handling UI.
//! - **Hazard B4 (Init Flag Mismatch):** Context initializes with `INIT_INVERTED_DEPTH`;
//!   if the first active world frame reports different `(depth_inverted, vectors_jittered,
//!   vectors_at_output)` bits, the host settles once and re-initializes the context with
//!   the exact active `initFlags`, surfacing any failure clearly in [`menu_status`].
//! - **Honest Displayed-FPS Reporting:** [`shown_per_frame`] strictly reflects the actual
//!   `framesPresented` reported by `xefgSwapChainGetLastPresentStatus` (`1` whenever off,
//!   paused, or `frameGenResult < 0` — never estimated from a requested multiplier).
//! - **Single Swapchain Owner:** When XeFG owns the swap chain, `dlssfg`, `slfg`, and
//!   `fsrfg::Proxy` stay off; Anti-Lag 2 yields via [`on`].

use std::ffi::{CStr, c_char, c_void};
use std::mem::{offset_of, size_of};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_STATES, ID3D12CommandQueue, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::{DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain3, IDXGISwapChain4};
use windows::core::{GUID, Interface};

use crate::dlssfg::XefgInputs;
use crate::host::HostList;

type Handle = *mut c_void;
type LogFn = unsafe extern "C" fn(*const c_char, u32, *mut c_void);

pub(crate) const INTEL_VENDOR_ID: u32 = 0x8086;

// xefg_swapchain.h / xefg_swapchain_d3d12.h / xell.h / xell_d3d12.h (XeSS SDK 3.0.2).
const SUCCESS: i32 = 0;

pub(crate) const INIT_NONE: u32 = 0;
pub(crate) const INIT_INVERTED_DEPTH: u32 = 1 << 0;
#[allow(dead_code)]
const INIT_EXTERNAL_DESCRIPTOR_HEAP: u32 = 1 << 1;
pub(crate) const INIT_HIGH_RES_MV: u32 = 1 << 2;
#[allow(dead_code)]
const INIT_USE_NDC_VELOCITY: u32 = 1 << 3;
pub(crate) const INIT_JITTERED_MV: u32 = 1 << 4;
#[allow(dead_code)]
const INIT_UITEXTURE_NOT_PREMUL_ALPHA: u32 = 1 << 5;

const RES_DEPTH: u32 = 1;
const RES_MOTION_VECTOR: u32 = 2;

const RV_ONLY_NOW: u32 = 1;
const UI_MODE_AUTO: u32 = 0;
const LOG_WARNING: u32 = 2;

const XELL_SIMULATION_START: u32 = 0;
const XELL_SIMULATION_END: u32 = 1;
const XELL_RENDERSUBMIT_START: u32 = 2;
const XELL_RENDERSUBMIT_END: u32 = 3;
const XELL_PRESENT_START: u32 = 4;
const XELL_PRESENT_END: u32 = 5;

/// `xefg_swapchain_d3d12_init_params_t` (`xefg_swapchain_d3d12.h`, `#pragma pack(push, 8)`).
#[repr(C)]
struct InitParams {
    application_swap_chain: *mut c_void,
    init_flags: u32,
    max_interpolated_frames: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
    ui_mode: u32,
}

/// `xefg_swapchain_d3d12_resource_data_t` (`xefg_swapchain_d3d12.h`, `#pragma pack(push, 8)`).
#[repr(C)]
struct ResourceData {
    kind: u32,
    validity: u32,
    base: [u32; 2],
    size: [u32; 2],
    resource: *mut c_void,
    incoming_state: i32,
}

/// `xefg_swapchain_frame_constant_data_t` (`xefg_swapchain.h`, `#pragma pack(push, 8)`).
#[repr(C)]
struct FrameConstants {
    view: [f32; 16],
    projection: [f32; 16],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    reset_history: u32,
    frame_render_time: f32,
}

/// `xefg_swapchain_present_status_t` (`xefg_swapchain.h`, `#pragma pack(push, 8)`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PresentStatus {
    pub(crate) frames_presented: u32,
    pub(crate) frame_gen_result: i32,
    pub(crate) is_frame_gen_enabled: u32,
}

/// `xefg_swapchain_properties_t` (`xefg_swapchain.h`, `#pragma pack(push, 8)`).
#[repr(C)]
#[derive(Default)]
struct Properties {
    required_descriptor_count: u32,
    temp_buffer_heap_size: u64,
    temp_texture_heap_size: u64,
    constant_buffer_size: u64,
    max_supported_interpolations: u32,
}

/// `xefg_swapchain_version_t` and `xell_version_t` (identical 8-byte layout).
#[repr(C)]
#[derive(Default)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

/// `xell_sleep_params_t` (`xell.h`, `#pragma pack(push, 8)`):
/// `bits` packs `bLowLatencyMode : 1`, `bLowLatencyBoost : 1`, `reserved : 30` (MSVC LSB-first).
#[repr(C)]
struct SleepParams {
    minimum_interval_us: u32,
    bits: u32,
}

// Compile-time C ABI verification against XeSS SDK 3.0.2 headers (x86_64 Windows, pack(8)).
const _: () = {
    assert!(size_of::<InitParams>() == 72);
    assert!(offset_of!(InitParams, application_swap_chain) == 0);
    assert!(offset_of!(InitParams, init_flags) == 8);
    assert!(offset_of!(InitParams, max_interpolated_frames) == 12);
    assert!(offset_of!(InitParams, creation_node_mask) == 16);
    assert!(offset_of!(InitParams, visible_node_mask) == 20);
    assert!(offset_of!(InitParams, temp_buffer_heap) == 24);
    assert!(offset_of!(InitParams, buffer_heap_offset) == 32);
    assert!(offset_of!(InitParams, temp_texture_heap) == 40);
    assert!(offset_of!(InitParams, texture_heap_offset) == 48);
    assert!(offset_of!(InitParams, pipeline_library) == 56);
    assert!(offset_of!(InitParams, ui_mode) == 64);

    assert!(size_of::<ResourceData>() == 40);
    assert!(offset_of!(ResourceData, kind) == 0);
    assert!(offset_of!(ResourceData, validity) == 4);
    assert!(offset_of!(ResourceData, base) == 8);
    assert!(offset_of!(ResourceData, size) == 16);
    assert!(offset_of!(ResourceData, resource) == 24);
    assert!(offset_of!(ResourceData, incoming_state) == 32);

    assert!(size_of::<FrameConstants>() == 152);
    assert!(offset_of!(FrameConstants, view) == 0);
    assert!(offset_of!(FrameConstants, projection) == 64);
    assert!(offset_of!(FrameConstants, jitter) == 128);
    assert!(offset_of!(FrameConstants, motion_scale) == 136);
    assert!(offset_of!(FrameConstants, reset_history) == 144);
    assert!(offset_of!(FrameConstants, frame_render_time) == 148);

    assert!(size_of::<PresentStatus>() == 12);
    assert!(offset_of!(PresentStatus, frames_presented) == 0);
    assert!(offset_of!(PresentStatus, frame_gen_result) == 4);
    assert!(offset_of!(PresentStatus, is_frame_gen_enabled) == 8);

    assert!(size_of::<Properties>() == 40);
    assert!(offset_of!(Properties, required_descriptor_count) == 0);
    assert!(offset_of!(Properties, temp_buffer_heap_size) == 8);
    assert!(offset_of!(Properties, temp_texture_heap_size) == 16);
    assert!(offset_of!(Properties, constant_buffer_size) == 24);
    assert!(offset_of!(Properties, max_supported_interpolations) == 32);

    assert!(size_of::<Version>() == 8);
    assert!(size_of::<SleepParams>() == 8);
    assert!(offset_of!(SleepParams, minimum_interval_us) == 0);
    assert!(offset_of!(SleepParams, bits) == 4);
};

struct Api {
    create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    destroy: unsafe extern "C" fn(Handle) -> i32,
    set_logging: unsafe extern "C" fn(Handle, u32, LogFn, *mut c_void) -> i32,
    set_latency: unsafe extern "C" fn(Handle, Handle) -> i32,
    init_from_desc: unsafe extern "C" fn(
        Handle,
        HWND,
        *const DXGI_SWAP_CHAIN_DESC1,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const InitParams,
    ) -> i32,
    swap_chain_ptr: unsafe extern "C" fn(Handle, *const GUID, *mut *mut c_void) -> i32,
    properties: unsafe extern "C" fn(Handle, *mut Properties) -> i32,
    set_interpolated: Option<unsafe extern "C" fn(Handle, u32) -> i32>,
    set_enabled: unsafe extern "C" fn(Handle, u32) -> i32,
    tag_resource: unsafe extern "C" fn(Handle, *mut c_void, u32, *const ResourceData) -> i32,
    tag_constants: unsafe extern "C" fn(Handle, u32, *const FrameConstants) -> i32,
    set_present_id: unsafe extern "C" fn(Handle, u32) -> i32,
    last_status: unsafe extern "C" fn(Handle, *mut PresentStatus) -> i32,
    xell_create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    xell_destroy: unsafe extern "C" fn(Handle) -> i32,
    xell_sleep_mode: unsafe extern "C" fn(Handle, *const SleepParams) -> i32,
    xell_sleep: unsafe extern "C" fn(Handle, u32) -> i32,
    xell_marker: unsafe extern "C" fn(Handle, u32, u32) -> i32,
}

// SAFETY: plain function pointers into DLLs that remain loaded for the process lifetime.
unsafe impl Send for Api {}
// SAFETY: as above.
unsafe impl Sync for Api {}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();
static XELL_VERSION: OnceLock<String> = OnceLock::new();

/// Hazard B5 pure gate: true ONLY on native Windows Intel GPUs (`0x8086`, not Wine).
pub(crate) fn supported_for(vendor_id: u32, on_wine: bool) -> bool {
    vendor_id == INTEL_VENDOR_ID && !on_wine
}

/// Hazard B5 runtime gate: native Windows Intel GPUs only.
pub fn supported() -> bool {
    crate::host::is_intel() && !crate::host::on_wine()
}

/// Checks whether both `libxell.dll` and `libxess_fg.dll` coexist in any candidate directory.
pub(crate) fn dlls_present_in(dirs: &[PathBuf]) -> bool {
    dirs.iter()
        .any(|dir| dir.join("libxell.dll").is_file() && dir.join("libxess_fg.dll").is_file())
}

fn dlls_present() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| dlls_present_in(&crate::xess::search_dirs()))
}

/// True ONLY on native Windows Intel when both `libxell.dll` and `libxess_fg.dll` exist in
/// [`crate::xess::search_dirs`] (does NOT load either DLL).
pub fn installed() -> bool {
    supported() && dlls_present()
}

/// Whether XeSS-FG should take ownership of the swap chain at creation time:
/// native Windows Intel, both DLLs present, and `frame_generator` is `auto` or `xess`.
pub(crate) fn wanted_at_create() -> bool {
    supported() && crate::dlssfg::xess_wanted_at_create()
}

/// Builds the XeSS-FG `initFlags` bitmask from active upscaler input properties.
pub(crate) fn init_flags_for(depth_inverted: bool, vectors_jittered: bool, vectors_at_output: bool) -> u32 {
    (if depth_inverted { INIT_INVERTED_DEPTH } else { INIT_NONE })
        | (if vectors_jittered { INIT_JITTERED_MV } else { INIT_NONE })
        | (if vectors_at_output { INIT_HIGH_RES_MV } else { INIT_NONE })
}

/// Multiplier asked for now from the menu/settings while XeSS is the chosen generator (0: off, 2..=4).
fn asked() -> u32 {
    if !crate::dlssfg::xess_chosen() {
        return 0;
    }
    match crate::dlssfg::asked_count() {
        0 => 0,
        n => (n + 1).min(4),
    }
}

/// Why XeSS frame generation is not running (surfaced in the F10 menu / status).
static FAILED: Mutex<Option<String>> = Mutex::new(None);

fn failed(why: impl Into<String>) {
    *FAILED.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.into());
}

fn clear_failed() {
    *FAILED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub(crate) fn failed_reason() -> Option<String> {
    FAILED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The F10 menu's status line while XeSS is the frame generator.
pub(crate) fn menu_status() -> String {
    if let Some((v, each)) = status() {
        return format!("Intel XeSS {v} generates: {each}x, with XeLL low latency.");
    }
    if let Some(why) = failed_reason() {
        return format!("XeSS frame generation is not running: {why}");
    }
    if presents() {
        return match asked() {
            0 => "Intel's swap chain is ready: pick 2x to 4x to generate.".to_owned(),
            n => format!("XeSS {n}x asked, waiting for the frame's inputs (the upscaler gives them)."),
        };
    }
    "XeSS frame generation from the next start (Intel's swap chain is made with the window's).".to_owned()
}

/// XeSS frame generation is actively generating or waiting for inputs on its swap chain.
pub(crate) fn on() -> bool {
    presents() && asked() > 0
}

/// Intel's swap chain was created and owns presentation right now.
static MADE: AtomicBool = AtomicBool::new(false);

/// Intel's swap chain presents in this run. Lock-free.
pub(crate) fn presents() -> bool {
    MADE.load(Relaxed)
}

/// Actual `framesPresented` returned by the last `xefgSwapChainGetLastPresentStatus` call
/// (`1` whenever off, paused, or `frameGenResult < 0`).
static LAST_SHOWN_PER_FRAME: AtomicU32 = AtomicU32::new(1);
static GENERATED: AtomicU64 = AtomicU64::new(0);

/// Initial `initFlags` used by [`swap_chain`] (starts as `INIT_INVERTED_DEPTH`, updated once
/// on Hazard B4 mismatch re-init).
static PREFERRED_INIT_FLAGS: AtomicU32 = AtomicU32::new(INIT_INVERTED_DEPTH);
static REINIT_ATTEMPTED: AtomicBool = AtomicBool::new(false);

/// Pure readout of actual displayed frames per title frame from `xefg_swapchain_present_status_t`.
/// Always returns `1` when XeFG is disabled, `is_frame_gen_enabled == 0`, `frame_gen_result < 0`,
/// or `frames_presented <= 1`.
pub(crate) fn shown_per_frame_from_status(enabled: bool, status: &PresentStatus) -> u32 {
    if !enabled
        || status.is_frame_gen_enabled == 0
        || status.frame_gen_result < 0
        || status.frames_presented <= 1
    {
        1
    } else {
        status.frames_presented
    }
}

/// Honest displayed frames per title frame from the last present (`1` when off/paused/error).
pub(crate) fn shown_per_frame() -> u32 {
    if !presents() {
        return 1;
    }
    LAST_SHOWN_PER_FRAME.load(Relaxed).max(1)
}

/// For status/overlay: XeSS-FG version and actual displayed multiplier while actively generating.
pub(crate) fn status() -> Option<(String, u32)> {
    let each = shown_per_frame();
    (each > 1).then(|| (VERSION.get().cloned().unwrap_or_default(), each))
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn load_from_dir(dir: &Path) -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };
    let open = |name: &str| -> Result<*mut c_void, String> {
        let path = dir.join(name);
        if !path.is_file() {
            return Err(format!("no {}", path.display()));
        }
        let w = wide(&path);
        // SAFETY: NUL-terminated absolute path.
        let module = unsafe { LoadLibraryExW(w.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() {
            Err(format!("{} did not load ({})", path.display(), std::io::Error::last_os_error()))
        } else {
            Ok(module)
        }
    };
    // Always load `libxell.dll` BEFORE `libxess_fg.dll` so XeFG resolves its XeLL dependency
    // from the exact same folder.
    let xell = open("libxell.dll")?;
    let fg = open("libxess_fg.dll")?;
    let find = |m: *mut c_void, name: &CStr| -> Result<usize, String> {
        // SAFETY: a loaded module and a NUL-terminated export name.
        unsafe { GetProcAddress(m, name.as_ptr().cast()) }
            .map(|f| f as usize)
            .ok_or_else(|| format!("missing export {}", name.to_string_lossy()))
    };
    macro_rules! f {
        ($m:expr, $n:literal) => {
            // SAFETY: the SDK's export signature matches the field type.
            unsafe { std::mem::transmute::<usize, _>(find($m, $n)?) }
        };
    }
    macro_rules! opt_f {
        ($m:expr, $n:literal) => {
            find($m, $n).ok().map(|addr| {
                // SAFETY: the SDK's export signature matches the field type.
                unsafe { std::mem::transmute::<usize, _>(addr) }
            })
        };
    }
    if let Ok(addr) = find(fg, c"xefgSwapChainGetVersion") {
        let mut fg_ver = Version::default();
        // SAFETY: `xefgSwapChainGetVersion(xefg_swapchain_version_t*) -> i32`.
        let get_fg_ver: unsafe extern "C" fn(*mut Version) -> i32 = unsafe { std::mem::transmute(addr) };
        // SAFETY: stack output struct.
        if unsafe { get_fg_ver(&mut fg_ver) } == SUCCESS {
            let _ = VERSION.set(format!("{}.{}.{}", fg_ver.major, fg_ver.minor, fg_ver.patch));
        }
    }
    if let Ok(addr) = find(xell, c"xellGetVersion") {
        let mut xell_ver = Version::default();
        // SAFETY: `xellGetVersion(xell_version_t*) -> i32`.
        let get_xell_ver: unsafe extern "C" fn(*mut Version) -> i32 = unsafe { std::mem::transmute(addr) };
        // SAFETY: stack output struct.
        if unsafe { get_xell_ver(&mut xell_ver) } == SUCCESS {
            let _ = XELL_VERSION.set(format!("{}.{}.{}", xell_ver.major, xell_ver.minor, xell_ver.patch));
        }
    }
    let set_interpolated = opt_f!(fg, c"xefgSwapChainSetNumInterpolatedFrames");
    tracing::info!(
        dir = %dir.display(),
        xefg = VERSION.get().map_or("?", String::as_str),
        xell = XELL_VERSION.get().map_or("?", String::as_str),
        multi_frame = set_interpolated.is_some(),
        "XeSS-FG + XeLL: libraries loaded"
    );
    Ok(Api {
        create: f!(fg, c"xefgSwapChainD3D12CreateContext"),
        destroy: f!(fg, c"xefgSwapChainDestroy"),
        set_logging: f!(fg, c"xefgSwapChainSetLoggingCallback"),
        set_latency: f!(fg, c"xefgSwapChainSetLatencyReduction"),
        init_from_desc: f!(fg, c"xefgSwapChainD3D12InitFromSwapChainDesc"),
        swap_chain_ptr: f!(fg, c"xefgSwapChainD3D12GetSwapChainPtr"),
        properties: f!(fg, c"xefgSwapChainGetProperties"),
        set_interpolated,
        set_enabled: f!(fg, c"xefgSwapChainSetEnabled"),
        tag_resource: f!(fg, c"xefgSwapChainD3D12TagFrameResource"),
        tag_constants: f!(fg, c"xefgSwapChainTagFrameConstants"),
        set_present_id: f!(fg, c"xefgSwapChainSetPresentId"),
        last_status: f!(fg, c"xefgSwapChainGetLastPresentStatus"),
        xell_create: f!(xell, c"xellD3D12CreateContext"),
        xell_destroy: f!(xell, c"xellDestroyContext"),
        xell_sleep_mode: f!(xell, c"xellSetSleepMode"),
        xell_sleep: f!(xell, c"xellSleep"),
        xell_marker: f!(xell, c"xellAddMarkerData"),
    })
}

fn load() -> Result<Api, String> {
    if !supported() {
        return Err("unsupported GPU vendor or Wine/Proton runtime".to_owned());
    }
    let mut errors = Vec::new();
    for dir in crate::xess::search_dirs() {
        match load_from_dir(&dir) {
            Ok(api) => return Ok(api),
            Err(e) => errors.push(e),
        }
    }
    Err(if errors.is_empty() {
        "no search directory for libxess_fg.dll / libxell.dll".to_owned()
    } else {
        errors.join("; ")
    })
}

fn api() -> Option<&'static Api> {
    if !supported() {
        return None;
    }
    match API.get_or_init(load) {
        Ok(api) => Some(api),
        Err(why) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                failed(format!("its libraries did not load: {why}"));
                tracing::warn!(why, "XeSS frame generation: not loaded; frames are presented as they are");
            }
            None
        }
    }
}

unsafe extern "C" fn log(message: *const c_char, level: u32, _: *mut c_void) {
    if message.is_null() {
        return;
    }
    // SAFETY: the SDK passes a NUL-terminated UTF-8 message for the duration of the callback.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::warn!(%text, "XeSS frame generation");
    } else {
        tracing::info!(%text, "XeSS frame generation");
    }
}

/// Running XeSS-FG + XeLL contexts, frame id, active init flags, and present telemetry.
struct Running {
    fg: Handle,
    xell: Handle,
    id: u32,
    flags: u32,
    interpolated: u32,
    most: u32,
    enabled: bool,
    tagged: bool,
    slept: Option<u32>,
    last_present: Option<std::time::Instant>,
    meter: Meter,
}

/// Periodic 5 s summary of presents through Intel's swap chain.
struct Meter {
    start: std::time::Instant,
    last: Option<std::time::Instant>,
    presents: u32,
    shown: u64,
    longest_ms: f32,
    over_50: u32,
    over_100: u32,
    untagged: u32,
    pauses: u32,
    sleep_ms: f64,
    sleep_longest_ms: f32,
}

impl Meter {
    fn new() -> Meter {
        Meter {
            start: std::time::Instant::now(),
            last: None,
            presents: 0,
            shown: 0,
            longest_ms: 0.0,
            over_50: 0,
            over_100: 0,
            untagged: 0,
            pauses: 0,
            sleep_ms: 0.0,
            sleep_longest_ms: 0.0,
        }
    }

    fn presented(&mut self, shown: u32) {
        let now = std::time::Instant::now();
        if let Some(last) = self.last {
            let ms = now.duration_since(last).as_secs_f32() * 1000.0;
            self.longest_ms = self.longest_ms.max(ms);
            self.over_50 += u32::from(ms > 50.0);
            self.over_100 += u32::from(ms > 100.0);
        }
        self.last = Some(now);
        self.presents += 1;
        self.shown += u64::from(shown.max(1));
        let secs = now.duration_since(self.start).as_secs_f64();
        if secs >= 5.0 {
            tracing::info!(
                "XeSS frame generation: {:.1} presents a second, {:.1} pictures shown; between presents longest {:.1} ms, {} over 50 ms, {} over 100 ms; {} without inputs, {} paused; XeLL waited {:.1} ms a present, longest {:.1}",
                f64::from(self.presents) / secs,
                self.shown as f64 / secs,
                self.longest_ms,
                self.over_50,
                self.over_100,
                self.untagged,
                self.pauses,
                self.sleep_ms / f64::from(self.presents.max(1)),
                self.sleep_longest_ms,
            );
            let last = self.last;
            *self = Meter::new();
            self.last = last;
        }
    }
}

// SAFETY: accessed only under the host presenter lock (via `RUNNING`).
unsafe impl Send for Running {}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

fn held() -> std::sync::MutexGuard<'static, Option<Running>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Creates Intel's XeSS-FG proxy swap chain for `hwnd` on native Windows Intel when
/// `frame_generator` is `auto` or `xess` and both DLLs exist.
/// Returns `None` on non-Intel GPUs, Wine/Proton, missing DLLs, or initialization failure so
/// the caller creates the standard swap chain cleanly.
pub(crate) fn swap_chain(
    factory: &IDXGIFactory2,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<IDXGISwapChain3> {
    if !wanted_at_create() || !installed() {
        return None;
    }
    let api = api()?;
    let mut xell = null_mut();
    // SAFETY: live host device and stack out-pointer.
    let xell_code = unsafe { (api.xell_create)(device.as_raw(), &mut xell) };
    if xell_code != SUCCESS || xell.is_null() {
        failed(format!("XeLL context not made ({xell_code})"));
        tracing::warn!(code = xell_code, "XeSS frame generation: XeLL context could not be made; presenting without it");
        return None;
    }
    // SAFETY: live XeLL context. Enable `bLowLatencyMode` (bit 0) as required by XeSS-FG SDK.
    let sleep_code = unsafe { (api.xell_sleep_mode)(xell, &SleepParams { minimum_interval_us: 0, bits: 1 }) };
    tracing::info!(
        version = XELL_VERSION.get().map_or("?", String::as_str),
        sleep_mode_result = sleep_code,
        low_latency = true,
        "XeLL: initialized and low-latency mode enabled"
    );

    let mut fg = null_mut();
    // SAFETY: live D3D12 device and stack out-pointer.
    let fg_code = unsafe { (api.create)(device.as_raw(), &mut fg) };
    if fg_code != SUCCESS || fg.is_null() {
        // SAFETY: live XeLL context created above; release on failure path.
        unsafe { (api.xell_destroy)(xell) };
        failed(format!("not supported on this device ({fg_code})"));
        tracing::warn!(code = fg_code, "XeSS frame generation: not supported on this device; presenting without it");
        return None;
    }
    let flags = PREFERRED_INIT_FLAGS.load(Relaxed);
    let params = InitParams {
        application_swap_chain: null_mut(),
        init_flags: flags,
        max_interpolated_frames: u32::MAX,
        creation_node_mask: 0,
        visible_node_mask: 0,
        temp_buffer_heap: null_mut(),
        buffer_heap_offset: 0,
        temp_texture_heap: null_mut(),
        texture_heap_offset: 0,
        pipeline_library: null_mut(),
        ui_mode: UI_MODE_AUTO,
    };
    let mut chain = null_mut();
    // SAFETY: live handles; desc, factory, and queue outlive the call.
    let code = unsafe {
        (api.set_logging)(fg, LOG_WARNING, log, null_mut());
        (api.set_latency)(fg, xell);
        let code = (api.init_from_desc)(fg, hwnd, desc, null(), queue.as_raw(), factory.as_raw(), &params);
        if code == SUCCESS {
            (api.swap_chain_ptr)(fg, &IDXGISwapChain4::IID, &mut chain)
        } else {
            code
        }
    };
    if code != SUCCESS || chain.is_null() {
        // SAFETY: destroy XeFG before XeLL (XeFG holds a reference to XeLL).
        unsafe {
            (api.destroy)(fg);
            (api.xell_destroy)(xell);
        }
        failed(format!("its swap chain not made ({code}, init_flags={flags:#x})"));
        tracing::warn!(
            code,
            init_flags = format_args!("{flags:#x}"),
            "XeSS frame generation: its swap chain could not be made; presenting without it"
        );
        return None;
    }
    let mut props = Properties::default();
    // SAFETY: live context and stack output struct.
    unsafe { (api.properties)(fg, &mut props) };
    let most = if api.set_interpolated.is_some() {
        props.max_supported_interpolations.max(1)
    } else {
        1
    };
    let interpolated = asked().saturating_sub(1).clamp(1, most);
    if let Some(set_interpolated) = api.set_interpolated {
        // SAFETY: live context.
        let _ = unsafe { set_interpolated(fg, interpolated) };
    }
    // SAFETY: SDK hands out an owned COM reference to `IDXGISwapChain4`.
    let swap_chain = match unsafe { IDXGISwapChain4::from_raw(chain) }.cast::<IDXGISwapChain3>() {
        Ok(sc) => sc,
        Err(e) => {
            // `IDXGISwapChain4` dropped above; refcount is 0 so destroy is safe.
            unsafe {
                (api.destroy)(fg);
                (api.xell_destroy)(xell);
            }
            failed(format!("swap chain cast failed ({e})"));
            tracing::warn!(error = %e, "XeSS frame generation: IDXGISwapChain3 cast failed");
            return None;
        }
    };
    clear_failed();
    tracing::info!(
        version = VERSION.get().map_or("?", String::as_str),
        xell_version = XELL_VERSION.get().map_or("?", String::as_str),
        init_flags = format_args!("{flags:#x}"),
        asked = asked(),
        most = most + 1,
        back_buffer = format_args!("{}x{} format {}", desc.Width, desc.Height, desc.Format.0),
        multiplier = interpolated + 1,
        ui_mode = "auto",
        "XeSS frame generation: its swap chain presents"
    );
    *held() = Some(Running {
        fg,
        xell,
        id: 0,
        flags,
        interpolated,
        most,
        enabled: false,
        tagged: false,
        slept: None,
        last_present: None,
        meter: Meter::new(),
    });
    MADE.store(true, Relaxed);
    LAST_SHOWN_PER_FRAME.store(1, Relaxed);
    Some(swap_chain)
}

/// Pauses XeFG cleanly before `ResizeBuffers` or teardown (after the GPU queue has settled)
/// so internal frame history resets cleanly.
pub(crate) fn before_resize() {
    let mut running = held();
    let Some(r) = running.as_mut() else { return };
    let Some(api) = api() else { return };
    r.tagged = false;
    r.last_present = None;
    set_enabled(api, r, false);
}

/// Destroys active XeFG + XeLL contexts.
/// Caller MUST settle the GPU and drop every COM reference to the XeFG `IDXGISwapChain3`
/// before calling this so `xefgSwapChainDestroy` sees zero live swap-chain references.
pub(crate) fn destroy() {
    let taken = held().take();
    MADE.store(false, Relaxed);
    LAST_SHOWN_PER_FRAME.store(1, Relaxed);
    let Some(mut r) = taken else { return };
    let Some(api) = api() else { return };
    set_enabled(api, &mut r, false);
    // SAFETY: swap chain COM references have been released and GPU settled by caller.
    let fg_res = unsafe { (api.destroy)(r.fg) };
    let xell_res = unsafe { (api.xell_destroy)(r.xell) };
    if fg_res != SUCCESS || xell_res != SUCCESS {
        tracing::warn!(
            fg_res,
            xell_res,
            "XeSS frame generation: context destroy returned non-zero status"
        );
    }
}

/// Takes the last submitted upscaler inputs for XeFG (before command-list recording so
/// Hazard B4 flag mismatches can settle and re-init cleanly without holding a back buffer).
pub(crate) fn take_inputs() -> Option<XefgInputs> {
    crate::dlssfg::take_for_xefg()
}

/// Active `initFlags` of the running XeFG context (0 when inactive).
pub(crate) fn active_flags() -> u32 {
    held().as_ref().map_or(0, |r| r.flags)
}

/// Hazard B4 check: returns `Some(want_flags)` when the running XeFG context was initialized
/// with different flags than `input` requires and one-shot re-init has not yet been attempted.
pub(crate) fn needs_reinit(input: &XefgInputs) -> Option<u32> {
    if asked() == 0 || REINIT_ATTEMPTED.load(Relaxed) {
        return None;
    }
    let want = init_flags_for(input.depth_inverted, input.vectors_jittered, input.vectors_at_output);
    let running = held();
    let r = running.as_ref()?;
    (want != r.flags).then_some(want)
}

/// Tears down the old XeFG context (after `Presenter` has dropped its swap chain) and sets
/// `PREFERRED_INIT_FLAGS = flags` for the immediate one-shot re-init.
pub(crate) fn prepare_reinit(flags: u32) {
    REINIT_ATTEMPTED.store(true, Relaxed);
    PREFERRED_INIT_FLAGS.store(flags, Relaxed);
    destroy();
}

fn flat(m: [[f32; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0; 16];
    for (i, row) in m.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(row);
    }
    out
}

const IDENTITY: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

/// Clamps elapsed frame render time in milliseconds to a finite strictly-positive value (or `0.0`).
fn frame_render_time_ms(elapsed_ms: f32) -> f32 {
    if elapsed_ms.is_finite() && elapsed_ms > 0.0 {
        elapsed_ms
    } else {
        0.0
    }
}

fn elapsed_frame_ms(last_present: Option<std::time::Instant>, now: std::time::Instant) -> f32 {
    last_present.map_or(0.0, |last| {
        frame_render_time_ms(now.saturating_duration_since(last).as_secs_f32() * 1000.0)
    })
}

/// Tags the frame about to be presented on `copy` (the present copy list, never split by
/// `LARP_LIST_CUT`): legacy-state depth, motion vectors, and camera/timing constants.
///
/// With `UI_MODE_AUTO`, XeSS-FG handles UI automatically without `RES_HUDLESS_COLOR`, so
/// `_hudless` is intentionally unused and frames without a hudless capture are never dropped.
///
/// Returns any `(depth, vectors)` input textures taken so the caller can retire them after
/// `copy` is submitted.
pub(crate) fn tag(
    copy: &HostList,
    input: Option<XefgInputs>,
    _hudless: Option<(&ID3D12Resource, D3D12_RESOURCE_STATES, [u32; 2])>,
) -> Option<(ID3D12Resource, ID3D12Resource)> {
    let mut running = held();
    let Some(r) = running.as_mut() else {
        return input.map(|i| (i.depth, i.vectors));
    };
    let Some(api) = api() else {
        return input.map(|i| (i.depth, i.vectors));
    };
    let id = r.id;
    sleep(api, r);
    // SAFETY: live XeLL context; markers for this frame id.
    unsafe {
        for marker in [XELL_SIMULATION_START, XELL_SIMULATION_END, XELL_RENDERSUBMIT_START] {
            (api.xell_marker)(r.xell, id, marker);
        }
    }
    r.tagged = false;
    let want = asked();
    if want == 0 {
        set_enabled(api, r, false);
        return input.map(|i| (i.depth, i.vectors));
    }
    let interpolated = (want - 1).clamp(1, r.most);
    if interpolated != r.interpolated {
        set_enabled(api, r, false);
        if let Some(set_interpolated) = api.set_interpolated {
            // SAFETY: live context, generation paused.
            let code = unsafe { set_interpolated(r.fg, interpolated) };
            tracing::info!(
                from = r.interpolated + 1,
                to = interpolated + 1,
                code,
                "XeSS frame generation: multiplier changed"
            );
            if code == SUCCESS {
                r.interpolated = interpolated;
            }
        }
    }
    let Some(input) = input else {
        r.meter.untagged += 1;
        set_enabled(api, r, false);
        return None;
    };
    let want_flags = init_flags_for(input.depth_inverted, input.vectors_jittered, input.vectors_at_output);
    if want_flags != r.flags {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                made = format_args!("{:#x}", r.flags),
                frame = format_args!("{:#x}", want_flags),
                "XeSS frame generation: init flags mismatch persists after re-init; presenting without interpolation (said once)"
            );
        }
        failed(format!("init flag mismatch (context {:#x}, frame {:#x})", r.flags, want_flags));
        set_enabled(api, r, false);
        return Some((input.depth, input.vectors));
    }
    if input.render.contains(&0)
        || input.vectors_size.contains(&0)
        || !input.jitter.iter().chain(&input.vectors_scale).all(|v| v.is_finite())
    {
        r.meter.untagged += 1;
        set_enabled(api, r, false);
        return Some((input.depth, input.vectors));
    }
    let tag_res = |kind: u32, res: &ID3D12Resource, res_size: [u32; 2], state: D3D12_RESOURCE_STATES| ResourceData {
        kind,
        validity: RV_ONLY_NOW,
        base: [0, 0],
        size: res_size,
        resource: res.as_raw(),
        incoming_state: state.0,
    };
    let rest = crate::dlssfg::XEFG_INPUT_STATE;
    let (view, projection) = input.camera.map_or((IDENTITY, IDENTITY), |(v, p)| (flat(v), flat(p)));
    let motion_scale = input.vectors_scale.map(|v| if v == 0.0 || !v.is_finite() { 1.0 } else { v });
    let now = std::time::Instant::now();
    let frame_ms = if r.enabled { elapsed_frame_ms(r.last_present, now) } else { 0.0 };
    let constants = FrameConstants {
        view,
        projection,
        jitter: input.jitter,
        motion_scale,
        reset_history: u32::from(input.reset || !r.enabled),
        frame_render_time: frame_ms,
    };
    {
        static TAGS: AtomicU64 = AtomicU64::new(0);
        let n = TAGS.fetch_add(1, Relaxed);
        if n < 3 || n % 600 == 0 {
            let desc = |res: &ID3D12Resource| {
                // SAFETY: live resource.
                let d = unsafe { res.GetDesc() };
                format!("{}x{} format {}", d.Width, d.Height, d.Format.0)
            };
            tracing::info!(
                tag = n,
                id,
                vectors = format_args!("{} tagged {}x{}", desc(&input.vectors), input.vectors_size[0], input.vectors_size[1]),
                depth = format_args!("{} tagged {}x{}", desc(&input.depth), input.render[0], input.render[1]),
                input_state = format_args!("{:#x}", rest.0),
                vectors_scale = format_args!("{} {}", motion_scale[0], motion_scale[1]),
                jitter = format_args!("{:.3} {:.3}", input.jitter[0], input.jitter[1]),
                reset = constants.reset_history,
                frame_ms = format_args!("{frame_ms:.2}"),
                flags = format_args!("depth_inverted {} jittered {} at_output {}", input.depth_inverted, input.vectors_jittered, input.vectors_at_output),
                camera = input.camera.is_some(),
                interpolated = r.interpolated,
                "XeSS frame generation: inputs"
            );
        }
    }
    let raw = copy.list().as_raw();
    // SAFETY: live context, open present copy list, and legacy-state resources kept alive on
    // `copy` and retired by the caller after submission.
    let code = unsafe {
        let mut code = (api.tag_resource)(r.fg, raw, id, &tag_res(RES_DEPTH, &input.depth, input.render, rest));
        if code == SUCCESS {
            code = (api.tag_resource)(r.fg, raw, id, &tag_res(RES_MOTION_VECTOR, &input.vectors, input.vectors_size, rest));
        }
        if code == SUCCESS {
            code = (api.tag_constants)(r.fg, id, &constants);
        }
        code
    };
    copy.keep(&input.depth);
    copy.keep(&input.vectors);
    if code != SUCCESS {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(code, "XeSS frame generation: a frame could not be tagged; presented as it is (said once)");
        }
        failed(format!("tagging frame resources failed ({code})"));
        set_enabled(api, r, false);
        return Some((input.depth, input.vectors));
    }
    clear_failed();
    r.tagged = true;
    set_enabled(api, r, true);
    r.last_present = Some(now);
    Some((input.depth, input.vectors))
}

/// XeLL's wait before frame `r.id`, strictly once per id.
fn sleep(api: &Api, r: &mut Running) {
    if r.slept != Some(r.id) {
        let started = std::time::Instant::now();
        // SAFETY: live XeLL context.
        unsafe { (api.xell_sleep)(r.xell, r.id) };
        let ms = started.elapsed().as_secs_f32() * 1000.0;
        r.meter.sleep_ms += f64::from(ms);
        r.meter.sleep_longest_ms = r.meter.sleep_longest_ms.max(ms);
        r.slept = Some(r.id);
    }
}

fn set_enabled(api: &Api, r: &mut Running, on: bool) {
    if r.enabled != on {
        // SAFETY: live context.
        unsafe { (api.set_enabled)(r.fg, u32::from(on)) };
        r.enabled = on;
        r.last_present = None;
        if !on {
            r.meter.pauses += 1;
            LAST_SHOWN_PER_FRAME.store(1, Relaxed);
        }
    }
}

/// Right before `Present`: emit XeLL markers and hand the frame's `presentId` to XeSS-FG.
pub(crate) fn before_present() {
    let running = held();
    let Some(r) = running.as_ref() else { return };
    let Some(api) = api() else { return };
    // SAFETY: live contexts.
    unsafe {
        (api.xell_marker)(r.xell, r.id, XELL_RENDERSUBMIT_END);
        (api.set_present_id)(r.fg, r.id);
        (api.xell_marker)(r.xell, r.id, XELL_PRESENT_START);
    }
}

/// Right after `Present`: record honest `framesPresented`, advance frame id, and run XeLL sleep
/// for the next frame.
pub(crate) fn after_present() {
    let mut running = held();
    let Some(r) = running.as_mut() else { return };
    let Some(api) = api() else { return };
    let mut status = PresentStatus::default();
    // SAFETY: live contexts and stack output struct.
    unsafe {
        (api.xell_marker)(r.xell, r.id, XELL_PRESENT_END);
        (api.last_status)(r.fg, &mut status);
    }
    let actual = shown_per_frame_from_status(r.enabled, &status);
    LAST_SHOWN_PER_FRAME.store(actual, Relaxed);
    r.id = r.id.wrapping_add(1);
    r.meter.presented(status.frames_presented);
    // Next frame starts here on the presenting thread: XeLL's wait for it.
    sleep(api, r);
    if r.enabled && status.frame_gen_result < 0 {
        tracing::warn!(
            result = status.frame_gen_result,
            "XeSS frame generation: generating failed; paused for this frame"
        );
        set_enabled(api, r, false);
        return;
    }
    if actual > 1 && GENERATED.fetch_add(u64::from(actual - 1), Relaxed) == 0 {
        tracing::info!(shown = actual, "XeSS frame generation: generating");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xefg_vendor_platform_gate_is_native_windows_intel_only() {
        assert!(supported_for(INTEL_VENDOR_ID, false));
        // Wine/Proton on Intel must stay off (Hazard B5).
        assert!(!supported_for(INTEL_VENDOR_ID, true));
        // NVIDIA, AMD, unknown/unset vendors must stay off even on native Windows.
        assert!(!supported_for(0x10de, false));
        assert!(!supported_for(0x10de, true));
        assert!(!supported_for(0x1002, false));
        assert!(!supported_for(0x1002, true));
        assert!(!supported_for(0, false));
    }

    #[test]
    fn xefg_missing_dlls_fallback_requires_both_xell_and_xefg() {
        let base = std::env::temp_dir().join(format!("larp_xefg_test_{}", std::process::id()));
        let empty = base.join("empty");
        let only_fg = base.join("only_fg");
        let only_xell = base.join("only_xell");
        let both = base.join("both");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&only_fg).unwrap();
        std::fs::create_dir_all(&only_xell).unwrap();
        std::fs::create_dir_all(&both).unwrap();
        std::fs::write(only_fg.join("libxess_fg.dll"), b"").unwrap();
        std::fs::write(only_xell.join("libxell.dll"), b"").unwrap();
        std::fs::write(both.join("libxess_fg.dll"), b"").unwrap();
        std::fs::write(both.join("libxell.dll"), b"").unwrap();

        assert!(!dlls_present_in(&[]));
        assert!(!dlls_present_in(&[empty.clone()]));
        assert!(!dlls_present_in(&[only_fg.clone()]));
        assert!(!dlls_present_in(&[only_xell.clone()]));
        // Even if split across two different folders, both must live in the same folder.
        assert!(!dlls_present_in(&[only_fg.clone(), only_xell.clone()]));
        assert!(dlls_present_in(&[empty, only_fg, both]));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn xefg_init_flags_and_honest_shown_per_frame_readout() {
        assert_eq!(init_flags_for(false, false, false), INIT_NONE);
        assert_eq!(init_flags_for(true, false, false), INIT_INVERTED_DEPTH);
        assert_eq!(init_flags_for(false, true, false), INIT_JITTERED_MV);
        assert_eq!(init_flags_for(false, false, true), INIT_HIGH_RES_MV);
        assert_eq!(
            init_flags_for(true, true, true),
            INIT_INVERTED_DEPTH | INIT_JITTERED_MV | INIT_HIGH_RES_MV
        );

        let ok_2x = PresentStatus { frames_presented: 2, frame_gen_result: SUCCESS, is_frame_gen_enabled: 1 };
        let ok_3x = PresentStatus { frames_presented: 3, frame_gen_result: SUCCESS, is_frame_gen_enabled: 1 };
        let ok_1x = PresentStatus { frames_presented: 1, frame_gen_result: SUCCESS, is_frame_gen_enabled: 1 };
        let ok_0x = PresentStatus { frames_presented: 0, frame_gen_result: SUCCESS, is_frame_gen_enabled: 1 };
        let fg_disabled = PresentStatus { frames_presented: 2, frame_gen_result: SUCCESS, is_frame_gen_enabled: 0 };
        let fg_error = PresentStatus { frames_presented: 3, frame_gen_result: -14, is_frame_gen_enabled: 1 };

        // Honest readout: exact `frames_presented` only when enabled & healthy; 1 otherwise.
        assert_eq!(shown_per_frame_from_status(true, &ok_2x), 2);
        assert_eq!(shown_per_frame_from_status(true, &ok_3x), 3);
        assert_eq!(shown_per_frame_from_status(true, &ok_1x), 1);
        assert_eq!(shown_per_frame_from_status(true, &ok_0x), 1);
        assert_eq!(shown_per_frame_from_status(false, &ok_2x), 1);
        assert_eq!(shown_per_frame_from_status(true, &fg_disabled), 1);
        assert_eq!(shown_per_frame_from_status(true, &fg_error), 1);
    }

    #[test]
    fn xefg_init_params_layout_and_ui_mode_auto() {
        assert_eq!(size_of::<InitParams>(), 72);
        assert_eq!(offset_of!(InitParams, ui_mode), 64);
        assert_eq!(UI_MODE_AUTO, 0);
    }

    #[test]
    fn xefg_frame_render_time_is_finite_and_non_negative() {
        use std::time::{Duration, Instant};

        assert_eq!(frame_render_time_ms(16.666), 16.666);
        assert_eq!(frame_render_time_ms(0.0), 0.0);
        assert_eq!(frame_render_time_ms(-0.0), 0.0);
        assert_eq!(frame_render_time_ms(-12.5), 0.0);
        assert_eq!(frame_render_time_ms(f32::NAN), 0.0);
        assert_eq!(frame_render_time_ms(f32::INFINITY), 0.0);
        assert_eq!(frame_render_time_ms(f32::NEG_INFINITY), 0.0);

        let t0 = Instant::now();
        let t1 = t0 + Duration::from_micros(16_667);
        assert_eq!(elapsed_frame_ms(None, t0), 0.0);
        assert_eq!(elapsed_frame_ms(Some(t0), t0), 0.0);
        assert_eq!(elapsed_frame_ms(Some(t1), t0), 0.0);
        let dt = elapsed_frame_ms(Some(t0), t1);
        assert!((dt - 16.667).abs() < 0.01, "unexpected dt {dt}");
    }
}
