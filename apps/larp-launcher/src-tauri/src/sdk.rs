//! D3 SDK Manager: non-executing PE version/SHA-256 inspection for XeSS, FSR, and DLSS DLLs,
//! whitelisted staged import, and closed-enum official HTTPS links.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::paths::{is_reparse_point, strip_outer_quotes};
use crate::state::atomic_write;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SdkVendor {
    IntelXess,
    AmdFsr,
    NvidiaDlss,
}

impl SdkVendor {
    pub fn official_url(self) -> &'static str {
        match self {
            Self::IntelXess => "https://github.com/intel/xess/releases",
            Self::AmdFsr => "https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/releases",
            Self::NvidiaDlss => "https://github.com/NVIDIA/DLSS/releases",
        }
    }

    pub fn target_subdir(self) -> &'static str {
        match self {
            Self::IntelXess => "xess",
            Self::AmdFsr => "fsr",
            Self::NvidiaDlss => "dlss",
        }
    }

    pub fn whitelist(self) -> &'static [&'static str] {
        match self {
            // Explicitly excludes `libxess_dx11.dll` and any non-whitelisted DLLs.
            Self::IntelXess => &["libxess.dll", "libxess_fg.dll", "libxell.dll"],
            Self::AmdFsr => &[
                "amd_fidelityfx_dx12.dll",
                "amd_fidelityfx_loader_dx12.dll",
                "amd_fidelityfx_upscaler_dx12.dll",
                "amd_fidelityfx_framegeneration_dx12.dll",
            ],
            Self::NvidiaDlss => &["nvngx_dlss.dll", "nvngx_dlssg.dll", "sl.interposer.dll"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkDllInfo {
    pub name: String,
    pub vendor: SdkVendor,
    pub found: bool,
    pub path: Option<String>,
    pub size_bytes: Option<u64>,
    pub sha256: Option<String>,
    pub file_version: Option<String>,
    pub product_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkScanResult {
    pub dlls: Vec<SdkDllInfo>,
    pub xess_sr_ready: bool,
    pub xess_fg_ready: bool,
    pub fsr_ready: bool,
    pub dlss_sr_ready: bool,
    pub dlss_fg_ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkImportedFile {
    pub name: String,
    pub dest_path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkImportResult {
    pub vendor: SdkVendor,
    pub dest_dir: String,
    pub imported: Vec<SdkImportedFile>,
    pub skipped: Vec<String>,
}

#[derive(Clone, Default)]
pub struct HashCache {
    inner: Arc<Mutex<HashMap<(PathBuf, u64, u128), String>>>,
}

impl HashCache {
    pub fn sha256_file(&self, path: &Path) -> Result<(u64, String), String> {
        let meta = fs::symlink_metadata(path)
            .map_err(|e| format!("Failed to stat {}: {e}", path.display()))?;
        if !meta.is_file() || is_reparse_point(&meta) {
            return Err(format!("Refusing non-regular file {}", path.display()));
        }
        let size = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let key = (path.to_path_buf(), size, mtime);
        if let Some(hit) = self.inner.lock().unwrap().get(&key).cloned() {
            return Ok((size, hit));
        }
        let digest = compute_sha256_file(path)?;
        self.inner.lock().unwrap().insert(key, digest.clone());
        Ok((size, digest))
    }
}

pub fn compute_sha256_file(path: &Path) -> Result<String, String> {
    let mut f = fs::File::open(path)
        .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn search_dirs_for_vendor(vendor: SdkVendor, exe_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let env_name = match vendor {
        SdkVendor::IntelXess => "LARP_XESS_PATH",
        SdkVendor::AmdFsr => "LARP_FSR_PATH",
        SdkVendor::NvidiaDlss => "LARP_DLSS_PATH",
    };
    if let Ok(raw) = std::env::var(env_name) {
        let cleaned = strip_outer_quotes(&raw);
        if !cleaned.is_empty() {
            let p = PathBuf::from(&cleaned);
            if p.is_file() {
                if let Some(parent) = p.parent() {
                    dirs.push(parent.to_path_buf());
                }
            } else {
                dirs.push(p);
            }
        }
    }
    if let Some(base) = exe_dir {
        match vendor {
            SdkVendor::IntelXess => {
                dirs.push(base.join("xess"));
                dirs.push(base.to_path_buf());
            }
            SdkVendor::AmdFsr => {
                dirs.push(base.join("fsr"));
                dirs.push(base.to_path_buf());
            }
            SdkVendor::NvidiaDlss => {
                dirs.push(base.join("dlss"));
                dirs.push(base.join("streamline"));
                dirs.push(base.to_path_buf());
            }
        }
    }
    dirs
}

pub fn sdk_scan(larp_exe: Option<&Path>, cache: &HashCache) -> SdkScanResult {
    let exe_dir = larp_exe.and_then(Path::parent);
    let specs: &[(SdkVendor, &str)] = &[
        (SdkVendor::IntelXess, "libxess.dll"),
        (SdkVendor::IntelXess, "libxess_fg.dll"),
        (SdkVendor::IntelXess, "libxell.dll"),
        (SdkVendor::AmdFsr, "amd_fidelityfx_dx12.dll"),
        (SdkVendor::AmdFsr, "amd_fidelityfx_loader_dx12.dll"),
        (SdkVendor::AmdFsr, "amd_fidelityfx_upscaler_dx12.dll"),
        (SdkVendor::AmdFsr, "amd_fidelityfx_framegeneration_dx12.dll"),
        (SdkVendor::NvidiaDlss, "nvngx_dlss.dll"),
        (SdkVendor::NvidiaDlss, "nvngx_dlssg.dll"),
        (SdkVendor::NvidiaDlss, "sl.interposer.dll"),
    ];

    let mut dlls = Vec::with_capacity(specs.len());
    for &(vendor, name) in specs {
        let dirs = search_dirs_for_vendor(vendor, exe_dir);
        let found_path = dirs
            .into_iter()
            .map(|d| d.join(name))
            .find(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && !is_reparse_point(&m)));

        if let Some(path) = found_path {
            let (size_bytes, sha256) = match cache.sha256_file(&path) {
                Ok((s, h)) => (Some(s), Some(h)),
                Err(_) => (None, None),
            };
            let (file_version, product_name) = read_pe_version_info(&path);
            dlls.push(SdkDllInfo {
                name: name.to_owned(),
                vendor,
                found: true,
                path: Some(path.to_string_lossy().into_owned()),
                size_bytes,
                sha256,
                file_version,
                product_name,
            });
        } else {
            dlls.push(SdkDllInfo {
                name: name.to_owned(),
                vendor,
                found: false,
                path: None,
                size_bytes: None,
                sha256: None,
                file_version: None,
                product_name: None,
            });
        }
    }

    let has = |n: &str| dlls.iter().any(|d| d.name == n && d.found);
    let xess_sr_ready = has("libxess.dll");
    let xess_fg_ready = has("libxess_fg.dll") && has("libxell.dll");
    let fsr_ready = has("amd_fidelityfx_loader_dx12.dll") || has("amd_fidelityfx_dx12.dll");
    let dlss_sr_ready = has("nvngx_dlss.dll");
    let dlss_fg_ready = has("nvngx_dlssg.dll") || has("sl.interposer.dll");

    SdkScanResult {
        dlls,
        xess_sr_ready,
        xess_fg_ready,
        fsr_ready,
        dlss_sr_ready,
        dlss_fg_ready,
    }
}

/// Opens the hardcoded official HTTPS download page for `vendor` via `ShellExecuteW`.
pub fn sdk_open_official_page(vendor: SdkVendor) -> Result<String, String> {
    let url = vendor.official_url();
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCWSTR;

        let op: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
        let target: Vec<u16> = OsStr::new(url).encode_wide().chain(Some(0)).collect();
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(op.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err(format!("ShellExecuteW failed to open {url}."));
        }
    }
    Ok(url.to_owned())
}

pub fn is_whitelisted_sdk_dll(vendor: SdkVendor, file_name: &str) -> Option<&'static str> {
    vendor
        .whitelist()
        .iter()
        .copied()
        .find(|allowed| allowed.eq_ignore_ascii_case(file_name))
}

fn normalize_path_cmp(p: &Path) -> String {
    p.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Imports ONLY whitelisted DLL filenames from `source_dir` into `<exe_dir>\<subdir>\`,
/// verifying destination SHA-256 == source SHA-256 and refusing to write inside `game_dir`.
pub fn sdk_import_folder(
    vendor: SdkVendor,
    source_dir: &Path,
    larp_exe: &Path,
    game_dir: Option<&Path>,
) -> Result<SdkImportResult, String> {
    let src_meta = fs::symlink_metadata(source_dir)
        .map_err(|e| format!("Source folder not readable: {e}"))?;
    if !src_meta.is_dir() || is_reparse_point(&src_meta) {
        return Err("Source must be a plain local directory (not a symlink or junction).".to_owned());
    }

    let exe_dir = larp_exe
        .parent()
        .ok_or_else(|| "larp.exe has no parent directory.".to_owned())?;
    let dest_dir = exe_dir.join(vendor.target_subdir());

    if let Some(gdir) = game_dir {
        let d_norm = normalize_path_cmp(&dest_dir);
        let g_norm = normalize_path_cmp(gdir);
        if !g_norm.is_empty() && (d_norm == g_norm || d_norm.starts_with(&format!("{g_norm}\\"))) {
            return Err(
                "Refusing to write SDK DLLs inside the game installation directory.".to_owned(),
            );
        }
    }

    let mut matched: Vec<(String, PathBuf)> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(source_dir.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if depth > 4 {
            continue;
        }
        let entries = fs::read_dir(&dir)
            .map_err(|e| format!("Failed reading {}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_point(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push((path, depth + 1));
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some(canonical) = is_whitelisted_sdk_dll(vendor, name) {
                if !matched.iter().any(|(c, _)| c == canonical) {
                    matched.push((canonical.to_owned(), path));
                }
            } else if name.to_ascii_lowercase().ends_with(".dll") {
                skipped.push(name.to_owned());
            }
        }
    }

    if matched.is_empty() {
        return Err(format!(
            "No whitelisted {:?} DLLs found in {}. Expected one or more of: {}",
            vendor,
            source_dir.display(),
            vendor.whitelist().join(", ")
        ));
    }

    fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("Failed creating {}: {e}", dest_dir.display()))?;

    let mut imported = Vec::with_capacity(matched.len());
    for (canonical_name, src_path) in matched {
        let bytes = fs::read(&src_path)
            .map_err(|e| format!("Failed reading {}: {e}", src_path.display()))?;
        let src_hash = hex_lower(&Sha256::digest(&bytes));
        let dest_path = dest_dir.join(&canonical_name);
        atomic_write(&dest_path, &bytes)?;
        let dst_hash = compute_sha256_file(&dest_path)?;
        if src_hash != dst_hash {
            let _ = fs::remove_file(&dest_path);
            return Err(format!(
                "SHA-256 verification failed for {canonical_name}: expected {src_hash}, got {dst_hash}"
            ));
        }
        imported.push(SdkImportedFile {
            name: canonical_name,
            dest_path: dest_path.to_string_lossy().into_owned(),
            size_bytes: bytes.len() as u64,
            sha256: dst_hash,
        });
    }

    imported.sort_by(|a, b| a.name.cmp(&b.name));
    skipped.sort();

    Ok(SdkImportResult {
        vendor,
        dest_dir: dest_dir.to_string_lossy().into_owned(),
        imported,
        skipped,
    })
}

/// Pure-Rust read-only PE `.rsrc` `VS_VERSION_INFO` parser (zero DLL execution).
/// Extracts `(FileVersion, ProductName)` from a DLL without calling `LoadLibrary`.
pub fn read_pe_version_info(path: &Path) -> (Option<String>, Option<String>) {
    let Ok(bytes) = fs::read(path) else {
        return (None, None);
    };
    parse_pe_version_bytes(&bytes)
}

fn read_u16_le(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}

fn read_u32_le(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

fn parse_pe_version_bytes(bytes: &[u8]) -> (Option<String>, Option<String>) {
    if bytes.len() < 64 || &bytes[0..2] != b"MZ" {
        return (None, None);
    }
    let Some(pe_off) = read_u32_le(bytes, 0x3C).map(|v| v as usize) else {
        return (None, None);
    };
    if bytes.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
        return (None, None);
    }
    let Some(num_sections) = read_u16_le(bytes, pe_off + 6).map(usize::from) else {
        return (None, None);
    };
    let Some(opt_size) = read_u16_le(bytes, pe_off + 20).map(usize::from) else {
        return (None, None);
    };
    let opt_off = pe_off + 24;
    let Some(magic) = read_u16_le(bytes, opt_off) else {
        return (None, None);
    };
    // DataDirectory[2] is Resource Table (RT_VERSION = 16).
    let dd_off = match magic {
        0x10B => opt_off + 96,  // PE32
        0x20B => opt_off + 112, // PE32+
        _ => return (None, None),
    };
    let Some(rsrc_rva) = read_u32_le(bytes, dd_off + 2 * 8) else {
        return (None, None);
    };
    let Some(rsrc_size) = read_u32_le(bytes, dd_off + 2 * 8 + 4) else {
        return (None, None);
    };
    if rsrc_rva == 0 || rsrc_size == 0 {
        return (None, None);
    }

    let sec_table = opt_off + opt_size;
    let mut rsrc_section: Option<(u32, u32, u32)> = None; // (virt_addr, raw_ptr, raw_size)
    for i in 0..num_sections {
        let s = sec_table + i * 40;
        let Some(vaddr) = read_u32_le(bytes, s + 12) else {
            break;
        };
        let Some(vsize) = read_u32_le(bytes, s + 8) else {
            break;
        };
        let Some(raw_size) = read_u32_le(bytes, s + 16) else {
            break;
        };
        let Some(raw_ptr) = read_u32_le(bytes, s + 20) else {
            break;
        };
        let span = vsize.max(raw_size);
        if rsrc_rva >= vaddr && rsrc_rva < vaddr.saturating_add(span) {
            rsrc_section = Some((vaddr, raw_ptr, raw_size));
            break;
        }
    }
    let Some((sec_vaddr, sec_raw_ptr, sec_raw_size)) = rsrc_section else {
        return (None, None);
    };
    let rsrc_base = (sec_raw_ptr as usize) + (rsrc_rva - sec_vaddr) as usize;
    let rsrc_end = (sec_raw_ptr as usize).saturating_add(sec_raw_size as usize).min(bytes.len());
    let Some(rsrc) = bytes.get(rsrc_base..rsrc_end) else {
        return (None, None);
    };

    // Walk RT_VERSION (id = 16) -> first resource -> first language -> IMAGE_RESOURCE_DATA_ENTRY
    let Some(type_dir_off) = find_rsrc_id_subdir(rsrc, 0, 16) else {
        return (None, None);
    };
    let Some(name_dir_off) = first_rsrc_subdir(rsrc, type_dir_off) else {
        return (None, None);
    };
    let Some(data_entry_off) = first_rsrc_data_entry(rsrc, name_dir_off) else {
        return (None, None);
    };
    let Some(data_rva) = read_u32_le(rsrc, data_entry_off) else {
        return (None, None);
    };
    let Some(data_size) = read_u32_le(rsrc, data_entry_off + 4) else {
        return (None, None);
    };
    if data_rva < sec_vaddr {
        return (None, None);
    }
    let data_file_off = (sec_raw_ptr as usize) + (data_rva - sec_vaddr) as usize;
    let Some(ver_blob) = bytes.get(data_file_off..data_file_off.saturating_add(data_size as usize))
    else {
        return (None, None);
    };

    let fixed_ver = extract_fixed_file_version(ver_blob);
    let str_ver = extract_utf16_kv(ver_blob, "FileVersion");
    let product = extract_utf16_kv(ver_blob, "ProductName");
    (str_ver.or(fixed_ver), product)
}

fn find_rsrc_id_subdir(rsrc: &[u8], dir_off: usize, target_id: u32) -> Option<usize> {
    let named = read_u16_le(rsrc, dir_off + 12)? as usize;
    let id_count = read_u16_le(rsrc, dir_off + 14)? as usize;
    let start = dir_off + 16 + named * 8;
    for i in 0..id_count {
        let entry = start + i * 8;
        let id = read_u32_le(rsrc, entry)?;
        let off = read_u32_le(rsrc, entry + 4)?;
        if id == target_id && (off & 0x8000_0000) != 0 {
            return Some((off & 0x7FFF_FFFF) as usize);
        }
    }
    None
}

fn first_rsrc_subdir(rsrc: &[u8], dir_off: usize) -> Option<usize> {
    let named = read_u16_le(rsrc, dir_off + 12)? as usize;
    let id_count = read_u16_le(rsrc, dir_off + 14)? as usize;
    let total = named + id_count;
    for i in 0..total {
        let entry = dir_off + 16 + i * 8;
        let off = read_u32_le(rsrc, entry + 4)?;
        if (off & 0x8000_0000) != 0 {
            return Some((off & 0x7FFF_FFFF) as usize);
        }
    }
    None
}

fn first_rsrc_data_entry(rsrc: &[u8], dir_off: usize) -> Option<usize> {
    let named = read_u16_le(rsrc, dir_off + 12)? as usize;
    let id_count = read_u16_le(rsrc, dir_off + 14)? as usize;
    let total = named + id_count;
    for i in 0..total {
        let entry = dir_off + 16 + i * 8;
        let off = read_u32_le(rsrc, entry + 4)?;
        if (off & 0x8000_0000) == 0 {
            return Some(off as usize);
        }
    }
    None
}

fn extract_fixed_file_version(blob: &[u8]) -> Option<String> {
    // VS_FIXEDFILEINFO magic signature: 0xFEEF04BD
    const SIG: [u8; 4] = 0xFEEF_04BD_u32.to_le_bytes();
    let pos = blob.windows(4).position(|w| w == SIG)?;
    let ms = read_u32_le(blob, pos + 8)?;
    let ls = read_u32_le(blob, pos + 12)?;
    Some(format!(
        "{}.{}.{}.{}",
        (ms >> 16) & 0xFFFF,
        ms & 0xFFFF,
        (ls >> 16) & 0xFFFF,
        ls & 0xFFFF
    ))
}

fn extract_utf16_kv(blob: &[u8], key: &str) -> Option<String> {
    let mut key_bytes = Vec::with_capacity((key.len() + 1) * 2);
    for ch in key.encode_utf16() {
        key_bytes.extend_from_slice(&ch.to_le_bytes());
    }
    key_bytes.extend_from_slice(&[0u8, 0u8]);

    let pos = blob.windows(key_bytes.len()).position(|w| w == key_bytes.as_slice())?;
    let mut cursor = pos + key_bytes.len();
    // 32-bit align after key NUL terminator
    while cursor % 4 != 0 && cursor < blob.len() {
        cursor += 1;
    }
    let mut words = Vec::new();
    while cursor + 2 <= blob.len() && words.len() < 128 {
        let w = u16::from_le_bytes([blob[cursor], blob[cursor + 1]]);
        if w == 0 {
            break;
        }
        words.push(w);
        cursor += 2;
    }
    let val = String::from_utf16_lossy(&words).trim().to_owned();
    (!val.is_empty()).then_some(val)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "larp-launcher-sdk-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn intel_whitelist_rejects_dx11_and_accepts_core_xess_dlls() {
        assert!(is_whitelisted_sdk_dll(SdkVendor::IntelXess, "libxess_dx11.dll").is_none());
        assert_eq!(
            is_whitelisted_sdk_dll(SdkVendor::IntelXess, "libxess.dll"),
            Some("libxess.dll")
        );
        assert_eq!(
            is_whitelisted_sdk_dll(SdkVendor::IntelXess, "LIBXESS_FG.DLL"),
            Some("libxess_fg.dll")
        );
        assert_eq!(
            is_whitelisted_sdk_dll(SdkVendor::IntelXess, "libxell.dll"),
            Some("libxell.dll")
        );
    }

    #[test]
    fn sdk_import_copies_only_whitelisted_dlls_and_verifies_sha256() {
        let root = temp_dir("import");
        let src = root.join("sdk_download");
        let bin = root.join("bin");
        let game = root.join("game");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&game).unwrap();
        let larp_exe = bin.join("larp.exe");
        fs::write(&larp_exe, b"stub").unwrap();

        fs::write(src.join("libxess.dll"), b"xess-sr-payload").unwrap();
        fs::write(src.join("libxess_fg.dll"), b"xess-fg-payload").unwrap();
        fs::write(src.join("libxell.dll"), b"xell-payload").unwrap();
        fs::write(src.join("libxess_dx11.dll"), b"must-be-skipped").unwrap();

        let res = sdk_import_folder(SdkVendor::IntelXess, &src, &larp_exe, Some(&game))
            .expect("import succeeds");
        assert_eq!(res.imported.len(), 3);
        assert_eq!(res.skipped, vec!["libxess_dx11.dll"]);
        assert!(bin.join("xess").join("libxess.dll").is_file());
        assert!(bin.join("xess").join("libxess_fg.dll").is_file());
        assert!(bin.join("xess").join("libxell.dll").is_file());
        assert!(!bin.join("xess").join("libxess_dx11.dll").exists());

        // Refuses writing inside game_dir
        let bad_exe = game.join("larp.exe");
        assert!(sdk_import_folder(SdkVendor::IntelXess, &src, &bad_exe, Some(&game)).is_err());

        let _ = fs::remove_dir_all(&root);
    }
}
