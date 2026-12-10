//! Barycentric weights for indexed mesh output on hosts without `SV_Barycentrics`
//! (e.g. Intel Arc Alchemist / Xe-HPG).
//!
//! Each vertex carries the 7 bits of its meshlet vertex index (`ARC_MESH_VERTEX_BITS`),
//! and each triangle carries its three vertex indices packed in one flat `u32`
//! (`ARC_MESH_TRIANGLE`). Any three distinct vertex indices have bits that isolate
//! at least two corners so the pixel shader reconstructs `(w1, w2)` exactly.

use std::cell::Cell;

use super::container::SigElement;
use super::{HostShader, rect::BARYCENTRIC_SEMANTIC};
use crate::{
    ShaderError,
    dxbc::{Container, FourCC},
};

pub(super) const VERTEX: &str = "ARC_MESH_VERTEX_BITS";
pub(super) const TRIANGLE: &str = "ARC_MESH_TRIANGLE";

pub(super) fn is_generated(element: &SigElement) -> bool {
    matches!(element.name.as_str(), VERTEX | TRIANGLE)
}

thread_local! {
    static MODES: Cell<u8> = const { Cell::new(0) };
}

pub(super) fn modes() -> impl Iterator<Item = u8> {
    let mask = MODES.get();
    (2..=7).filter(move |mode| mask & (1 << mode) != 0)
}

pub(super) fn requested(mode: u8) -> bool {
    MODES.get() & (1 << mode) != 0
}

pub(super) fn with_modes<T>(mask: u8, emit: impl FnOnce() -> T) -> T {
    let saved = MODES.replace(mask);
    struct Restore(u8);
    impl Drop for Restore {
        fn drop(&mut self) {
            MODES.set(self.0);
        }
    }
    let _restore = Restore(saved);
    emit()
}

/// Builds matching mesh and pixel variants when the host lacks `SV_Barycentrics`
/// and the translated pixel shader requests `ARC_BARYCENTRIC`.
pub fn mesh_barycentric_pair(
    mesh: &[u8],
    pixel: &[u8],
    translated_pixel: &[u8],
    quad_masked: bool,
) -> Result<Option<[HostShader; 2]>, ShaderError> {
    if super::lower::host_barycentrics() {
        return Ok(None);
    }
    let c = Container::parse(translated_pixel)?;
    let Some(inputs) = c.part(FourCC::ISG1) else {
        return Ok(None);
    };
    let mask = super::signature(inputs.data)?
        .iter()
        .filter(|e| e.name == BARYCENTRIC_SEMANTIC && (2..=7).contains(&e.index))
        .fold(0u8, |mask, e| mask | (1 << e.index));
    if mask == 0 {
        return Ok(None);
    }
    with_modes(mask, || {
        let ps = if quad_masked {
            super::translate_quad_masked(pixel)
        } else {
            super::translate(pixel)
        };
        if let Ok(ps) = ps
            && let Ok(ms) = super::translate(mesh)
            && !super::mesh_link::mesh_requires_link(&ms.dxil)?
        {
            return Ok(Some([ms, ps]));
        }
        let linked_ps = if quad_masked {
            super::mesh_link::link_pixel_quad_masked(pixel)?
        } else {
            super::mesh_link::link_pixel(pixel)?
        };
        let linked_ms = super::mesh_link::link_mesh(mesh, Some(&linked_ps.dxil))?;
        Ok(Some([linked_ms, linked_ps]))
    })
}

/// Mesh shader lanes write only their own vertex (max 128), so 7 bits suffice.
pub(super) const BIT_ROWS: [u8; 2] = [4, 3];

pub(super) fn append(
    signature: &mut Vec<SigElement>,
    name: &str,
    index: u32,
    interp: u8,
    cols: u8,
) -> Option<usize> {
    let row = (0..32).find(|&row| !signature.iter().any(|e| e.row == Some(row)))?;
    let id = signature.len();
    signature.push(SigElement {
        name: name.into(),
        index,
        kind: 0,
        comp: if name == TRIANGLE { 5 } else { 9 },
        interp,
        row: Some(row),
        col: 0,
        cols,
        usage: (1 << cols) - 1,
        half: false,
    });
    Some(id)
}
