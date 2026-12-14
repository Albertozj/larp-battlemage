//! Embedded SIL OFL 1.1 typography (`Open Sans` + `JetBrains Mono`) registered once per process
//! via Win32 `AddFontMemResourceEx`, with graceful fallback to system fonts (`Segoe UI` /
//! `Consolas`) and explicit CJK face selection so non-Latin glyphs never render as tofu boxes.

use std::ffi::c_void;
use std::sync::OnceLock;

/// Primary proportional UI font family for in-game overlays (`F9` and `F10`).
pub const UI_FONT: &str = "Open Sans";
/// Primary monospace font family for tabular telemetry readouts.
pub const MONO_FONT: &str = "JetBrains Mono";
/// System fallback when `Open Sans` fails to register or resolve.
pub const UI_FALLBACK: &str = "Segoe UI";
/// System fallback when `JetBrains Mono` fails to register or resolve.
pub const MONO_FALLBACK: &str = "Consolas";
/// System CJK fallback faces (Simplified & Traditional Chinese).
pub const CJK_SC_FONT: &str = "Microsoft YaHei UI";
pub const CJK_TC_FONT: &str = "Microsoft JhengHei UI";

const OPEN_SANS_TTF: &[u8] = include_bytes!("../../assets/fonts/OpenSans.ttf");
const JETBRAINS_MONO_TTF: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono.ttf");

#[link(name = "gdi32")]
unsafe extern "system" {
    fn AddFontMemResourceEx(
        p_file_view: *const c_void,
        cj_size: u32,
        pv_reserved: *const c_void,
        p_num_fonts: *mut u32,
    ) -> *mut c_void;
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn GetTextFaceW(hdc: *mut c_void, count: i32, face: *mut u16) -> i32;
}

/// Registration status for the embedded overlay font families.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedFonts {
    pub ui_loaded: bool,
    pub mono_loaded: bool,
}

struct PinnedResources {
    // Handles returned by `AddFontMemResourceEx` kept alive for the lifetime of the process.
    _ui_handle: usize,
    _mono_handle: usize,
    status: LoadedFonts,
}

fn register_ttf(bytes: &'static [u8]) -> usize {
    let mut num_fonts: u32 = 0;
    // SAFETY: `bytes` is `'static` and valid for `bytes.len()` bytes; `pv_reserved` must be NULL.
    let handle = unsafe {
        AddFontMemResourceEx(
            bytes.as_ptr().cast(),
            bytes.len() as u32,
            std::ptr::null(),
            &mut num_fonts,
        )
    };
    if !handle.is_null() && num_fonts > 0 {
        handle as usize
    } else {
        0
    }
}

fn gdi_resolves(family: &str) -> bool {
    let wide: Vec<u16> = family.encode_utf16().chain([0]).collect();
    // SAFETY: self-owned memory DC and HFONT, cleaned up before returning.
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() {
            return false;
        }
        let font = CreateFontW(-16, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 4, 0, wide.as_ptr());
        if font.is_null() {
            DeleteDC(dc);
            return false;
        }
        let old = SelectObject(dc, font);
        let mut got = [0u16; 64];
        let len = GetTextFaceW(dc, got.len() as i32, got.as_mut_ptr());
        SelectObject(dc, old);
        DeleteObject(font);
        DeleteDC(dc);
        let len = usize::try_from(len).unwrap_or(0).min(got.len());
        let resolved = String::from_utf16_lossy(&got[..len]);
        resolved.trim_end_matches('\0').eq_ignore_ascii_case(family)
    }
}

/// Registers the embedded `Open Sans` and `JetBrains Mono` fonts once per process lifetime
/// and returns which faces resolved cleanly in GDI.
pub fn ensure_loaded() -> LoadedFonts {
    static FONTS: OnceLock<PinnedResources> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let ui_handle = register_ttf(OPEN_SANS_TTF);
            let mono_handle = register_ttf(JETBRAINS_MONO_TTF);
            let ui_loaded = ui_handle != 0 && gdi_resolves(UI_FONT);
            let mono_loaded = mono_handle != 0 && gdi_resolves(MONO_FONT);
            PinnedResources {
                _ui_handle: ui_handle,
                _mono_handle: mono_handle,
                status: LoadedFonts { ui_loaded, mono_loaded },
            }
        })
        .status
}

/// Active proportional UI font family (`Open Sans`, falling back to `Segoe UI`).
pub fn ui_face() -> &'static str {
    if ensure_loaded().ui_loaded {
        UI_FONT
    } else {
        UI_FALLBACK
    }
}

/// Active tabular monospace font family (`JetBrains Mono`, falling back to `Consolas`).
pub fn mono_face() -> &'static str {
    if ensure_loaded().mono_loaded {
        MONO_FONT
    } else {
        MONO_FALLBACK
    }
}

/// System CJK font family matching the active locale (`zh-TW` vs `zh-CN` / default).
pub fn cjk_face() -> &'static str {
    if larp_core::i18n::language() == "zh-TW" {
        CJK_TC_FONT
    } else {
        CJK_SC_FONT
    }
}

/// Returns `true` when `text` contains any wide/CJK glyph that requires a system CJK face.
pub fn needs_cjk_fallback(text: &str) -> bool {
    text.chars().any(|c| larp_core::i18n::char_width(c) == 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_fonts_register_and_resolve_with_cjk_detection() {
        let loaded = ensure_loaded();
        assert!(loaded.ui_loaded, "Open Sans TTF must register and resolve via GDI");
        assert!(loaded.mono_loaded, "JetBrains Mono TTF must register and resolve via GDI");
        assert_eq!(ui_face(), UI_FONT);
        assert_eq!(mono_face(), MONO_FONT);
        assert!(!needs_cjk_fallback("60 FPS · 16.7 ms · 1% 58"));
        assert!(needs_cjk_fallback("1% 低帧"));
        assert!(needs_cjk_fallback("水平列"));
    }
}
