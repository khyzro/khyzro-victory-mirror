//! Move constant-buffer rows to an existing loop preheader (Darner #295).
//!
//! The buffer handle must already be available there. A conditional read may
//! execute earlier only when a live read of the same handle has already
//! reached at least that row. Root descriptors can have a shorter bound
//! allocation than their DXIL annotation, and a dynamic handle may be valid
//! only on the branch that uses it.

use std::collections::HashMap;
use std::ops::Range;

use super::{Attr, Module, Op, Term, Tree, V, successors};

impl Module {
    fn constant_row(&self, i: u32) -> Option<(V, u64)> {
        let Op::Call(function, args) = &self.insts[i as usize].op else {
            return None;
        };
        let f = &self.funcs[*function as usize];
        let [opcode, handle @ V::Inst(_), row] = args[..] else {
            return None;
        };
        if f.name != "dx.op.cbufferLoadLegacy.i32"
            || f.attr != Some(Attr::ReadOnly)
            || self.int_k(opcode) != Some((32, 59))
        {
            return None;
        }
        let (32, row) = self.int_k(row)? else {
            return None;
        };
        (row < 4096).then_some((handle, row))
    }

    pub(super) fn hoist_constant_rows(&mut self, live_rows: bool) -> usize {
        if !self.func_ids.contains_key("dx.op.cbufferLoadLegacy.i32") {
            return 0;
        }
        let tree = self.dominator_tree();
        let intervals = tree.intervals();
        let dominates = |a: usize, b: usize| intervals[a].contains(&intervals[b].start);

        let mut location = vec![None; self.insts.len()];
        let mut reads = vec![None; self.insts.len()];
        let mut reads_by_handle = HashMap::<V, Vec<(usize, u64)>>::new();
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                let id = i as usize;
                location[id] = Some(b);
                if let Some((handle, row)) = self.constant_row(i) {
                    reads[id] = Some((handle, row));
                    reads_by_handle.entry(handle).or_default().push((id, row));
                }
            }
        }
        if reads_by_handle.is_empty() {
            return 0;
        }

        let mut moved = 0;
        let mut member = vec![false; self.blocks.len()];
        // Process inner loops first so a row can move through both preheaders.
        for &head in tree.order.iter().rev() {
            let (back, outside): (Vec<_>, Vec<_>) = tree.preds[head]
                .iter()
                .copied()
                .partition(|&p| dominates(head, p));
            let [pre] = outside[..] else { continue };
            if back.is_empty() || !matches!(self.blocks[pre].term, Some(Term::Br(b)) if b == head) {
                continue;
            }

            let mut body = vec![head];
            member[head] = true;
            let mut pending = back;
            while let Some(b) = pending.pop() {
                if !member[b] {
                    member[b] = true;
                    body.push(b);
                    pending.extend(&tree.preds[b]);
                }
            }

            if body.iter().all(|&b| dominates(head, b)) {
                let frontier: Vec<_> = body
                    .iter()
                    .copied()
                    .filter(|&b| {
                        let successors = successors(self.blocks[b].term);
                        successors.is_empty() || successors.iter().any(|&s| s == head || !member[s])
                    })
                    .collect();
                // Pixel discard can change the lanes reaching a later read.
                let discards = body.iter().any(|&b| {
                    self.blocks[b].body.iter().any(|&i| {
                        matches!(self.insts[i as usize].op, Op::Call(f, _)
                            if self.funcs[f as usize].name == "dx.op.discard")
                    })
                });

                for &b in &body {
                    let guaranteed = !discards && frontier.iter().all(|&exit| dominates(b, exit));
                    let mut kept = std::mem::take(&mut self.blocks[b].body);
                    kept.retain(|&i| {
                        let Some((handle @ V::Inst(binding), row)) = reads[i as usize] else {
                            return true;
                        };
                        if !location[binding as usize].is_some_and(|at| dominates(at, pre)) {
                            return true;
                        }
                        let already_read = live_rows
                            && reads_by_handle[&handle].iter().any(|&(id, prior_row)| {
                                prior_row >= row
                                    && location[id].is_some_and(|at| dominates(at, pre))
                            });
                        if !guaranteed && !already_read {
                            return true;
                        }
                        self.blocks[pre].body.push(i);
                        location[i as usize] = Some(pre);
                        moved += 1;
                        false
                    });
                    self.blocks[b].body = kept;
                }
            }
            for b in body {
                member[b] = false;
            }
        }
        moved
    }
}

impl Tree {
    /// A block dominates exactly the entries in its dominator subtree.
    fn intervals(&self) -> Vec<Range<usize>> {
        let mut intervals = vec![usize::MAX..usize::MAX; self.children.len()];
        let mut stack = vec![(0, false)];
        let mut next = 0;
        while let Some((b, leaving)) = stack.pop() {
            if leaving {
                intervals[b].end = next;
            } else {
                intervals[b].start = next;
                next += 1;
                stack.push((b, true));
                stack.extend(self.children[b].iter().map(|&child| (child, false)));
            }
        }
        intervals
    }
}
