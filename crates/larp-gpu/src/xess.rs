//! Intel XeSS Super Resolution in place of the title's FidelityFX upscaler:
//! the fourth answer of [`crate::dlss`], from Intel's `libxess.dll` loaded at
//! run time from `LARP_XESS_PATH` (file or directory) or beside `larp.exe`
//! (`xess\libxess.dll` / `libxess.dll`).
//!
//! Each dispatch translates the title's `ffxDispatchDescUpscale` into a
//! `xessD3D12Execute` call on the title's host command list, transitions any
//! input or output resource whose title state lacks compute-read / unordered-
//! access (matching [`crate::fsr`]), applies [`crate::sharpen`] if opted in,
//! and forwards depth, motion vectors, jitter, and camera parameters to frame
//! generation ([`crate::dlssfg::dispatched`]) with exact [`crate::fsr`] parity
//! so XeSS SR + MVFG / FSR FG work together cleanly.

use std::ffi::{CStr, OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_SRV, D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
    D3D12_FEATURE_DATA_FORMAT_SUPPORT, D3D12_FEATURE_FORMAT_SUPPORT,
    D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW, D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE,
    D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_ROOT_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER,
    D3D12_ROOT_PARAMETER_0, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_SHADER_BYTECODE,
    D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SHADER_RESOURCE_VIEW_DESC_0, D3D12_SHADER_VISIBILITY_ALL,
    D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_TEX2D_SRV, D3D12_TEX2D_UAV, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    D3D12_UAV_DIMENSION_TEXTURE2D, D3D12_UNORDERED_ACCESS_VIEW_DESC,
    D3D12_UNORDERED_ACCESS_VIEW_DESC_0, ID3D12DescriptorHeap, ID3D12Device, ID3D12Device1,
    ID3D12PipelineLibrary, ID3D12PipelineState, ID3D12Resource, ID3D12RootSignature,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_FORMAT_R32G32B32A32_FLOAT,
    DXGI_FORMAT_R32G32B32A32_TYPELESS, DXGI_SAMPLE_DESC,
};
use windows::core::{Interface, s};

use crate::ffx::{self, Header};
use crate::host::HostList;
use crate::object::This;

const DLL: &str = "libxess.dll";
const SUCCESS: i32 = 0;

/// What the card's time in a XeSS dispatch goes under (`crate::cardzones`).
pub(crate) const CARD_UPSCALING: &str = "layer: XeSS upscaling";
const CARD_SANITIZE: &str = "layer: XeSS sanitize";

// XeSS SDK 2.x/3.x types (xess.h, xess_d3d12.h).
type XessContext = *mut c_void;
type XessResult = i32;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Size2 {
    x: u32,
    y: u32,
}

const QUALITY_ULTRA_PERFORMANCE: i32 = 100;
const QUALITY_PERFORMANCE: i32 = 101;
const QUALITY_BALANCED: i32 = 102;
const QUALITY_QUALITY: i32 = 103;
const QUALITY_ULTRA_QUALITY: i32 = 104;
const QUALITY_ULTRA_QUALITY_PLUS: i32 = 105;
const QUALITY_AA: i32 = 106;

const QUALITIES: [(i32, &str); 7] = [
    (QUALITY_AA, "native AA"),
    (QUALITY_ULTRA_QUALITY_PLUS, "ultra quality plus"),
    (QUALITY_ULTRA_QUALITY, "ultra quality"),
    (QUALITY_QUALITY, "quality"),
    (QUALITY_BALANCED, "balanced"),
    (QUALITY_PERFORMANCE, "performance"),
    (QUALITY_ULTRA_PERFORMANCE, "ultra performance"),
];

const FLAG_HIGH_RES_MV: u32 = 1 << 0;
const FLAG_INVERTED_DEPTH: u32 = 1 << 1;
const FLAG_EXPOSURE_SCALE_TEXTURE: u32 = 1 << 2;
const FLAG_RESPONSIVE_PIXEL_MASK: u32 = 1 << 3;
const FLAG_LDR_INPUT_COLOR: u32 = 1 << 6;
const FLAG_JITTERED_MV: u32 = 1 << 7;
const FLAG_ENABLE_AUTOEXPOSURE: u32 = 1 << 8;

/// `FFX_UPSCALE_ENABLE_*` create flags from `ffx_upscale.h`.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

#[repr(C)]
struct InitParams {
    output: Size2,
    quality: i32,
    flags: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
}

#[repr(C)]
struct ExecuteParams {
    color: *mut c_void,
    velocity: *mut c_void,
    depth: *mut c_void,
    exposure_scale: *mut c_void,
    responsive_mask: *mut c_void,
    output: *mut c_void,
    jitter_x: f32,
    jitter_y: f32,
    exposure_scale_value: f32,
    reset_history: u32,
    input_width: u32,
    input_height: u32,
    input_color_base: Size2,
    input_motion_vector_base: Size2,
    input_depth_base: Size2,
    input_responsive_mask_base: Size2,
    reserved0: Size2,
    output_color_base: Size2,
    descriptor_heap: *mut c_void,
    descriptor_heap_offset: u32,
}

/// `ffxDispatchDescUpscale` (matching `crate::fsr`).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour, depth, motion vectors, exposure, reactive, transparency and
    /// composition, output.
    resources: [ffx::Resource; 7],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<InitParams>() == 64);
    assert!(std::mem::size_of::<ExecuteParams>() == 136);
    assert!(std::mem::size_of::<DispatchUpscale>() == 0x1B0);
};

const COLOR: usize = 0;
const DEPTH: usize = 1;
const MOTION: usize = 2;
const EXPOSURE: usize = 3;
const REACTIVE: usize = 4;
const OUTPUT: usize = 6;
const USED_SLOTS: [usize; 6] = [COLOR, DEPTH, MOTION, EXPOSURE, REACTIVE, OUTPUT];
const REQUIRED: [usize; 4] = [COLOR, DEPTH, MOTION, OUTPUT];

type CreateContextFn = unsafe extern "C" fn(device: *mut c_void, context: *mut XessContext) -> XessResult;
type InitFn = unsafe extern "C" fn(context: XessContext, params: *const InitParams) -> XessResult;
type ExecuteFn = unsafe extern "C" fn(context: XessContext, list: *mut c_void, params: *const ExecuteParams) -> XessResult;
type OptimalInputFn = unsafe extern "C" fn(
    context: XessContext,
    output: *const Size2,
    quality: i32,
    optimal: *mut Size2,
    min: *mut Size2,
    max: *mut Size2,
) -> XessResult;
type SetScaleFn = unsafe extern "C" fn(context: XessContext, x: f32, y: f32) -> XessResult;
type SetExposureFn = unsafe extern "C" fn(context: XessContext, scale: f32) -> XessResult;
type DestroyContextFn = unsafe extern "C" fn(context: XessContext) -> XessResult;
type GetVersionFn = unsafe extern "C" fn(version: *mut [u16; 4]) -> XessResult;

struct Api {
    create_context: CreateContextFn,
    init: InitFn,
    execute: ExecuteFn,
    optimal_input: OptimalInputFn,
    set_velocity_scale: SetScaleFn,
    set_jitter_scale: SetScaleFn,
    set_exposure_multiplier: Option<SetExposureFn>,
    destroy_context: DestroyContextFn,
}

// SAFETY: plain function pointers into a DLL that stays loaded for the process.
unsafe impl Send for Api {}
// SAFETY: as above.
unsafe impl Sync for Api {}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static PREPARED: OnceLock<Result<String, String>> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();

static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// Candidate folders holding Intel's XeSS DLLs (`LARP_XESS_PATH`,
/// `<exe_dir>\xess`, `<exe_dir>`). Shared with [`crate::xefg`].
fn search_dirs_in(
    env_val: Option<&OsStr>,
    exe_dir: Option<&Path>,
    is_file: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(path) = env_val.and_then(larp_core::config::env_path_value) {
        let is_dll_file = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
            || is_file(&path);
        let dir = if is_dll_file {
            path.parent().map(Path::to_path_buf)
        } else {
            Some(path)
        };
        if let Some(dir) = dir.filter(|d| !d.as_os_str().is_empty()) {
            dirs.push(dir);
        }
    }
    if let Some(dir) = exe_dir {
        let sub = dir.join("xess");
        if !dirs.contains(&sub) {
            dirs.push(sub);
        }
        let here = dir.to_path_buf();
        if !dirs.contains(&here) {
            dirs.push(here);
        }
    }
    dirs
}

/// Candidate folders holding Intel's XeSS DLLs (`LARP_XESS_PATH`,
/// `<exe_dir>\xess`, `<exe_dir>`). Shared with [`crate::xefg`].
pub(crate) fn search_dirs() -> Vec<PathBuf> {
    let env = std::env::var_os("LARP_XESS_PATH");
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_deref().and_then(Path::parent);
    search_dirs_in(env.as_deref(), exe_dir, Path::is_file)
}

/// Resolves the `libxess.dll` path from `LARP_XESS_PATH` (file or directory)
/// or auto-discovers `<exe_dir>\xess\libxess.dll` and `<exe_dir>\libxess.dll`.
fn resolve_dll_path_in(
    env_val: Option<&OsStr>,
    exe_dir: Option<&Path>,
    is_file: impl Fn(&Path) -> bool,
) -> Result<PathBuf, String> {
    if let Some(path) = env_val.and_then(larp_core::config::env_path_value) {
        let is_dll_file = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
            || is_file(&path);
        return Ok(if is_dll_file { path } else { path.join(DLL) });
    }
    if let Some(dir) = exe_dir {
        let sub = dir.join("xess").join(DLL);
        if is_file(&sub) {
            return Ok(sub);
        }
        let beside = dir.join(DLL);
        if is_file(&beside) {
            return Ok(beside);
        }
        return Err(
            "LARP_XESS_PATH unset (and no xess\\libxess.dll or libxess.dll beside the executable)".to_owned(),
        );
    }
    Err("LARP_XESS_PATH unset (executable folder unknown)".to_owned())
}

fn resolve_dll_path() -> Result<PathBuf, String> {
    let env = std::env::var_os("LARP_XESS_PATH");
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_deref().and_then(Path::parent);
    resolve_dll_path_in(env.as_deref(), exe_dir, Path::is_file)
}

fn load() -> Result<(Api, String), String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };
    let path = resolve_dll_path()?;
    let path_display = path.display().to_string();
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated full path.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        let err = std::io::Error::last_os_error();
        tracing::warn!(path = %path_display, error = %err, "XeSS: failed to load libxess.dll");
        return Err(format!("{path_display} did not load ({err})"));
    }
    let find = |name: &CStr| -> Result<usize, String> {
        // SAFETY: a loaded module and a NUL-terminated export name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as usize)
            .ok_or_else(|| format!("{DLL} has no {}", name.to_string_lossy()))
    };
    // SAFETY: the XeSS SDK 2.x/3.x signatures for these exports.
    let api = unsafe {
        Api {
            create_context: std::mem::transmute::<usize, CreateContextFn>(find(c"xessD3D12CreateContext")?),
            init: std::mem::transmute::<usize, InitFn>(find(c"xessD3D12Init")?),
            execute: std::mem::transmute::<usize, ExecuteFn>(find(c"xessD3D12Execute")?),
            optimal_input: std::mem::transmute::<usize, OptimalInputFn>(find(c"xessGetOptimalInputResolution")?),
            set_velocity_scale: std::mem::transmute::<usize, SetScaleFn>(find(c"xessSetVelocityScale")?),
            set_jitter_scale: std::mem::transmute::<usize, SetScaleFn>(find(c"xessSetJitterScale")?),
            set_exposure_multiplier: find(c"xessSetExposureMultiplier")
                .ok()
                .map(|p| std::mem::transmute::<usize, SetExposureFn>(p)),
            destroy_context: std::mem::transmute::<usize, DestroyContextFn>(find(c"xessDestroyContext")?),
        }
    };
    let mut ver = [0u16; 4];
    if let Ok(get) = find(c"xessGetVersion") {
        // SAFETY: XeSS SDK `xessGetVersion(xess_version_t*)`.
        let code = unsafe { std::mem::transmute::<usize, GetVersionFn>(get)(&mut ver) };
        if code == SUCCESS && (ver[0] > 0 || ver[1] > 0 || ver[2] > 0) {
            let _ = VERSION.set(format!("{}.{}.{}", ver[0], ver[1], ver[2]));
        }
    }
    let v = VERSION.get().map_or("unknown", String::as_str);
    tracing::info!(path = %path_display, version = v, "XeSS: loaded libxess.dll");
    Ok((api, format!("XeSS {v} ({path_display})")))
}

fn api() -> Option<&'static Api> {
    API.get().and_then(|r| r.as_ref().ok())
}

/// Loads `libxess.dll` from `LARP_XESS_PATH` or beside `larp.exe` and resolves
/// its D3D12 entry points.
pub fn prepare() -> Result<String, String> {
    PREPARED
        .get_or_init(|| {
            let mut line = String::new();
            let res = API.get_or_init(|| match load() {
                Ok((api, desc)) => {
                    line = desc;
                    Ok(api)
                }
                Err(why) => {
                    tracing::info!(reason = %why, "XeSS: Super Resolution unavailable");
                    Err(why)
                }
            });
            match res {
                Ok(_) => Ok(line),
                Err(why) => Err(why.clone()),
            }
        })
        .clone()
}

/// XeSS can answer: [`prepare`] loaded `libxess.dll` cleanly.
pub fn ready() -> bool {
    PREPARED.get().is_some_and(Result::is_ok)
}

/// The loaded XeSS version string (e.g. `"2.1.0"` or `"3.0.2"`), if reported by `xessGetVersion`.
pub fn version() -> Option<String> {
    VERSION.get().cloned()
}

/// Parses an optional `"x,y"` multiplier override from an environment variable.
fn parse_pair(text: Option<&str>) -> [f32; 2] {
    let Some(t) = text else { return [1.0, 1.0] };
    let mut parts = t.split(',').map(|s| s.trim().parse::<f32>().ok());
    match (parts.next().flatten(), parts.next().flatten(), parts.next()) {
        (Some(x), Some(y), None) if x.is_finite() && y.is_finite() => [x, y],
        _ => [1.0, 1.0],
    }
}

fn env_pair(name: &str) -> [f32; 2] {
    parse_pair(std::env::var(name).ok().as_deref())
}

/// Parses `LARP_XESS_REACTIVE`: on by default (matching clean Phase 5B);
/// `0`/`off`/`false` disables passing the title's FSR reactive mask.
fn parse_reactive(val: Option<&str>) -> bool {
    !matches!(
        val.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false")
    )
}

fn reactive_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_reactive(std::env::var("LARP_XESS_REACTIVE").ok().as_deref());
        if !on {
            tracing::info!("XeSS: FSR reactive mask disabled (LARP_XESS_REACTIVE=0)");
        }
        on
    })
}

/// Parses `LARP_XESS_PRE_EXPOSURE`: off by default when `FLAG_ENABLE_AUTOEXPOSURE`
/// is active (XeSS auto-exposure already reads the pre-exposed HDR input buffer).
fn parse_pre_exposure_override(val: Option<&str>) -> bool {
    matches!(
        val.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "on" | "true")
    )
}

fn pre_exposure_override() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_pre_exposure_override(std::env::var("LARP_XESS_PRE_EXPOSURE").ok().as_deref()))
}

/// Parses `LARP_XESS_SHARPEN`: off by default so unclamped linear-HDR NIS
/// sharpening does not run on top of XeSS; `1`/`on`/`true` opts back in.
fn parse_xess_sharpen(val: Option<&str>) -> bool {
    matches!(
        val.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "on" | "true")
    )
}

fn xess_sharpen_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_xess_sharpen(std::env::var("LARP_XESS_SHARPEN").ok().as_deref()))
}

/// Converts the title's `pre_exposure` into XeSS's `xessSetExposureMultiplier`.
/// Suppressed (`1.0`) when `FLAG_ENABLE_AUTOEXPOSURE` is active unless explicitly
/// opted in via `LARP_XESS_PRE_EXPOSURE=1`.
fn exposure_multiplier_for(flags: u32, pre_exposure: f32, force: bool) -> f32 {
    if (flags & FLAG_ENABLE_AUTOEXPOSURE != 0) && !force {
        return 1.0;
    }
    exposure_multiplier_of(pre_exposure)
}

/// Converts the title's `pre_exposure` into XeSS's `xessSetExposureMultiplier`.
fn exposure_multiplier_of(pre_exposure: f32) -> f32 {
    if pre_exposure > 0.0 && pre_exposure.is_finite() {
        1.0 / pre_exposure
    } else {
        1.0
    }
}

/// Persistent `ID3D12PipelineLibrary` backing XeSS's compiled XMX kernels.
/// D3D12 requires the initial blob buffer to outlive the library object; `lib`
/// is declared before `_backing` so Rust drops `lib` first.
struct PipelineCache {
    lib: ID3D12PipelineLibrary,
    _backing: Vec<u8>,
}

// SAFETY: `ID3D12PipelineLibrary` is free-threaded; `_backing` is immutable after creation.
unsafe impl Send for PipelineCache {}
// SAFETY: as above.
unsafe impl Sync for PipelineCache {}

fn pso_cache_path() -> Option<PathBuf> {
    let dir = std::env::var_os("LARP_CACHE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::pipeline::blob_dir().and_then(|d| d.parent().map(Path::to_path_buf)))?;
    Some(dir.join("xess_pso.bin"))
}

fn open_pipeline_library(device: &ID3D12Device) -> Option<(PipelineCache, Option<PathBuf>, usize)> {
    let dev1 = device.cast::<ID3D12Device1>().ok()?;
    let path = pso_cache_path();
    if let Some(ref p) = path
        && let Ok(data) = std::fs::read(p)
        && !data.is_empty()
    {
        let len = data.len();
        // SAFETY: `data` stays alive inside `PipelineCache._backing` until after `lib` drops.
        match unsafe { dev1.CreatePipelineLibrary::<ID3D12PipelineLibrary>(&data) } {
            Ok(lib) => return Some((PipelineCache { lib, _backing: data }, path, len)),
            Err(e) => {
                tracing::info!(
                    error = %e,
                    path = %p.display(),
                    "XeSS: cached pipeline library rejected by driver/device; rebuilding"
                );
            }
        }
    }
    // SAFETY: empty initial library.
    let lib: ID3D12PipelineLibrary = unsafe { dev1.CreatePipelineLibrary(&[]) }.ok()?;
    Some((PipelineCache { lib, _backing: Vec::new() }, path, 0))
}

fn save_pipeline_library(lib: &ID3D12PipelineLibrary, path: &Path, loaded_len: usize) {
    // SAFETY: live pipeline library.
    let size = unsafe { lib.GetSerializedSize() };
    if size == 0 || size == loaded_len {
        return;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: live pipeline library and writable buffer of `GetSerializedSize()` bytes.
    if let Err(e) = unsafe { lib.Serialize(&mut buf) } {
        tracing::warn!(error = %e, "XeSS: failed to serialize pipeline library");
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("bin.tmp");
    if let Err(e) = std::fs::write(&tmp, &buf) {
        tracing::warn!(error = %e, path = %tmp.display(), "XeSS: failed to write temporary pipeline library");
        return;
    }
    let renamed = std::fs::rename(&tmp, path).or_else(|_| {
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path)
    });
    match renamed {
        Ok(()) => {
            tracing::info!(
                bytes = size,
                path = %path.display(),
                "XeSS: saved compiled pipeline library"
            );
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            tracing::warn!(error = %e, path = %path.display(), "XeSS: failed to save pipeline library");
        }
    }
}

/// Maps FidelityFX upscale create flags and optional textures to XeSS init flags.
fn flags_of(ctx_flags: u32, has_exposure: bool, has_reactive: bool) -> u32 {
    let mut flags = 0;
    if ctx_flags & FFX_DEPTH_INVERTED != 0 {
        flags |= FLAG_INVERTED_DEPTH;
    }
    if ctx_flags & FFX_DISPLAY_RESOLUTION_MV != 0 {
        flags |= FLAG_HIGH_RES_MV;
    }
    if ctx_flags & FFX_MV_JITTERED != 0 {
        flags |= FLAG_JITTERED_MV;
    }
    if ctx_flags & FFX_HDR == 0 {
        flags |= FLAG_LDR_INPUT_COLOR;
    }
    if has_exposure && (ctx_flags & FFX_AUTO_EXPOSURE == 0) {
        flags |= FLAG_EXPOSURE_SCALE_TEXTURE;
    } else {
        flags |= FLAG_ENABLE_AUTOEXPOSURE;
    }
    if has_reactive {
        flags |= FLAG_RESPONSIVE_PIXEL_MASK;
    }
    flags
}

/// Picks the candidate XeSS quality preset whose `[min..=max]` range contains
/// `render` and whose `optimal` size is closest to `render` (L1 distance).
fn pick_closest_quality(
    render: Size2,
    candidates: &[(i32, &'static str, Size2, Size2, Size2)],
) -> Option<(i32, &'static str, (Size2, Size2), Size2)> {
    candidates
        .iter()
        .copied()
        .filter(|(_, _, _, min, max)| {
            (min.x..=max.x).contains(&render.x) && (min.y..=max.y).contains(&render.y)
        })
        .min_by_key(|(_, _, opt, _, _)| opt.x.abs_diff(render.x) + opt.y.abs_diff(render.y))
        .map(|(q, name, opt, min, max)| (q, name, (min, max), opt))
}

/// `FfxApiResourceState` bits as legacy D3D12 states (matching `crate::fsr`).
fn legacy_state(state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (ffx::STATE_UNORDERED_ACCESS, 0x8),
        (ffx::STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),  // pixel read
        (1 << 4, 0x800), // copy source
        (1 << 5, 0x400), // copy destination
        (1 << 6, 0x200), // indirect argument
        (1 << 8, 0x4),   // render target
        (1 << 9, 0x10),  // depth attachment
        (1 << 0, 0),     // common
    ];
    MAP.iter().filter(|(bit, _)| state & bit != 0).fold(0, |s, (_, legacy)| s | legacy)
}

/// Pre-XeSS HDR color sanitizer (always active on HDR float inputs):
/// - Zeroes stale/uninitialized sub-rect border texels (`id.x >= width || id.y >= height`)
///   so non-native scale boundaries never bleed into XMX blocks.
/// - Replaces NaN/±Inf and isolated HDR firefly spikes (`mx > 1024` or
///   `mx > hdr_cap && mx > mn * 8 + 16`) with a clamped 4-neighbor average.
/// - Clamps negative channels to `0` and hue-preserving caps HDR luminance at `SANITIZE_HDR_CAP`.
const SANITIZE_HDR_CAP: f32 = 64.0;
const SANITIZE_THREADS: u32 = 8;
const SANITIZE_CONSTANTS: u32 = 5;
/// Ring buffer of shader-visible descriptor pairs `[SRV(t0), UAV(u0)]` (32 in-flight dispatches).
const SANITIZE_VIEWS: u32 = 64;

const SANITIZE_HLSL: &str = r#"
Texture2D<float4> src : register(t0);
RWTexture2D<float4> dst : register(u0);
cbuffer Extent : register(b0) { uint width; uint height; uint tex_w; uint tex_h; float hdr_cap; };

bool is_nonfinite_rgb(float3 rgb) {
    uint3 b = asuint(rgb);
    return any((b & 0x7F800000u) == 0x7F800000u);
}

bool is_firefly_rgb(float3 rgb, float cap) {
    if (is_nonfinite_rgb(rgb)) return true;
    float mx = max(rgb.x, max(rgb.y, rgb.z));
    float mn = max(0.0, min(rgb.x, min(rgb.y, rgb.z)));
    if (mx > 1024.0) return true;
    if (mx > cap && mx > mn * 8.0 + 16.0) return true;
    return false;
}

float3 clamp_hdr(float3 rgb, float cap) {
    rgb = max(rgb, 0.0.xxx);
    float mx = max(rgb.x, max(rgb.y, rgb.z));
    if (mx > cap) {
        rgb *= (cap / mx);
    }
    return rgb;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= tex_w || id.y >= tex_h) return;
    if (id.x >= width || id.y >= height) {
        dst[id.xy] = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    float4 c = src.Load(int3(id.xy, 0));
    uint a_bits = asuint(c.w);
    float a = ((a_bits & 0x7F800000u) != 0x7F800000u) ? clamp(c.w, 0.0, 1.0) : 1.0;
    bool nonfin = is_nonfinite_rgb(c.xyz);
    float3 rgb;
    if (nonfin || is_firefly_rgb(c.xyz, hdr_cap)) {
        float3 sum = 0.0.xxx;
        float cnt = 0.0;
        int2 p = int2(id.xy);
        int2 lim = int2(width - 1, height - 1);
        int2 offs[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
        [unroll]
        for (int i = 0; i < 4; ++i) {
            int2 q = clamp(p + offs[i], int2(0, 0), lim);
            float3 n = src.Load(int3(q, 0)).xyz;
            if (!is_firefly_rgb(n, hdr_cap)) {
                sum += clamp_hdr(n, hdr_cap);
                cnt += 1.0;
            }
        }
        if (nonfin) {
            if (cnt > 0.0) {
                rgb = sum / cnt;
            } else {
                float3 fsum = 0.0.xxx;
                float fcnt = 0.0;
                [unroll]
                for (int i = 0; i < 4; ++i) {
                    int2 q = clamp(p + offs[i], int2(0, 0), lim);
                    float3 n = src.Load(int3(q, 0)).xyz;
                    if (!is_nonfinite_rgb(n)) {
                        fsum += clamp_hdr(n, hdr_cap);
                        fcnt += 1.0;
                    }
                }
                rgb = (fcnt > 0.0) ? (fsum / fcnt) : 0.0.xxx;
            }
        } else if (cnt >= 3.0) {
            rgb = sum / cnt;
        } else {
            rgb = clamp_hdr(c.xyz, hdr_cap);
        }
    } else {
        rgb = clamp_hdr(c.xyz, hdr_cap);
    }
    dst[id.xy] = float4(rgb, a);
}
"#;

/// Maps HDR floating-point texture formats (including typeless variants) to their typed SRV format.
/// Non-HDR / integer / UNORM formats return `None` so the raw color resource passes through unchanged.
fn hdr_srv_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
            Some(DXGI_FORMAT_R16G16B16A16_FLOAT)
        }
        DXGI_FORMAT_R11G11B10_FLOAT => Some(DXGI_FORMAT_R11G11B10_FLOAT),
        DXGI_FORMAT_R32G32B32A32_FLOAT | DXGI_FORMAT_R32G32B32A32_TYPELESS => {
            Some(DXGI_FORMAT_R32G32B32A32_FLOAT)
        }
        _ => None,
    }
}

/// Computes root constants `[dispatch_w, dispatch_h, tex_w, tex_h, hdr_cap_bits]` and
/// 8x8 thread-group counts covering the full `(tex_w, tex_h)` texture (including border clear).
fn sanitize_constants(render: [u32; 2], tex: [u32; 2]) -> Option<([u32; 5], [u32; 2])> {
    let [tex_w, tex_h] = tex;
    let dispatch_w = render[0].min(tex_w);
    let dispatch_h = render[1].min(tex_h);
    if dispatch_w == 0 || dispatch_h == 0 {
        return None;
    }
    let groups = [tex_w.div_ceil(SANITIZE_THREADS), tex_h.div_ceil(SANITIZE_THREADS)];
    Some(([dispatch_w, dispatch_h, tex_w, tex_h, SANITIZE_HDR_CAP.to_bits()], groups))
}

/// Holds `reset_history` across initial zero-jitter black/loading frames AND on the first frame
/// with finite non-zero jitter so XeSS auto-exposure and temporal history never calibrate on black.
fn compute_reset_history(title_reset: bool, jitter: [f32; 2], had_nonzero_jitter: &mut bool) -> bool {
    let nonzero_jitter =
        (jitter[0].is_finite() && jitter[0] != 0.0) || (jitter[1].is_finite() && jitter[1] != 0.0);
    let jitter_started = nonzero_jitter && !*had_nonzero_jitter;
    if nonzero_jitter {
        *had_nonzero_jitter = true;
    }
    title_reset || !*had_nonzero_jitter || jitter_started
}

struct SanitizePipeline {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

// SAFETY: D3D12 descriptor heap, root signature, and compute PSO are free-threaded.
unsafe impl Send for SanitizePipeline {}
// SAFETY: as above.
unsafe impl Sync for SanitizePipeline {}

impl SanitizePipeline {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 1,
            },
        ];
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            crate::host::root_param_constants(0, SANITIZE_CONSTANTS),
        ];
        let root = crate::host::root_signature_from_params(device, &params)?;
        let code = crate::host::compile(SANITIZE_HLSL, s!("main"), s!("cs_5_1"))?;
        // SAFETY: live device, root signature, and compiled CS bytecode.
        unsafe {
            let pipeline = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: SANITIZE_VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Self {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipeline,
            })
        }
    }
}

fn sanitize_pipeline(device: &ID3D12Device) -> Option<&'static SanitizePipeline> {
    static PIPELINE: OnceLock<Option<SanitizePipeline>> = OnceLock::new();
    PIPELINE
        .get_or_init(|| match SanitizePipeline::new(device) {
            Ok(p) => Some(p),
            Err(error) => {
                tracing::warn!(%error, "XeSS: could not create pre-XeSS HDR sanitizer pipeline; falling back to raw color");
                None
            }
        })
        .as_ref()
}

fn uav_store_supported(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: plain query into a struct of its own size on a live device.
    let ok = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            (&raw mut support).cast(),
            std::mem::size_of_val(&support) as u32,
        )
    };
    ok.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

fn choose_sanitize_uav_format(device: &ID3D12Device, srv_fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    if srv_fmt == DXGI_FORMAT_R16G16B16A16_FLOAT || uav_store_supported(device, srv_fmt) {
        srv_fmt
    } else {
        DXGI_FORMAT_R16G16B16A16_FLOAT
    }
}

/// Cached per-`(width, height, format)` legacy-state UAV scratch texture owned by [`RuntimeState`].
/// Stays in `D3D12_RESOURCE_STATE_UNORDERED_ACCESS` between dispatches and drops cleanly when
/// the XeSS [`Runtime`] is recreated or input dimensions/format change.
struct SanitizeScratch {
    tex: ID3D12Resource,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

impl SanitizeScratch {
    fn allocate(device: &ID3D12Device, width: u32, height: u32, format: DXGI_FORMAT) -> windows::core::Result<Self> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut tex: Option<ID3D12Resource> = None;
        // SAFETY: valid default-heap 2D UAV texture created directly in UNORDERED_ACCESS.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                None,
                &mut tex,
            )?;
        }
        let tex = tex.ok_or_else(windows::core::Error::empty)?;
        crate::hostmem::committed(crate::hostmem::Pool::Textures, &heap, &tex);
        crate::residency::set_resource(device, &tex, crate::residency::Priority::Critical);
        Ok(Self { tex, width, height, format })
    }
}

/// Records the pre-XeSS HDR sanitizer pass into `list`, returning the sanitized scratch texture
/// transitioned to `NON_PIXEL_SHADER_RESOURCE` (caller MUST call [`restore_sanitize_uav`] after
/// `xessD3D12Execute`), or `None` to fall back safely to the raw `color_tex`.
fn record_sanitize(
    list: &HostList,
    slot: &mut Option<SanitizeScratch>,
    color_tex: &ID3D12Resource,
    render: Size2,
) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let pipe = sanitize_pipeline(&host.device)?;
    // SAFETY: live D3D12 color texture resource.
    let desc = unsafe { color_tex.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
    {
        return None;
    }
    let srv_fmt = hdr_srv_format(desc.Format)?;
    let tex_w = u32::try_from(desc.Width).ok()?;
    let tex_h = desc.Height;
    let (constants, groups) = sanitize_constants([render.x, render.y], [tex_w, tex_h])?;
    let uav_fmt = choose_sanitize_uav_format(&host.device, srv_fmt);

    let needs_alloc = slot
        .as_ref()
        .is_none_or(|s| s.width != tex_w || s.height != tex_h || s.format != uav_fmt);
    if needs_alloc {
        match SanitizeScratch::allocate(&host.device, tex_w, tex_h, uav_fmt) {
            Ok(new_scratch) => {
                tracing::debug!(
                    size = format_args!("{tex_w}x{tex_h}"),
                    render = format_args!("{}x{}", render.x, render.y),
                    srv_format = srv_fmt.0,
                    uav_format = uav_fmt.0,
                    "XeSS: allocated pre-XeSS HDR sanitizer scratch texture"
                );
                *slot = Some(new_scratch);
            }
            Err(error) => {
                static WARNED: AtomicBool = AtomicBool::new(false);
                if !WARNED.swap(true, Relaxed) {
                    tracing::warn!(
                        %error,
                        tex_w,
                        tex_h,
                        format = uav_fmt.0,
                        "XeSS: pre-XeSS sanitizer scratch allocation failed; falling back to raw color (said once)"
                    );
                }
                return None;
            }
        }
    }

    let scratch = slot.as_ref()?;
    let pair = pipe.next.fetch_add(1, Relaxed) % (SANITIZE_VIEWS / 2) * 2;
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pipe.cpu + ((pair + at) * pipe.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pipe.gpu + u64::from(pair * pipe.step) };
    let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: srv_fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: scratch.format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };

    list.keep(color_tex);
    list.keep(&scratch.tex);
    crate::cardzones::own(list, CARD_SANITIZE);
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("XeSS HDR sanitize ({}x{} inside {tex_w}x{tex_h})", constants[0], constants[1]));
    #[cfg(not(feature = "diagnostics"))]
    list.note_own("layer: XeSS HDR sanitize");

    // SAFETY: live device, open host list, valid descriptors in static ring heap, `color_tex`
    // in compute-readable state and `scratch.tex` in legacy UNORDERED_ACCESS state.
    unsafe {
        host.device.CreateShaderResourceView(color_tex, Some(&srv_desc), cpu(0));
        crate::shows::wrote(cpu(0), Some(color_tex), "as XeSS sanitizer's view of the HDR colour input");
        host.device.CreateUnorderedAccessView(&scratch.tex, None::<&ID3D12Resource>, Some(&uav_desc), cpu(1));
        crate::shows::wrote(cpu(1), Some(&scratch.tex), "as XeSS sanitizer's view of its scratch texture");
        let l = list.list();
        l.SetDescriptorHeaps(&[Some(pipe.views.clone())]);
        l.SetComputeRootSignature(&pipe.root);
        l.SetPipelineState(&pipe.pipeline);
        l.SetComputeRootDescriptorTable(0, gpu);
        l.SetComputeRoot32BitConstants(1, SANITIZE_CONSTANTS, constants.as_ptr().cast(), 0);
        l.Dispatch(groups[0], groups[1], 1);
        l.ResourceBarrier(&[crate::host::transition(
            &scratch.tex,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )]);
    }
    Some(scratch.tex.clone())
}

fn restore_sanitize_uav(list: &HostList, tex: &ID3D12Resource) {
    // SAFETY: `tex` is our legacy-state scratch texture transitioned to NON_PIXEL_SHADER_RESOURCE
    // by `record_sanitize` and kept alive on `list`.
    unsafe {
        list.list().ResourceBarrier(&[crate::host::transition(
            tex,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
    }
}

struct RuntimeState {
    context: XessContext,
    velocity_scale: Option<[f32; 2]>,
    exposure_multiplier: Option<f32>,
    had_nonzero_jitter: bool,
    sanitizer: Option<SanitizeScratch>,
}

/// An initialized XeSS D3D12 context. Held by `Arc` inside both [`Context`] and
/// every host command list that recorded an execution of it (`list.hold(...)`),
/// so `xessDestroyContext` only runs after all GPU work referencing it finishes.
struct Runtime {
    state: Mutex<RuntimeState>,
    output: Size2,
    flags: u32,
    range: (Size2, Size2),
    quality: i32,
    /// Kept alive until after `Drop::drop` destroys `state.context`.
    _pso_cache: Option<PipelineCache>,
}

// SAFETY: XeSS context handle is accessed strictly under `state` mutex.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = api() else { return };
        let ctx = self.state.get_mut().unwrap_or_else(|e| e.into_inner()).context;
        if !ctx.is_null() {
            // SAFETY: a context created by `xessD3D12CreateContext`, with no in-flight GPU work.
            let code = unsafe { (api.destroy_context)(ctx) };
            if code != SUCCESS {
                tracing::warn!(code, "XeSS: xessDestroyContext failed");
            }
            DESTROYED.fetch_add(1, Relaxed);
        }
    }
}

impl Runtime {
    fn fits(&self, output: Size2, render: Size2, flags: u32) -> bool {
        self.output == output
            && self.flags == flags
            && (self.range.0.x..=self.range.1.x).contains(&render.x)
            && (self.range.0.y..=self.range.1.y).contains(&render.y)
    }
}

/// The XeSS side of a FidelityFX upscale context created by the title.
pub(crate) struct Context {
    runtime: Mutex<Option<Arc<Runtime>>>,
    refused: Mutex<Option<(Size2, Size2, u32)>>,
}

/// Creates a lazy XeSS context for `ffxCreateContext`.
pub(crate) fn create(_desc: *const u8) -> (Context, u32) {
    let code = if ready() { ffx::OK } else { ffx::ERROR };
    (
        Context {
            runtime: Mutex::new(None),
            refused: Mutex::new(None),
        },
        code,
    )
}

fn once_failed(what: &str, code: i32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            code,
            "XeSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

fn make_runtime(api: &Api, output: Size2, render: Size2, flags: u32) -> Result<Arc<Runtime>, String> {
    let host = crate::host::host().ok_or_else(|| "no host D3D12 device".to_owned())?;
    let mut context: XessContext = null_mut();
    // SAFETY: live D3D12 device and valid out pointer.
    let code = unsafe { (api.create_context)(host.device.as_raw(), &mut context) };
    if code != SUCCESS || context.is_null() {
        return Err(format!("xessD3D12CreateContext failed ({code})"));
    }
    let mut candidates = Vec::with_capacity(QUALITIES.len());
    for (quality, name) in QUALITIES {
        let (mut opt, mut min, mut max) = (Size2::default(), Size2::default(), Size2::default());
        // SAFETY: live XeSS context and valid pointers.
        let r = unsafe { (api.optimal_input)(context, &output, quality, &mut opt, &mut min, &mut max) };
        if r == SUCCESS {
            candidates.push((quality, name, opt, min, max));
        }
    }
    let Some((quality, mode_name, range, optimal)) = pick_closest_quality(render, &candidates) else {
        // SAFETY: context created above.
        unsafe { (api.destroy_context)(context) };
        return Err(format!(
            "no XeSS quality preset accepts {}x{} -> {}x{}",
            render.x, render.y, output.x, output.y
        ));
    };
    let mut pso_cache = open_pipeline_library(&host.device);
    let mut params = InitParams {
        output,
        quality,
        flags,
        creation_node_mask: 0,
        visible_node_mask: 0,
        temp_buffer_heap: null_mut(),
        buffer_heap_offset: 0,
        temp_texture_heap: null_mut(),
        texture_heap_offset: 0,
        pipeline_library: pso_cache.as_ref().map_or(null_mut(), |(c, _, _)| c.lib.as_raw()),
    };
    let init_started = std::time::Instant::now();
    // SAFETY: live XeSS context and valid InitParams (and pipeline_library if non-null).
    let mut code = unsafe { (api.init)(context, &params) };
    if code != SUCCESS && !params.pipeline_library.is_null() {
        tracing::warn!(code, "XeSS: xessD3D12Init failed with pipeline library; retrying without cache");
        pso_cache = None;
        params.pipeline_library = null_mut();
        // SAFETY: live XeSS context and valid InitParams.
        code = unsafe { (api.init)(context, &params) };
    }
    if code != SUCCESS {
        // SAFETY: context created above.
        unsafe { (api.destroy_context)(context) };
        return Err(format!("xessD3D12Init failed ({code})"));
    }
    let init_ms = init_started.elapsed().as_millis() as u64;
    let cached_pso_bytes = pso_cache.as_ref().map_or(0, |(_, _, loaded)| *loaded);
    if let Some((ref cache, Some(ref path), loaded_len)) = pso_cache {
        save_pipeline_library(&cache.lib, path, loaded_len);
    }
    let jitter_scale = env_pair("LARP_XESS_JITTER");
    // SAFETY: initialized XeSS context.
    unsafe { (api.set_jitter_scale)(context, jitter_scale[0], jitter_scale[1]) };
    CREATED.fetch_add(1, Relaxed);
    tracing::info!(
        version = VERSION.get().map_or("unknown", String::as_str),
        render = format_args!("{}x{}", render.x, render.y),
        output = format_args!("{}x{}", output.x, output.y),
        mode = mode_name,
        quality,
        optimal = format_args!("{}x{}", optimal.x, optimal.y),
        min = format_args!("{}x{}", range.0.x, range.0.y),
        max = format_args!("{}x{}", range.1.x, range.1.y),
        flags = format_args!("{flags:#x}"),
        init_ms,
        cached_pso_bytes,
        "XeSS: Super Resolution context initialized"
    );
    Ok(Arc::new(Runtime {
        state: Mutex::new(RuntimeState {
            context,
            velocity_scale: None,
            exposure_multiplier: None,
            had_nonzero_jitter: false,
            sanitizer: None,
        }),
        output,
        flags,
        range,
        quality,
        _pso_cache: pso_cache.map(|(c, _, _)| c),
    }))
}

/// `ffxDispatch` on a XeSS context: records `xessD3D12Execute` into the title's
/// host command list, runs optional [`crate::sharpen`], and notifies frame
/// generation ([`crate::dlssfg::dispatched`]).
pub(crate) fn dispatch(ctx: &Context, ctx_flags: u32, desc: *const u8, title_list: This) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: XeSS dispatch");
    let Some(api) = api() else { return ffx::ERROR };
    // SAFETY: the title's `ffxDispatchDescUpscale`.
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        let use_reactive = reactive_enabled();
        let named = title.resources.map(|r| r.resource as This);
        let needs = |i: usize| if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
        let moved: Vec<(usize, u32, u32)> = USED_SLOTS
            .into_iter()
            .filter(|&i| i != REACTIVE || use_reactive)
            .filter(|&i| !named[i].is_null() && crate::resource::host_side(named[i]).is_some())
            .filter(|&i| title.resources[i].state & needs(i) == 0)
            .map(|i| (i, legacy_state(title.resources[i].state), legacy_state(needs(i))))
            .collect();
        for &(i, from, to) in &moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, from, to);
        }
        let host: [Option<&ID3D12Resource>; 7] = std::array::from_fn(|i| match i {
            OUTPUT => crate::dlss::output_resource(list, named[i]),
            COLOR | DEPTH | MOTION | EXPOSURE => crate::dlss::input_resource(list, named[i]),
            REACTIVE if use_reactive => crate::dlss::input_resource(list, named[i]),
            _ => None,
        });
        let missing: Vec<usize> = REQUIRED.into_iter().filter(|&i| host[i].is_none()).collect();
        let mut exec_result: Option<(i32, Arc<Runtime>, *mut c_void)> = None;
        if missing.is_empty() && title.render[0] > 0 && title.render[1] > 0 && title.upscale[0] > 0 && title.upscale[1] > 0 {
            let output = Size2 { x: title.upscale[0], y: title.upscale[1] };
            let render = Size2 { x: title.render[0], y: title.render[1] };
            let has_exposure = host[EXPOSURE].is_some() && (ctx_flags & FFX_AUTO_EXPOSURE == 0);
            let has_reactive = use_reactive && host[REACTIVE].is_some();
            let flags = flags_of(ctx_flags, has_exposure, has_reactive);
            static LOGGED_REACTIVE: AtomicBool = AtomicBool::new(false);
            if !LOGGED_REACTIVE.swap(true, Relaxed) {
                tracing::info!(
                    reactive_enabled = use_reactive,
                    reactive_title_null = named[REACTIVE].is_null(),
                    reactive_has_host = host[REACTIVE].is_some(),
                    flags = format_args!("{flags:#x}"),
                    "XeSS: first dispatch input flags"
                );
            }
            let (runtime, old) = {
                let mut slot = ctx.runtime.lock().unwrap_or_else(|e| e.into_inner());
                let mut refused = ctx.refused.lock().unwrap_or_else(|e| e.into_inner());
                let asked = (output, render, flags);
                if slot.as_ref().is_some_and(|r| r.fits(output, render, flags)) {
                    (slot.clone(), None)
                } else if *refused == Some(asked) {
                    (None, None)
                } else {
                    match make_runtime(api, output, render, flags) {
                        Ok(made) => {
                            *refused = None;
                            let old = slot.replace(made.clone());
                            (Some(made), old)
                        }
                        Err(why) => {
                            *refused = Some(asked);
                            FAILED.fetch_add(1, Relaxed);
                            tracing::warn!("XeSS: {why}");
                            (None, None)
                        }
                    }
                }
            };
            drop(old);
            if let Some(runtime) = runtime {
                let raw = |i: usize| host[i].map_or(null_mut(), ID3D12Resource::as_raw);
                let out_raw = raw(OUTPUT);
                let mv_mul = env_pair("LARP_XESS_MV");
                let sx = if title.vectors_scale[0] == 0.0 { 1.0 } else { title.vectors_scale[0] } * mv_mul[0];
                let sy = if title.vectors_scale[1] == 0.0 { 1.0 } else { title.vectors_scale[1] } * mv_mul[1];
                let exp_mul = exposure_multiplier_for(flags, title.pre_exposure, pre_exposure_override());
                let mut xess_state = runtime.state.lock().unwrap_or_else(|e| e.into_inner());
                let mut next_had_nonzero_jitter = xess_state.had_nonzero_jitter;
                let reset_history = compute_reset_history(
                    title.reset != 0,
                    title.jitter,
                    &mut next_had_nonzero_jitter,
                );
                let sanitized = host[COLOR]
                    .and_then(|color_tex| record_sanitize(list, &mut xess_state.sanitizer, color_tex, render));
                let color_raw = sanitized.as_ref().map_or_else(|| raw(COLOR), ID3D12Resource::as_raw);
                let params = ExecuteParams {
                    color: color_raw,
                    velocity: raw(MOTION),
                    depth: raw(DEPTH),
                    exposure_scale: if has_exposure { raw(EXPOSURE) } else { null_mut() },
                    responsive_mask: if has_reactive { raw(REACTIVE) } else { null_mut() },
                    output: out_raw,
                    jitter_x: title.jitter[0],
                    jitter_y: title.jitter[1],
                    exposure_scale_value: 1.0,
                    reset_history: u32::from(reset_history),
                    input_width: render.x,
                    input_height: render.y,
                    input_color_base: Size2::default(),
                    input_motion_vector_base: Size2::default(),
                    input_depth_base: Size2::default(),
                    input_responsive_mask_base: Size2::default(),
                    reserved0: Size2::default(),
                    output_color_base: Size2::default(),
                    descriptor_heap: null_mut(),
                    descriptor_heap_offset: 0,
                };
                crate::cardzones::own(list, CARD_UPSCALING);
                let cmd_raw = list.list().as_raw();
                // SAFETY: initialized XeSS context, open host list, live resources in required states.
                let r = unsafe {
                    if xess_state.velocity_scale != Some([sx, sy]) {
                        let _ = (api.set_velocity_scale)(xess_state.context, sx, sy);
                        xess_state.velocity_scale = Some([sx, sy]);
                    }
                    if let Some(set_exp) = api.set_exposure_multiplier
                        && xess_state.exposure_multiplier != Some(exp_mul)
                    {
                        let _ = set_exp(xess_state.context, exp_mul);
                        xess_state.exposure_multiplier = Some(exp_mul);
                    }
                    (api.execute)(xess_state.context, cmd_raw, &params)
                };
                if let Some(ref tex) = sanitized {
                    restore_sanitize_uav(list, tex);
                }
                if r == SUCCESS {
                    xess_state.had_nonzero_jitter = next_had_nonzero_jitter;
                }
                drop(xess_state);
                let _ = runtime.quality;
                exec_result = Some((r, runtime, out_raw));
            }
        } else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    render = ?title.render,
                    upscale = ?title.upscale,
                    "XeSS: a dispatch recorded nothing; a required resource has no host copy or size is zero (said once; counted)"
                );
            }
        }
        for &(i, from, to) in &moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
        }
        let Some((result, runtime, out_raw)) = exec_result else { return };
        state.after_foreign(list);
        list.hold(Box::new(runtime));
        if result != SUCCESS {
            once_failed("xessD3D12Execute", result);
            crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
            return;
        }
        EVALUATED.fetch_add(1, Relaxed);
        code = ffx::OK;
        if xess_sharpen_enabled() {
            crate::sharpen::record(list, state, out_raw, ctx_flags & FFX_HDR != 0);
        }
        crate::dlssfg::dispatched(
            list,
            title_list,
            &crate::dlssfg::Dispatched {
                depth: named[DEPTH],
                vectors: named[MOTION],
                depth_state: title.resources[DEPTH].state,
                vectors_state: title.resources[MOTION].state,
                render: title.render,
                upscale: title.upscale,
                vectors_scale: title.vectors_scale,
                jitter: title.jitter,
                reset: title.reset != 0,
                planes: title.planes,
                fov: title.fov,
                depth_inverted: ctx_flags & FFX_DEPTH_INVERTED != 0,
                vectors_jittered: ctx_flags & FFX_MV_JITTERED != 0,
                vectors_at_output: ctx_flags & FFX_DISPLAY_RESOLUTION_MV != 0,
            },
        );
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The XeSS part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "XeSS {:.2} dispatched, {:.2} failed, {:.2} skipped; since the start {} contexts made, {} destroyed",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xess_abi_struct_sizes() {
        assert_eq!(std::mem::size_of::<InitParams>(), 64);
        assert_eq!(std::mem::size_of::<ExecuteParams>(), 136);
        assert_eq!(std::mem::size_of::<DispatchUpscale>(), 0x1B0);
    }

    #[test]
    fn flags_of_maps_hdr_depth_mv_exposure_and_reactive() {
        let f = flags_of(FFX_HDR | FFX_DEPTH_INVERTED | FFX_MV_JITTERED, true, true);
        assert_eq!(
            f,
            FLAG_INVERTED_DEPTH | FLAG_JITTERED_MV | FLAG_EXPOSURE_SCALE_TEXTURE | FLAG_RESPONSIVE_PIXEL_MASK
        );

        let ldr_auto = flags_of(FFX_DISPLAY_RESOLUTION_MV | FFX_AUTO_EXPOSURE, true, false);
        assert_eq!(ldr_auto, FLAG_HIGH_RES_MV | FLAG_LDR_INPUT_COLOR | FLAG_ENABLE_AUTOEXPOSURE);

        let no_exp = flags_of(FFX_HDR, false, false);
        assert_eq!(no_exp, FLAG_ENABLE_AUTOEXPOSURE);
    }

    #[test]
    fn pick_closest_quality_selects_nearest_optimal_preset() {
        let s = |x, y| Size2 { x, y };
        let candidates = [
            (QUALITY_AA, "native AA", s(1920, 1080), s(1920, 1080), s(1920, 1080)),
            (QUALITY_QUALITY, "quality", s(1280, 720), s(960, 540), s(1920, 1080)),
            (QUALITY_BALANCED, "balanced", s(1129, 635), s(960, 540), s(1920, 1080)),
            (QUALITY_PERFORMANCE, "performance", s(960, 540), s(640, 360), s(1920, 1080)),
            (QUALITY_ULTRA_PERFORMANCE, "ultra performance", s(640, 360), s(480, 270), s(1280, 720)),
        ];
        assert_eq!(pick_closest_quality(s(1920, 1080), &candidates).unwrap().0, QUALITY_AA);
        assert_eq!(pick_closest_quality(s(1280, 720), &candidates).unwrap().0, QUALITY_QUALITY);
        assert_eq!(pick_closest_quality(s(1120, 624), &candidates).unwrap().0, QUALITY_BALANCED);
        assert_eq!(pick_closest_quality(s(960, 540), &candidates).unwrap().0, QUALITY_PERFORMANCE);
        assert_eq!(pick_closest_quality(s(640, 360), &candidates).unwrap().0, QUALITY_ULTRA_PERFORMANCE);
    }

    #[test]
    fn parse_pair_parses_valid_and_defaults_invalid() {
        assert_eq!(parse_pair(None), [1.0, 1.0]);
        assert_eq!(parse_pair(Some("-1, -1")), [-1.0, -1.0]);
        assert_eq!(parse_pair(Some("0.5,2.0")), [0.5, 2.0]);
        assert_eq!(parse_pair(Some("bad")), [1.0, 1.0]);
        assert_eq!(parse_pair(Some("1,2,3")), [1.0, 1.0]);
    }

    #[test]
    fn reactive_default_and_exposure_multiplier() {
        assert_eq!(FFX_AUTO_EXPOSURE, 1 << 5);
        assert!(parse_reactive(None));
        assert!(parse_reactive(Some("1")));
        assert!(parse_reactive(Some(" 1 ")));
        assert!(parse_reactive(Some("")));
        assert!(!parse_reactive(Some("0")));
        assert!(!parse_reactive(Some("off")));
        assert!(!parse_reactive(Some(" FALSE ")));

        assert_eq!(exposure_multiplier_of(2.0), 0.5);
        assert_eq!(exposure_multiplier_of(0.25), 4.0);
        assert_eq!(exposure_multiplier_of(0.0), 1.0);
        assert_eq!(exposure_multiplier_of(-1.0), 1.0);
        assert_eq!(exposure_multiplier_of(f32::NAN), 1.0);
        assert_eq!(exposure_multiplier_of(f32::INFINITY), 1.0);

        // Suppressed when auto-exposure is active unless explicitly forced.
        assert_eq!(exposure_multiplier_for(FLAG_ENABLE_AUTOEXPOSURE, 0.25, false), 1.0);
        assert_eq!(exposure_multiplier_for(FLAG_ENABLE_AUTOEXPOSURE, 0.25, true), 4.0);
        assert_eq!(exposure_multiplier_for(FLAG_EXPOSURE_SCALE_TEXTURE, 0.25, false), 4.0);
    }

    #[test]
    fn xess_sharpen_defaults_off_and_accepts_opt_in() {
        assert!(!parse_xess_sharpen(None));
        assert!(!parse_xess_sharpen(Some("0")));
        assert!(!parse_xess_sharpen(Some("false")));
        assert!(parse_xess_sharpen(Some("1")));
        assert!(parse_xess_sharpen(Some("on")));
        assert!(parse_xess_sharpen(Some(" TRUE ")));
    }

    #[test]
    fn resolve_dll_path_supports_env_file_or_dir_and_exe_adjacent_fallback() {
        let exe_dir = Path::new(r"D:\Runners\bin");
        let sub_dll = exe_dir.join("xess").join(DLL);
        let root_dll = exe_dir.join(DLL);

        // Explicit LARP_XESS_PATH directory (quoted + trailing slash, as cmd sets).
        let dir_res = resolve_dll_path_in(
            Some(OsStr::new(r#" "D:\My SDK\xess\" "#)),
            Some(exe_dir),
            |_| false,
        );
        assert_eq!(dir_res, Ok(PathBuf::from(r"D:\My SDK\xess\libxess.dll")));

        // Explicit LARP_XESS_PATH pointing directly to a .dll file.
        let file_res = resolve_dll_path_in(
            Some(OsStr::new(r"D:\Custom\libxess.dll")),
            Some(exe_dir),
            |_| false,
        );
        assert_eq!(file_res, Ok(PathBuf::from(r"D:\Custom\libxess.dll")));

        // Unset LARP_XESS_PATH prefers <exe_dir>\xess\libxess.dll over <exe_dir>\libxess.dll.
        let sub_res = resolve_dll_path_in(None, Some(exe_dir), |p| p == sub_dll || p == root_dll);
        assert_eq!(sub_res, Ok(sub_dll.clone()));

        // Blank LARP_XESS_PATH falls back to <exe_dir>\libxess.dll when xess\ subfolder lacks it.
        let root_res = resolve_dll_path_in(Some(OsStr::new("  ")), Some(exe_dir), |p| p == root_dll);
        assert_eq!(root_res, Ok(root_dll));

        // Neither env nor adjacent DLL present returns a clear error.
        let err = resolve_dll_path_in(None, Some(exe_dir), |_| false).unwrap_err();
        assert!(err.contains("LARP_XESS_PATH unset"), "{err}");
        assert!(err.contains(r"xess\libxess.dll"), "{err}");

        // Shared search dirs for XeSS-FG / XeLL: env dir (or parent of env DLL), <exe_dir>\xess, <exe_dir>.
        assert_eq!(
            search_dirs_in(Some(OsStr::new(r"D:\Custom\libxess.dll")), Some(exe_dir), |_| false),
            vec![PathBuf::from(r"D:\Custom"), exe_dir.join("xess"), exe_dir.to_path_buf()]
        );
        assert_eq!(
            search_dirs_in(Some(OsStr::new(r"D:\Runners\bin\xess")), Some(exe_dir), |_| false),
            vec![exe_dir.join("xess"), exe_dir.to_path_buf()]
        );
    }

    #[test]
    fn zero_jitter_reset_history_state_machine() {
        let mut had_nonzero = false;

        // Initial zero-jitter black/loading frames keep reset_history = 1.
        assert!(compute_reset_history(false, [0.0, 0.0], &mut had_nonzero));
        assert!(!had_nonzero);
        assert!(compute_reset_history(false, [-0.0, 0.0], &mut had_nonzero));
        assert!(!had_nonzero);
        // Non-finite jitter does not falsely latch nonzero jitter during boot.
        assert!(compute_reset_history(false, [f32::NAN, 0.0], &mut had_nonzero));
        assert!(!had_nonzero);

        // First real nonzero-jitter frame STILL resets history so XeSS never calibrates on black.
        assert!(compute_reset_history(false, [0.25, -0.125], &mut had_nonzero));
        assert!(had_nonzero);

        // Subsequent nonzero-jitter frames accumulate normally without resetting.
        assert!(!compute_reset_history(false, [-0.25, 0.125], &mut had_nonzero));
        assert!(!compute_reset_history(false, [0.0, 0.5], &mut had_nonzero));
        // Later zero-jitter frames after 3D has started do not spurious-reset.
        assert!(!compute_reset_history(false, [0.0, 0.0], &mut had_nonzero));

        // Explicit title reset always resets even after nonzero jitter has been seen.
        assert!(compute_reset_history(true, [0.1, -0.1], &mut had_nonzero));
        assert!(had_nonzero);
    }

    #[test]
    fn sanitize_helpers_formats_dimensions_cap_and_hlsl() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_UNKNOWN,
        };

        assert_eq!(SANITIZE_HDR_CAP, 64.0);
        assert_eq!(SANITIZE_CONSTANTS, 5);
        assert_eq!(SANITIZE_THREADS, 8);

        // HDR formats resolve to typed float SRV formats; non-HDR formats skip sanitizer.
        assert_eq!(hdr_srv_format(DXGI_FORMAT_R16G16B16A16_FLOAT), Some(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert_eq!(hdr_srv_format(DXGI_FORMAT_R16G16B16A16_TYPELESS), Some(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert_eq!(hdr_srv_format(DXGI_FORMAT_R11G11B10_FLOAT), Some(DXGI_FORMAT_R11G11B10_FLOAT));
        assert_eq!(hdr_srv_format(DXGI_FORMAT_R32G32B32A32_FLOAT), Some(DXGI_FORMAT_R32G32B32A32_FLOAT));
        assert_eq!(hdr_srv_format(DXGI_FORMAT_R32G32B32A32_TYPELESS), Some(DXGI_FORMAT_R32G32B32A32_FLOAT));
        assert_eq!(hdr_srv_format(DXGI_FORMAT_R8G8B8A8_UNORM), None);
        assert_eq!(hdr_srv_format(DXGI_FORMAT_R10G10B10A2_UNORM), None);
        assert_eq!(hdr_srv_format(DXGI_FORMAT_UNKNOWN), None);

        // Sub-rect Balanced render (1136x640) inside 1920x1080 dispatches over full texture so border clears.
        let (consts, groups) = sanitize_constants([1136, 640], [1920, 1080]).expect("valid extent");
        assert_eq!(consts, [1136, 640, 1920, 1080, 64.0f32.to_bits()]);
        assert_eq!(groups, [240, 135]);

        // Render larger than backing texture clamps active extent cleanly; non-multiple-of-8 rounds up.
        let (consts, groups) = sanitize_constants([1920, 1080], [1285, 723]).expect("clamped extent");
        assert_eq!(consts, [1285, 723, 1285, 723, 64.0f32.to_bits()]);
        assert_eq!(groups, [161, 91]);

        // Zero dimensions reject cleanly.
        assert!(sanitize_constants([0, 640], [1920, 1080]).is_none());
        assert!(sanitize_constants([1136, 0], [1920, 1080]).is_none());
        assert!(sanitize_constants([1136, 640], [0, 1080]).is_none());
        assert!(sanitize_constants([1136, 640], [1920, 0]).is_none());

        // HLSL source must compile cleanly via D3DCompile (cs_5_1).
        let bytecode = crate::host::compile(SANITIZE_HLSL, s!("main"), s!("cs_5_1"))
            .expect("pre-XeSS sanitizer HLSL must compile");
        assert!(!bytecode.is_empty());
    }
}
