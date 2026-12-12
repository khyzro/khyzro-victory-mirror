//! Priority 2 wave-uniformity DXIL optimization pass (opt-in via `VICTORY_OPT_P2=1`).
//!
//! Computes a greatest-fixed-point wave-uniformity set over DXIL SSA and:
//! 1. Replaces `dx.op.waveReadLaneFirst.*(v)` with `v` when `v` is provably wave-uniform
//!    (which also allows `FOLD` to collapse `select(isHelperLane(), v, v) -> v`).
//! 2. Clears `nonUniformIndex` (`i1 true -> i1 false`) on `dx.op.createHandleFromHeap`
//!    when its index is provably wave-uniform, removing RDNA2 scalarization waterfall loops.
//!
//! **MANDATORY AMD DRIVER GUARD:** Preserves `nonUniformIndex = true` on any heap handle
//! feeding `dx.op.getDimensions` (directly or through `dx.op.annotateHandle`) to avoid
//! the `amdxc64.dll+0x861b9f` crash on AMD RDNA drivers.

use super::opt::{dominates, map_operands, resolve};
use super::{Const, MdDef, Module, Op, Term, V, successors};

/// `VICTORY_OPT_P2=1`: enables wave-uniformity analysis and `fold_uniform_wave_reads`.
pub fn opt_p2() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        victory_core::env::var_os("VICTORY_OPT_P2").is_some_and(|v| v == "1")
    })
}

impl Module {
    fn p2_wave_rlf_arg(&self, v: V) -> Option<V> {
        let V::Inst(id) = v else { return None };
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        let name = self.funcs[*f as usize].name.as_str();
        if name.starts_with("dx.op.waveReadLaneFirst.")
            && args
                .first()
                .is_some_and(|&op| self.int_k(op) == Some((32, 118)))
        {
            args.get(1).copied()
        } else {
            None
        }
    }

    /// Computes which SSA values are guaranteed wave-uniform across all active lanes.
    pub(super) fn wave_uniform_set(&self) -> Vec<bool> {
        let mut uni = vec![false; self.insts.len()];
        let tree = (!self.blocks.is_empty()).then(|| self.dominator_tree());
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &p in &blk.phis {
                def_block[p as usize] = b;
            }
        }
        let op_uniform = |id: u32, uni: &[bool]| -> bool {
            let is_u = |v: V| match v {
                V::Const(_) | V::Global(_) | V::Func(_) => true,
                V::Inst(i) => uni[i as usize],
            };
            match &self.insts[id as usize].op {
                Op::Bin(_, a, b) | Op::Cmp(_, a, b) => is_u(*a) && is_u(*b),
                Op::Cast(_, v) | Op::Extract(v, _) => is_u(*v),
                Op::Select(c, t, f) => {
                    (is_u(*t) && is_u(*f))
                        && (is_u(*c)
                            || self.p2_wave_rlf_arg(*t) == Some(*f)
                            || self.p2_wave_rlf_arg(*f) == Some(*t))
                }
                Op::Phi(incoming) => {
                    let Some(ref tree) = tree else {
                        return false;
                    };
                    let b = def_block[id as usize];
                    if b == usize::MAX || b == 0 || tree.idom[b] == usize::MAX {
                        return false;
                    }
                    if !incoming.iter().all(|&(v, _)| is_u(v)) {
                        return false;
                    }
                    let n_blocks = self.blocks.len();
                    let mut visited = vec![false; n_blocks];
                    let mut can_escape = vec![false; n_blocks];
                    let mut region = Vec::new();
                    let mut stack = Vec::new();
                    for &(_, pred) in incoming {
                        if pred >= n_blocks || tree.idom[pred] == usize::MAX {
                            return false;
                        }
                        let stop = if dominates(&tree.idom, b, pred) {
                            b
                        } else {
                            tree.idom[b]
                        };
                        for &u in &region {
                            visited[u] = false;
                            can_escape[u] = false;
                        }
                        region.clear();
                        stack.clear();
                        stack.push(pred);
                        visited[pred] = true;
                        region.push(pred);
                        while let Some(x) = stack.pop() {
                            if x == stop {
                                continue;
                            }
                            if x == 0 {
                                return false;
                            }
                            for &p in &tree.preds[x] {
                                if !visited[p] {
                                    visited[p] = true;
                                    region.push(p);
                                    stack.push(p);
                                }
                            }
                        }
                        let mut changed_esc = true;
                        while changed_esc {
                            changed_esc = false;
                            for &u in &region {
                                if u == pred || u == stop || can_escape[u] {
                                    continue;
                                }
                                let escapes = successors(self.blocks[u].term).iter().any(|&s| {
                                    !visited[s]
                                        || (stop == b && s == stop)
                                        || (s != pred && s != stop && can_escape[s])
                                });
                                if escapes {
                                    can_escape[u] = true;
                                    changed_esc = true;
                                }
                            }
                        }
                        for &x in &region {
                            let Some(Term::CondBr(c, t, f)) = self.blocks[x].term else {
                                continue;
                            };
                            if is_u(c) {
                                continue;
                            }
                            if x == pred || x == stop {
                                return false;
                            }
                            if !visited[t]
                                || !visited[f]
                                || (stop == b && (t == stop || f == stop))
                                || can_escape[t]
                                || can_escape[f]
                            {
                                return false;
                            }
                        }
                    }
                    true
                }
                Op::Call(f, args) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    let short = name.strip_prefix("dx.op.").unwrap_or(name);
                    if short.starts_with("groupId.")
                        || short.starts_with("waveReadLaneFirst.")
                        || short.starts_with("waveActiveAllEqual.")
                        || short.starts_with("waveActiveOp.")
                        || short.starts_with("waveActiveBit.")
                        || short == "waveAnyTrue"
                        || short == "waveAllTrue"
                        || short == "waveActiveBallot"
                        || short == "createHandleFromBinding"
                    {
                        true
                    } else if short.starts_with("cbufferLoadLegacy.") {
                        args.get(1).is_some_and(|&h| is_u(h))
                            && args.get(2).is_some_and(|&row| is_u(row))
                    } else if short == "createHandleFromHeap" {
                        args.get(3).is_some_and(|&nu| self.int_k(nu) == Some((1, 0)))
                            || args.get(1).is_some_and(|&idx| is_u(idx))
                    } else if short == "annotateHandle" {
                        args.get(1).is_some_and(|&h| is_u(h))
                    } else if short.starts_with("waveReadLaneAt.") {
                        args.get(2).is_some_and(|&lane| is_u(lane))
                    } else if short.starts_with("rawBufferLoad.") {
                        self.is_raw_srv_load(id)
                            && args.get(1).is_some_and(|&h| is_u(h))
                            && args.get(2).is_some_and(|&idx| is_u(idx))
                            && args.get(3).is_none_or(|&off| {
                                matches!(
                                    off,
                                    V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef)
                                ) || is_u(off)
                            })
                    } else if short.starts_with("unary.")
                        || short.starts_with("unaryBits.")
                        || short.starts_with("binary.")
                        || short.starts_with("tertiary.")
                        || short.starts_with("isSpecialFloat.")
                        || short.starts_with("dot")
                    {
                        args.iter().skip(1).all(|&a| is_u(a))
                    } else {
                        false
                    }
                }
                _ => false,
            }
        };
        for id in 0..self.insts.len() as u32 {
            if matches!(
                self.insts[id as usize].op,
                Op::Bin(..)
                    | Op::Cmp(..)
                    | Op::Cast(..)
                    | Op::Extract(..)
                    | Op::Select(..)
                    | Op::Phi(..)
                    | Op::Call(..)
            ) {
                uni[id as usize] = true;
            }
        }
        loop {
            let mut changed = false;
            for id in 0..self.insts.len() as u32 {
                if uni[id as usize] && !op_uniform(id, &uni) {
                    uni[id as usize] = false;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        uni
    }

    /// Eliminates `dx.op.waveReadLaneFirst.*(v)` when `v` is provably wave-uniform,
    /// and clears `nonUniformIndex` on `dx.op.createHandleFromHeap` when its index is
    /// provably wave-uniform (preserving `nonUniformIndex=true` on handles feeding
    /// `dx.op.getDimensions` directly or via `dx.op.annotateHandle`).
    pub(super) fn fold_uniform_wave_reads(&mut self) -> bool {
        let uni = self.wave_uniform_set();
        // Keep `nonUniformIndex = true` on handles that feed `dx.op.getDimensions`
        // (directly or via `annotateHandle`) to prevent AMD `amdxc64.dll+0x861b9f` crashes.
        let mut keep_nu = vec![false; self.insts.len()];
        for blk in &self.blocks {
            for &id in &blk.body {
                let Some(inst) = self.insts.get(id as usize) else {
                    continue;
                };
                if let Op::Call(f, args) = &inst.op
                    && self
                        .funcs
                        .get(*f as usize)
                        .is_some_and(|func| func.name == "dx.op.getDimensions")
                    && let Some(&V::Inst(mut h)) = args.get(1)
                {
                    if let Some(slot) = keep_nu.get_mut(h as usize) {
                        *slot = true;
                    }
                    if let Some(h_inst) = self.insts.get(h as usize)
                        && let Op::Call(af, aargs) = &h_inst.op
                        && self
                            .funcs
                            .get(*af as usize)
                            .is_some_and(|func| func.name == "dx.op.annotateHandle")
                        && let Some(&V::Inst(inner)) = aargs.get(1)
                    {
                        h = inner;
                        if let Some(slot) = keep_nu.get_mut(h as usize) {
                            *slot = true;
                        }
                    }
                }
            }
        }
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut clear_nu: Vec<usize> = Vec::new();
        let mut any_repl = false;
        let is_u = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(u) => uni[u as usize],
        };
        for (id, inst) in self.insts.iter().enumerate() {
            if let Op::Call(f, args) = &inst.op {
                let name = self.funcs[*f as usize].name.as_str();
                if name.starts_with("dx.op.waveReadLaneFirst.")
                    && args
                        .first()
                        .is_some_and(|&op| self.int_k(op) == Some((32, 118)))
                    && let Some(&arg) = args.get(1)
                    && is_u(arg)
                {
                    repl[id] = Some(arg);
                    any_repl = true;
                } else if name == "dx.op.createHandleFromHeap"
                    && !keep_nu[id]
                    && let Some(&idx) = args.get(1)
                    && let Some(&nu) = args.get(3)
                    && self.int_k(nu) == Some((1, 1))
                    && is_u(idx)
                {
                    clear_nu.push(id);
                }
            }
        }
        if !any_repl && clear_nu.is_empty() {
            return false;
        }
        if !clear_nu.is_empty() {
            let f_false = self.bool(false);
            for id in clear_nu {
                if let Op::Call(_, ref mut args) = self.insts[id].op {
                    args[3] = f_false;
                }
            }
        }
        if any_repl {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            for inst in &mut self.insts {
                map_operands(&mut inst.op, |v| resolve(&repl, v));
            }
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
            for md in &mut self.mds {
                if let MdDef::Value(_, v) = md {
                    *v = resolve(&repl, *v);
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitcode::Attr;

    fn new_fn_module() -> (Module, usize) {
        let mut m = Module::default();
        let void = m.void();
        let entry = m.func_ty(void, vec![]);
        let _ = m.function("main", entry, None, true);
        let b0 = m.new_block();
        (m, b0)
    }

    #[test]
    fn folds_uniform_wave_read_lane_first_and_clears_uniform_nonuniform_heap() {
        let (mut m, b0) = new_fn_module();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let void = m.void();
        let handle_ty = m.named_struct("dx.types.Handle", vec![i32t]);

        let gid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let gid = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let wlf_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let wlf = m.function("dx.op.waveReadLaneFirst.i32", wlf_ty, Some(Attr::ReadOnly), false);
        let heap_ty = m.func_ty(handle_ty, vec![i32t, i32t, i1t, i1t]);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t, handle_ty]);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let args_gx = vec![m.i32(94), m.i32(0)];
        let gx = m.call(b0, gid, args_gx);
        let args_rlf = vec![m.i32(118), gx];
        let rlf = m.call(b0, wlf, args_rlf);
        let args_h = vec![m.i32(218), rlf, m.bool(false), m.bool(true)];
        let h = m.call(b0, heap, args_h);
        let _ = m.call(b0, sink, vec![rlf, h]);
        m.blocks[b0].term = Some(Term::Ret);

        assert!(m.fold_uniform_wave_reads());
        // `waveReadLaneFirst(gx)` must be removed and replaced by `gx`, and `h` must have `nonUniform=false`.
        let V::Inst(hid) = h else { panic!() };
        let Op::Call(_, ref args) = m.insts[hid as usize].op else {
            panic!()
        };
        assert_eq!(args[1], gx);
        assert_eq!(m.int_k(args[3]), Some((1, 0)));
    }

    #[test]
    fn preserves_nonuniform_on_getdimensions_handles_for_amd_driver_safety() {
        let (mut m, b0) = new_fn_module();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let void = m.void();
        let handle_ty = m.named_struct("dx.types.Handle", vec![i32t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let dim_ty = m.named_struct("dx.types.Dimensions", vec![i32t, i32t, i32t, i32t]);

        let heap_ty = m.func_ty(handle_ty, vec![i32t, i32t, i1t, i1t]);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        let ann = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let getdim_ty = m.func_ty(dim_ty, vec![i32t, handle_ty, i32t]);
        let getdim = m.function("dx.op.getDimensions", getdim_ty, Some(Attr::ReadOnly), false);
        let sink_ty = m.func_ty(void, vec![dim_ty, dim_ty, handle_ty]);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        // 1. Direct createHandleFromHeap -> getDimensions (must keep nonUniform=true)
        let args_h1 = vec![m.i32(218), m.i32(7), m.bool(false), m.bool(true)];
        let h_direct = m.call(b0, heap, args_h1);
        let args_d1 = vec![m.i32(72), h_direct, m.i32(0)];
        let d1 = m.call(b0, getdim, args_d1);

        // 2. createHandleFromHeap -> annotateHandle -> getDimensions (must keep nonUniform=true)
        let args_h2 = vec![m.i32(218), m.i32(8), m.bool(false), m.bool(true)];
        let h_ann_raw = m.call(b0, heap, args_h2);
        let props = m.undef(props_ty);
        let args_ann = vec![m.i32(216), h_ann_raw, props];
        let h_ann = m.call(b0, ann, args_ann);
        let args_d2 = vec![m.i32(72), h_ann, m.i32(0)];
        let d2 = m.call(b0, getdim, args_d2);

        // 3. Normal uniform handle NOT feeding getDimensions (must be cleared to nonUniform=false)
        let args_h3 = vec![m.i32(218), m.i32(9), m.bool(false), m.bool(true)];
        let h_normal = m.call(b0, heap, args_h3);
        let _ = m.call(b0, sink, vec![d1, d2, h_normal]);
        m.blocks[b0].term = Some(Term::Ret);

        assert!(m.fold_uniform_wave_reads());

        let nu_of = |v: V| -> Option<(u32, u64)> {
            let V::Inst(id) = v else { return None };
            let Op::Call(_, ref args) = m.insts[id as usize].op else {
                return None;
            };
            m.int_k(args[3])
        };
        assert_eq!(nu_of(h_direct), Some((1, 1)), "direct getDimensions handle must keep nonUniform=true");
        assert_eq!(nu_of(h_ann_raw), Some((1, 1)), "annotated getDimensions handle must keep nonUniform=true");
        assert_eq!(nu_of(h_normal), Some((1, 0)), "normal uniform handle should clear nonUniform to false");
    }

    #[test]
    fn keeps_nonuniform_when_index_is_divergent() {
        let (mut m, b0) = new_fn_module();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let void = m.void();
        let handle_ty = m.named_struct("dx.types.Handle", vec![i32t]);

        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let heap_ty = m.func_ty(handle_ty, vec![i32t, i32t, i1t, i1t]);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![handle_ty]);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let args_lane = vec![m.i32(93), m.i32(0)];
        let lane = m.call(b0, tid, args_lane);
        let args_h = vec![m.i32(218), lane, m.bool(false), m.bool(true)];
        let h = m.call(b0, heap, args_h);
        let _ = m.call(b0, sink, vec![h]);
        m.blocks[b0].term = Some(Term::Ret);

        assert!(!m.fold_uniform_wave_reads());
        let V::Inst(hid) = h else { panic!() };
        let Op::Call(_, ref args) = m.insts[hid as usize].op else {
            panic!()
        };
        assert_eq!(m.int_k(args[3]), Some((1, 1)));
    }
}
