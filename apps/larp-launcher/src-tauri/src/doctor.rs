//! System Doctor, DXGI hardware detection, Windows Developer Mode (D2),
//! NVIDIA shader heap helper, cache size walk, and closed-enum folder opener.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::paths::{ResolvedPaths, is_reparse_point};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GpuVendor {
    Intel,
    Nvidia,
    Amd,
    Unknown,
}

impl GpuVendor {
    pub fn from_pci_id(vendor_id: u32) -> Self {
        match vendor_id {
            0x8086 => Self::Intel,
            0x10DE => Self::Nvidia,
            0x1002 => Self::Amd,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareInfo {
    pub gpu_name: Option<String>,
    pub vendor: GpuVendor,
    pub vendor_id: u32,
    pub device_id: u32,
    pub vram_mb: u64,
    pub driver_version: String,
    pub rebar_status: String,
    pub logical_cores: usize,
    pub total_ram_mb: u64,
    pub commit_limit_mb: u64,
    pub os_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DoctorSeverity {
    Ok,
    Warn,
    Problem,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorCheck {
    pub id: String,
    pub title: String,
    pub severity: DoctorSeverity,
    pub detail: String,
    pub action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorReport {
    pub hardware: HardwareInfo,
    pub dev_mode_enabled: Option<bool>,
    pub power_plan_name: String,
    pub power_plan_guid: Option<String>,
    pub proxy_dlls_found: Vec<String>,
    pub checks: Vec<DoctorCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevModeResult {
    pub enabled: bool,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NvProfileResult {
    pub applied: bool,
    pub cancelled: bool,
    pub exit_code: Option<i32>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheDirStats {
    pub path: String,
    pub exists: bool,
    pub total_bytes: u64,
    pub file_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheInfo {
    pub cache: Option<CacheDirStats>,
    pub pipeline_cache: Option<CacheDirStats>,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TesterBundleResult {
    pub archive_path: String,
    pub included_files: Vec<String>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OpenFolderKind {
    Cache,
    Data,
    Logs,
    Snapshots,
    Game,
    Saves,
    Xess,
    Fsr,
    Dlss,
}

pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[cfg(windows)]
pub fn detect_hardware() -> HardwareInfo {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
        IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6,
    };
    use windows::Win32::System::SystemInformation::{
        GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW,
    };
    use windows::core::Interface;

    let primary_adapter = unsafe {
        CreateDXGIFactory1::<IDXGIFactory1>().ok().and_then(|factory| {
            let preferred = factory.cast::<IDXGIFactory6>().ok();
            (0u32..)
                .map_while(|index| {
                    preferred
                        .as_ref()
                        .map_or_else(
                            || factory.EnumAdapters1(index),
                            |f6| {
                                f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                                    index,
                                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                                )
                            },
                        )
                        .ok()
                })
                .filter_map(|adapter| adapter.GetDesc1().ok().map(|desc| (adapter, desc)))
                .find(|(_, desc)| (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) == 0)
        })
    };

    let (gpu_name, vendor_id, device_id, vram_mb) = match &primary_adapter {
        Some((_, desc)) => {
            let name = String::from_utf16_lossy(&desc.Description)
                .trim_end_matches('\0')
                .trim()
                .to_owned();
            (
                (!name.is_empty()).then_some(name),
                desc.VendorId,
                desc.DeviceId,
                (desc.DedicatedVideoMemory as u64) / (1024 * 1024),
            )
        }
        None => (None, 0, 0, 0),
    };

    let rebar_status = primary_adapter
        .as_ref()
        .map_or_else(|| "Unknown".to_owned(), |(adapter, _)| probe_rebar_status(adapter));

    let driver_version = query_gpu_driver_version(vendor_id, device_id)
        .unwrap_or_else(|| "unknown".to_owned());

    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let (total_ram_mb, commit_limit_mb) = if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
        (
            mem.ullTotalPhys / (1024 * 1024),
            mem.ullTotalPageFile / (1024 * 1024),
        )
    } else {
        (0, 0)
    };

    let mut ver = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let os_version = if unsafe { RtlGetVersion(&mut ver) }.is_ok() {
        let label = if ver.dwBuildNumber >= 22000 {
            "Windows 11"
        } else {
            "Windows 10"
        };
        format!(
            "{label} ({}.{}.{})",
            ver.dwMajorVersion, ver.dwMinorVersion, ver.dwBuildNumber
        )
    } else {
        "Windows".to_owned()
    };

    HardwareInfo {
        gpu_name,
        vendor: GpuVendor::from_pci_id(vendor_id),
        vendor_id,
        device_id,
        vram_mb,
        driver_version,
        rebar_status,
        logical_cores: std::thread::available_parallelism().map_or(1, usize::from),
        total_ram_mb,
        commit_limit_mb,
        os_version,
    }
}

/// Probes Resizable BAR support via `D3D12_FEATURE_D3D12_OPTIONS16::GPUUploadHeapSupported`
/// on the given DXGI adapter using raw `D3D12CreateDevice` + COM vtable calls so no extra
/// `windows` crate features are required.
#[cfg(windows)]
fn probe_rebar_status(adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1) -> String {
    use std::ffi::c_void;
    use windows::core::{GUID, Interface};

    const D3D_FEATURE_LEVEL_11_0: u32 = 0xb000;
    // Verified against Windows SDK `um/d3d12.h`: `D3D12_FEATURE_D3D12_OPTIONS16 = 45`.
    const D3D12_FEATURE_D3D12_OPTIONS16: u32 = 45;
    const IID_ID3D12_DEVICE: GUID = GUID::from_values(
        0x1898_19f1,
        0x1db6,
        0x4b57,
        [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
    );
    // `ID3D12DeviceVtbl` slots (verified against Windows SDK `um/d3d12.h`):
    // IUnknown: 0 QueryInterface, 1 AddRef, 2 Release
    // ID3D12Object: 3 GetPrivateData, 4 SetPrivateData, 5 SetPrivateDataInterface, 6 SetName
    // ID3D12Device: 7 GetNodeCount, 8 CreateCommandQueue, 9 CreateCommandAllocator,
    //               10 CreateGraphicsPipelineState, 11 CreateComputePipelineState,
    //               12 CreateCommandList, 13 CheckFeatureSupport
    const VTABLE_RELEASE: usize = 2;
    const VTABLE_CHECK_FEATURE_SUPPORT: usize = 13;

    #[repr(C)]
    #[derive(Default)]
    struct D3D12FeatureDataOptions16 {
        dynamic_depth_bias_supported: i32,
        gpu_upload_heap_supported: i32,
    }

    #[link(name = "d3d12")]
    unsafe extern "system" {
        fn D3D12CreateDevice(
            p_adapter: *mut c_void,
            minimum_feature_level: u32,
            riid: *const GUID,
            pp_device: *mut *mut c_void,
        ) -> i32;
    }

    type ReleaseFn = unsafe extern "system" fn(this: *mut c_void) -> u32;
    type CheckFeatureSupportFn = unsafe extern "system" fn(
        this: *mut c_void,
        feature: u32,
        feature_support_data: *mut c_void,
        feature_support_data_size: u32,
    ) -> i32;

    let mut device: *mut c_void = std::ptr::null_mut();
    // SAFETY: `adapter.as_raw()` is a live `IDXGIAdapter1` COM pointer for the call duration,
    // `IID_ID3D12_DEVICE` points to a valid GUID, and `device` receives an owned COM interface
    // pointer when `hr >= 0`.
    let hr = unsafe {
        D3D12CreateDevice(
            adapter.as_raw(),
            D3D_FEATURE_LEVEL_11_0,
            &IID_ID3D12_DEVICE,
            &mut device,
        )
    };
    if hr < 0 || device.is_null() {
        return "Unknown".to_owned();
    }

    let mut options = D3D12FeatureDataOptions16::default();
    // SAFETY: `device` is a non-null `ID3D12Device` COM pointer whose first word is its vtable.
    // Slots 13 (`CheckFeatureSupport`) and 2 (`Release`) match `ID3D12DeviceVtbl` in `d3d12.h`,
    // `options` is an 8-byte `D3D12_FEATURE_DATA_D3D12_OPTIONS16` buffer, and `device` is always
    // released before returning.
    let check_hr = unsafe {
        let vtable = *(device as *const *const *const c_void);
        let check_fn: CheckFeatureSupportFn =
            std::mem::transmute(*vtable.add(VTABLE_CHECK_FEATURE_SUPPORT));
        let res = check_fn(
            device,
            D3D12_FEATURE_D3D12_OPTIONS16,
            std::ptr::from_mut(&mut options).cast::<c_void>(),
            std::mem::size_of::<D3D12FeatureDataOptions16>() as u32,
        );
        let release_fn: ReleaseFn = std::mem::transmute(*vtable.add(VTABLE_RELEASE));
        release_fn(device);
        res
    };

    if check_hr < 0 {
        "Unknown".to_owned()
    } else if options.gpu_upload_heap_supported != 0 {
        "Enabled".to_owned()
    } else {
        "Disabled".to_owned()
    }
}

#[cfg(not(windows))]
pub fn detect_hardware() -> HardwareInfo {
    HardwareInfo {
        gpu_name: None,
        vendor: GpuVendor::Unknown,
        vendor_id: 0,
        device_id: 0,
        vram_mb: 0,
        driver_version: "unknown".to_owned(),
        rebar_status: "Unknown".to_owned(),
        logical_cores: std::thread::available_parallelism().map_or(1, usize::from),
        total_ram_mb: 0,
        commit_limit_mb: 0,
        os_version: std::env::consts::OS.to_owned(),
    }
}

#[cfg(windows)]
fn query_gpu_driver_version(vendor_id: u32, device_id: u32) -> Option<String> {
    if vendor_id == 0 {
        return None;
    }
    let needle = format!("ven_{vendor_id:04x}&dev_{device_id:04x}");
    let base = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    for idx in 0..16 {
        let subkey = format!(r"{base}\{idx:04}");
        let Some(match_id) = read_hklm_string(&subkey, "MatchingDeviceId") else {
            continue;
        };
        if match_id.to_ascii_lowercase().contains(&needle)
            && let Some(ver) = read_hklm_string(&subkey, "DriverVersion")
            && !ver.trim().is_empty()
        {
            return Some(ver.trim().to_owned());
        }
    }
    None
}

#[cfg(windows)]
fn read_hklm_string(subkey: &str, value_name: &str) -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };
    use windows::core::PCWSTR;

    let sub_w: Vec<u16> = OsStr::new(subkey).encode_wide().chain(Some(0)).collect();
    let val_w: Vec<u16> = OsStr::new(value_name).encode_wide().chain(Some(0)).collect();
    let mut hkey = HKEY::default();
    let open = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if open.is_err() {
        return None;
    }
    let mut ty = REG_VALUE_TYPE::default();
    let mut size: u32 = 0;
    let probe = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut size),
        )
    };
    if probe.is_err() || ty != REG_SZ || size < 2 || size > 4096 {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let read = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if read.is_err() {
        return None;
    }
    let words: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let s = String::from_utf16_lossy(&words)
        .trim_end_matches('\0')
        .to_owned();
    Some(s)
}

#[cfg(windows)]
pub fn read_windows_dev_mode() -> Option<bool> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };
    use windows::core::PCWSTR;

    let subkey: Vec<u16> =
        OsStr::new(r"SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock")
            .encode_wide()
            .chain(Some(0))
            .collect();
    let val_name: Vec<u16> = OsStr::new("AllowDevelopmentWithoutDevLicense")
        .encode_wide()
        .chain(Some(0))
        .collect();

    let mut hkey = HKEY::default();
    let open = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if open.is_err() {
        return Some(false);
    }
    let mut ty = REG_VALUE_TYPE::default();
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut ty),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if res.is_err() {
        return Some(false);
    }
    Some(ty == REG_DWORD && data != 0)
}

#[cfg(not(windows))]
pub fn read_windows_dev_mode() -> Option<bool> {
    None
}

/// Elevates `reg.exe` via `ShellExecuteExW` (`runas`) with fixed arguments — NO PowerShell interpolation.
#[cfg(windows)]
pub fn enable_dev_mode() -> DevModeResult {
    const FIXED_ARGS: &str = r"add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock /v AllowDevelopmentWithoutDevLicense /t REG_DWORD /d 1 /f";
    match run_elevated_exe("reg.exe", FIXED_ARGS, None) {
        ElevatedOutcome::Completed(code) => {
            let enabled = read_windows_dev_mode().unwrap_or(false);
            if enabled {
                DevModeResult {
                    enabled: true,
                    cancelled: false,
                    message: "Windows Developer Mode enabled. Restart the game to disable driver background shader work.".to_owned(),
                }
            } else {
                DevModeResult {
                    enabled: false,
                    cancelled: false,
                    message: format!(
                        "reg.exe finished (code {code}) but Developer Mode still reads off."
                    ),
                }
            }
        }
        ElevatedOutcome::Cancelled => DevModeResult {
            enabled: read_windows_dev_mode().unwrap_or(false),
            cancelled: true,
            message: "Administrator prompt was declined (ERROR_CANCELLED 1223). Developer Mode was left unchanged.".to_owned(),
        },
        ElevatedOutcome::Failed(err) => DevModeResult {
            enabled: read_windows_dev_mode().unwrap_or(false),
            cancelled: false,
            message: format!("Failed to elevate reg.exe: {err}"),
        },
    }
}

#[cfg(not(windows))]
pub fn enable_dev_mode() -> DevModeResult {
    DevModeResult {
        enabled: false,
        cancelled: false,
        message: "Windows Developer Mode is only supported on Windows.".to_owned(),
    }
}

/// Runs `larp.exe nv-profile --mb <1024|2048>` (exact hyphenated subcommand), elevating via UAC if needed.
pub fn fix_nv_profile(larp_exe: &Path, mb: u32) -> NvProfileResult {
    if mb != 1024 && mb != 2048 {
        return NvProfileResult {
            applied: false,
            cancelled: false,
            exit_code: None,
            message: "Shader heap size must be 1024 or 2048 MiB.".to_owned(),
        };
    }
    if !larp_exe.is_file() {
        return NvProfileResult {
            applied: false,
            cancelled: false,
            exit_code: None,
            message: format!("larp.exe not found at {}", larp_exe.display()),
        };
    }

    let mb_str = mb.to_string();
    let status = hidden_command(larp_exe)
        .args(["nv-profile", "--mb", &mb_str])
        .status();

    match status {
        Ok(st) if st.success() => NvProfileResult {
            applied: true,
            cancelled: false,
            exit_code: st.code(),
            message: format!("NVIDIA shader heap set to {mb} MiB."),
        },
        Ok(st) if st.code() == Some(2) => {
            #[cfg(windows)]
            {
                let args = format!("nv-profile --mb {mb}");
                let exe_str = larp_exe.to_string_lossy().into_owned();
                let cwd = larp_exe.parent().map(|p| p.to_string_lossy().into_owned());
                match run_elevated_exe(&exe_str, &args, cwd.as_deref()) {
                    ElevatedOutcome::Completed(0) => NvProfileResult {
                        applied: true,
                        cancelled: false,
                        exit_code: Some(0),
                        message: format!("NVIDIA shader heap set to {mb} MiB (elevated)."),
                    },
                    ElevatedOutcome::Completed(code) => NvProfileResult {
                        applied: false,
                        cancelled: false,
                        exit_code: Some(code as i32),
                        message: format!("larp nv-profile exited with code {code}."),
                    },
                    ElevatedOutcome::Cancelled => NvProfileResult {
                        applied: false,
                        cancelled: true,
                        exit_code: Some(1223),
                        message: "Administrator prompt was declined (ERROR_CANCELLED 1223)."
                            .to_owned(),
                    },
                    ElevatedOutcome::Failed(err) => NvProfileResult {
                        applied: false,
                        cancelled: false,
                        exit_code: None,
                        message: format!("Failed to elevate larp nv-profile: {err}"),
                    },
                }
            }
            #[cfg(not(windows))]
            {
                NvProfileResult {
                    applied: false,
                    cancelled: false,
                    exit_code: st.code(),
                    message: "Administrator rights required to update NVIDIA profile.".to_owned(),
                }
            }
        }
        Ok(st) => NvProfileResult {
            applied: false,
            cancelled: false,
            exit_code: st.code(),
            message: format!(
                "larp nv-profile failed with exit code {:?}.",
                st.code()
            ),
        },
        Err(e) => NvProfileResult {
            applied: false,
            cancelled: false,
            exit_code: None,
            message: format!("Failed to run larp nv-profile: {e}"),
        },
    }
}

#[cfg(windows)]
enum ElevatedOutcome {
    Completed(u32),
    Cancelled,
    Failed(String),
}

#[cfg(windows)]
fn run_elevated_exe(file: &str, params: &str, dir: Option<&str>) -> ElevatedOutcome {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::PCWSTR;

    let verb_w: Vec<u16> = OsStr::new("runas").encode_wide().chain(Some(0)).collect();
    let file_w: Vec<u16> = OsStr::new(file).encode_wide().chain(Some(0)).collect();
    let params_w: Vec<u16> = OsStr::new(params).encode_wide().chain(Some(0)).collect();
    let dir_w: Option<Vec<u16>> =
        dir.map(|d| OsStr::new(d).encode_wide().chain(Some(0)).collect());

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

    let ok = unsafe { ShellExecuteExW(&mut sei) };
    if let Err(err) = ok {
        let last = unsafe { GetLastError() };
        if last == ERROR_CANCELLED || (err.code().0 as u32 & 0xFFFF) == ERROR_CANCELLED.0 {
            return ElevatedOutcome::Cancelled;
        }
        return ElevatedOutcome::Failed(format!("{err}"));
    }

    let mut exit_code: u32 = 0;
    if !sei.hProcess.is_invalid() {
        unsafe {
            let _ = WaitForSingleObject(sei.hProcess, 60_000);
            let _ = GetExitCodeProcess(sei.hProcess, &mut exit_code);
            let _ = CloseHandle(sei.hProcess);
        }
    }
    ElevatedOutcome::Completed(exit_code)
}

pub fn query_power_plan() -> (String, Option<String>) {
    let Ok(output) = hidden_command("powercfg").arg("/getactivescheme").output() else {
        return ("Unknown".to_owned(), None);
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_powercfg_output(&text)
}

pub fn parse_powercfg_output(output: &str) -> (String, Option<String>) {
    // Example: "Power Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced)"
    let guid = output.split_whitespace().find(|tok| {
        tok.len() == 36
            && tok.chars().enumerate().all(|(i, c)| match i {
                8 | 13 | 18 | 23 => c == '-',
                _ => c.is_ascii_hexdigit(),
            })
    });
    let name = output
        .rfind('(')
        .and_then(|start| output[start + 1..].find(')').map(|end| &output[start + 1..start + 1 + end]))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown");
    (name.to_owned(), guid.map(|g| g.to_ascii_lowercase()))
}

#[cfg(windows)]
fn free_disk_gb(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;

    let probe = existing_ancestor(path)?;
    let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut avail: u64 = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut avail), None, None) };
    ok.ok().map(|_| avail / (1024 * 1024 * 1024))
}

#[cfg(not(windows))]
fn free_disk_gb(_path: &Path) -> Option<u64> {
    None
}

fn existing_ancestor(path: &Path) -> Option<PathBuf> {
    for anc in path.ancestors() {
        if anc.exists() {
            return Some(anc.to_path_buf());
        }
    }
    None
}

fn detect_proxy_dlls(larp_exe: Option<&str>) -> Vec<String> {
    let Some(exe) = larp_exe else {
        return Vec::new();
    };
    let Some(dir) = Path::new(exe).parent() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for dll in ["winmm.dll", "dxgi.dll"] {
        if dir.join(dll).is_file() {
            found.push(dll.to_owned());
        }
    }
    found
}

pub fn rebar_check(rebar_status: &str, vendor: GpuVendor) -> DoctorCheck {
    let (severity, detail) = match (rebar_status, vendor) {
        ("Enabled", _) => (
            DoctorSeverity::Ok,
            "Resizable BAR / GPU Upload Heap is enabled.".to_owned(),
        ),
        ("Disabled", GpuVendor::Intel) => (
            DoctorSeverity::Warn,
            "Resizable BAR appears disabled; Intel Arc GPUs require ReBAR enabled in BIOS for full performance.".to_owned(),
        ),
        ("Disabled", _) => (
            DoctorSeverity::Ok,
            "Resizable BAR / GPU Upload Heap is not reported as enabled (optional outside Intel Arc; enabling ReBAR in BIOS may improve upload performance).".to_owned(),
        ),
        _ => (
            DoctorSeverity::Warn,
            "Could not determine Resizable BAR / GPU Upload Heap support via D3D12.".to_owned(),
        ),
    };
    DoctorCheck {
        id: "rebar".to_owned(),
        title: "Resizable BAR".to_owned(),
        severity,
        detail,
        action: None,
    }
}

pub fn d3d12_agility_check(larp_exe: Option<&str>) -> DoctorCheck {
    let Some(exe) = larp_exe.filter(|s| !s.trim().is_empty()) else {
        return DoctorCheck {
            id: "d3d12_agility".to_owned(),
            title: "D3D12 Agility SDK".to_owned(),
            severity: DoctorSeverity::Problem,
            detail: "larp.exe path is not configured; cannot verify D3D12\\D3D12Core.dll beside larp.exe. Missing Agility SDK DLLs can cause 0x887E0003 on Windows 10 and disable the D3D12 Debug Layer.".to_owned(),
            action: None,
        };
    };
    let larp_dir = Path::new(exe).parent().unwrap_or_else(|| Path::new(""));
    let core_dll = larp_dir.join("D3D12").join("D3D12Core.dll");
    if core_dll.is_file() {
        let has_layers = larp_dir.join("D3D12").join("d3d12SDKLayers.dll").is_file();
        let detail = if has_layers {
            format!(
                "Found D3D12\\D3D12Core.dll and d3d12SDKLayers.dll beside larp.exe ({}).",
                core_dll.display()
            )
        } else {
            format!(
                "Found D3D12\\D3D12Core.dll beside larp.exe ({}). Add d3d12SDKLayers.dll alongside it if you need the D3D12 Debug Layer.",
                core_dll.display()
            )
        };
        DoctorCheck {
            id: "d3d12_agility".to_owned(),
            title: "D3D12 Agility SDK".to_owned(),
            severity: DoctorSeverity::Ok,
            detail,
            action: None,
        }
    } else {
        DoctorCheck {
            id: "d3d12_agility".to_owned(),
            title: "D3D12 Agility SDK".to_owned(),
            severity: DoctorSeverity::Problem,
            detail: format!(
                "Missing {} beside larp.exe. Copy the D3D12\\ folder (D3D12Core.dll + d3d12SDKLayers.dll) next to larp.exe — required to prevent 0x887E0003 on Windows 10 and enable the D3D12 Debug Layer.",
                core_dll.display()
            ),
            action: None,
        }
    }
}

pub fn run_doctor(resolved: &ResolvedPaths) -> DoctorReport {
    let hw = detect_hardware();
    let dev_mode = read_windows_dev_mode();
    let (power_plan_name, power_plan_guid) = query_power_plan();
    let proxy_dlls = detect_proxy_dlls(resolved.larp_exe.as_deref());

    let mut checks = Vec::new();

    // 1. GPU check
    let gpu_detail = match &hw.gpu_name {
        Some(name) => format!(
            "{name} ({} MB VRAM, driver {}, PCI {:04X}:{:04X})",
            hw.vram_mb, hw.driver_version, hw.vendor_id, hw.device_id
        ),
        None => "No hardware DXGI adapter detected.".to_owned(),
    };
    checks.push(DoctorCheck {
        id: "gpu".to_owned(),
        title: "Graphics Adapter".to_owned(),
        severity: if hw.gpu_name.is_some() {
            DoctorSeverity::Ok
        } else {
            DoctorSeverity::Problem
        },
        detail: gpu_detail,
        action: None,
    });

    // 2. Resizable BAR check
    checks.push(rebar_check(&hw.rebar_status, hw.vendor));

    // 2b. D3D12 Agility SDK beside larp.exe
    checks.push(d3d12_agility_check(resolved.larp_exe.as_deref()));

    // 3. Power plan check
    let is_power_saver = power_plan_guid
        .as_deref()
        .is_some_and(|g| g.starts_with("a1841308-"));
    checks.push(DoctorCheck {
        id: "power_plan".to_owned(),
        title: "Windows Power Plan".to_owned(),
        severity: if is_power_saver {
            DoctorSeverity::Problem
        } else {
            DoctorSeverity::Ok
        },
        detail: if is_power_saver {
            format!("Active scheme is Power Saver ({power_plan_name}); switch to Balanced or High Performance.")
        } else {
            format!("Active scheme: {power_plan_name}.")
        },
        action: None,
    });

    // 3. Windows Developer Mode
    let (dev_sev, dev_detail, dev_action) = match dev_mode {
        Some(true) => (
            DoctorSeverity::Ok,
            "Windows Developer Mode is enabled (driver background shader compiling can be disabled).".to_owned(),
            None,
        ),
        Some(false) => (
            if hw.vendor == GpuVendor::Intel {
                DoctorSeverity::Problem
            } else {
                DoctorSeverity::Warn
            },
            "Windows Developer Mode is off. Enabling it lets larp disable driver background shader work.".to_owned(),
            Some("enable_dev_mode".to_owned()),
        ),
        None => (
            DoctorSeverity::Warn,
            "Could not read Windows Developer Mode registry key.".to_owned(),
            None,
        ),
    };
    checks.push(DoctorCheck {
        id: "dev_mode".to_owned(),
        title: "Windows Developer Mode".to_owned(),
        severity: dev_sev,
        detail: dev_detail,
        action: dev_action,
    });

    // 4. Commit limit / Pagefile
    let commit_gb = hw.commit_limit_mb / 1024;
    let (mem_sev, mem_detail) = if hw.commit_limit_mb == 0 {
        (
            DoctorSeverity::Warn,
            "Could not query Windows virtual memory commit limit.".to_owned(),
        )
    } else if hw.commit_limit_mb < 28 * 1024 {
        (
            DoctorSeverity::Problem,
            format!("Total commit limit is {commit_gb} GB (< 28 GB). Increase pagefile size to prevent out-of-memory crashes."),
        )
    } else if hw.commit_limit_mb < 48 * 1024 {
        (
            DoctorSeverity::Warn,
            format!("Total commit limit is {commit_gb} GB (< 48 GB recommended)."),
        )
    } else {
        (
            DoctorSeverity::Ok,
            format!(
                "RAM: {} GB, Commit limit: {commit_gb} GB.",
                hw.total_ram_mb / 1024
            ),
        )
    };
    checks.push(DoctorCheck {
        id: "commit_limit".to_owned(),
        title: "System Memory & Pagefile".to_owned(),
        severity: mem_sev,
        detail: mem_detail,
        action: None,
    });

    // 5. NVIDIA shader heap check
    if hw.vendor == GpuVendor::Nvidia {
        checks.push(DoctorCheck {
            id: "nv_shader_heap".to_owned(),
            title: "NVIDIA Shader Heap".to_owned(),
            severity: DoctorSeverity::Warn,
            detail: "NVIDIA default 512 MiB shader heap can cause 0x887A0005 device removal. Apply 1024 or 2048 MiB via larp nv-profile.".to_owned(),
            action: Some("fix_nv_profile".to_owned()),
        });
    }

    // 6. Free disk space on cache/data drives
    for (id, label, opt_dir) in [
        ("disk_cache", "Cache Drive Free Space", resolved.cache_dir.as_deref()),
        ("disk_data", "Data Drive Free Space", resolved.data_dir.as_deref()),
    ] {
        if let Some(dir) = opt_dir
            && let Some(free_gb) = free_disk_gb(Path::new(dir))
        {
            checks.push(DoctorCheck {
                id: id.to_owned(),
                title: label.to_owned(),
                severity: if free_gb < 20 {
                    DoctorSeverity::Warn
                } else {
                    DoctorSeverity::Ok
                },
                detail: format!("{free_gb} GB free on {dir}."),
                action: None,
            });
        }
    }

    // 7. Proxy DLL warning
    if !proxy_dlls.is_empty() {
        checks.push(DoctorCheck {
            id: "proxy_dlls".to_owned(),
            title: "Proxy DLLs Beside larp.exe".to_owned(),
            severity: DoctorSeverity::Warn,
            detail: format!(
                "Found proxy DLL(s) beside larp.exe: {}. Third-party injectors/proxies can destabilize D3D12.",
                proxy_dlls.join(", ")
            ),
            action: None,
        });
    }

    DoctorReport {
        hardware: hw,
        dev_mode_enabled: dev_mode,
        power_plan_name,
        power_plan_guid,
        proxy_dlls_found: proxy_dlls,
        checks,
    }
}

/// Reparse-point-skipping directory size walk.
pub fn walk_dir_stats(root: &Path) -> CacheDirStats {
    let mut total_bytes: u64 = 0;
    let mut file_count: u64 = 0;
    let exists = fs::symlink_metadata(root).is_ok_and(|m| m.is_dir() && !is_reparse_point(&m));
    if exists {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if is_reparse_point(&meta) {
                    continue;
                }
                if meta.is_dir() {
                    stack.push(path);
                } else if meta.is_file() {
                    total_bytes = total_bytes.saturating_add(meta.len());
                    file_count = file_count.saturating_add(1);
                }
            }
        }
    }
    CacheDirStats {
        path: root.to_string_lossy().into_owned(),
        exists,
        total_bytes,
        file_count,
    }
}

fn is_same_or_nested_dir(parent: &Path, child: &Path) -> bool {
    if let (Ok(canon_parent), Ok(canon_child)) = (fs::canonicalize(parent), fs::canonicalize(child))
    {
        return canon_child.starts_with(&canon_parent);
    }
    #[cfg(windows)]
    {
        let norm = |p: &Path| {
            p.to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase()
        };
        let p_str = norm(parent);
        let c_str = norm(child);
        if p_str.is_empty() {
            return false;
        }
        c_str == p_str
            || (c_str.len() > p_str.len()
                && c_str.starts_with(&p_str)
                && c_str.as_bytes()[p_str.len()] == b'\\')
    }
    #[cfg(not(windows))]
    {
        child.starts_with(parent)
    }
}

pub fn collect_cache_info(
    cache_dir: Option<&Path>,
    pipeline_cache_dir: Option<&Path>,
) -> CacheInfo {
    let explicit_pipe = pipeline_cache_dir
        .filter(|p| !p.to_string_lossy().trim().is_empty())
        .map(Path::to_path_buf);

    let effective_pipe = explicit_pipe.or_else(|| {
        let candidate = cache_dir?.join("pipelines");
        fs::symlink_metadata(&candidate)
            .is_ok_and(|m| m.is_dir() && !is_reparse_point(&m))
            .then_some(candidate)
    });

    let cache = cache_dir.map(walk_dir_stats);
    let pipeline_cache = effective_pipe.as_deref().map(walk_dir_stats);

    let pipe_inside_cache = match (cache_dir, effective_pipe.as_deref()) {
        (Some(c), Some(p)) => {
            let pipe_exists = pipeline_cache.as_ref().is_some_and(|s| s.exists);
            let cache_exists = cache.as_ref().is_some_and(|s| s.exists);
            cache_exists && pipe_exists && is_same_or_nested_dir(c, p)
        }
        _ => false,
    };

    let cache_bytes = cache.as_ref().map_or(0, |c| c.total_bytes);
    let pipe_bytes = pipeline_cache.as_ref().map_or(0, |p| p.total_bytes);
    let total_bytes = if pipe_inside_cache {
        cache_bytes
    } else {
        cache_bytes.saturating_add(pipe_bytes)
    };

    CacheInfo {
        cache,
        pipeline_cache,
        total_bytes,
    }
}

/// Opens a backend-validated folder using `explorer.exe` with an argument array.
pub fn open_folder(
    kind: OpenFolderKind,
    resolved: &ResolvedPaths,
    snapshots_dir: &Path,
) -> Result<String, String> {
    let exe_dir = resolved
        .larp_exe
        .as_deref()
        .and_then(|p| Path::new(p).parent().map(Path::to_path_buf));

    let target: PathBuf = match kind {
        OpenFolderKind::Cache => resolved
            .cache_dir
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| "Cache directory is not configured.".to_owned())?,
        OpenFolderKind::Data => resolved
            .data_dir
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| "Data directory is not configured.".to_owned())?,
        OpenFolderKind::Logs => resolved
            .logs_dir
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| "Logs directory is not configured.".to_owned())?,
        OpenFolderKind::Snapshots => snapshots_dir.to_path_buf(),
        OpenFolderKind::Game => resolved
            .game_dir
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| "Game directory is not configured.".to_owned())?,
        OpenFolderKind::Saves => resolved
            .saves_dir
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| "Saves directory is not resolved (check Game and Data paths).".to_owned())?,
        OpenFolderKind::Xess => exe_dir
            .map(|d| d.join("xess"))
            .ok_or_else(|| "larp.exe path is not configured.".to_owned())?,
        OpenFolderKind::Fsr => exe_dir
            .map(|d| d.join("fsr"))
            .ok_or_else(|| "larp.exe path is not configured.".to_owned())?,
        OpenFolderKind::Dlss => exe_dir
            .map(|d| d.join("dlss"))
            .ok_or_else(|| "larp.exe path is not configured.".to_owned())?,
    };

    if matches!(
        kind,
        OpenFolderKind::Logs
            | OpenFolderKind::Snapshots
            | OpenFolderKind::Xess
            | OpenFolderKind::Fsr
            | OpenFolderKind::Dlss
    ) && !target.exists()
    {
        fs::create_dir_all(&target)
            .map_err(|e| format!("Failed to create {}: {e}", target.display()))?;
    }

    if !target.is_dir() {
        return Err(format!("Folder does not exist: {}", target.display()));
    }

    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(&target)
            .spawn()
            .map_err(|e| format!("Failed to open Explorer for {}: {e}", target.display()))?;
    }
    Ok(target.to_string_lossy().into_owned())
}

const MAX_BUNDLE_LOG_BYTES: u64 = 10 * 1024 * 1024;
const PRESENTMON_MAX_AGE_SECS: u64 = 24 * 60 * 60;

pub struct TesterReportInput<'a> {
    pub app_version: &'a str,
    pub larp_exe: Option<&'a Path>,
    pub doctor: &'a DoctorReport,
    pub settings: &'a crate::settings_io::AllSettingsSnapshot,
    pub launch: &'a crate::state::LaunchPrefs,
    pub telemetry: &'a crate::state::SessionTelemetry,
    pub cache: &'a CacheInfo,
    pub xess_sr_installed: bool,
    pub xess_fg_installed: bool,
}

/// Scrubs Windows user profile paths and `<Drive>:\Users\<username>` segments so
/// no personal paths or Windows usernames leak into shared Markdown reports.
pub fn sanitize_privacy(input: &str) -> String {
    let mut out = input.to_owned();

    if let Ok(profile) = std::env::var("USERPROFILE")
        && !profile.trim().is_empty()
    {
        out = replace_ascii_case_insensitive(&out, profile.trim(), "<USERPROFILE>");
        let slash_profile = profile.trim().replace('\\', "/");
        out = replace_ascii_case_insensitive(&out, &slash_profile, "<USERPROFILE>");
    }

    redact_users_paths(&out)
}

fn replace_ascii_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_owned();
    }
    let h_lower = haystack.to_ascii_lowercase();
    let n_lower = needle.to_ascii_lowercase();
    let mut result = String::with_capacity(haystack.len());
    let mut cursor = 0usize;
    while let Some(rel) = h_lower[cursor..].find(&n_lower) {
        let start = cursor + rel;
        result.push_str(&haystack[cursor..start]);
        result.push_str(replacement);
        cursor = start + needle.len();
    }
    result.push_str(&haystack[cursor..]);
    result
}

fn redact_users_paths(input: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let lbytes = lower.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        let matched = if i + 9 <= bytes.len()
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
            && &lbytes[i + 3..i + 8] == b"users"
            && (bytes[i + 8] == b'\\' || bytes[i + 8] == b'/')
        {
            Some(i + 9)
        } else {
            None
        };

        if let Some(user_start) = matched {
            let mut end = user_start;
            while end < bytes.len()
                && !matches!(
                    bytes[end],
                    b'\\' | b'/' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b'`' | b')' | b']' | b',' | b';'
                )
            {
                end += 1;
            }
            if end > user_start {
                out.push_str("<USERPROFILE>");
                i = end;
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn format_utc_timestamp(epoch_secs: u64) -> String {
    let secs_of_day = epoch_secs % 86_400;
    let days = (epoch_secs / 86_400) as i64;
    let hour = secs_of_day / 3600;
    let min = (secs_of_day % 3600) / 60;
    let sec = secs_of_day % 60;

    // Howard Hinnant's civil_from_days algorithm (UTC proleptic Gregorian).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}:{sec:02} UTC")
}

fn fmt_mib_to_gib(mib: u64) -> String {
    if mib == 0 {
        "Unknown".to_owned()
    } else {
        format!("{:.1} GiB ({mib} MiB)", mib as f64 / 1024.0)
    }
}

fn fmt_size_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn detect_active_preset_label(
    settings: &crate::settings_io::AllSettingsSnapshot,
    hw: &HardwareInfo,
    xess_sr_installed: bool,
    xess_fg_installed: bool,
) -> &'static str {
    use crate::settings_io::{PresetId, preset_preview};
    for (id, label) in [
        (PresetId::Recommended, "Recommended (This PC)"),
        (PresetId::Low, "Low"),
        (PresetId::Medium, "Medium"),
        (PresetId::High, "High"),
        (PresetId::Ultra, "Ultra"),
    ] {
        let rows = preset_preview(id, settings, hw, xess_sr_installed, xess_fg_installed);
        if !rows.is_empty() && rows.iter().all(|r| r.current == r.target) {
            return label;
        }
    }
    "Custom"
}

/// Builds a clean, privacy-safe GitHub/Discord-ready Markdown tester report.
/// Never emits personal paths or Windows usernames.
pub fn build_tester_report(input: &TesterReportInput<'_>) -> String {
    use std::fmt::Write as _;

    let hw = &input.doctor.hardware;
    let vendor_label = match hw.vendor {
        GpuVendor::Intel => "Intel",
        GpuVendor::Nvidia => "NVIDIA",
        GpuVendor::Amd => "AMD",
        GpuVendor::Unknown => "Unknown",
    };

    let larp_meta = match input.larp_exe.and_then(|p| fs::metadata(p).ok()) {
        Some(m) => {
            let modified = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| format_utc_timestamp(d.as_secs()))
                .unwrap_or_else(|| "Unknown".to_owned());
            format!("{} ({} bytes), modified {modified}", fmt_size_bytes(m.len()), m.len())
        }
        None => "Not configured / not found".to_owned(),
    };

    let preset_label = detect_active_preset_label(
        input.settings,
        hw,
        input.xess_sr_installed,
        input.xess_fg_installed,
    );

    let console_val = input
        .launch
        .console_override
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("{s} (launch override)"))
        .or_else(|| input.settings.menu.get("console").cloned())
        .unwrap_or_else(|| "series-x (default)".to_owned());

    let display_mode = input
        .settings
        .menu
        .get("display_mode")
        .cloned()
        .unwrap_or_else(|| "windowed (default)".to_owned());

    let resolution = input
        .settings
        .settings
        .get("resolution")
        .cloned()
        .unwrap_or_else(|| "default".to_owned());

    let upscaler = input
        .settings
        .settings
        .get("upscaler")
        .cloned()
        .unwrap_or_else(|| "default".to_owned());

    let upscaler_mode = input
        .settings
        .settings
        .get("upscaler_mode")
        .cloned()
        .unwrap_or_else(|| "default".to_owned());

    let frame_generator = input
        .settings
        .settings
        .get("frame_generator")
        .cloned()
        .unwrap_or_else(|| "default".to_owned());

    let frame_generation = input
        .settings
        .settings
        .get("frame_generation")
        .cloned()
        .unwrap_or_else(|| "default".to_owned());

    let texture_detail = input
        .settings
        .settings
        .get("texture_detail")
        .cloned()
        .unwrap_or_else(|| "full (default)".to_owned());

    let stream_budget = if let Some(mb) = input.launch.stream_budget_override {
        format!("{mb} MB (launch override)")
    } else if let Some(v) = input
        .settings
        .menu
        .get("stream_budget")
        .filter(|s| !s.trim().is_empty())
    {
        format!("{v} MB")
    } else {
        "Auto (default)".to_owned()
    };

    let perf_overlay = input
        .settings
        .menu
        .get("perf_overlay")
        .cloned()
        .unwrap_or_else(|| "default".to_owned());

    let skip_to_iis = if input.launch.skip_to_iis { "on" } else { "off" };

    let mut md = String::with_capacity(2048);
    let _ = writeln!(md, "## Battlemage Unified Tester Report\n");
    let _ = writeln!(md, "### Build");
    let _ = writeln!(
        md,
        "- **Launcher:** Battlemage Unified v0.3 (`v{}`)",
        input.app_version
    );
    let _ = writeln!(md, "- **larp.exe:** {larp_meta}\n");

    let _ = writeln!(md, "### Hardware");
    let _ = writeln!(
        md,
        "- **GPU:** {} ({vendor_label} `0x{:04X}:0x{:04X}`)",
        hw.gpu_name.as_deref().unwrap_or("Unknown"),
        hw.vendor_id,
        hw.device_id
    );
    let _ = writeln!(md, "- **VRAM:** {}", fmt_mib_to_gib(hw.vram_mb));
    let _ = writeln!(
        md,
        "- **Driver:** {}",
        if hw.driver_version.is_empty() {
            "Unknown"
        } else {
            &hw.driver_version
        }
    );
    let _ = writeln!(md, "- **Resizable BAR:** {}", hw.rebar_status);
    let _ = writeln!(md, "- **CPU Logical Cores:** {}", hw.logical_cores);
    let _ = writeln!(md, "- **System RAM:** {}", fmt_mib_to_gib(hw.total_ram_mb));
    let _ = writeln!(
        md,
        "- **Commit Limit:** {}",
        fmt_mib_to_gib(hw.commit_limit_mb)
    );
    let _ = writeln!(
        md,
        "- **OS:** {}",
        if hw.os_version.is_empty() {
            "Unknown"
        } else {
            &hw.os_version
        }
    );
    let _ = writeln!(md, "- **Power Plan:** {}\n", input.doctor.power_plan_name);

    let _ = writeln!(md, "### Active Preset & Key Config");
    let _ = writeln!(md, "- **Preset:** {preset_label}");
    let _ = writeln!(md, "- **console:** `{console_val}`");
    let _ = writeln!(md, "- **display_mode:** `{display_mode}`");
    let _ = writeln!(md, "- **resolution:** `{resolution}`");
    let _ = writeln!(md, "- **upscaler:** `{upscaler}` (`{upscaler_mode}`)");
    let _ = writeln!(
        md,
        "- **frame_generator / frame_generation:** `{frame_generator}` / `{frame_generation}`"
    );
    let _ = writeln!(md, "- **texture_detail:** `{texture_detail}`");
    let _ = writeln!(md, "- **stream_budget:** `{stream_budget}`");
    let _ = writeln!(md, "- **perf_overlay:** `{perf_overlay}`");
    let _ = writeln!(md, "- **skip_to_iis:** `{skip_to_iis}`\n");

    let _ = writeln!(md, "### Cache & Session Telemetry");
    let cache_line = match &input.cache.cache {
        Some(c) if c.exists => format!("{} ({} files)", fmt_size_bytes(c.total_bytes), c.file_count),
        _ => "Not present".to_owned(),
    };
    let pipe_line = match &input.cache.pipeline_cache {
        Some(p) if p.exists => format!("{} ({} files)", fmt_size_bytes(p.total_bytes), p.file_count),
        _ => "Not present".to_owned(),
    };
    let _ = writeln!(
        md,
        "- **Cache Total:** {} (Shader/Cache: {cache_line} | Pipeline Cache: {pipe_line})",
        fmt_size_bytes(input.cache.total_bytes)
    );
    if input.telemetry.launches > 0
        || input.telemetry.last_session_fps.is_some()
        || input.telemetry.total_play_secs > 0
    {
        let avg_fps = input
            .telemetry
            .last_session_fps
            .map(|f| format!("{f:.1} FPS"))
            .unwrap_or_else(|| "N/A".to_owned());
        let mins = input.telemetry.total_play_secs / 60;
        let secs = input.telemetry.total_play_secs % 60;
        let exit_str = input
            .telemetry
            .last_exit_code
            .map(|c| format!(" (last exit code `{c}`)"))
            .unwrap_or_default();
        let _ = writeln!(
            md,
            "- **Last Session Telemetry:** Avg FPS: `{avg_fps}` | 1% Low: `N/A` | Total Duration: `{mins}m {secs}s` across `{}` launch(es){exit_str}\n",
            input.telemetry.launches
        );
    } else {
        let _ = writeln!(md, "- **Last Session Telemetry:** None recorded yet\n");
    }

    let _ = writeln!(md, "### System Doctor Checks");
    if input.doctor.checks.is_empty() {
        let _ = writeln!(md, "- None");
    } else {
        for c in &input.doctor.checks {
            let status = match c.severity {
                DoctorSeverity::Ok => "Pass",
                DoctorSeverity::Warn => "Warn",
                DoctorSeverity::Problem => "Fail",
            };
            let _ = writeln!(md, "- **[{status}] {}:** {}", c.title, c.detail);
        }
    }

    sanitize_privacy(&md)
}

fn read_file_or_tail(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};

    let mut f = fs::File::open(path)
        .map_err(|e| format!("Failed opening {}: {e}", path.display()))?;
    let len = f
        .metadata()
        .map_err(|e| format!("Failed reading metadata for {}: {e}", path.display()))?
        .len();
    if len <= max_bytes {
        let mut buf = Vec::with_capacity(len as usize);
        f.read_to_end(&mut buf)
            .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
        return Ok(buf);
    }

    let mut bom = [0u8; 2];
    let has_utf16le_bom = f.read_exact(&mut bom).is_ok() && bom == [0xFF, 0xFE];

    let mut offset = len - max_bytes;
    let mut out = Vec::with_capacity(max_bytes as usize);
    if has_utf16le_bom {
        // Keep UTF-16 LE code-unit alignment and preserve BOM.
        if offset % 2 != 0 {
            offset += 1;
        }
        out.extend_from_slice(&[0xFF, 0xFE]);
        let tail_offset = offset.saturating_add(2).min(len);
        f.seek(SeekFrom::Start(tail_offset))
            .map_err(|e| format!("Failed seeking {}: {e}", path.display()))?;
    } else {
        f.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("Failed seeking {}: {e}", path.display()))?;
    }
    f.read_to_end(&mut out)
        .map_err(|e| format!("Failed reading tail of {}: {e}", path.display()))?;
    Ok(out)
}

fn find_recent_presentmon_csv(logs_dir: &Path) -> Option<PathBuf> {
    let now = std::time::SystemTime::now();
    let entries = fs::read_dir(logs_dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with("presentmon-") || !name.ends_with(".csv") {
            continue;
        }
        let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        let within_24h = match now.duration_since(mtime) {
            Ok(age) => age.as_secs() <= PRESENTMON_MAX_AGE_SECS,
            Err(_) => true, // slightly future mtime still counts as recent
        };
        if !within_24h {
            continue;
        }
        if best.as_ref().is_none_or(|(b, _)| mtime > *b) {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, p)| p)
}

/// Builds `<logs_dir>\battlemage-tester-bundle-<epoch>.zip` containing `tester-report.md`,
/// present INI configs, `play.log`/`crashes.log` (tailed to 10 MiB each), and the newest
/// recent `presentmon-*.csv` (within 24 hours).
pub fn create_tester_bundle_zip(
    resolved: &ResolvedPaths,
    logs_dir: &Path,
    report_md: &str,
) -> Result<TesterBundleResult, String> {
    use std::io::Write;

    fs::create_dir_all(logs_dir)
        .map_err(|e| format!("Failed creating logs dir {}: {e}", logs_dir.display()))?;

    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let zip_path = logs_dir.join(format!("battlemage-tester-bundle-{epoch}.zip"));
    let tmp_path = logs_dir.join(format!(
        ".battlemage-tester-bundle-{}-{epoch}.zip.tmp",
        std::process::id()
    ));

    let mut included_files = Vec::new();
    let res = (|| -> Result<(), String> {
        let f = fs::File::create(&tmp_path)
            .map_err(|e| format!("Failed creating {}: {e}", tmp_path.display()))?;
        let mut writer = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        // 1. tester-report.md
        writer
            .start_file("tester-report.md", opts)
            .map_err(|e| format!("ZIP write error for tester-report.md: {e}"))?;
        writer
            .write_all(report_md.as_bytes())
            .map_err(|e| format!("ZIP write error for tester-report.md: {e}"))?;
        included_files.push("tester-report.md".to_owned());

        // 2. INI configs when present
        for (entry_name, opt_path) in [
            ("settings.ini", resolved.settings_ini.as_deref()),
            ("menu_style.ini", resolved.menu_style_ini.as_deref()),
            ("controls.ini", resolved.controls_ini.as_deref()),
        ] {
            if let Some(p) = opt_path.map(Path::new).filter(|p| p.is_file()) {
                let data = fs::read(p)
                    .map_err(|e| format!("Failed reading {}: {e}", p.display()))?;
                writer
                    .start_file(entry_name, opts)
                    .map_err(|e| format!("ZIP write error for {entry_name}: {e}"))?;
                writer
                    .write_all(&data)
                    .map_err(|e| format!("ZIP write error for {entry_name}: {e}"))?;
                included_files.push(entry_name.to_owned());
            }
        }

        // 3. play.log & crashes.log (from logs_dir, fallback larp_root), tailed to 10 MiB
        let larp_root = resolved.larp_root.as_deref().map(Path::new);
        for log_name in ["play.log", "crashes.log"] {
            let candidate = [
                Some(logs_dir.join(log_name)),
                larp_root.map(|r| r.join(log_name)),
            ]
            .into_iter()
            .flatten()
            .find(|p| p.is_file());
            if let Some(p) = candidate {
                let data = read_file_or_tail(&p, MAX_BUNDLE_LOG_BYTES)?;
                writer
                    .start_file(log_name, opts)
                    .map_err(|e| format!("ZIP write error for {log_name}: {e}"))?;
                writer
                    .write_all(&data)
                    .map_err(|e| format!("ZIP write error for {log_name}: {e}"))?;
                included_files.push(log_name.to_owned());
            }
        }

        // 4. Newest presentmon-*.csv modified within last 24 hours
        if let Some(csv_path) = find_recent_presentmon_csv(logs_dir)
            && let Some(csv_name) = csv_path.file_name().and_then(|n| n.to_str())
        {
            let data = read_file_or_tail(&csv_path, MAX_BUNDLE_LOG_BYTES)?;
            writer
                .start_file(csv_name, opts)
                .map_err(|e| format!("ZIP write error for {csv_name}: {e}"))?;
            writer
                .write_all(&data)
                .map_err(|e| format!("ZIP write error for {csv_name}: {e}"))?;
            included_files.push(csv_name.to_owned());
        }

        let f = writer
            .finish()
            .map_err(|e| format!("Failed finalizing tester bundle ZIP: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("Failed syncing tester bundle ZIP: {e}"))?;
        Ok(())
    })();

    if let Err(e) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    if zip_path.exists() {
        let _ = fs::remove_file(&zip_path);
    }
    fs::rename(&tmp_path, &zip_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Failed moving ZIP to {}: {e}", zip_path.display())
    })?;

    let size_bytes = fs::metadata(&zip_path).map(|m| m.len()).unwrap_or(0);
    Ok(TesterBundleResult {
        archive_path: zip_path.to_string_lossy().into_owned(),
        included_files,
        size_bytes,
    })
}

/// Creates the tester bundle ZIP and reveals it in Windows Explorer (`explorer.exe /select,"<zip>"`).
pub fn export_tester_bundle(
    resolved: &ResolvedPaths,
    logs_dir: &Path,
    report_md: &str,
) -> Result<TesterBundleResult, String> {
    let result = create_tester_bundle_zip(resolved, logs_dir, report_md)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let arg = format!("/select,\"{}\"", result.archive_path);
        let _ = Command::new("explorer.exe").raw_arg(arg).spawn();
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powercfg_parser_detects_power_saver_and_balanced() {
        let (name, guid) = parse_powercfg_output(
            "Power Scheme GUID: a1841308-3541-4fab-bc81-f71556f20b4a  (Power saver)\r\n",
        );
        assert_eq!(name, "Power saver");
        assert_eq!(
            guid.as_deref(),
            Some("a1841308-3541-4fab-bc81-f71556f20b4a")
        );

        let (name2, guid2) = parse_powercfg_output(
            "Power Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced)",
        );
        assert_eq!(name2, "Balanced");
        assert_eq!(
            guid2.as_deref(),
            Some("381b4222-f694-41f0-9685-ff5bb260df2e")
        );
    }

    #[test]
    fn collect_cache_info_handles_nested_default_and_custom_pipeline_dirs() {
        let base = std::env::temp_dir().join(format!(
            "larp-launcher-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let cache_dir = base.join("cache");
        let shaders_dir = cache_dir.join("shaders");
        let nested_pipes = cache_dir.join("pipelines");
        let custom_pipes = base.join("custom-pipelines");

        fs::create_dir_all(&shaders_dir).unwrap();
        fs::create_dir_all(&nested_pipes).unwrap();
        fs::create_dir_all(&custom_pipes).unwrap();

        fs::write(shaders_dir.join("s1.dxil"), vec![1u8; 100]).unwrap();
        fs::write(nested_pipes.join("p1.pso"), vec![2u8; 250]).unwrap();
        fs::write(nested_pipes.join("p2.pso"), vec![3u8; 150]).unwrap();
        fs::write(custom_pipes.join("c1.pso"), vec![4u8; 300]).unwrap();

        // 1. Unset pipeline_cache_dir falls back to <cache_dir>\pipelines without double-counting.
        let nested_info = collect_cache_info(Some(&cache_dir), None);
        let pipe = nested_info
            .pipeline_cache
            .as_ref()
            .expect("nested pipelines dir should be detected");
        assert!(pipe.exists);
        assert_eq!(pipe.file_count, 2);
        assert_eq!(pipe.total_bytes, 400);
        assert_eq!(nested_info.cache.as_ref().unwrap().total_bytes, 500);
        assert_eq!(nested_info.total_bytes, 500);

        // Empty/whitespace override behaves identically to unset.
        let empty_override = collect_cache_info(Some(&cache_dir), Some(Path::new("   ")));
        assert_eq!(empty_override.total_bytes, 500);
        assert_eq!(
            empty_override.pipeline_cache.as_ref().unwrap().total_bytes,
            400
        );

        // Explicit nested pipeline_cache_dir also avoids double-counting.
        let explicit_nested = collect_cache_info(Some(&cache_dir), Some(&nested_pipes));
        assert_eq!(explicit_nested.total_bytes, 500);

        // 2. Separate custom pipeline_cache_dir sums cleanly without overlap.
        let separate_info = collect_cache_info(Some(&cache_dir), Some(&custom_pipes));
        let custom_stats = separate_info
            .pipeline_cache
            .as_ref()
            .expect("custom pipelines dir should be detected");
        assert!(custom_stats.exists);
        assert_eq!(custom_stats.file_count, 1);
        assert_eq!(custom_stats.total_bytes, 300);
        assert_eq!(separate_info.total_bytes, 800);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rebar_check_maps_status_and_vendor_severities() {
        for vendor in [GpuVendor::Intel, GpuVendor::Nvidia, GpuVendor::Amd, GpuVendor::Unknown] {
            let ok = rebar_check("Enabled", vendor);
            assert_eq!(ok.id, "rebar");
            assert_eq!(ok.severity, DoctorSeverity::Ok);
            assert_eq!(ok.detail, "Resizable BAR / GPU Upload Heap is enabled.");
        }

        let intel_disabled = rebar_check("Disabled", GpuVendor::Intel);
        assert_eq!(intel_disabled.severity, DoctorSeverity::Warn);
        assert!(intel_disabled.detail.contains("Intel Arc"));

        for vendor in [GpuVendor::Nvidia, GpuVendor::Amd, GpuVendor::Unknown] {
            let other_disabled = rebar_check("Disabled", vendor);
            assert_eq!(other_disabled.severity, DoctorSeverity::Ok);
        }

        for vendor in [GpuVendor::Intel, GpuVendor::Nvidia, GpuVendor::Unknown] {
            let unknown = rebar_check("Unknown", vendor);
            assert_eq!(unknown.severity, DoctorSeverity::Warn);
        }
    }

    #[test]
    fn detect_hardware_probes_live_rebar_status() {
        let hw = detect_hardware();
        println!(
            "live detect_hardware: gpu={:?} vendor={:?} rebar_status={}",
            hw.gpu_name, hw.vendor, hw.rebar_status
        );
        assert_ne!(hw.rebar_status, "unknown");
        assert!(
            matches!(hw.rebar_status.as_str(), "Enabled" | "Disabled" | "Unknown"),
            "unexpected rebar_status: {}",
            hw.rebar_status
        );
        #[cfg(windows)]
        if hw.gpu_name.is_some() {
            assert!(
                matches!(hw.rebar_status.as_str(), "Enabled" | "Disabled"),
                "expected live D3D12 OPTIONS16 probe to resolve Enabled/Disabled on hardware GPU, got: {}",
                hw.rebar_status
            );
        }
    }

    #[test]
    fn build_tester_report_redacts_user_paths_and_includes_key_sections() {
        let base = std::env::temp_dir().join(format!(
            "larp-launcher-report-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let fake_larp = base.join("larp.exe");
        fs::write(&fake_larp, vec![0u8; 4096]).unwrap();

        let doctor = DoctorReport {
            hardware: HardwareInfo {
                gpu_name: Some("Intel(R) Arc(TM) B580 Graphics".into()),
                vendor: GpuVendor::Intel,
                vendor_id: 0x8086,
                device_id: 0xE20B,
                vram_mb: 12288,
                driver_version: "32.0.101.9175".into(),
                rebar_status: "Enabled".into(),
                logical_cores: 16,
                total_ram_mb: 32768,
                commit_limit_mb: 49152,
                os_version: "Windows 11 24H2".into(),
            },
            dev_mode_enabled: Some(true),
            power_plan_name: "Balanced".into(),
            power_plan_guid: None,
            proxy_dlls_found: vec![],
            checks: vec![
                DoctorCheck {
                    id: "dev_mode".into(),
                    title: "Windows Developer Mode".into(),
                    severity: DoctorSeverity::Ok,
                    detail: "Enabled (checked C:\\Users\\AliceSecret\\AppData\\Local\\larp)".into(),
                    action: None,
                },
                DoctorCheck {
                    id: "rebar".into(),
                    title: "Resizable BAR".into(),
                    severity: DoctorSeverity::Warn,
                    detail: "Check D:/Users/BobPrivate/docs for details".into(),
                    action: None,
                },
            ],
        };

        let mut settings = crate::settings_io::AllSettingsSnapshot::default();
        settings.menu.insert("console".into(), "series-s".into());
        settings.menu.insert("display_mode".into(), "borderless".into());
        settings.menu.insert("perf_overlay".into(), "1".into());
        settings.settings.insert("resolution".into(), "2560x1440".into());
        settings.settings.insert("upscaler".into(), "xess".into());
        settings.settings.insert("upscaler_mode".into(), "balanced".into());
        settings.settings.insert("frame_generator".into(), "xess".into());
        settings.settings.insert("frame_generation".into(), "2x".into());
        settings.settings.insert("texture_detail".into(), "full".into());

        let launch = crate::state::LaunchPrefs {
            skip_to_iis: true,
            ..Default::default()
        };
        let telemetry = crate::state::SessionTelemetry {
            launches: 3,
            total_play_secs: 615,
            last_played_epoch: Some(1_700_000_000),
            last_exit_code: Some(0),
            last_error: None,
            last_session_fps: Some(72.4),
        };
        let cache = CacheInfo {
            cache: Some(CacheDirStats {
                path: r"C:\Users\AliceSecret\AppData\Local\larp\cache".into(),
                exists: true,
                total_bytes: 5 * 1024 * 1024,
                file_count: 12,
            }),
            pipeline_cache: Some(CacheDirStats {
                path: r"C:\Users\AliceSecret\AppData\Local\larp\cache\pipelines".into(),
                exists: true,
                total_bytes: 2 * 1024 * 1024,
                file_count: 4,
            }),
            total_bytes: 5 * 1024 * 1024,
        };

        let md = build_tester_report(&TesterReportInput {
            app_version: "0.3.0",
            larp_exe: Some(&fake_larp),
            doctor: &doctor,
            settings: &settings,
            launch: &launch,
            telemetry: &telemetry,
            cache: &cache,
            xess_sr_installed: true,
            xess_fg_installed: true,
        });

        assert!(md.contains("Intel(R) Arc(TM) B580 Graphics"));
        assert!(md.contains("32.0.101.9175"));
        assert!(md.contains("`series-s`"));
        assert!(md.contains("`borderless`"));
        assert!(md.contains("`2560x1440`"));
        assert!(md.contains("`xess` (`balanced`)"));
        assert!(md.contains("`72.4 FPS`"));
        assert!(md.contains("**[Pass] Windows Developer Mode:**"));
        assert!(md.contains("**[Warn] Resizable BAR:**"));
        // Strict privacy assertions: zero username / C:\Users\ leakage
        assert!(!md.to_ascii_lowercase().contains("c:\\users\\"));
        assert!(!md.contains("AliceSecret"));
        assert!(!md.contains("BobPrivate"));
        assert!(md.contains("<USERPROFILE>"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn create_tester_bundle_zip_writes_valid_archive_with_report_configs_logs_and_csv() {
        use std::io::Read;

        let base = std::env::temp_dir().join(format!(
            "larp-launcher-bundle-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let logs_dir = base.join("logs");
        let data_dir = base.join("data");
        fs::create_dir_all(&logs_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();

        let settings_ini = data_dir.join("settings.ini");
        let menu_ini = data_dir.join("menu_style.ini");
        let controls_ini = base.join("controls.ini");
        fs::write(&settings_ini, "[picture]\nupscaler = xess\n").unwrap();
        fs::write(&menu_ini, "console = series-s\n").unwrap();
        fs::write(&controls_ini, "sensitivity = 1.0\n").unwrap();
        fs::write(logs_dir.join("play.log"), "sample play log\n").unwrap();
        fs::write(logs_dir.join("presentmon-999.csv"), "FrameTime\n16.6\n").unwrap();

        let resolved = ResolvedPaths {
            larp_root: Some(base.to_string_lossy().into_owned()),
            settings_ini: Some(settings_ini.to_string_lossy().into_owned()),
            menu_style_ini: Some(menu_ini.to_string_lossy().into_owned()),
            controls_ini: Some(controls_ini.to_string_lossy().into_owned()),
            logs_dir: Some(logs_dir.to_string_lossy().into_owned()),
            ..ResolvedPaths::default()
        };

        let report_md = "## Battlemage Unified Tester Report\n- **GPU:** Mock\n";
        let bundle = create_tester_bundle_zip(&resolved, &logs_dir, report_md)
            .expect("bundle zip should be created");

        assert!(Path::new(&bundle.archive_path).is_file());
        assert!(bundle.size_bytes > 0);
        for expected in [
            "tester-report.md",
            "settings.ini",
            "menu_style.ini",
            "controls.ini",
            "play.log",
            "presentmon-999.csv",
        ] {
            assert!(
                bundle.included_files.iter().any(|f| f == expected),
                "missing {expected} in {:?}",
                bundle.included_files
            );
        }

        // Open and verify ZIP archive contents are valid and readable.
        let file = fs::File::open(&bundle.archive_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).expect("valid zip archive");
        {
            let mut report_entry = archive.by_name("tester-report.md").unwrap();
            let mut extracted = String::new();
            report_entry.read_to_string(&mut extracted).unwrap();
            assert_eq!(extracted, report_md);
        }
        {
            let mut settings_entry = archive.by_name("settings.ini").unwrap();
            let mut settings_text = String::new();
            settings_entry.read_to_string(&mut settings_text).unwrap();
            assert!(settings_text.contains("upscaler = xess"));
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn d3d12_agility_check_reports_ok_when_present_and_problem_when_missing() {
        let missing_cfg = d3d12_agility_check(None);
        assert_eq!(missing_cfg.id, "d3d12_agility");
        assert_eq!(missing_cfg.severity, DoctorSeverity::Problem);
        assert!(missing_cfg.detail.contains("0x887E0003"));

        let base = std::env::temp_dir().join(format!(
            "larp-doctor-d3d12-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let bin_dir = base.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let fake_exe = bin_dir.join("larp.exe");
        fs::write(&fake_exe, b"MZ").unwrap();

        let fail = d3d12_agility_check(Some(&fake_exe.to_string_lossy()));
        assert_eq!(fail.severity, DoctorSeverity::Problem);
        assert!(fail.detail.contains("0x887E0003"));
        assert!(fail.detail.contains("D3D12 Debug Layer"));

        let d3d12_dir = bin_dir.join("D3D12");
        fs::create_dir_all(&d3d12_dir).unwrap();
        fs::write(d3d12_dir.join("D3D12Core.dll"), b"dll").unwrap();
        let pass_core_only = d3d12_agility_check(Some(&fake_exe.to_string_lossy()));
        assert_eq!(pass_core_only.severity, DoctorSeverity::Ok);

        fs::write(d3d12_dir.join("d3d12SDKLayers.dll"), b"dll").unwrap();
        let pass_both = d3d12_agility_check(Some(&fake_exe.to_string_lossy()));
        assert_eq!(pass_both.severity, DoctorSeverity::Ok);
        assert!(pass_both.detail.contains("d3d12SDKLayers.dll"));

        let _ = fs::remove_dir_all(&base);
    }
}
