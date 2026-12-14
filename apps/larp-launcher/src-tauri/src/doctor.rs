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
}
