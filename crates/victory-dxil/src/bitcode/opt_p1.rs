//! Priority 1 bit-exact DXIL optimization passes (opt-in via `VICTORY_OPT_P1=1`).
//!
//! Adapted for `victory-dxil` from exact lane-local SSA identities:
//! - `remove_guarded_selects` + `narrow_guarded_selects` + `simplify_select_trees`
//! - `retype_float_joins`
//! - `narrow_raw_loads`
//! - `simplify_cfg` + `merge_linear_blocks`

use std::collections::HashSet;

use super::opt::{Effect, effect, map_operands, resolve};
use super::{Bin, Block, Cast, Const, Func, Inst, MdDef, Module, Op, Term, Ty, TypeDef, V, for_each_operand, successors};

/// `VICTORY_OPT_P1=1`: enables Priority 1 bit-exact compiler passes
/// (guarded select narrowing, float-join retyping, trailing rawBufferLoad
/// narrowing, CFG simplification, and `v_cmp_class_f32` -> `isSpecialFloat`).
pub fn opt_p1() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        victory_core::env::var_os("VICTORY_OPT_P1").is_some_and(|v| v == "1")
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Demand {
    #[default]
    Unused,
    When(V, bool),
    Always,
}

impl Demand {
    fn record(self, demands: &mut [Self], operand: V) {
        if let V::Inst(i) = operand {
            let previous = &mut demands[i as usize];
            if *previous == Self::Unused {
                *previous = self;
            } else if *previous != self && self != Self::Unused {
                *previous = Self::Always;
            }
        }
    }
}

impl Module {
    fn p1_op_of(&self, v: V) -> Option<&Op> {
        match v {
            V::Inst(i) => Some(&self.insts[i as usize].op),
            _ => None,
        }
    }

    fn p1_undef_value(&self, v: V) -> bool {
        matches!(v, V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef))
    }

    fn p1_rewrite_values(&mut self, repl: &[Option<V>]) {
        if repl.is_empty() || !repl.iter().any(Option::is_some) {
            return;
        }
        let res = |v: V| resolve(repl, v);
        for blk in &mut self.blocks {
            for &id in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut self.insts[id as usize].op, res);
            }
            if let Some(Term::CondBr(c, _, _)) = &mut blk.term {
                *c = res(*c);
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = res(*v);
            }
        }
    }

    fn p1_fold_bitcast(&mut self, v: V, to: Ty) -> Option<V> {
        let from = self.type_of(v);
        if from == to {
            return Some(v);
        }
        if let Some(&Op::Cast(Cast::Bitcast, x)) = self.p1_op_of(v)
            && self.type_of(x) == to
        {
            return Some(x);
        }
        let V::Const(c) = v else { return None };
        match self.consts[c as usize].1 {
            Const::Int(bits)
                if self.types[to.0 as usize] == TypeDef::Float
                    && self.int_bits(from) == Some(32) =>
            {
                Some(self.f32(bits as u32))
            }
            Const::Float(bits) if self.int_bits(to) == Some(32) => {
                Some(self.int_const(to, i64::from(bits as i32)))
            }
            _ => None,
        }
    }

    fn p1_raw_read_args(&self, v: V) -> Option<(u32, &[V], u32)> {
        let Op::Call(f, args) = self.p1_op_of(v)? else {
            return None;
        };
        if !matches!(
            self.funcs[*f as usize].name.as_str(),
            "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32"
        ) {
            return None;
        }
        let [_, _, at, element, mask, align] = args[..] else {
            return None;
        };
        if !self.p1_undef_value(element)
            || self.p1_undef_value(at)
            || !self
                .int_k(align)
                .is_some_and(|(bits, k)| bits == 32 && k >= 4)
        {
            return None;
        }
        let width = match self.int_k(mask) {
            Some((8, 1)) => 1,
            Some((8, 3)) => 2,
            Some((8, 7)) => 3,
            Some((8, 15)) => 4,
            _ => return None,
        };
        Some((*f, args, width))
    }

    /// Operations whose output depends only on the operands of this lane.
    fn p1_propagates_demand(&self, op: &Op) -> bool {
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) => true,
            Op::Call(f, args) => {
                let Some(name) = self.funcs[*f as usize].name.strip_prefix("dx.op.") else {
                    return false;
                };
                match name.split('.').next().unwrap_or("") {
                    "unary" => args
                        .first()
                        .and_then(|&v| self.int_value(v))
                        .is_some_and(|code| matches!(code, 6..=29)),
                    "binary"
                    | "tertiary"
                    | "unaryBits"
                    | "isSpecialFloat"
                    | "legacyF16ToF32"
                    | "legacyF32ToF16" => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Backward Demand-lattice pass eliminating redundant inner `Select(guard, t, f)`
    /// even through multi-use lane-local ALU chains when all uses share the same guard.
    pub(super) fn remove_guarded_selects(&mut self) -> bool {
        let tree = self.dominator_tree();
        let effects = self.effects();
        let mut demands = vec![Demand::Unused; self.insts.len()];
        let mut repl = vec![None; self.insts.len()];
        for &b in &tree.order {
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term {
                Demand::Always.record(&mut demands, c);
            }
            for &p in &self.blocks[b].phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    Demand::Always.record(&mut demands, v);
                });
            }
        }
        let mut changed = false;
        for &b in tree.order.iter().rev() {
            for &i in self.blocks[b].body.iter().rev() {
                let op = &self.insts[i as usize].op;
                let demand = demands[i as usize];
                if demand == Demand::Unused && !self.has_effect(&effects, i) {
                    continue;
                }
                if let Op::Select(c, t, f) = *op {
                    if let Demand::When(guard, holds) = demand
                        && guard == c
                    {
                        let chosen = if holds { t } else { f };
                        demand.record(&mut demands, chosen);
                        repl[i as usize] = Some(chosen);
                        changed = true;
                    } else {
                        Demand::Always.record(&mut demands, c);
                        Demand::When(c, true).record(&mut demands, t);
                        Demand::When(c, false).record(&mut demands, f);
                    }
                } else {
                    let operands = if self.p1_propagates_demand(op) {
                        demand
                    } else {
                        Demand::Always
                    };
                    for_each_operand(op, |v| operands.record(&mut demands, v));
                }
            }
        }
        if changed {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.p1_rewrite_values(&repl);
        }
        changed
    }

    /// Single-use backward walk over pure passthrough chains inside each arm of a
    /// `Select(cond, t, f)`, collapsing inner selects sharing the same `cond`.
    pub(super) fn narrow_guarded_selects(&mut self) -> bool {
        let reached = self.reached();
        let mut uses = vec![0u32; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                uses[u as usize] += 1;
            }
        }
        let is_safe_passthrough = |id: u32, insts: &[Inst], funcs: &[Func]| -> bool {
            let eff = match &insts[id as usize].op {
                Op::Call(f, _) => effect(&funcs[*f as usize]),
                _ => Effect::Pure,
            };
            if eff != Effect::Pure {
                return false;
            }
            matches!(
                insts[id as usize].op,
                Op::Bin(b, ..) if !matches!(b, Bin::SDiv | Bin::UDiv | Bin::URem)
            ) || matches!(
                insts[id as usize].op,
                Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Select(..)
            )
        };
        let mut dead_q = Vec::new();
        let drop_dead_uses = |dead_q: &mut Vec<u32>,
                              uses: &mut [u32],
                              insts: &[Inst],
                              funcs: &[Func]| {
            while let Some(d) = dead_q.pop() {
                let is_pure = match &insts[d as usize].op {
                    Op::Call(f, _) => effect(&funcs[*f as usize]) == Effect::Pure,
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
                    _ => true,
                };
                if !is_pure {
                    continue;
                }
                for_each_operand(&insts[d as usize].op, |v| {
                    if let V::Inst(op) = v
                        && uses[op as usize] > 0
                    {
                        uses[op as usize] -= 1;
                        if uses[op as usize] == 0 {
                            dead_q.push(op);
                        }
                    }
                });
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in blk.phis.iter().chain(&blk.body) {
                if uses[id as usize] == 0 {
                    dead_q.push(id);
                }
            }
        }
        drop_dead_uses(&mut dead_q, &mut uses, &self.insts, &self.funcs);

        let mut changed = false;
        let block_count = self.blocks.len();
        for b in (0..block_count).rev() {
            if !reached[b] {
                continue;
            }
            for idx in (0..self.blocks[b].body.len()).rev() {
                let s_id = self.blocks[b].body[idx];
                if uses[s_id as usize] == 0 {
                    continue;
                }
                let Op::Select(cond, t, f) = self.insts[s_id as usize].op else {
                    continue;
                };
                let mut stack = vec![(t, true), (f, false)];
                let mut seen = HashSet::new();
                while let Some((val, want)) = stack.pop() {
                    let V::Inst(u) = val else {
                        continue;
                    };
                    if uses[u as usize] != 1
                        || !seen.insert(u)
                        || !is_safe_passthrough(u, &self.insts, &self.funcs)
                    {
                        continue;
                    }
                    let mut op = self.insts[u as usize].op.clone();
                    let mut local_changed = false;
                    let mut next = Vec::new();
                    map_operands(&mut op, |v| {
                        if let V::Inst(s2) = v
                            && let Op::Select(c2, t2, f2) = self.insts[s2 as usize].op
                            && c2 == cond
                        {
                            let chosen = if want { t2 } else { f2 };
                            if chosen != v {
                                if uses[s2 as usize] > 0 {
                                    uses[s2 as usize] -= 1;
                                    if uses[s2 as usize] == 0 {
                                        dead_q.push(s2);
                                    }
                                }
                                if let V::Inst(cn) = chosen {
                                    uses[cn as usize] += 1;
                                }
                                drop_dead_uses(&mut dead_q, &mut uses, &self.insts, &self.funcs);
                                local_changed = true;
                                next.push(chosen);
                                return chosen;
                            }
                        }
                        next.push(v);
                        v
                    });
                    if local_changed {
                        self.insts[u as usize].op = op;
                        changed = true;
                    }
                    for nv in next {
                        stack.push((nv, want));
                    }
                }
            }
        }
        changed
    }

    /// 4-round pass collapsing nested selects and factoring shared outer ops.
    pub(super) fn simplify_select_trees(&mut self) -> bool {
        let mut any_changed = false;
        let i1_ty = self.int(1);
        for _ in 0..4 {
            let reached = self.reached();
            let mut uses = vec![0u32; self.insts.len()];
            for (b, blk) in self.blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &id in blk.phis.iter().chain(&blk.body) {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v {
                            uses[u as usize] += 1;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                    uses[u as usize] += 1;
                }
            }
            let mut round_changed = false;
            let num_blocks = self.blocks.len();
            for b in 0..num_blocks {
                if !reached[b] || self.blocks[b].body.is_empty() {
                    continue;
                }
                let old_body = std::mem::take(&mut self.blocks[b].body);
                let mut new_body = Vec::with_capacity(old_body.len());
                for i in old_body {
                    let ty = self.insts[i as usize].ty;
                    if let Op::Select(c, t, f) = self.insts[i as usize].op {
                        // 1. `select(c1, select(c2, a, b), b)` -> `select(c1 & c2, a, b)`
                        if let V::Inst(ti) = t
                            && uses[ti as usize] == 1
                            && let Op::Select(c2, a, b_arm) = self.insts[ti as usize].op
                            && b_arm == f
                        {
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::And, c, c2),
                                flags: 0,
                            });
                            self.origins.push((0, "opt_p1"));
                            uses.push(1);
                            uses[ti as usize] = 0;
                            self.insts[i as usize].op = Op::Select(V::Inst(m_id), a, f);
                            new_body.push(m_id);
                            new_body.push(i);
                            round_changed = true;
                            continue;
                        }
                        // 2. `select(c1, a, select(c2, a, b))` -> `select(c1 | c2, a, b)`
                        if let V::Inst(fi) = f
                            && uses[fi as usize] == 1
                            && let Op::Select(c2, a, b_arm) = self.insts[fi as usize].op
                            && a == t
                        {
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::Or, c, c2),
                                flags: 0,
                            });
                            self.origins.push((0, "opt_p1"));
                            uses.push(1);
                            uses[fi as usize] = 0;
                            self.insts[i as usize].op = Op::Select(V::Inst(m_id), t, b_arm);
                            new_body.push(m_id);
                            new_body.push(i);
                            round_changed = true;
                            continue;
                        }
                        // 3. `select(c1, or(c2, x), x)` (i1) -> `or(c1 & c2, x)`
                        if ty == i1_ty
                            && let V::Inst(ti) = t
                            && uses[ti as usize] == 1
                            && let Op::Bin(Bin::Or, oa, ob) = self.insts[ti as usize].op
                            && (oa == f || ob == f)
                        {
                            let c2 = if oa == f { ob } else { oa };
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::And, c, c2),
                                flags: 0,
                            });
                            self.origins.push((0, "opt_p1"));
                            uses.push(1);
                            uses[ti as usize] = 0;
                            self.insts[i as usize].op = Op::Bin(Bin::Or, V::Inst(m_id), f);
                            new_body.push(m_id);
                            new_body.push(i);
                            round_changed = true;
                            continue;
                        }
                        // 4. Factor identical outer select/and/or out of both arms
                        if let (V::Inst(ti), V::Inst(fi)) = (t, f)
                            && ti != fi
                            && (uses[ti as usize] == 1 || uses[fi as usize] == 1)
                        {
                            let factored = match (
                                self.insts[ti as usize].op.clone(),
                                self.insts[fi as usize].op.clone(),
                            ) {
                                (Op::Select(d1, a1, b1), Op::Select(d2, a2, b2)) if d1 == d2 => {
                                    if a1 == a2 {
                                        Some((Op::Select(c, b1, b2), true, d1, a1))
                                    } else if b1 == b2 {
                                        Some((Op::Select(c, a1, a2), false, d1, b1))
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            };
                            if let Some((inner_op, shared_true, d1, k)) = factored {
                                let s_id = self.insts.len() as u32;
                                self.insts.push(Inst { ty, op: inner_op, flags: 0 });
                                self.origins.push((0, "opt_p1"));
                                uses.push(1);
                                uses[ti as usize] = uses[ti as usize].saturating_sub(1);
                                uses[fi as usize] = uses[fi as usize].saturating_sub(1);
                                self.insts[i as usize].op = if shared_true {
                                    Op::Select(d1, k, V::Inst(s_id))
                                } else {
                                    Op::Select(d1, V::Inst(s_id), k)
                                };
                                new_body.push(s_id);
                                new_body.push(i);
                                round_changed = true;
                                continue;
                            }
                            if self.int_bits(ty).is_some()
                                && let (Op::Bin(bop1, a1, b1), Op::Bin(bop2, a2, b2)) = (
                                    self.insts[ti as usize].op.clone(),
                                    self.insts[fi as usize].op.clone(),
                                )
                                && bop1 == bop2
                                && matches!(bop1, Bin::And | Bin::Or)
                            {
                                let shared = if a1 == a2 {
                                    Some((a1, b1, b2))
                                } else if a1 == b2 {
                                    Some((a1, b1, a2))
                                } else if b1 == a2 {
                                    Some((b1, a1, b2))
                                } else if b1 == b2 {
                                    Some((b1, a1, a2))
                                } else {
                                    None
                                };
                                if let Some((k, o1, o2)) = shared {
                                    let s_id = self.insts.len() as u32;
                                    self.insts.push(Inst {
                                        ty,
                                        op: Op::Select(c, o1, o2),
                                        flags: 0,
                                    });
                                    self.origins.push((0, "opt_p1"));
                                    uses.push(1);
                                    uses[ti as usize] = uses[ti as usize].saturating_sub(1);
                                    uses[fi as usize] = uses[fi as usize].saturating_sub(1);
                                    self.insts[i as usize].op = Op::Bin(bop1, k, V::Inst(s_id));
                                    new_body.push(s_id);
                                    new_body.push(i);
                                    round_changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                    new_body.push(i);
                }
                self.blocks[b].body = new_body;
            }
            if !round_changed {
                break;
            }
            any_changed = true;
        }
        any_changed
    }

    /// Retypes connected components of `i32` `Phi`/`Select` instructions to `f32`
    /// when all inputs are float bits (or constants/undef) and all external uses
    /// bitcast back to `f32`.
    pub(super) fn retype_float_joins(&mut self) {
        let (float, i32t) = (self.float(), self.int(32));
        let reached = self.reached();
        let instructions = || {
            self.blocks
                .iter()
                .enumerate()
                .filter(|&(b, _)| reached[b])
                .flat_map(|(_, blk)| blk.phis.iter().chain(&blk.body).copied())
        };
        let joins: Vec<_> = instructions()
            .filter(|&i| {
                let inst = &self.insts[i as usize];
                inst.ty == i32t && matches!(inst.op, Op::Phi(_) | Op::Select(..))
            })
            .collect();
        if joins.is_empty() {
            return;
        }
        let mut index = vec![None; self.insts.len()];
        for (n, &i) in joins.iter().enumerate() {
            index[i as usize] = Some(n);
        }
        let join_index = |v: V| match v {
            V::Inst(i) => index[i as usize],
            _ => None,
        };
        let mut neighbors = vec![Vec::new(); joins.len()];
        let mut blocked = vec![false; joins.len()];
        for (n, &i) in joins.iter().enumerate() {
            let mut input = |v| {
                if let Some(m) = join_index(v) {
                    if n != m {
                        neighbors[n].push(m);
                        neighbors[m].push(n);
                    }
                } else if !matches!(v, V::Const(_))
                    && !matches!(self.p1_op_of(v), Some(&Op::Cast(Cast::Bitcast, f))
                        if self.type_of(f) == float)
                {
                    blocked[n] = true;
                }
            };
            match &self.insts[i as usize].op {
                Op::Phi(incoming) => incoming.iter().for_each(|&(v, _)| input(v)),
                &Op::Select(_, a, b) => {
                    input(a);
                    input(b);
                }
                _ => unreachable!(),
            }
        }
        let mut casts = Vec::new();
        let mut block_use = |v| {
            if let Some(n) = join_index(v) {
                blocked[n] = true;
            }
        };
        for i in instructions() {
            let inst = &self.insts[i as usize];
            if let Op::Cast(Cast::Bitcast, v) = inst.op
                && inst.ty == float
                && let Some(n) = join_index(v)
            {
                casts.push((i, n));
            } else if index[i as usize].is_none() {
                for_each_operand(&inst.op, &mut block_use);
            }
        }
        for (b, blk) in self.blocks.iter().enumerate() {
            if reached[b]
                && let Some(Term::CondBr(c, ..)) = blk.term
            {
                block_use(c);
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                block_use(v);
            }
        }
        let mut seen = vec![false; joins.len()];
        let mut convert = vec![false; joins.len()];
        let mut repl = vec![None; self.insts.len()];
        for (cast, n) in casts {
            if !seen[n] {
                let mut component = vec![n];
                seen[n] = true;
                let mut cursor = 0;
                while let Some(&m) = component.get(cursor) {
                    cursor += 1;
                    for &next in &neighbors[m] {
                        if !seen[next] {
                            seen[next] = true;
                            component.push(next);
                        }
                    }
                }
                if component.iter().all(|&m| !blocked[m]) {
                    for m in component {
                        convert[m] = true;
                    }
                }
            }
            if convert[n] {
                repl[cast as usize] = Some(V::Inst(joins[n]));
            }
        }
        for (n, &i) in joins.iter().enumerate() {
            if !convert[n] {
                continue;
            }
            let mut op = self.insts[i as usize].op.clone();
            let mut input = |v: V| {
                if join_index(v).is_some() {
                    v
                } else if self.p1_undef_value(v) {
                    self.undef(float)
                } else {
                    self.p1_fold_bitcast(v, float).expect("proved float bits")
                }
            };
            match &mut op {
                Op::Phi(incoming) => incoming.iter_mut().for_each(|(v, _)| *v = input(*v)),
                Op::Select(_, a, b) => {
                    *a = input(*a);
                    *b = input(*b);
                }
                _ => unreachable!(),
            }
            self.insts[i as usize] = Inst { ty: float, op, flags: 0 };
        }
        self.p1_rewrite_values(&repl);
    }

    /// Trims unused trailing components from wide `dx.op.rawBufferLoad.{f32,i32}`
    /// calls (`mask` in `{3, 7, 15}`), never shifting the starting byte offset.
    pub(super) fn narrow_raw_loads(&mut self) {
        let reached = self.reached();
        let mut used_lanes = vec![0u8; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(src) = v {
                        used_lanes[src as usize] = 0xFF;
                    }
                });
            }
            for &id in &blk.body {
                if let Op::Extract(V::Inst(src), lane) = self.insts[id as usize].op {
                    if lane <= 3 {
                        if used_lanes[src as usize] != 0xFF {
                            used_lanes[src as usize] |= 1u8 << lane;
                        }
                    } else {
                        used_lanes[src as usize] = 0xFF;
                    }
                    continue;
                }
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v {
                        used_lanes[src as usize] = 0xFF;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(src), _, _)) = blk.term {
                used_lanes[src as usize] = 0xFF;
            }
        }
        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            for pos in 0..self.blocks[b].body.len() {
                let id = self.blocks[b].body[pos];
                let lanes = used_lanes[id as usize];
                if lanes == 0 || lanes == 0xFF {
                    continue;
                }
                let Some((_, _, orig_w)) = self.p1_raw_read_args(V::Inst(id)) else {
                    continue;
                };
                let max_lane = 31 - u32::from(lanes).leading_zeros();
                if max_lane + 1 < orig_w {
                    let new_mask = self.i8(((1u32 << (max_lane + 1)) - 1) as u8);
                    if let Op::Call(_, ref mut mut_args) = self.insts[id as usize].op {
                        mut_args[4] = new_mask;
                    }
                }
            }
        }
    }

    /// Merges single-predecessor unconditional fallthrough blocks (`a -> b`).
    pub(super) fn merge_linear_blocks(&mut self) {
        if self.blocks.len() < 2 {
            return;
        }
        let reached = self.reached();
        let mut incoming_edges = vec![0usize; self.blocks.len()];
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &to in successors(block.term).iter() {
                incoming_edges[to] += 1;
            }
        }
        let mut repl = vec![None; self.insts.len()];
        for b in (0..self.blocks.len()).filter(|&b| reached[b]) {
            while let Some(Term::Br(to)) = self.blocks[b].term {
                if to == 0 || to == b || incoming_edges[to] != 1 {
                    break;
                }
                // Check that phis in `to` only refer to `b` cleanly.
                let mut ok = true;
                for &i in &self.blocks[to].phis {
                    if let Op::Phi(incoming) = &self.insts[i as usize].op {
                        if incoming.len() != 1 || incoming[0].1 != b {
                            ok = false;
                            break;
                        }
                    } else {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
                let next = std::mem::take(&mut self.blocks[to]);
                for i in next.phis {
                    let Op::Phi(incoming) = &self.insts[i as usize].op else {
                        unreachable!()
                    };
                    repl[i as usize] = Some(incoming[0].0);
                }
                self.blocks[b].body.extend(next.body);
                self.blocks[b].term = next.term;
                for &succ in successors(next.term).iter() {
                    for &i in &self.blocks[succ].phis {
                        let Op::Phi(incoming) = &mut self.insts[i as usize].op else {
                            unreachable!()
                        };
                        for (_, from) in incoming {
                            if *from == to {
                                *from = b;
                            }
                        }
                    }
                }
            }
        }
        if repl.iter().any(Option::is_some) {
            self.p1_rewrite_values(&repl);
        }
    }

    /// Simplifies the CFG in place: folds `CondBr(_, t, t) -> Br(t)`, coalesces
    /// single-predecessor unconditional chains (`a -> b`), and threads empty
    /// phi-free trampolines into phi-free targets.
    pub(super) fn simplify_cfg(&mut self) -> bool {
        let n = self.blocks.len();
        if n <= 1 {
            return false;
        }
        let mut reached = self.reached();
        let mut pred_count = vec![0usize; n];
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            for &s in successors(self.blocks[b].term).iter() {
                pred_count[s] += 1;
            }
        }
        let resolve_opt = |repl: &[Option<V>], v: V| -> V {
            if repl.is_empty() { v } else { resolve(repl, v) }
        };
        let mut repl: Vec<Option<V>> = Vec::new();
        let mut phi_marks = vec![0u32; self.insts.len()];
        let mut phi_gen = 0u32;
        let mut any_changed = false;
        let mut any_phi_replaced = false;

        loop {
            let mut round = false;

            // 1. Fold `CondBr(_, t, t)` -> `Br(t)`.
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                let Some(Term::CondBr(_, t, f)) = self.blocks[b].term else {
                    continue;
                };
                if t != f {
                    continue;
                }
                let mut can_fold = true;
                for &p in &self.blocks[t].phis {
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        can_fold = false;
                        break;
                    };
                    let mut vals = incoming
                        .iter()
                        .filter(|&&(_, from)| from == b)
                        .map(|&(v, _)| resolve_opt(&repl, v));
                    if let Some(first) = vals.next()
                        && !vals.all(|v| v == first)
                    {
                        can_fold = false;
                        break;
                    }
                }
                if !can_fold {
                    continue;
                }
                for &p in &self.blocks[t].phis {
                    if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                        let mut kept_one = false;
                        incoming.retain(|&(_, from)| {
                            if from == b {
                                if kept_one {
                                    return false;
                                }
                                kept_one = true;
                            }
                            true
                        });
                    }
                }
                self.blocks[b].term = Some(Term::Br(t));
                pred_count[t] -= 1;
                round = true;
                any_changed = true;
            }

            // 2. Coalesce single-predecessor unconditional fallthrough `a -> b`.
            for a in 0..n {
                if !reached[a] {
                    continue;
                }
                while let Some(Term::Br(b)) = self.blocks[a].term {
                    if b == 0 || b == a || pred_count[b] != 1 {
                        break;
                    }
                    let mut phi_vals: Vec<(u32, V)> = Vec::new();
                    let mut ok = true;
                    if !self.blocks[b].phis.is_empty() {
                        phi_gen += 1;
                        for &pid in &self.blocks[b].phis {
                            phi_marks[pid as usize] = phi_gen;
                        }
                    }
                    for &p in &self.blocks[b].phis {
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            ok = false;
                            break;
                        };
                        let mut from_a = incoming
                            .iter()
                            .filter(|&&(_, from)| from == a)
                            .map(|&(v, _)| resolve_opt(&repl, v));
                        let Some(first) = from_a.next() else {
                            ok = false;
                            break;
                        };
                        if !from_a.all(|v| v == first) {
                            ok = false;
                            break;
                        }
                        if let V::Inst(id) = first
                            && phi_marks[id as usize] == phi_gen
                        {
                            ok = false;
                            break;
                        }
                        phi_vals.push((p, first));
                    }
                    if !ok {
                        break;
                    }
                    if !phi_vals.is_empty() && repl.is_empty() {
                        repl.resize(self.insts.len(), None);
                    }
                    for (p, v) in phi_vals {
                        repl[p as usize] = Some(v);
                        any_phi_replaced = true;
                    }
                    let b_body = std::mem::take(&mut self.blocks[b].body);
                    let b_term = self.blocks[b].term.take();
                    self.blocks[b].phis.clear();
                    self.blocks[a].body.extend(b_body);
                    self.blocks[a].term = b_term;
                    reached[b] = false;
                    pred_count[b] = 0;

                    let succs = successors(b_term);
                    for (idx, &s) in succs.iter().enumerate() {
                        if succs[..idx].contains(&s) {
                            continue;
                        }
                        for &q in &self.blocks[s].phis {
                            if let Op::Phi(incoming) = &mut self.insts[q as usize].op {
                                for (_, from) in incoming.iter_mut() {
                                    if *from == b {
                                        *from = a;
                                    }
                                }
                            }
                        }
                    }
                    round = true;
                    any_changed = true;
                }
            }

            // 3. Thread jumps through empty phi-free trampolines.
            let mut thread_next = vec![None; n];
            for e in 1..n {
                if reached[e]
                    && self.blocks[e].phis.is_empty()
                    && self.blocks[e].body.is_empty()
                    && let Some(Term::Br(t)) = self.blocks[e].term
                    && t != 0
                    && t != e
                    && self.blocks[t].phis.is_empty()
                {
                    thread_next[e] = Some(t);
                }
            }
            let mut state = vec![0u8; n];
            state[0] = 2;
            let mut dest: Vec<usize> = (0..n).collect();
            let mut stack: Vec<usize> = Vec::new();
            for start in 1..n {
                if state[start] != 0 || thread_next[start].is_none() {
                    state[start] = 2;
                    continue;
                }
                stack.clear();
                let mut cur = start;
                let final_dest = loop {
                    if state[cur] == 2 {
                        break dest[cur];
                    }
                    if state[cur] == 1 {
                        let cyc_start =
                            stack.iter().position(|&b| b == cur).expect("cycle node on stack");
                        let rep = stack[cyc_start..]
                            .iter()
                            .copied()
                            .min_by_key(|&b| (pred_count[b] <= 1, b))
                            .expect("non-empty cycle");
                        if let Some(old_next) = thread_next[rep].take() {
                            self.blocks[rep].term = Some(Term::Br(rep));
                            pred_count[old_next] -= 1;
                            pred_count[rep] += 1;
                            round = true;
                            any_changed = true;
                        }
                        break rep;
                    }
                    if let Some(nxt) = thread_next[cur] {
                        state[cur] = 1;
                        stack.push(cur);
                        cur = nxt;
                    } else {
                        state[cur] = 2;
                        dest[cur] = cur;
                        break cur;
                    }
                };
                for b in stack.drain(..) {
                    state[b] = 2;
                    dest[b] = final_dest;
                }
            }

            let can_single_thread = |arm: usize, target: usize, pred_count: &[usize]| -> bool {
                if arm == target || !reached[target] || pred_count[target] != 1 {
                    return false;
                }
                let mut cur = arm;
                let mut steps = 0usize;
                while cur != target {
                    if pred_count[cur] != 1 || steps >= n {
                        return false;
                    }
                    let Some(nxt) = thread_next[cur] else {
                        return false;
                    };
                    cur = nxt;
                    steps += 1;
                }
                true
            };

            for p in 0..n {
                if !reached[p] || thread_next[p].is_some() {
                    continue;
                }
                match self.blocks[p].term {
                    Some(Term::Br(dst)) => {
                        let ta = dest[dst];
                        if ta != dst {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[dst] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        }
                    }
                    Some(Term::CondBr(c, a, b)) => {
                        let (ta, tb) = (dest[a], dest[b]);
                        if ta == tb && self.blocks[ta].phis.is_empty() {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[a] -= 1;
                            pred_count[b] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        } else if ta != tb {
                            let mut na = a;
                            let mut nb = b;
                            let mut term_changed = false;
                            if a != ta && can_single_thread(a, ta, &pred_count) {
                                na = ta;
                                pred_count[a] -= 1;
                                pred_count[ta] += 1;
                                term_changed = true;
                            }
                            if b != tb && can_single_thread(b, tb, &pred_count) {
                                nb = tb;
                                pred_count[b] -= 1;
                                pred_count[tb] += 1;
                                term_changed = true;
                            }
                            if term_changed {
                                self.blocks[p].term = Some(Term::CondBr(c, na, nb));
                                round = true;
                                any_changed = true;
                            }
                        }
                    }
                    _ => {}
                }
            }

            let reap_dead_trampolines = |blocks: &mut [Block],
                                         reached: &mut [bool],
                                         pred_count: &mut [usize],
                                         thread_next: &[Option<usize>],
                                         round: &mut bool,
                                         any_changed: &mut bool| {
                let mut dead_q = Vec::new();
                for e in 1..n {
                    if reached[e] && pred_count[e] == 0 && thread_next[e].is_some() {
                        dead_q.push(e);
                    }
                }
                let mut qi = 0;
                while qi < dead_q.len() {
                    let e = dead_q[qi];
                    qi += 1;
                    if !reached[e] {
                        continue;
                    }
                    if let Some(Term::Br(nxt)) = blocks[e].term {
                        reached[e] = false;
                        blocks[e].term = None;
                        pred_count[nxt] -= 1;
                        if reached[nxt] && pred_count[nxt] == 0 && thread_next[nxt].is_some() {
                            dead_q.push(nxt);
                        }
                        *round = true;
                        *any_changed = true;
                    }
                }
            };
            reap_dead_trampolines(
                &mut self.blocks,
                &mut reached,
                &mut pred_count,
                &thread_next,
                &mut round,
                &mut any_changed,
            );

            if !round {
                break;
            }
        }

        if any_phi_replaced {
            self.p1_rewrite_values(&repl);
        }
        any_changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitcode::{Attr, pred};

    fn new_fn_module() -> (Module, usize) {
        let mut m = Module::default();
        let void = m.void();
        let entry = m.func_ty(void, vec![]);
        let _ = m.function("main", entry, None, true);
        let b0 = m.new_block();
        (m, b0)
    }

    #[test]
    fn remove_and_narrow_guarded_selects_collapse_nested_same_guard() {
        let (mut m, b0) = new_fn_module();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let void = m.void();
        let sink_ty = m.func_ty(void, vec![i32t]);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);
        let src_ty = m.func_ty(i32t, vec![]);
        let src = m.function("dx.op.src", src_ty, Some(Attr::ReadOnly), false);
        let s0 = m.call(b0, src, vec![]);
        let z = m.i32(0);
        let g = m.cmp(b0, pred::NE, s0, z);
        let a = m.call(b0, src, vec![]);
        let b = m.call(b0, src, vec![]);
        let inner = m.select(b0, g, a, b);
        let one = m.i32(1);
        let sum = m.bin(b0, Bin::Add, inner, one);
        let outer = m.select(b0, g, sum, b);
        let _ = m.call(b0, sink, vec![outer]);
        m.blocks[b0].term = Some(Term::Ret);
        assert_eq!(m.type_of(g), i1t);

        assert!(m.remove_guarded_selects());
        let selects = m.blocks[b0]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects, 1, "inner select with same guard must be eliminated");
    }

    #[test]
    fn simplify_select_trees_merges_conditions() {
        let (mut m, b0) = new_fn_module();
        let i32t = m.int(32);
        let void = m.void();
        let sink_ty = m.func_ty(void, vec![i32t]);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);
        let src_ty = m.func_ty(i32t, vec![]);
        let src = m.function("dx.op.src", src_ty, Some(Attr::ReadOnly), false);
        let s0 = m.call(b0, src, vec![]);
        let z = m.i32(0);
        let c1 = m.cmp(b0, pred::NE, s0, z);
        let s1 = m.call(b0, src, vec![]);
        let one = m.i32(1);
        let c2 = m.cmp(b0, pred::NE, s1, one);
        let a = m.call(b0, src, vec![]);
        let b = m.call(b0, src, vec![]);
        let inner = m.select(b0, c2, a, b);
        let outer = m.select(b0, c1, inner, b);
        let _ = m.call(b0, sink, vec![outer]);
        m.blocks[b0].term = Some(Term::Ret);

        assert!(m.simplify_select_trees());
        let V::Inst(oid) = outer else { panic!() };
        let Op::Select(V::Inst(and_id), oa, ob) = m.insts[oid as usize].op else {
            panic!("expected outer select");
        };
        assert_eq!(oa, a);
        assert_eq!(ob, b);
        assert!(matches!(m.insts[and_id as usize].op, Op::Bin(Bin::And, x, y) if x == c1 && y == c2));
    }

    #[test]
    fn retype_float_joins_eliminates_roundtrip_bitcasts() {
        let (mut m, b0) = new_fn_module();
        let i32t = m.int(32);
        let f32t = m.float();
        let void = m.void();
        let sink_ty = m.func_ty(void, vec![f32t]);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);
        let fsrc_ty = m.func_ty(f32t, vec![]);
        let fsrc = m.function("dx.op.fsrc", fsrc_ty, Some(Attr::ReadOnly), false);
        let isrc_ty = m.func_ty(i32t, vec![]);
        let isrc = m.function("dx.op.isrc", isrc_ty, Some(Attr::ReadOnly), false);
        let s0 = m.call(b0, isrc, vec![]);
        let z = m.i32(0);
        let c = m.cmp(b0, pred::NE, s0, z);
        let fa = m.call(b0, fsrc, vec![]);
        let fb = m.call(b0, fsrc, vec![]);
        let ia = m.cast(b0, Cast::Bitcast, fa, i32t);
        let ib = m.cast(b0, Cast::Bitcast, fb, i32t);
        let sel = m.select(b0, c, ia, ib);
        let back = m.cast(b0, Cast::Bitcast, sel, f32t);
        let _ = m.call(b0, sink, vec![back]);
        m.blocks[b0].term = Some(Term::Ret);

        m.retype_float_joins();
        let V::Inst(sid) = sel else { panic!() };
        assert_eq!(m.insts[sid as usize].ty, f32t);
        assert!(matches!(m.insts[sid as usize].op, Op::Select(_, x, y) if x == fa && y == fb));
    }

    #[test]
    fn narrow_raw_loads_trims_unused_trailing_lanes_only() {
        let (mut m, b0) = new_fn_module();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let void = m.void();
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let load_ty = m.func_ty(res_ret, vec![i32t, i32t, i32t, i32t, i8t, i32t]);
        let load_fn = m.function("dx.op.rawBufferLoad.i32", load_ty, Some(Attr::ReadOnly), false);
        let sink_ty = m.func_ty(void, vec![i32t]);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);
        let undef32 = m.undef(i32t);
        let args = vec![m.i32(139), m.i32(0), m.i32(16), undef32, m.i8(15), m.i32(4)];
        let ld = m.call(b0, load_fn, args);
        // Only lane 1 is used -> mask must narrow from 15 (x4) to 3 (x2), keeping lane 0 untouched!
        let lane1 = m.extract(b0, ld, 1);
        let _ = m.call(b0, sink, vec![lane1]);
        m.blocks[b0].term = Some(Term::Ret);

        m.narrow_raw_loads();
        let V::Inst(lid) = ld else { panic!() };
        let Op::Call(_, ref args) = m.insts[lid as usize].op else {
            panic!()
        };
        assert_eq!(m.int_k(args[4]), Some((8, 3)));
    }

    #[test]
    fn simplify_cfg_merges_trampoline_and_linear_chain() {
        let (mut m, b0) = new_fn_module();
        let b1 = m.new_block();
        let b2 = m.new_block();
        m.blocks[b0].term = Some(Term::Br(b1));
        m.blocks[b1].term = Some(Term::Br(b2));
        m.blocks[b2].term = Some(Term::Ret);

        assert!(m.simplify_cfg());
        assert!(matches!(m.blocks[b0].term, Some(Term::Ret)));
    }
}
