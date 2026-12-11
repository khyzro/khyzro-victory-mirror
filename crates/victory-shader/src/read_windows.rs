//! Where in a buffer view a program can read: for each descriptor-table entry
//! read only by scalar buffer loads (`s_buffer_load_*`) whose offsets the
//! code computes from a root constant and constants (and loop counts), the
//! byte window of the view those loads can reach, as a root constant plus a
//! range.
//!
//! The host copies a view's whole range of title memory before a submission
//! that reads it (`victory-gpu` `draw.rs` `readable`). A view over a large
//! buffer read at one record whose place a root constant gives (on the boat,
//! a 174 MiB view read 17 times a frame at some kilobytes each) then costs
//! the whole range each time: with the window, only that is copied.
//!
//! The bound is sound for the translated program, not for the console's:
//! every loop the translation runs leaves after at most [`ITERATIONS`]
//! passes through its header per entry (`emit/lower.rs` `count_iteration`;
//! a lane that reaches it is killed), so a value a loop adds to with each
//! pass stays within that many steps of where it started. Anything the
//! analysis does not know (a value loaded from memory, an operation it does
//! not model, two loops at once) leaves the entry out: its view is copied
//! whole, as before.

use std::collections::HashMap;

use crate::gfx10::{Encoding, Fields, NULL, Operand};
use crate::ir::{Exit, Program, Reg, Value};
use crate::native::{NativeProgram, RootType};
use crate::resource::{Role, Source};

/// A byte window of the view at a table entry: `[c + lo, c + hi)` where `c`
/// is the root constant at `base` (`None`: 0). Bytes the program can read
/// through that entry lie inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadWindow {
    /// The table entry, as [`crate::native::UsedResource::slot`] and
    /// [`crate::native::UsedResource::table_offset_dwords`].
    pub slot: u8,
    pub table_offset_dwords: u32,
    /// Root parameter slot and dword of the root constant added.
    pub base: Option<(u8, u32)>,
    pub lo: i64,
    pub hi: i64,
}

/// At most this many passes through a loop header per entry in the
/// translation: the largest of `count_iteration`'s per-stage limits (4,096 for
/// compute; pixel 128, other stages 256), or the diagnostic override if larger.
pub fn iterations() -> i64 {
    let limit = crate::emit::loop_limit();
    i64::from(if limit == crate::emit::DEFAULT_LOOP_LIMIT { ITERATIONS } else { limit.max(ITERATIONS) })
}

/// [`iterations`] without an override.
pub const ITERATIONS: u32 = 1 << 12;

/// The windows of `native`'s entries that qualify (see the module); empty
/// when none does or the program does not build or trace.
pub fn of(native: &NativeProgram) -> Vec<ReadWindow> {
    let Ok(p) = crate::spill::build(native) else { return Vec::new() };
    if p.blocks.iter().any(|b| b.exit == Exit::Indirect) {
        return Vec::new();
    }
    let st = crate::structure::structure(&p);
    let Ok(res) = crate::resource::track(&p, &native.layout, native.stage, st.as_ref().ok()) else {
        return Vec::new();
    };
    let mut a = Analysis::new(&p, native, &res.params);
    if a.two_back_edges() {
        return Vec::new();
    }
    // Per entry: its window so far, or `None` once something through it is
    // not known.
    let mut by: HashMap<(u8, u32), Option<ReadWindow>> = HashMap::new();
    for d in res.descriptors.iter().filter(|d| d.role == Role::Resource) {
        for leaf in d.source.leaves() {
            let Source::Loaded { load, first } = leaf else { continue };
            let Some((_, addr)) = res.scalar.iter().find(|(site, _)| site == load) else { continue };
            let Some(rp) = native.layout.get(addr.param) else { continue };
            if rp.root != RootType::Table {
                continue;
            }
            let dword = addr.offset / 4 + u32::from(*first);
            let Some(u) = native
                .used
                .iter()
                .filter(|u| u.root == RootType::Table && u.user_data == rp.user_data && u.table_offset_dwords <= dword)
                .max_by_key(|u| u.table_offset_dwords)
            else {
                continue;
            };
            let key = (u.slot, u.table_offset_dwords);
            // Only the entry's own descriptor, whole, and only by index-free
            // dynamic-free loads.
            let window = if addr.dynamic.is_some() || addr.offset % 4 != 0 || dword != u.table_offset_dwords || u.dwords != 4 {
                None
            } else {
                a.site(d.site, key)
            };
            #[cfg(test)]
            if window.is_none() && victory_core::env::var_os("VICTORY_DUMP_CDXIL").is_some() {
                let i = &p.blocks[d.site.0].insts[d.site.1];
                eprintln!("read windows: entry {key:?} refused at {:?}: {}", d.site, i.machine.text(p.wave64));
            }
            let e = by.entry(key).or_insert(window);
            *e = match (*e, window) {
                (Some(x), Some(y)) if x.base == y.base => Some(ReadWindow { lo: x.lo.min(y.lo), hi: x.hi.max(y.hi), ..x }),
                _ => None,
            };
        }
    }
    let mut out: Vec<ReadWindow> = by.into_values().flatten().collect();
    out.sort_unstable_by_key(|w| (w.slot, w.table_offset_dwords));
    out
}

/// A value: `base + [lo, hi]` (inclusive), modulo nothing (bounds are kept
/// well inside 32 bits, or the value is not known).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Expr {
    base: Base,
    lo: i64,
    hi: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    None,
    /// A root constant (slot, dword).
    Root(u8, u32),
    /// The loop header phi being solved for.
    Phi(Value),
}

/// Bounds kept below this in magnitude; past it, not known.
const BOUND: i64 = 1 << 31;

impl Expr {
    fn constant(c: i64) -> Option<Expr> {
        Expr::new(Base::None, c, c)
    }

    fn new(base: Base, lo: i64, hi: i64) -> Option<Expr> {
        (lo <= hi && lo.abs() < BOUND && hi.abs() < BOUND).then_some(Expr { base, lo, hi })
    }

    fn add(self, o: Expr) -> Option<Expr> {
        let base = match (self.base, o.base) {
            (Base::None, b) | (b, Base::None) => b,
            _ => return None,
        };
        Expr::new(base, self.lo + o.lo, self.hi + o.hi)
    }

    fn sub(self, o: Expr) -> Option<Expr> {
        if o.base != Base::None {
            return None;
        }
        Expr::new(self.base, self.lo - o.hi, self.hi - o.lo)
    }

    fn plain(self) -> Option<(i64, i64)> {
        (self.base == Base::None).then_some((self.lo, self.hi))
    }

    fn mul(self, o: Expr) -> Option<Expr> {
        let (a, b) = (self.plain()?, o.plain()?);
        let p = [a.0 * b.0, a.0 * b.1, a.1 * b.0, a.1 * b.1];
        Expr::new(Base::None, *p.iter().min()?, *p.iter().max()?)
    }

    fn hull(self, o: Expr) -> Option<Expr> {
        (self.base == o.base).then(|| Expr { base: self.base, lo: self.lo.min(o.lo), hi: self.hi.max(o.hi) })
    }
}

struct Analysis<'a> {
    p: &'a Program,
    /// Where each value is made: an instruction (block, index) or a phi.
    made: HashMap<Value, Made>,
    /// Root constants on entry: value to (slot, dword).
    roots: HashMap<Value, (u8, u32)>,
    rpo: Vec<usize>,
    /// Values known without a phi being solved for.
    known: HashMap<Value, Option<Expr>>,
    /// Phis being solved for, innermost last.
    solving: Vec<Value>,
    depth: u32,
}

#[derive(Clone, Copy)]
enum Made {
    Inst(usize, usize),
    Phi(usize, usize),
}

impl<'a> Analysis<'a> {
    fn new(p: &'a Program, native: &NativeProgram, params: &[(Value, usize, u32)]) -> Self {
        let mut made = HashMap::new();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, phi) in block.phis.iter().enumerate() {
                made.insert(phi.value, Made::Phi(b, i));
            }
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    made.insert(v, Made::Inst(b, i));
                }
            }
        }
        let roots = params
            .iter()
            .filter_map(|&(v, param, dword)| {
                let rp = native.layout.get(param)?;
                (rp.root == RootType::Constants).then_some((v, (rp.slot, dword)))
            })
            .collect();
        let mut rpo = vec![usize::MAX; p.blocks.len()];
        for (n, b) in crate::ir::reverse_postorder(&p.blocks).into_iter().enumerate() {
            rpo[b] = n;
        }
        Analysis { p, made, roots, rpo, known: HashMap::new(), solving: Vec::new(), depth: 0 }
    }

    /// Whether `q` to `b` is a back edge, as the translation counts it.
    fn back(&self, q: usize, b: usize) -> bool {
        self.rpo[q] != usize::MAX && self.rpo[b] <= self.rpo[q]
    }

    /// A block both of whose ways go back to a header: the translation
    /// counts only one of them.
    fn two_back_edges(&self) -> bool {
        self.p.blocks.iter().enumerate().any(|(b, block)| match block.exit {
            Exit::Branch { taken, not_taken } => self.back(b, taken) && self.back(b, not_taken),
            _ => false,
        })
    }

    /// The window of the scalar buffer load at `site` through entry `key`.
    fn site(&mut self, site: (usize, usize), key: (u8, u32)) -> Option<ReadWindow> {
        let p = self.p;
        let inst = p.blocks.get(site.0)?.insts.get(site.1)?;
        if inst.machine.encoding != Encoding::Smem || !inst.name().starts_with("s_buffer_load_dword") {
            return None;
        }
        let Fields::Smem { data: Some(Operand::Scalar { dwords, .. }), offset, soffset, .. } = inst.fields.clone() else {
            return None;
        };
        let at = self.operand(site, &soffset)?.add(Expr::constant(i64::from(offset))?)?;
        let base = match at.base {
            Base::None => None,
            Base::Root(slot, dword) => Some((slot, dword)),
            Base::Phi(_) => return None,
        };
        // (The hardware drops the low two bits of the offset.)
        Some(ReadWindow {
            slot: key.0,
            table_offset_dwords: key.1,
            base,
            lo: at.lo - 3,
            hi: at.hi + 4 * i64::from(dwords),
        })
    }

    /// The value operand `o` of the instruction at `site` holds.
    fn operand(&mut self, site: (usize, usize), o: &Operand) -> Option<Expr> {
        match *o {
            Operand::Scalar { code: NULL, .. } => Expr::constant(0),
            Operand::Scalar { code, .. } => {
                let v = self.p.blocks[site.0].insts[site.1].read(Reg::S(code))?;
                self.value(v)
            }
            Operand::Const(c @ 128..=192) => Expr::constant(i64::from(c) - 128),
            Operand::Const(c @ 193..=208) => Expr::constant(192 - i64::from(c)),
            Operand::Literal(x) => Expr::constant(i64::from(x as i32)),
            _ => None,
        }
    }

    fn value(&mut self, v: Value) -> Option<Expr> {
        if let Some(&p) = self.solving.last()
            && p == v
        {
            return Expr::new(Base::Phi(v), 0, 0);
        }
        if self.solving.contains(&v) {
            // An outer loop's phi inside an inner one: two unknowns.
            return None;
        }
        if self.solving.is_empty()
            && let Some(&k) = self.known.get(&v)
        {
            return k;
        }
        if self.depth > 256 {
            return None;
        }
        self.depth += 1;
        let r = self.make(v);
        self.depth -= 1;
        if self.solving.is_empty() {
            self.known.insert(v, r);
        }
        r
    }

    fn make(&mut self, v: Value) -> Option<Expr> {
        match self.made.get(&v).copied() {
            None => {
                let &(slot, dword) = self.roots.get(&v)?;
                Expr::new(Base::Root(slot, dword), 0, 0)
            }
            Some(Made::Phi(b, i)) => self.phi(b, i),
            Some(Made::Inst(b, i)) => self.inst(b, i, v),
        }
    }

    fn phi(&mut self, b: usize, i: usize) -> Option<Expr> {
        let p = self.p;
        let block = &p.blocks[b];
        let phi = &block.phis[i];
        if !matches!(phi.reg, Reg::S(_)) {
            return None;
        }
        let (value, args, preds) = (phi.value, phi.args.clone(), block.preds.clone());
        let header = preds.iter().any(|&q| self.back(q, b));
        if !header {
            let mut out: Option<Expr> = None;
            for a in args {
                let e = self.value(a)?;
                out = Some(match out {
                    None => e,
                    Some(o) => o.hull(e)?,
                });
            }
            return out;
        }
        let mut init: Option<Expr> = None;
        let join = |e: Expr, init: &mut Option<Expr>| -> Option<()> {
            *init = Some(match *init {
                None => e,
                Some(o) => o.hull(e)?,
            });
            Some(())
        };
        for (&a, &q) in args.iter().zip(&preds) {
            if !self.back(q, b) {
                let e = self.value(a)?;
                join(e, &mut init)?;
            }
        }
        let mut init = init?;
        let (mut down, mut up) = (0i64, 0i64);
        for (&a, &q) in args.iter().zip(&preds) {
            if !self.back(q, b) {
                continue;
            }
            self.solving.push(value);
            let e = self.value(a);
            self.solving.pop();
            let e = e?;
            match e.base {
                Base::Phi(p) if p == value => {
                    if e.lo >= 0 {
                        up = up.max(e.hi);
                    } else if e.hi <= 0 {
                        down = down.min(e.lo);
                    } else {
                        return None;
                    }
                }
                // Set afresh on the way round: one more start.
                _ => init = init.hull(e)?,
            }
        }
        let n = iterations() - 1;
        Expr::new(init.base, init.lo + down * n, init.hi + up * n)
    }

    fn inst(&mut self, b: usize, i: usize, v: Value) -> Option<Expr> {
        let p = self.p;
        let inst = &p.blocks[b].insts[i];
        // One SGPR (and SCC, which scalar arithmetic sets too).
        if inst.writes.iter().filter(|w| matches!(w.0, Reg::S(_))).count() != 1
            || inst.writes.iter().any(|w| matches!(w.0, Reg::V(_)))
            || !inst.writes.iter().any(|w| w.1 == v && matches!(w.0, Reg::S(_)))
        {
            return None;
        }
        let name = inst.name();
        let Fields::Sop { dst, src, imm } = inst.fields.clone() else { return None };
        let site = (b, i);
        let arg = |a: &mut Self, n: usize| -> Option<Expr> { a.operand(site, src.get(n)?) };
        // SOPK reads its destination.
        let old = |a: &mut Self| -> Option<Expr> { a.operand(site, dst.as_ref()?) };
        let k = imm.map(|k| i64::from(k as i16));
        let shift = |e: Expr| -> Option<u32> {
            let (lo, hi) = e.plain()?;
            (lo == hi && (0..32).contains(&lo)).then_some(lo as u32)
        };
        match name {
            "s_mov_b32" => arg(self, 0),
            "s_movk_i32" => Expr::constant(k?),
            "s_add_i32" | "s_add_u32" => arg(self, 0)?.add(arg(self, 1)?),
            "s_sub_i32" | "s_sub_u32" => arg(self, 0)?.sub(arg(self, 1)?),
            "s_addk_i32" => old(self)?.add(Expr::constant(k?)?),
            "s_mul_i32" => arg(self, 0)?.mul(arg(self, 1)?),
            "s_mulk_i32" => old(self)?.mul(Expr::constant(k?)?),
            "s_lshl_b32" => {
                let s = shift(arg(self, 1)?)?;
                arg(self, 0)?.mul(Expr::constant(1i64 << s)?)
            }
            "s_lshr_b32" => {
                let s = shift(arg(self, 1)?)?;
                let (lo, hi) = arg(self, 0)?.plain()?;
                (lo >= 0).then_some(())?;
                Expr::new(Base::None, lo >> s, hi >> s)
            }
            "s_mul_hi_u32" => {
                let (lo, hi) = arg(self, 0)?.plain()?;
                let (c, c2) = arg(self, 1)?.plain()?;
                let c = if c == c2 { c as u32 as i64 } else { return None };
                (lo >= 0 && hi < 1 << 32).then_some(())?;
                Expr::new(Base::None, (lo * c) >> 32, (hi * c) >> 32)
            }
            "s_and_b32" => {
                // A non-negative mask bounds the result whatever the value.
                let m = [arg(self, 0), arg(self, 1)]
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.plain().filter(|&(l, h)| l == h && l >= 0).map(|(l, _)| l))
                    .min()?;
                Expr::new(Base::None, 0, m)
            }
            "s_cselect_b32" => arg(self, 0)?.hull(arg(self, 1)?),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_keep_one_base() {
        let r = Expr::new(Base::Root(2, 1), 0, 0).unwrap();
        let c = Expr::constant(0x114).unwrap();
        assert_eq!(r.add(c), Expr::new(Base::Root(2, 1), 0x114, 0x114));
        assert_eq!(r.add(r), None);
        assert_eq!(c.sub(r), None);
        assert_eq!(r.mul(c), None);
        let i = Expr::new(Base::None, 0, 4095).unwrap();
        assert_eq!(i.mul(Expr::constant(16).unwrap()), Expr::new(Base::None, 0, 65520));
        assert_eq!(i.sub(i), Expr::new(Base::None, -4095, 4095));
        assert_eq!(Expr::new(Base::None, 0, BOUND), None);
    }

    #[test]
    fn a_counted_loop_bounds_its_phi() {
        assert_eq!(iterations(), i64::from(ITERATIONS));
    }
}
