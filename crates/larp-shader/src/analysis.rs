//! Cross-half UAV ordering analysis for wave64 compute shaders lowered onto 32-lane host waves.
//!
//! Ported from Darner `rel14b` (`emit/lower/analysis.rs`).

use std::collections::{HashMap, HashSet};

use crate::gfx10::Fields;
use crate::ir::{Program, reverse_postorder};
use crate::native::{NativeProgram, ResourceType, RootType, UsedResource};
use crate::resource::{Address, CODE, MEMORY, Resources, Role, Site, Source};
use crate::structure::{LaneExit, Structured};

#[derive(Default)]
pub(crate) struct UavOrder {
    /// Whether any UAV load is reachable after a UAV store/atomic (or a UAV atomic after a plain
    /// UAV store) without an intervening convergent `s_barrier`.
    pub(crate) needed: bool,
    /// Convergent `(block, inst)` sites that need a group+UAV barrier before the instruction.
    pub(crate) before_inst: HashSet<(usize, usize)>,
    /// Convergent IR blocks that need a group+UAV barrier before exiting into a non-convergent
    /// successor that can reach a UAV load or atomic.
    pub(crate) before_exit: Vec<bool>,
    /// Non-convergent `(block, inst)` sites reachable from a UAV write without passing through a
    /// convergent block: emit a UAV fence only, never a group execution sync.
    pub(crate) fence_before_inst: HashSet<(usize, usize)>,
}

fn used_kind_of<'a>(
    native: &'a NativeProgram,
    scalar: &HashMap<Site, Address>,
    src: &Source,
) -> Option<&'a UsedResource> {
    if let Source::Phi { args, .. } | Source::Select { args, .. } | Source::Lanes { args, .. } =
        src
    {
        return used_kind_of(native, scalar, args.first()?);
    }
    if let Source::LanePhi { args, .. } = src {
        return args
            .iter()
            .flatten()
            .find_map(|a| used_kind_of(native, scalar, a));
    }
    if let Source::Built { address, .. } = src {
        let rp = native.layout.get(address.param)?;
        return native
            .used
            .iter()
            .find(|u| u.root == RootType::Descriptor && u.user_data == rp.user_data);
    }
    let (Source::Loaded { load, first } | Source::Fetched { load, first }) = src else {
        return None;
    };
    let a = scalar.get(load)?;
    let rp = native.layout.get(a.param)?;
    if rp.root != RootType::Table {
        return None;
    }
    let dword = (a.offset / 4) + u32::from(*first);
    native
        .used
        .iter()
        .filter(|u| {
            u.root == RootType::Table
                && u.user_data == rp.user_data
                && u.table_offset_dwords <= dword
        })
        .max_by_key(|u| u.table_offset_dwords)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Read,
    Write,
    Atomic,
    Sync,
}

/// Identifies cross-half UAV write->read and write->atomic hazards in `p`.
///
/// Only blocks marked `true` in `conv` receive group+UAV execution+memory barriers (`before_inst`,
/// `before_exit`); non-convergent blocks receive memory-only fences (`fence_before_inst`) so
/// divergent control flow can never deadlock on a group sync.
pub(crate) fn uav_order(
    p: &Program,
    st: &Structured,
    native: &NativeProgram,
    res: &Resources,
    conv: &[bool],
    fence_only: &HashSet<usize>,
) -> UavOrder {
    let n = p.blocks.len().min(st.exits.len());
    if n == 0 {
        return UavOrder::default();
    }

    let scalar: HashMap<Site, Address> = res.scalar.iter().copied().collect();
    let descriptors: HashMap<Site, &Source> = res
        .descriptors
        .iter()
        .filter(|d| d.role == Role::Resource)
        .map(|d| (d.site, &d.source))
        .collect();

    let is_uav_descriptor = |site: Site| -> bool {
        let Some(&src) = descriptors.get(&site) else {
            return false;
        };
        used_kind_of(native, &scalar, src).is_some_and(|u| u.kind == ResourceType::Uav)
    };

    let mut ops: Vec<Vec<(usize, Op)>> = vec![Vec::new(); n];
    let mut has_read = false;
    let mut has_write = false;
    let mut has_atomic = false;

    for (b, block) in p.blocks.iter().take(n).enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            let name = inst.name();
            let op = match &inst.fields {
                Fields::Sopp { .. } if name == "s_barrier" && !fence_only.contains(&b) => {
                    Some(Op::Sync)
                }
                Fields::Buffer { lds: false, .. } => {
                    if name.contains("store") {
                        Some(Op::Write)
                    } else if name.contains("atomic") {
                        Some(Op::Atomic)
                    } else if (name.starts_with("buffer_load_") || name.starts_with("tbuffer_load_"))
                        && is_uav_descriptor((b, i))
                    {
                        Some(Op::Read)
                    } else {
                        None
                    }
                }
                Fields::Image { .. } => {
                    if name.starts_with("image_store") {
                        Some(Op::Write)
                    } else if name.starts_with("image_atomic_") {
                        Some(Op::Atomic)
                    } else if name.starts_with("image_load") && is_uav_descriptor((b, i)) {
                        Some(Op::Read)
                    } else {
                        None
                    }
                }
                Fields::Flat { lds: false, .. } if name.starts_with("global_") => {
                    if name.starts_with("global_load_") {
                        let is_uav = scalar.get(&(b, i)).is_some_and(|a| {
                            if a.param == CODE {
                                false
                            } else if a.param == MEMORY {
                                true
                            } else if let Some(rp) = native.layout.get(a.param) {
                                native.used.iter().any(|u| {
                                    u.root == RootType::Descriptor
                                        && u.user_data == rp.user_data
                                        && u.kind == ResourceType::Uav
                                })
                            } else {
                                false
                            }
                        });
                        is_uav.then_some(Op::Read)
                    } else if name.starts_with("global_atomic_") {
                        Some(Op::Atomic)
                    } else {
                        Some(Op::Write)
                    }
                }
                Fields::Smem { .. }
                    if name.starts_with("s_load_dword")
                        && scalar.get(&(b, i)).is_some_and(|a| a.param == MEMORY) =>
                {
                    Some(Op::Read)
                }
                _ => None,
            };
            if let Some(op) = op {
                match op {
                    Op::Read => has_read = true,
                    Op::Write => has_write = true,
                    Op::Atomic => has_atomic = true,
                    Op::Sync => {}
                }
                ops[b].push((i, op));
            }
        }
    }

    if (!has_write && !has_atomic) || (!has_read && !(has_write && has_atomic)) {
        return UavOrder::default();
    }

    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut has_indirect = false;
    for (b, e) in st.exits.iter().take(n).enumerate() {
        match *e {
            LaneExit::Jump(t) => {
                if t < n {
                    succ[b].push(t);
                    preds[t].push(b);
                }
            }
            LaneExit::Branch {
                taken, not_taken, ..
            } => {
                if taken < n {
                    succ[b].push(taken);
                    preds[taken].push(b);
                }
                if not_taken < n && not_taken != taken {
                    succ[b].push(not_taken);
                    preds[not_taken].push(b);
                }
            }
            LaneExit::End => {}
            LaneExit::Indirect => {
                has_indirect = true;
            }
        }
    }

    if has_indirect {
        let mut fence_before_inst = HashSet::new();
        for (b, block_ops) in ops.iter().enumerate() {
            for &(i, op) in block_ops {
                if op == Op::Read || (has_write && op == Op::Atomic) {
                    fence_before_inst.insert((b, i));
                }
            }
        }
        return UavOrder {
            needed: !fence_before_inst.is_empty(),
            before_inst: HashSet::new(),
            before_exit: Vec::new(),
            fence_before_inst,
        };
    }

    let is_conv = |b: usize| conv.get(b).copied().unwrap_or(false);

    // Non-convergent lookahead: can a non-convergent block reach a Read/Atomic before any
    // convergent block or convergent `s_barrier`?
    let mut passes_through = vec![false; n];
    let mut div_reads_any = vec![false; n];
    let mut div_reads_atomic = vec![false; n];
    for b in 0..n {
        if is_conv(b) {
            continue;
        }
        let mut hit_sync = false;
        for &(_, op) in &ops[b] {
            match op {
                Op::Sync => {
                    hit_sync = true;
                    break;
                }
                Op::Read => div_reads_any[b] = true,
                Op::Atomic => div_reads_atomic[b] = true,
                Op::Write => {}
            }
        }
        passes_through[b] = !hit_sync;
    }
    let mut changed = true;
    while changed {
        changed = false;
        for b in 0..n {
            if is_conv(b) || !passes_through[b] {
                continue;
            }
            for &t in &succ[b] {
                if is_conv(t) {
                    continue;
                }
                if div_reads_any[t] && !div_reads_any[b] {
                    div_reads_any[b] = true;
                    changed = true;
                }
                if div_reads_atomic[t] && !div_reads_atomic[b] {
                    div_reads_atomic[b] = true;
                    changed = true;
                }
            }
        }
    }

    let order: Vec<usize> = reverse_postorder(&p.blocks)
        .into_iter()
        .filter(|&b| b < n)
        .collect();

    let mut before_inst = HashSet::new();
    let mut before_exit = vec![false; n];
    let mut in_state;

    loop {
        in_state = vec![(false, false); n];
        let mut df_changed = true;
        while df_changed {
            df_changed = false;
            for &b in &order {
                let (mut ds, mut da) = in_state[b];
                for &(i, op) in &ops[b] {
                    match op {
                        Op::Sync => {
                            ds = false;
                            da = false;
                        }
                        Op::Read => {
                            if before_inst.contains(&(b, i)) {
                                ds = false;
                                da = false;
                            }
                        }
                        Op::Atomic => {
                            if before_inst.contains(&(b, i)) {
                                ds = false;
                            }
                            da = true;
                        }
                        Op::Write => {
                            ds = true;
                        }
                    }
                }
                if before_exit[b] {
                    ds = false;
                    da = false;
                }
                if ds || da {
                    for &t in &succ[b] {
                        let next = (in_state[t].0 || ds, in_state[t].1 || da);
                        if next != in_state[t] {
                            in_state[t] = next;
                            df_changed = true;
                        }
                    }
                }
            }
        }

        let mut added = false;
        for &b in &order {
            if !is_conv(b) {
                continue;
            }
            let (mut ds, mut da) = in_state[b];
            for &(i, op) in &ops[b] {
                match op {
                    Op::Sync => {
                        ds = false;
                        da = false;
                    }
                    Op::Read => {
                        if (ds || da) && before_inst.insert((b, i)) {
                            added = true;
                            break;
                        }
                        if before_inst.contains(&(b, i)) {
                            ds = false;
                            da = false;
                        }
                    }
                    Op::Atomic => {
                        if ds && before_inst.insert((b, i)) {
                            added = true;
                            break;
                        }
                        if before_inst.contains(&(b, i)) {
                            ds = false;
                        }
                        da = true;
                    }
                    Op::Write => {
                        ds = true;
                    }
                }
            }
            if added {
                break;
            }
            if !before_exit[b]
                && (ds || da)
                && succ[b]
                    .iter()
                    .any(|&t| !is_conv(t) && (div_reads_any[t] || (ds && div_reads_atomic[t])))
            {
                before_exit[b] = true;
                added = true;
                break;
            }
        }

        if !added {
            break;
        }
    }

    let mut fence_before_inst = HashSet::new();
    for &b in &order {
        if is_conv(b) {
            continue;
        }
        let (mut ds, mut da) = in_state[b];
        for &(i, op) in &ops[b] {
            match op {
                Op::Sync => {
                    ds = false;
                    da = false;
                }
                Op::Read => {
                    if ds || da {
                        fence_before_inst.insert((b, i));
                        ds = false;
                        da = false;
                    }
                }
                Op::Atomic => {
                    if ds {
                        fence_before_inst.insert((b, i));
                        ds = false;
                    }
                    da = true;
                }
                Op::Write => {
                    ds = true;
                }
            }
        }
    }

    let needed = !before_inst.is_empty()
        || before_exit.iter().any(|&x| x)
        || !fence_before_inst.is_empty();

    UavOrder {
        needed,
        before_inst,
        before_exit,
        fence_before_inst,
    }
}
