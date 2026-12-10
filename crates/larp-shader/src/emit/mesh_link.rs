//! Link oversized mesh output signatures against the paired pixel program (#4672).
//! Runs after lowering the original exports so half-packing and root bindings stay
//! identical for every use of the same title shader.

use super::{
    HostShader,
    container::{self, SigElement},
    shader::Shader,
};
use crate::dxbc::u32_at;
use crate::{Container, FourCC, ShaderError};

/// Whether an oversized (>32 KiB) mesh shader is linked against its pixel
/// program: on by default, `LARP_MESH_LINK=0` turns it off.
pub fn mesh_link_enabled() -> bool {
    link_enabled(std::env::var_os("LARP_MESH_LINK").as_deref())
}

fn link_enabled(setting: Option<&std::ffi::OsStr>) -> bool {
    setting.is_none_or(|v| v != "0")
}

/// Whether a translated mesh template exceeds D3D12's 32 KiB output limit and
/// needs its pixel signature before PSO creation.
pub fn mesh_requires_link(dxil: &[u8]) -> Result<bool, ShaderError> {
    Ok(mesh_output_bytes_of(dxil)? > container::MESH_OUTPUT_LIMIT)
}

/// Output byte footprint of a translated mesh DXIL container (4 bytes per scalar
/// component × vertex/primitive limits aligned up to multiples of 32).
pub fn mesh_output_bytes_of(dxil: &[u8]) -> Result<u64, ShaderError> {
    let c = Container::parse(dxil)?;
    let p = c
        .part(FourCC::PSV0)
        .ok_or(ShaderError::Malformed("missing mesh PSV"))?
        .data;
    let limits = u32_at(p, 16)?;
    let bytes = |tag, limit: u32| -> Result<u64, ShaderError> {
        let Some(part) = c.part(tag) else {
            return Ok(0);
        };
        let data = part.data;
        let count = u32_at(data, 0)? as usize;
        let start = u32_at(data, 4)? as usize;
        let rows = data
            .get(start..)
            .and_then(|s| s.get(..count.checked_mul(32)?))
            .ok_or(ShaderError::Malformed("truncated mesh signature"))?;
        let scalars: u64 = rows
            .chunks_exact(32)
            .map(|r| u64::from(r[24].count_ones()))
            .sum();
        Ok(4 * scalars * u64::from(limit).next_multiple_of(32))
    };
    Ok(bytes(FourCC::OSG1, limits & 0xffff)? + bytes(FourCC::PSG1, limits >> 16)?)
}

/// Materialize the mesh variant for a specific translated pixel shader, or a depth-only draw.
pub fn link_mesh(source: &[u8], pixel: Option<&[u8]>) -> Result<HostShader, ShaderError> {
    let mut inputs = Vec::new();
    if let Some(pixel) = pixel {
        let c = Container::parse(pixel)?;
        if let Some(part) = c.part(FourCC::ISG1) {
            inputs = super::signature(part.data)?;
            let base = u32_at(part.data, 4)? as usize;
            for (i, input) in inputs.iter_mut().enumerate() {
                input.usage = part.data[base + i * 32 + 25] >> input.col;
            }
        }
    }
    let linked = scoped_translate(source, inputs)?;
    if mesh_requires_link(&linked.dxil)? {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "live mesh outputs exceed the 32 KiB limit",
        });
    }
    Ok(linked)
}

/// Remove unread generic inputs and narrow remaining declarations to their live
/// prefix, matching the linked producing mesh stage.
pub fn link_pixel(source: &[u8]) -> Result<HostShader, ShaderError> {
    scoped_translate(source, Vec::new())
}

/// Quad-masked variant of [`link_pixel`].
pub fn link_pixel_quad_masked(source: &[u8]) -> Result<HostShader, ShaderError> {
    super::lower::with_quad_mask(|| scoped_translate(source, Vec::new()))
}

thread_local! {
    static INPUTS: std::cell::RefCell<Option<Vec<SigElement>>> = const { std::cell::RefCell::new(None) };
}

fn scoped_translate(source: &[u8], inputs: Vec<SigElement>) -> Result<HostShader, ShaderError> {
    struct Restore(Option<Vec<SigElement>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            INPUTS.set(self.0.take());
        }
    }
    let _restore = Restore(INPUTS.replace(Some(inputs)));
    super::translate(source)
}

/// Frees register rows on generic mesh outputs not consumed by the active linked
/// pixel signature so `mesh_bary` can allocate its vertex-bit and triangle-id
/// attributes before [`apply`] removes the dead elements.
pub(super) fn free_dead_rows(outputs: &mut [SigElement], prims: &mut [SigElement]) {
    INPUTS.with_borrow(|scope| {
        let Some(inputs) = scope else { return };
        for list in [outputs, prims] {
            for o in &mut *list {
                if o.kind == 0 {
                    let used = inputs.iter().any(|i| {
                        i.kind == 0
                            && i.index == o.index
                            && i.name.eq_ignore_ascii_case(&o.name)
                            && i.usage != 0
                    });
                    if !used {
                        o.row = None;
                    }
                }
            }
        }
    });
}

pub(super) fn apply(shader: &mut Shader) {
    INPUTS.with_borrow(|scope| {
        let Some(inputs) = scope else { return };
        if shader.pixel {
            let mut map = Vec::with_capacity(shader.inputs.len());
            let mut next = 0;
            shader.inputs.retain_mut(|i| {
                if i.kind == 0 && !super::mesh_bary::is_generated(i) {
                    i.cols = i.cols.min((8 - i.usage.leading_zeros()) as u8);
                }
                let keep = i.cols != 0;
                map.push(keep.then_some((next, i.cols)));
                next += u32::from(keep);
                keep
            });
            shader.m.link_signature_ops(&[], &[], &map);
        } else if shader.mesh.is_some() {
            link_outputs(shader, inputs);
        }
    });
}

fn link_outputs(shader: &mut Shader, inputs: &[SigElement]) {
    let prune = |outputs: &mut Vec<SigElement>| {
        let mut map = Vec::with_capacity(outputs.len());
        let mut next = 0;
        outputs.retain_mut(|o| {
            if o.kind == 0 && !super::mesh_bary::is_generated(o) {
                let used = inputs
                    .iter()
                    .filter(|i| {
                        i.kind == 0 && i.index == o.index && i.name.eq_ignore_ascii_case(&o.name)
                    })
                    .map(|i| i.usage)
                    .fold(0u8, |a, b| a | b);
                o.cols = o.cols.min((8 - used.leading_zeros()) as u8);
                o.usage &= ((1u16 << o.cols) - 1) as u8;
            }
            let keep = o.cols != 0;
            map.push(keep.then_some((next, o.cols)));
            next += u32::from(keep);
            keep
        });
        map
    };
    let vertex = prune(&mut shader.outputs);
    let primitive = prune(&mut shader.prims);
    shader.m.link_signature_ops(&vertex, &primitive, &[]);
}

#[cfg(test)]
mod tests {
    use super::link_enabled;
    use std::ffi::OsStr;

    #[test]
    fn linking_is_on_unless_turned_off() {
        assert!(link_enabled(None));
        assert!(link_enabled(Some(OsStr::new("1"))));
        assert!(link_enabled(Some(OsStr::new(""))));
        assert!(!link_enabled(Some(OsStr::new("0"))));
    }
}
