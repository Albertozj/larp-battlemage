//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use windows::Win32::Graphics::Direct3D12::*;

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    /// `aniso_point_mip`: whether the host supports anisotropic filtering with
    /// point mipmaps (`D3D12_OPTIONS19::AnisoFilterWithPointMipSupported`, `0x54`).
    fn host(&self, aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = self.mag >= 2 || self.min >= 2;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            // Anisotropic with point mips (0x54) where supported, else linear mips (0x55).
            0x54 | u32::from(self.mip == 2 || !aniso_point_mip)
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        let min_lod = finite_lod(self.min_lod, 0.0);
        // Without a mip filter the console clamps sampling to `min_lod`.
        let max_lod = if self.mip == 0 {
            min_lod
        } else {
            finite_lod(self.max_lod, min_lod).max(min_lod)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: address_mode(self.address[0]),
            AddressV: address_mode(self.address[1]),
            AddressW: address_mode(self.address[2]),
            MipLODBias: if self.bias.is_nan() {
                0.0
            } else {
                self.bias.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
            },
            MaxAnisotropy: if aniso {
                self.anisotropy.clamp(1, 16)
            } else {
                1
            },
            ComparisonFunc: if reduction == 1 {
                D3D12_COMPARISON_FUNC(self.compare as i32)
            } else {
                D3D12_COMPARISON_FUNC_NEVER
            },
            BorderColor: self.border,
            MinLOD: min_lod,
            MaxLOD: max_lod,
        }
    }
}

struct HeldDevice(#[allow(dead_code)] ID3D12Device);

// SAFETY: `ID3D12Device` is free-threaded; held only to keep its refcount
// positive so raw pointers cannot suffer ABA reuse across test devices.
unsafe impl Send for HeldDevice {}
unsafe impl Sync for HeldDevice {}

fn query_aniso_point_mip(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
    // SAFETY: plain feature query; older runtimes return Err meaning unsupported.
    unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS19,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    }
    .is_ok()
        && options.AnisoFilterWithPointMipSupported.as_bool()
}

/// Whether `device` filters anisotropically with point mips
/// (`D3D12_OPTIONS19::AnisoFilterWithPointMipSupported`), cached per device.
pub(crate) fn aniso_point_mip(device: &ID3D12Device) -> bool {
    use std::sync::{OnceLock, RwLock};
    use windows::core::Interface;
    static FIRST: OnceLock<(usize, HeldDevice, bool)> = OnceLock::new();
    let raw = device.as_raw() as usize;
    let &(first_raw, _, first_val) = FIRST.get_or_init(|| {
        let val = query_aniso_point_mip(device);
        tracing::info!(
            supported = val,
            "samplers: AnisoFilterWithPointMipSupported (0x54)"
        );
        (raw, HeldDevice(device.clone()), val)
    });
    if first_raw == raw {
        return first_val;
    }
    static OTHERS: RwLock<Vec<(usize, HeldDevice, bool)>> = RwLock::new(Vec::new());
    if let Some(&(_, _, val)) = OTHERS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|&&(d, _, _)| d == raw)
    {
        return val;
    }
    let val = query_aniso_point_mip(device);
    let mut others = OTHERS.write().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, _, existing)) = others.iter().find(|&&(d, _, _)| d == raw) {
        return existing;
    }
    others.push((raw, HeldDevice(device.clone()), val));
    val
}

/// Maps a console address mode (`1..=5`) to host D3D12, falling back to `CLAMP`.
fn address_mode(mode: u32) -> D3D12_TEXTURE_ADDRESS_MODE {
    match mode {
        1..=5 => D3D12_TEXTURE_ADDRESS_MODE(mode as i32),
        _ => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
    }
}

/// Sanitizes an LOD bound for D3D12, substituting `fallback` for `NaN` and clamping infinities.
fn finite_lod(value: f32, fallback: f32) -> f32 {
    if value.is_nan() {
        fallback
    } else {
        value.clamp(-D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX)
    }
}

/// Applies a negative `MipLODBias` floor (e.g., XeSS `log2(render/output)`) to
/// eligible mipmapped color/material samplers (plain reduction, anisotropic
/// `0x54`/`0x55` or trilinear `0x15`, with `MaxLOD > MinLOD`). Leaves comparison,
/// min/max reduction, point, and single-mip samplers untouched, and never stacks
/// double-bias on samplers already biased below `target`.
pub(crate) fn apply_upscaler_mip_bias(desc: &mut D3D12_SAMPLER_DESC, bias: Option<f32>) {
    let Some(target) = bias else { return };
    if !target.is_finite() || target >= 0.0 {
        return;
    }
    let raw = desc.Filter.0 as u32;
    let reduction = (raw >> 7) & 0x3;
    let base = raw & 0x7f;
    let eligible_filter = matches!(base, 0x54 | 0x55 | 0x15);
    if reduction == 0 && eligible_filter && desc.MaxLOD > desc.MinLOD {
        let cur = if desc.MipLODBias.is_nan() { 0.0 } else { desc.MipLODBias };
        desc.MipLODBias = cur.min(target).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
    }
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
pub(crate) fn console(words: &[u32; 27], aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: f(11),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host(aniso_point_mip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anisotropic_samplers_keep_point_mips_where_supported() {
        let mut w = [0u32; 27];
        w[1] = 3;
        w[2] = 3;
        w[13] = 8;
        for (mip, supported, filter) in [
            (1, true, 0x54),
            (1, false, 0x55),
            (2, true, 0x55),
            (2, false, 0x55),
            (0, true, 0x54),
        ] {
            w[3] = mip;
            let d = console(&w, supported);
            assert_eq!(d.Filter.0, filter);
            assert_eq!(d.MaxAnisotropy, 8);
        }
        w[3] = 1;
        w[16] = 4; // less-or-equal comparison
        assert_eq!(console(&w, true).Filter.0, 0xd4);
        assert_eq!(console(&w, false).Filter.0, 0xd5);
    }

    #[test]
    fn upscaler_mip_bias_applies_only_to_plain_mipmapped_material_samplers() {
        let mut w = [0u32; 27];
        w[1] = 3;
        w[2] = 3;
        w[3] = 2;
        w[10] = 1000.0f32.to_bits();
        w[13] = 8;
        let mut aniso = console(&w, true);
        apply_upscaler_mip_bias(&mut aniso, Some(-0.75));
        assert_eq!(aniso.MipLODBias, -0.75);

        // Does not double-stack if title already set a stronger negative bias.
        w[11] = (-1.25f32).to_bits();
        let mut stronger = console(&w, true);
        apply_upscaler_mip_bias(&mut stronger, Some(-0.75));
        assert_eq!(stronger.MipLODBias, -1.25);

        // Skips comparison samplers (shadow maps).
        w[11] = 0.0f32.to_bits();
        w[16] = 4;
        let mut cmp = console(&w, true);
        apply_upscaler_mip_bias(&mut cmp, Some(-0.75));
        assert_eq!(cmp.MipLODBias, 0.0);

        // Skips point samplers and single-mip samplers.
        w[16] = 0;
        w[1] = 0;
        w[2] = 0;
        w[3] = 1;
        let mut point = console(&w, true);
        apply_upscaler_mip_bias(&mut point, Some(-0.75));
        assert_eq!(point.MipLODBias, 0.0);

        w[1] = 3;
        w[2] = 3;
        w[3] = 0; // mip none -> MaxLOD == MinLOD
        let mut no_mip = console(&w, true);
        apply_upscaler_mip_bias(&mut no_mip, Some(-0.75));
        assert_eq!(no_mip.MipLODBias, 0.0);
    }
}
