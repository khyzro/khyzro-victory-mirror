//! Lower the five-tap history reconstruction in the known TAA2 resolve to its
//! center sample. The reprojected history, rejection and all stores still run.

use super::{Bin, Module, Op, V, pred};

impl Module {
    /// Replace only the recognized normalized five-tap TAA2 history filter.
    pub fn simplify_taa_history(&mut self) -> bool {
        let mut matches = Vec::new();
        for block in &self.blocks {
            let samples: Vec<_> = block
                .body
                .iter()
                .copied()
                .filter_map(|id| {
                    let args = self.dx_call(V::Inst(id), "dx.op.sampleLevel.f32", 62)?;
                    (args.len() == 11).then_some((id, args))
                })
                .collect();
            for window in samples.windows(5) {
                let [(top, t), (left, l), (center, c), (right, r), (bottom, b)] = window else {
                    unreachable!()
                };
                let [x, y] = [c[3], c[4]];
                if [t[3], b[3], l[4], r[4]] != [x, x, y, y]
                    || t[4] == y
                    || b[4] == y
                    || t[4] == b[4]
                    || l[3] == x
                    || r[3] == x
                    || l[3] == r[3]
                    || [t, l, r, b]
                        .iter()
                        .any(|args| args[..3] != c[..3] || args[5..] != c[5..])
                {
                    continue;
                }
                let taps = [*top, *left, *center, *right, *bottom];
                let mut channels = [None; 4];
                let mut common_scale = None;
                let mut unambiguous = true;
                for &id in &block.body {
                    let Some((channel, scale)) = self.taa_filtered_channel(V::Inst(id), taps)
                    else {
                        continue;
                    };
                    if common_scale.is_some_and(|value| value != scale)
                        || channels[channel as usize].replace(id).is_some()
                    {
                        unambiguous = false;
                        break;
                    }
                    common_scale = Some(scale);
                }
                if unambiguous && let [Some(r), Some(g), Some(b), Some(a)] = channels {
                    matches.push((*center, [r, g, b, a]));
                }
            }
        }
        let [(sample, channels)] = matches.as_slice() else {
            return false;
        };
        for (channel, &normalized) in channels.iter().enumerate() {
            self.insts[normalized as usize].op = Op::Extract(V::Inst(*sample), channel as u32);
        }
        true
    }

    fn taa_filtered_channel(&self, value: V, taps: [u32; 5]) -> Option<(u32, V)> {
        let [mut sum, scale] = self.taa_product(value)?;
        if !matches!(self.value_op(scale)?, Op::Bin(Bin::SDiv, one, _) if self.float_k(*one) == Some(1.0))
        {
            return None;
        }
        let lane =
            self.taa_sample_channel(self.dx_call(sum, "dx.op.tertiary.f32", 46)?[1], taps[4])?;
        for tap in taps[1..].iter().rev() {
            let [_, sample, _, accumulator] = self.dx_call(sum, "dx.op.tertiary.f32", 46)? else {
                return None;
            };
            if self.taa_sample_channel(*sample, *tap)? != lane {
                return None;
            }
            sum = *accumulator;
        }
        let [first, _] = self.taa_product(sum)?;
        (self.taa_sample_channel(first, taps[0])? == lane).then_some((lane, scale))
    }

    fn taa_product(&self, value: V) -> Option<[V; 2]> {
        // The release profile's raw multiply and the zero-guarded console
        // expansion can both carry the same five tap weights.
        let op = self.value_op(value)?;
        let product = match op {
            Op::Select(test, zero, product)
                if self.float_k(*zero) == Some(0.0) && self.taa_zero_test(*test) =>
            {
                self.value_op(*product)?
            }
            _ => op,
        };
        let Op::Bin(Bin::Mul, left, right) = product else {
            return None;
        };
        Some([*left, *right])
    }

    fn taa_zero_test(&self, value: V) -> bool {
        let compares_to_zero = |value| {
            matches!(self.value_op(value), Some(Op::Cmp(pred::OEQ, lhs, rhs))
                if self.float_k(*lhs) == Some(0.0) || self.float_k(*rhs) == Some(0.0))
        };
        match self.value_op(value) {
            Some(Op::Bin(Bin::Or, left, right)) => {
                compares_to_zero(*left) && compares_to_zero(*right)
            }
            _ => compares_to_zero(value),
        }
    }

    fn taa_sample_channel(&self, value: V, sample: u32) -> Option<u32> {
        let Op::Extract(V::Inst(texture), lane) = self.value_op(value)? else {
            return None;
        };
        (*texture == sample && *lane < 4).then_some(*lane)
    }

    fn dx_call(&self, value: V, name: &str, opcode: i64) -> Option<&[V]> {
        let Op::Call(function, args) = self.value_op(value)? else {
            return None;
        };
        (self.funcs[*function as usize].name == name
            && self.int_value(*args.first()?) == Some(opcode))
        .then_some(args)
    }

    fn value_op(&self, value: V) -> Option<&Op> {
        let V::Inst(id) = value else { return None };
        self.insts.get(id as usize).map(|inst| &inst.op)
    }
}
