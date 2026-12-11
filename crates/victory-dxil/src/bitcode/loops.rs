//! Dedicated loop exits (`VICTORY_LOOP_EXITS=1`, an experiment).
//!
//! A translated console program leaves nested loops through many early
//! exits to one label (the console jumps with its registers as they are).
//! In SSA form each such label's phis then take a value from every depth
//! (the outer loop's, the middle one's, the inner one's), and the AMD
//! compiler copies them through extra registers instead of coalescing them
//! (RadianceSpatialFilter: ~57 of 136 live VGPRs at its peak were such
//! copies). Here, innermost loop first, the edges by which a loop leaves to
//! a block that is also reached from outside it are routed through one new
//! block of that loop, whose phis merge that loop's values; the target then
//! takes one value per depth.

use super::{Module, Op, Term};
use std::collections::HashSet;

fn succs(t: &Option<Term>) -> Vec<usize> {
    match t {
        Some(Term::Br(b)) => vec![*b],
        Some(Term::CondBr(_, a, b)) => vec![*a, *b],
        _ => vec![],
    }
}

impl Module {
    fn preds_all(&self) -> Vec<Vec<usize>> {
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for (b, bl) in self.blocks.iter().enumerate() {
            for s in succs(&bl.term) {
                preds[s].push(b);
            }
        }
        preds
    }

    /// Immediate dominators (Cooper, Harvey, Kennedy), from block 0;
    /// unreachable blocks get `usize::MAX`.
    fn idoms(&self, preds: &[Vec<usize>]) -> Vec<usize> {
        let nb = self.blocks.len();
        let mut order = Vec::with_capacity(nb);
        let mut seen = vec![false; nb];
        // Iterative post-order.
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(&mut (b, ref mut k)) = stack.last_mut() {
            let ss = succs(&self.blocks[b].term);
            if *k < ss.len() {
                let s = ss[*k];
                *k += 1;
                if !seen[s] {
                    seen[s] = true;
                    stack.push((s, 0));
                }
            } else {
                order.push(b);
                stack.pop();
            }
        }
        let mut po = vec![usize::MAX; nb];
        for (i, &b) in order.iter().enumerate() {
            po[b] = i;
        }
        let mut idom = vec![usize::MAX; nb];
        idom[0] = 0;
        let intersect = |idom: &[usize], mut a: usize, mut b: usize| {
            while a != b {
                while po[a] < po[b] {
                    a = idom[a];
                }
                while po[b] < po[a] {
                    b = idom[b];
                }
            }
            a
        };
        loop {
            let mut changed = false;
            for &b in order.iter().rev() {
                if b == 0 {
                    continue;
                }
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    new = if new == usize::MAX { p } else { intersect(&idom, p, new) };
                }
                if new != idom[b] {
                    idom[b] = new;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        idom
    }

    /// Routes each loop's exits to shared targets through one block of the
    /// loop (see the module notes); the number of blocks added.
    pub fn dedicate_loop_exits(&mut self) -> usize {
        let mut done: HashSet<usize> = HashSet::new();
        let mut count = 0;
        loop {
            let preds = self.preds_all();
            let idom = self.idoms(&preds);
            let dominates = |d: usize, mut b: usize| {
                if idom[b] == usize::MAX {
                    return false;
                }
                loop {
                    if b == d {
                        return true;
                    }
                    if b == 0 {
                        return false;
                    }
                    b = idom[b];
                }
            };
            // Natural loops by header (bodies of all back edges merged).
            let nb = self.blocks.len();
            let mut loops: Vec<(usize, Vec<bool>)> = Vec::new();
            for h in 0..nb {
                if done.contains(&h) {
                    continue;
                }
                let latches: Vec<usize> = preds[h].iter().copied().filter(|&l| dominates(h, l)).collect();
                if latches.is_empty() {
                    continue;
                }
                let mut body = vec![false; nb];
                body[h] = true;
                let mut stack = latches;
                while let Some(b) = stack.pop() {
                    if body[b] {
                        continue;
                    }
                    body[b] = true;
                    stack.extend(preds[b].iter().copied());
                }
                // The loop's exit tails: blocks reached only from it that go on to one
                // block (the forwarding blocks of its early exits, and the exit blocks
                // made for inner loops).
                loop {
                    let mut grew = false;
                    for b in 0..nb {
                        if !body[b]
                            && !preds[b].is_empty()
                            && preds[b].iter().all(|&p| body[p])
                            && succs(&self.blocks[b].term).len() == 1
                            && dominates(h, b)
                        {
                            body[b] = true;
                            grew = true;
                        }
                    }
                    if !grew {
                        break;
                    }
                }
                loops.push((h, body));
            }
            // Innermost first: the smallest body.
            let Some((h, body)) = loops
                .into_iter()
                .min_by_key(|(_, b)| b.iter().filter(|&&x| x).count())
            else {
                break;
            };
            done.insert(h);
            // Targets outside the loop with several edges from it and some from outside.
            let mut targets: Vec<usize> = Vec::new();
            for b in (0..nb).filter(|&b| body[b]) {
                for s in succs(&self.blocks[b].term) {
                    if !body[s] && !targets.contains(&s) {
                        targets.push(s);
                    }
                }
            }
            for x in targets {
                let inside = preds[x].iter().filter(|&&p| body[p]).count();
                let outside = preds[x].len() - inside;
                if inside < 2 || outside == 0 {
                    continue;
                }
                let e = self.new_block();
                // The new block takes the place of x for the loop's edges.
                for b in (0..nb).filter(|&b| body[b]) {
                    let t = match self.blocks[b].term {
                        Some(Term::Br(s)) if s == x => Some(Term::Br(e)),
                        Some(Term::CondBr(c, a, s)) if a == x || s == x => Some(Term::CondBr(
                            c,
                            if a == x { e } else { a },
                            if s == x { e } else { s },
                        )),
                        t => t,
                    };
                    self.blocks[b].term = t;
                }
                let phis = self.blocks[x].phis.clone();
                for p in phis {
                    let Op::Phi(inc) = self.insts[p as usize].op.clone() else { continue };
                    let (mine, rest): (Vec<_>, Vec<_>) = inc.into_iter().partition(|&(_, from)| body[from]);
                    let v = if mine.iter().all(|&(v, _)| v == mine[0].0) {
                        mine[0].0
                    } else {
                        let ty = self.insts[p as usize].ty;
                        let q = self.phi(e, ty);
                        self.set_phi(q, mine);
                        q
                    };
                    let mut inc = rest;
                    inc.push((v, e));
                    self.insts[p as usize].op = Op::Phi(inc);
                }
                self.blocks[e].term = Some(Term::Br(x));
                count += 1;
            }
        }
        count
    }

    /// Empty blocks that only jump on (`VICTORY_SKIP_FORWARD=1`, an
    /// experiment): their predecessors jump straight to where they go, and
    /// the phis there take the value from each predecessor instead. Not where
    /// a predecessor already reaches that block with another value. The number
    /// of edges moved.
    pub fn skip_forwarding_blocks(&mut self) -> usize {
        let mut moved = 0;
        loop {
            let preds = self.preds_all();
            let mut changed = false;
            for f in 1..self.blocks.len() {
                if !self.blocks[f].phis.is_empty() || !self.blocks[f].body.is_empty() {
                    continue;
                }
                let Some(Term::Br(s)) = self.blocks[f].term else { continue };
                if s == f || preds[f].is_empty() {
                    continue;
                }
                let phis = self.blocks[s].phis.clone();
                let from_f = |m: &Module, p: u32| -> Option<super::V> {
                    let Op::Phi(inc) = &m.insts[p as usize].op else { return None };
                    inc.iter().find(|x| x.1 == f).map(|x| x.0)
                };
                let mut ps: Vec<usize> = preds[f].clone();
                ps.sort_unstable();
                ps.dedup();
                for p in ps {
                    // A predecessor already reaching s must bring the same values.
                    let direct = succs(&self.blocks[p].term).contains(&s);
                    if direct {
                        let same = phis.iter().all(|&ph| {
                            let Op::Phi(inc) = &self.insts[ph as usize].op else { return true };
                            let vp = inc.iter().find(|x| x.1 == p).map(|x| x.0);
                            vp == from_f(self, ph)
                        });
                        if !same {
                            continue;
                        }
                    }
                    let t = match self.blocks[p].term {
                        Some(Term::Br(x)) if x == f => Term::Br(s),
                        Some(Term::CondBr(c, a, b)) => {
                            let a2 = if a == f { s } else { a };
                            let b2 = if b == f { s } else { b };
                            if a2 == b2 { Term::Br(a2) } else { Term::CondBr(c, a2, b2) }
                        }
                        _ => continue,
                    };
                    self.blocks[p].term = Some(t);
                    for &ph in &phis {
                        let v = from_f(self, ph);
                        if let Op::Phi(inc) = &mut self.insts[ph as usize].op {
                            if !direct && let Some(v) = v {
                                inc.push((v, p));
                            }
                        }
                    }
                    moved += 1;
                    changed = true;
                }
                // Once nothing jumps to f any more, its phi entries go.
                let still = self.blocks.iter().any(|bl| succs(&bl.term).contains(&f));
                if !still {
                    for &ph in &phis {
                        if let Op::Phi(inc) = &mut self.insts[ph as usize].op {
                            inc.retain(|x| x.1 != f);
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        // Phi entries only for edges from blocks the entry reaches (the
        // writer lays out reachable blocks alone).
        let nb = self.blocks.len();
        let mut reach = vec![false; nb];
        let mut stack = vec![0usize];
        while let Some(b) = stack.pop() {
            if reach[b] {
                continue;
            }
            reach[b] = true;
            stack.extend(succs(&self.blocks[b].term));
        }
        for s in 0..nb {
            if !reach[s] {
                continue;
            }
            let into: Vec<usize> = (0..nb)
                .filter(|&p| reach[p] && succs(&self.blocks[p].term).contains(&s))
                .collect();
            for ph in self.blocks[s].phis.clone() {
                if let Op::Phi(inc) = &mut self.insts[ph as usize].op {
                    inc.retain(|x| into.contains(&x.1));
                }
            }
        }
        moved
    }

    /// Rematerialization (`VICTORY_REMAT=<cost>`, an experiment): a value
    /// made only of constants, pure calls (arithmetic, constant-buffer reads,
    /// handles, inputs) and other such values, at most `max_cost`
    /// instructions in all, is made again in each other block that uses it,
    /// instead of living from its block to there. The originals no longer
    /// used go. Exact (pure computations). The number of uses moved.
    pub fn rematerialize(&mut self, max_cost: usize) -> usize {
        use super::opt::{Effect, effect};
        let effects: Vec<Effect> = self.funcs.iter().map(effect).collect();
        let n = self.insts.len();
        let nb = self.blocks.len();
        let mut block_of = vec![usize::MAX; n];
        for (b, bl) in self.blocks.iter().enumerate() {
            for &i in bl.phis.iter().chain(&bl.body) {
                block_of[i as usize] = b;
            }
        }
        // Cost of making i again (usize::MAX: not possible).
        let mut cost: Vec<Option<usize>> = vec![None; n];
        fn cost_of(
            m: &Module,
            effects: &[Effect],
            block_of: &[usize],
            cost: &mut Vec<Option<usize>>,
            i: usize,
            depth: usize,
        ) -> usize {
            if let Some(c) = cost[i] {
                return c;
            }
            if depth > 32 || block_of[i] == usize::MAX {
                return usize::MAX;
            }
            let inst = &m.insts[i];
            let ok = match &inst.op {
                Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
                Op::Call(f, _) => {
                    matches!(effects[*f as usize], Effect::Pure) || m.pure_reads.contains(&(i as u32))
                }
                _ => false,
            };
            let mut c = if ok { 1usize } else { usize::MAX };
            if ok {
                let mut ops = Vec::new();
                super::live::operands_pub(&inst.op, |v| ops.push(v));
                for v in ops {
                    match v {
                        super::V::Inst(j) => {
                            let cj = cost_of(m, effects, block_of, cost, j as usize, depth + 1);
                            c = c.saturating_add(cj);
                        }
                        super::V::Const(_) | super::V::Func(_) => {}
                        super::V::Global(_) => c = usize::MAX,
                    }
                    if c == usize::MAX {
                        break;
                    }
                }
            }
            cost[i] = Some(c);
            c
        }
        for i in 0..n {
            cost_of(self, &effects, &block_of, &mut cost, i, 0);
        }
        let can = |i: u32, cost: &Vec<Option<usize>>| cost[i as usize].is_some_and(|c| c <= max_cost);
        // Clones by (block, original).
        let mut memo: std::collections::HashMap<(usize, u32), super::V> = std::collections::HashMap::new();
        let mut moved = 0usize;
        fn clone_in(
            m: &mut Module,
            memo: &mut std::collections::HashMap<(usize, u32), super::V>,
            out: &mut Vec<u32>,
            b: usize,
            j: u32,
        ) -> super::V {
            if let Some(&v) = memo.get(&(b, j)) {
                return v;
            }
            let mut op = m.insts[j as usize].op.clone();
            let mut ops = Vec::new();
            super::live::operands_pub(&op, |v| ops.push(v));
            let mut repl = std::collections::HashMap::new();
            for v in ops {
                if let super::V::Inst(k) = v {
                    let nv = clone_in(m, memo, out, b, k);
                    repl.insert(k, nv);
                }
            }
            super::live::map_operands_pub(&mut op, |v| match v {
                super::V::Inst(k) => repl.get(&k).copied().unwrap_or(v),
                v => v,
            });
            let ty = m.insts[j as usize].ty;
            let flags = m.insts[j as usize].flags;
            let nv = m.push(b, ty, op);
            let super::V::Inst(ni) = nv else { unreachable!() };
            m.insts[ni as usize].flags = flags;
            // push appended it to b's body; the caller places it.
            m.blocks[b].body.pop();
            out.push(ni);
            memo.insert((b, j), nv);
            nv
        }
        // Body users.
        for b in 0..nb {
            let old = std::mem::take(&mut self.blocks[b].body);
            let mut new = Vec::with_capacity(old.len());
            for &u in &old {
                let mut ops = Vec::new();
                super::live::operands_pub(&self.insts[u as usize].op, |v| ops.push(v));
                let mut repl = std::collections::HashMap::new();
                for v in ops {
                    if let super::V::Inst(j) = v
                        && block_of[j as usize] != b
                        && can(j, &cost)
                    {
                        let nv = clone_in(self, &mut memo, &mut new, b, j);
                        repl.insert(j, nv);
                        moved += 1;
                    }
                }
                if !repl.is_empty() {
                    super::live::map_operands_pub(&mut self.insts[u as usize].op, |v| match v {
                        super::V::Inst(k) => repl.get(&k).copied().unwrap_or(v),
                        v => v,
                    });
                }
                new.push(u);
            }
            // The branch condition.
            if let Some(Term::CondBr(super::V::Inst(j), t, f)) = self.blocks[b].term
                && block_of[j as usize] != b
                && can(j, &cost)
            {
                let nv = clone_in(self, &mut memo, &mut new, b, j);
                self.blocks[b].term = Some(Term::CondBr(nv, t, f));
                moved += 1;
            }
            self.blocks[b].body = new;
        }
        // Phi incomings: made at the end of the predecessor.
        for b in 0..nb {
            for ph in self.blocks[b].phis.clone() {
                let Op::Phi(inc) = self.insts[ph as usize].op.clone() else { continue };
                let mut inc2 = inc.clone();
                for e in inc2.iter_mut() {
                    if let super::V::Inst(j) = e.0
                        && block_of[j as usize] != e.1
                        && can(j, &cost)
                    {
                        let p = e.1;
                        let mut out = Vec::new();
                        let nv = clone_in(self, &mut memo, &mut out, p, j);
                        self.blocks[p].body.extend(out);
                        e.0 = nv;
                        moved += 1;
                    }
                }
                self.insts[ph as usize].op = Op::Phi(inc2);
            }
        }
        // Originals no longer used.
        loop {
            let mut used = vec![false; self.insts.len()];
            for bl in &self.blocks {
                for &i in bl.phis.iter().chain(&bl.body) {
                    super::live::operands_pub(&self.insts[i as usize].op, |v| {
                        if let super::V::Inst(j) = v {
                            used[j as usize] = true;
                        }
                    });
                }
                if let Some(Term::CondBr(super::V::Inst(j), ..)) = bl.term {
                    used[j as usize] = true;
                }
            }
            let mut removed = false;
            for b in 0..nb {
                let before = self.blocks[b].body.len();
                let keep: Vec<u32> = self.blocks[b]
                    .body
                    .iter()
                    .copied()
                    .filter(|&i| {
                        used[i as usize]
                            || !(i as usize) .lt(&cost.len())
                            || cost[i as usize].is_none_or(|c| c == usize::MAX)
                    })
                    .collect();
                if keep.len() != before {
                    removed = true;
                    self.blocks[b].body = keep;
                }
            }
            if !removed {
                break;
            }
        }
        moved
    }
}
