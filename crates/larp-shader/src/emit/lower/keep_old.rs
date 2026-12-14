//! Elides guard `select` instructions on VGPR writes when no lane outside the guard can read
//! the previous register value (`keep_old::free_writes`).
//!
//! A guarded vector instruction retains the old VGPR value in inactive lanes by emitting
//! `select(guard, new, old)`. That `select` is unnecessary when every lane that could read the
//! value before it is overwritten runs under conditions that contradict `!guard`.
//!
//! Gated strictly on [`super::INTEL_KEEP_OLD`] (`intel && !wine`): when off, `Lower::new`
//! supplies an empty set so NVIDIA, AMD, and Wine produce byte-identical DXIL.

use std::collections::{HashMap, HashSet};

use crate::gfx10::{Fields, Operand};
use crate::ir::{Program, Reg, Value};
use crate::structure::{Bool, Meets, Structured};

/// Where a value is read.
#[derive(Debug, Clone, Copy)]
enum Use {
    /// Instruction `i` of block `b` reads it from `Reg`.
    Inst(usize, usize, Reg),
    /// Phi `k` of block `b` takes it from predecessor `p` (an index into `preds`).
    Phi(usize, usize, usize),
}

/// Values followed per guarded write before analysis gives up conservatively.
const BUDGET: usize = 256;
/// Maximum stacked guard conditions tracked along one chain.
const MAX_GUARDS: usize = 8;

/// Whether `inst` may read a VGPR from another lane than its own (or let a lane's register
/// affect another lane's result).
fn cross_lane(inst: &crate::ir::Inst) -> bool {
    let name = inst.name();
    match &inst.fields {
        Fields::Valu(v) => {
            v.dpp.is_some()
                || name.contains("lane")
                || name.starts_with("v_movrel")
                || name.contains("permute")
                || name.starts_with("v_interp")
        }
        Fields::Ds { .. } => name.contains("swizzle") || name.contains("permute") || name.contains("gws"),
        // Implicit-LOD image samples/gathers/get_lod read quad derivatives from neighbor lanes.
        Fields::Image { .. } => {
            if name.starts_with("image_get_lod") {
                return true;
            }
            let sampled = name.starts_with("image_sample") || name.starts_with("image_gather");
            let explicit = name.contains("_lz") || name.contains("_l_") || name.ends_with("_l") || name.contains("_d");
            sampled && !explicit
        }
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } => false,
        Fields::Buffer { .. } | Fields::Flat { .. } => false,
        _ => true,
    }
}

/// Whether `inst` writes VGPR `reg` whole in every active lane without reading `reg` as a source
/// operand (plain 32-bit VALU destination).
fn writes_whole(inst: &crate::ir::Inst, reg: u8) -> bool {
    let Fields::Valu(v) = &inst.fields else { return false };
    let name = inst.name();
    if v.dpp.is_some()
        || v.sdwa.is_some()
        || v.opsel != 0
        || name.contains("16")
        || name.contains("lane")
        || name.contains("mac")
        || name.contains("dot")
        || name.starts_with("v_movrel")
        || name.starts_with("v_swap")
        || name.starts_with("v_interp")
    {
        return false;
    }
    let Some(Operand::Vector { reg: d, dwords }) = v.dst else { return false };
    if !(d..d.saturating_add(dwords.max(1))).contains(&reg) {
        return false;
    }
    !v.src.iter().any(|op| match *op {
        Operand::Vector { reg: s, dwords } => (s..s.saturating_add(dwords.max(1))).contains(&reg),
        _ => false,
    })
}

/// Returns the set of guarded VGPR write [`Value`]s whose previous value no lane can observe.
pub(super) fn free_writes(p: &Program, st: &Structured) -> HashSet<Value> {
    let n = p.blocks.len();
    let mut rpo = vec![usize::MAX; n];
    for (k, b) in crate::ir::reverse_postorder(&p.blocks).into_iter().enumerate() {
        rpo[b] = k;
    }
    let mut uses: HashMap<Value, Vec<Use>> = HashMap::new();
    for (b, block) in p.blocks.iter().enumerate() {
        for (k, phi) in block.phis.iter().enumerate() {
            for (at, &a) in phi.args.iter().enumerate() {
                uses.entry(a).or_default().push(Use::Phi(b, k, at));
            }
        }
        for (i, inst) in block.insts.iter().enumerate() {
            for &(reg, v) in &inst.reads {
                uses.entry(v).or_default().push(Use::Inst(b, i, reg));
            }
        }
    }
    let mut meets = Meets::default();
    let mut free = HashSet::new();
    for (b, block) in p.blocks.iter().enumerate() {
        if rpo[b] == usize::MAX {
            continue;
        }
        for (i, inst) in block.insts.iter().enumerate() {
            let Some(g) = st.guards.get(b).and_then(|g| g.get(i)).copied().flatten() else { continue };
            let Fields::Valu(v) = &inst.fields else { continue };
            let name = inst.name();
            if v.dpp.is_some() || name.contains("lane") || name.starts_with("v_movrel") || name.starts_with("v_swap") {
                continue;
            }
            for &(reg, w) in &inst.writes {
                if !matches!(reg, Reg::V(_)) {
                    continue;
                }
                let mut budget = BUDGET;
                let mut memo = HashSet::new();
                if unread(p, st, &uses, &rpo, w, &[(g, false)], &mut budget, &mut meets, &mut memo) {
                    free.insert(w);
                }
            }
        }
    }
    free
}

/// Whether no lane in `bad` can read `v` or a downstream value that preserves `v`.
#[allow(clippy::too_many_arguments)]
fn unread(
    p: &Program,
    st: &Structured,
    uses: &HashMap<Value, Vec<Use>>,
    rpo: &[usize],
    v: Value,
    bad: &[(Bool, bool)],
    budget: &mut usize,
    meets: &mut Meets,
    seen: &mut HashSet<(Value, Vec<(Bool, bool)>)>,
) -> bool {
    if bad.len() > MAX_GUARDS || *budget == 0 {
        return false;
    }
    let key = (v, bad.to_vec());
    if seen.contains(&key) {
        return true;
    }
    *budget -= 1;
    let Some(list) = uses.get(&v) else {
        seen.insert(key);
        return true;
    };
    for &u in list {
        match u {
            Use::Phi(b, k, at) => {
                let block = &p.blocks[b];
                let Some(&pred) = block.preds.get(at) else { return false };
                if rpo[b] == usize::MAX || rpo[pred] == usize::MAX || rpo[b] <= rpo[pred] {
                    // Reject back edges and unreachable joins conservatively.
                    return false;
                }
                if !unread(p, st, uses, rpo, block.phis[k].value, bad, budget, meets, seen) {
                    return false;
                }
            }
            Use::Inst(b, i, reg) => {
                let inst = &p.blocks[b].insts[i];
                if cross_lane(inst) {
                    return false;
                }
                let guard = st.guards.get(b).and_then(|g| g.get(i)).copied().flatten();
                let Reg::V(r) = reg else {
                    return false;
                };
                let result = inst.write(reg);
                if let Some(next) = result
                    && writes_whole(inst, r)
                {
                    let Some(g) = guard else { continue };
                    let mut more = bad.to_vec();
                    more.push((g, false));
                    if !unread(p, st, uses, rpo, next, &more, budget, meets, seen) {
                        return false;
                    }
                    continue;
                }
                let mut runs = bad.to_vec();
                runs.push((st.reach[b], true));
                if let Some(g) = guard {
                    runs.push((g, true));
                }
                if st.bools.meet_seen(&runs, meets) {
                    return false;
                }
                if let Some(next) = result
                    && guard.is_some()
                    && !unread(p, st, uses, rpo, next, bad, budget, meets, seen)
                {
                    return false;
                }
            }
        }
    }
    seen.insert(key);
    true
}

#[cfg(test)]
mod tests {
    use super::free_writes;
    use crate::ir::{self, Reg};
    use crate::structure;

    const S_ENDPGM: u32 = 0xBF81_0000;
    fn vop1(op: u32, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (u32::from(vdst) << 17) | (op << 9) | (u32::from(src0) & 0x1FF)
    }
    fn vop2(op: u32, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
        (op << 25) | (u32::from(vdst) << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
    }
    fn vopc(op: u32, vsrc1: u8, src0: u16) -> u32 {
        0x7C00_0000 | (op << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
    }
    fn sop1(op: u32, sdst: u8, ssrc0: u8) -> u32 {
        0xBE80_0000 | (u32::from(sdst) << 16) | (op << 8) | u32::from(ssrc0)
    }
    fn sop2(op: u32, sdst: u8, ssrc0: u8, ssrc1: u8) -> u32 {
        0x8000_0000 | (op << 23) | (u32::from(sdst) << 16) | (u32::from(ssrc1) << 8) | u32::from(ssrc0)
    }
    fn sopc(op: u32, ssrc0: u8, ssrc1: u8) -> u32 {
        0xBF00_0000 | (op << 16) | (u32::from(ssrc1) << 8) | u32::from(ssrc0)
    }
    fn sopp(op: u32, imm: i16) -> u32 {
        0xBF80_0000 | (op << 16) | u32::from(imm as u16)
    }
    fn vgpr(n: u8) -> u16 {
        256 + u16::from(n)
    }

    fn analyze(words: &[u32]) -> (ir::Program, structure::Structured, std::collections::HashSet<ir::Value>) {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p = ir::build(&bytes, true, 8).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let free = free_writes(&p, &st);
        (p, st, free)
    }

    #[test]
    fn dead_old_lane_vgpr_write_is_elided() {
        let words = [
            vop1(0x01, 2, 128 + 10),     // v_mov_b32 v2, 10
            vop1(0x01, 4, 128 + 10),     // v_mov_b32 v4, 10
            vopc(0xC2, 0, 128),          // v_cmp_eq_u32 vcc, 0, v0 (guard g)
            sop1(0x24, 20, 106),         // s_and_saveexec_b64 s[20:21], vcc
            vop2(0x25, 2, 1, 128 + 5),   // [4] guarded v_add_nc_u32 v2, 5, v1 (write_placed)
            vop2(0x03, 4, 2, vgpr(1)),   // [5] guarded v_add_f32 v4, v1, v2 (write_f)
            vop2(0x25, 3, 4, 128 + 1),   // [6] guarded v_add_nc_u32 v3, 1, v4
            sop1(0x04, 126, 20),         // s_mov_b64 exec, s[20:21]
            vop1(0x01, 2, 128),          // unguarded overwrite of v2
            vop1(0x01, 4, 128),          // unguarded overwrite of v4
            S_ENDPGM,
        ];
        let (p, _st, free) = analyze(&words);
        let w_int = p.blocks[0].insts[4].write(Reg::V(2)).expect("v2 write");
        let w_flt = p.blocks[0].insts[5].write(Reg::V(4)).expect("v4 write");
        assert!(free.contains(&w_int), "dead old-lane integer VGPR write must be elided");
        assert!(free.contains(&w_flt), "dead old-lane float VGPR write must be elided");
    }

    #[test]
    fn live_old_lane_vgpr_read_is_preserved() {
        let words = [
            vop1(0x01, 2, 128 + 10),     // v_mov_b32 v2, 10
            vopc(0xC2, 0, 128),          // v_cmp_eq_u32 vcc, 0, v0
            sop1(0x24, 20, 106),         // s_and_saveexec_b64 s[20:21], vcc
            vop2(0x25, 2, 1, 128 + 5),   // [3] guarded v_add_nc_u32 v2, 5, v1
            sop1(0x04, 126, 20),         // s_mov_b64 exec, s[20:21]
            vop2(0x25, 3, 2, 128 + 1),   // unguarded read of v2 (inactive lanes read 10!)
            S_ENDPGM,
        ];
        let (p, _st, free) = analyze(&words);
        let w = p.blocks[0].insts[3].write(Reg::V(2)).expect("v2 write");
        assert!(!free.contains(&w), "live old-lane VGPR read must never be elided");
    }

    #[test]
    fn loop_back_edge_vgpr_read_is_preserved() {
        let words = [
            sop1(0x03, 10, 128 + 4),     // s_mov_b32 s10, 4 (loop counter)
            vop1(0x01, 2, 128 + 10),     // v_mov_b32 v2, 10
            // loop header (word 2):
            vopc(0xC2, 0, 128),          // v_cmp_eq_u32 vcc, 0, v0
            sop1(0x24, 20, 106),         // s_and_saveexec_b64 s[20:21], vcc
            vop2(0x25, 2, 1, 128 + 5),   // guarded write to v2 inside loop
            sop1(0x04, 126, 20),         // s_mov_b64 exec, s[20:21]
            sop2(0x01, 10, 10, 129),     // s_sub_u32 s10, s10, 1
            sopc(0x07, 10, 128),         // s_cmp_lg_u32 s10, 0
            sopp(0x05, -7),              // s_cbranch_scc1 back to word 2
            S_ENDPGM,
        ];
        let (p, _st, free) = analyze(&words);
        let loop_blk = p.blocks.iter().find(|b| b.phis.iter().any(|phi| phi.reg == Reg::V(2))).expect("loop block");
        let w = loop_blk
            .insts
            .iter()
            .find(|inst| inst.name() == "v_add_nc_u32")
            .and_then(|inst| inst.write(Reg::V(2)))
            .expect("guarded loop v2 write");
        assert!(!free.contains(&w), "guarded VGPR write feeding loop back-edge must never be elided");
    }

    #[test]
    fn cross_lane_readfirstlane_is_preserved() {
        let words = [
            vop1(0x01, 2, 128 + 10),     // v_mov_b32 v2, 10
            vopc(0xC2, 0, 128),          // v_cmp_eq_u32 vcc, 0, v0
            sop1(0x24, 20, 106),         // s_and_saveexec_b64 s[20:21], vcc
            vop2(0x25, 2, 1, 128 + 5),   // [3] guarded v_add_nc_u32 v2, 5, v1
            vop1(0x02, 22, vgpr(2)),     // [4] v_readfirstlane_b32 s22, v2 (cross-lane)
            sop1(0x04, 126, 20),         // s_mov_b64 exec, s[20:21]
            S_ENDPGM,
        ];
        let (p, _st, free) = analyze(&words);
        let w = p.blocks[0].insts[3].write(Reg::V(2)).expect("v2 write");
        assert!(!free.contains(&w), "cross-lane v_readfirstlane read must never be elided");
    }

    #[test]
    fn compare_atom_lane_interaction_is_sound() {
        // Under the same guard g, v_cmp_eq_u32's Atom::Lane is masked by exec (= g), so elision is sound.
        let same_guard = [
            vop1(0x01, 2, 128 + 10),
            vopc(0xC2, 0, 128),          // guard g
            sop1(0x24, 20, 106),         // s_and_saveexec_b64 s[20:21], vcc
            vop2(0x25, 2, 1, 128 + 5),   // [3] guarded write v2
            vopc(0xC2, 2, 128),          // [4] guarded v_cmp_eq_u32 vcc, 0, v2 (same guard g)
            sop1(0x04, 126, 20),         // s_mov_b64 exec, s[20:21]
            S_ENDPGM,
        ];
        let (p, _st, free) = analyze(&same_guard);
        let w = p.blocks[0].insts[3].write(Reg::V(2)).expect("v2 write");
        assert!(free.contains(&w), "guarded compare under same guard allows elision");

        // After restoring exec, an unguarded v_cmp_eq_u32 reads v2 in inactive lanes -> must preserve!
        let unguarded_cmp = [
            vop1(0x01, 2, 128 + 10),
            vopc(0xC2, 0, 128),
            sop1(0x24, 20, 106),
            vop2(0x25, 2, 1, 128 + 5),   // [3] guarded write v2
            sop1(0x04, 126, 20),         // s_mov_b64 exec, s[20:21]
            vopc(0xC2, 2, 128),          // unguarded v_cmp_eq_u32 vcc, 0, v2
            S_ENDPGM,
        ];
        let (p2, _st2, free2) = analyze(&unguarded_cmp);
        let w2 = p2.blocks[0].insts[3].write(Reg::V(2)).expect("v2 write");
        assert!(!free2.contains(&w2), "unguarded compare after exec restore must preserve old value");
    }

    #[test]
    fn partial_overwrite_fmac_blocks_elision() {
        // v_fmac_f32 implicitly reads its destination VGPR v2; writes_whole must reject it.
        let words = [
            vop1(0x01, 2, 128 + 10),
            vopc(0xC2, 0, 128),
            sop1(0x24, 20, 106),
            vop2(0x25, 2, 1, 128 + 5),   // [3] guarded write v2
            sop1(0x04, 126, 20),
            vop2(0x2B, 2, 1, vgpr(3)),   // unguarded v_fmac_f32 v2, v3, v1 (reads old v2!)
            S_ENDPGM,
        ];
        let (p, _st, free) = analyze(&words);
        let w = p.blocks[0].insts[3].write(Reg::V(2)).expect("v2 write");
        assert!(!free.contains(&w), "v_fmac_f32 implicitly reads dst VGPR and must preserve old value");
    }
}
