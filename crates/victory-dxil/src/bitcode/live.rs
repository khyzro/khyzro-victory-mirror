//! Which values a written module keeps live at once, and which console
//! instruction each one came from (a diagnostic).
//!
//! `VICTORY_LIVE_DUMP=<dir>` turns it on: before a module is written its
//! values' live ranges are found on the final control flow; the report of
//! the module a thread wrote last is read with [`take`]. The `translate`
//! command writes it as `<hash>-<stage>-live.txt`.
//!
//! Every instruction carries the console offset the lowering was at when it
//! made it ([`Module::origin`]). A value counts the dwords its type holds;
//! the per-lane values (those that depend on the lane: lane ids, inputs,
//! memory read at per-lane addresses, and anything made from them) are what
//! needs vector registers. The split is an estimate of what the driver's
//! compiler finds uniform, not its answer.

use super::{Module, Op, Term, TypeDef, V};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};

thread_local! {
    static WRITTEN: RefCell<Vec<(usize, u64, String)>> = const { RefCell::new(Vec::new()) };
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The report's folder, when on.
pub fn dir() -> Option<&'static std::path::Path> {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| victory_core::env::var_os("VICTORY_LIVE_DUMP").map(Into::into)).as_deref()
}

/// The report of the module whose bitcode `dxil` holds, if this thread
/// wrote it since the last call.
pub fn take(dxil: &[u8]) -> Option<String> {
    let written = WRITTEN.with(|l| std::mem::take(&mut *l.borrow_mut()));
    let at = dxil.windows(4).position(|w| w == b"BC\xC0\xDE")?;
    written
        .into_iter()
        .rev()
        .find(|(len, hash, _)| dxil.get(at..at + len).is_some_and(|b| fnv(b) == *hash))
        .map(|w| w.2)
}

pub fn note(m: &Module, bitcode: &[u8]) {
    if dir().is_none() {
        return;
    }
    let r = report(m);
    // With a label (`set_label`), each written module goes to its own file
    // at once: `<label>-<n>-live.txt` (a program may be written in several
    // forms; the last is the one kept).
    let label = LABEL.with(|l| l.borrow().clone());
    if let (Some(label), Some(dir)) = (label, dir()) {
        let n = COUNT.with(|c| {
            let n = c.get();
            c.set(n + 1);
            n
        });
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(dir.join(format!("{label}-{n}-live.txt")), &r);
    }
    WRITTEN.with(|l| l.borrow_mut().push((bitcode.len(), fnv(bitcode), r)));
}

thread_local! {
    static LABEL: RefCell<Option<String>> = const { RefCell::new(None) };
    static COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The label [`set_label`] gave this thread, if any.
pub fn label() -> Option<String> {
    LABEL.with(|l| l.borrow().clone())
}

/// Names the files of the modules this thread writes next (see [`note`]).
pub fn set_label(label: Option<&str>) {
    LABEL.with(|l| *l.borrow_mut() = label.map(str::to_owned));
    COUNT.with(|c| c.set(0));
}

fn operands(op: &Op, mut f: impl FnMut(V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(*a);
            f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(*a);
            f(*b);
            f(*c);
        }
        Op::Call(_, args) => args.iter().copied().for_each(f),
        Op::Phi(inc) => inc.iter().for_each(|x| f(x.0)),
        Op::Gep(_, p, idx) => {
            f(*p);
            idx.iter().copied().for_each(f);
        }
    }
}

/// A call's operation name without `dx.op.` and the overload.
fn call_name(m: &Module, f: u32) -> &str {
    let n = &m.funcs[f as usize].name;
    let n = n.strip_prefix("dx.op.").unwrap_or(n);
    n.split('.').next().unwrap_or(n)
}

/// Lane-dependent whatever the arguments.
fn lane_source(name: &str) -> bool {
    matches!(
        name,
        "threadId"
            | "threadIdInGroup"
            | "flattenedThreadIdInGroup"
            | "waveGetLaneIndex"
            | "loadInput"
            | "evalCentroid"
            | "evalSampleIndex"
            | "evalSnappedCentroid"
            | "sampleIndex"
            | "coverage"
            | "innerCoverage"
            | "primitiveID"
            | "viewID"
            | "attributeAtVertex"
            | "wavePrefixOp"
            | "wavePrefixBitCount"
            | "atomicBinOp"
            | "atomicCompareExchange"
            | "isHelperLane"
            | "discard"
            | "cycleCounterLegacy"
            | "waveMatch"
            | "waveMultiPrefixOp"
            | "waveMultiPrefixBitCount"
            | "loadOutputControlPoint"
            | "loadPatchConstant"
            | "domainLocation"
            | "outputControlPointID"
            | "barycentrics"
    ) || name.starts_with("quad")
}

/// One value for the whole wave whatever the arguments.
fn wave_uniform(name: &str) -> bool {
    matches!(
        name,
        "waveReadLaneFirst"
            | "waveActiveOp"
            | "waveActiveBit"
            | "waveActiveAllEqual"
            | "waveAnyTrue"
            | "waveAllTrue"
            | "waveActiveBallot"
            | "waveActiveCountBits"
            | "waveGetLaneCount"
            | "waveIsFirstLane"
    )
}

/// Dwords a value of type `t` holds in registers (masks and handles none).
fn dwords(m: &Module, t: super::Ty) -> u32 {
    match &m.types[t.0 as usize] {
        TypeDef::Int(1) | TypeDef::Void | TypeDef::Func(..) => 0,
        TypeDef::Int(64) | TypeDef::Double => 2,
        TypeDef::Int(_) | TypeDef::Float | TypeDef::Half | TypeDef::Ptr(..) => 1,
        TypeDef::Struct(Some(n), _) if n.contains("Handle") => 0,
        // A result struct lives in registers only as its fields.
        TypeDef::Struct(..) | TypeDef::Array(..) => 0,
    }
}

fn kind(m: &Module, op: &Op) -> String {
    match op {
        Op::Bin(b, ..) => format!("{b:?}"),
        Op::Cast(c, _) => format!("{c:?}"),
        Op::Cmp(..) => "cmp".into(),
        Op::Select(..) => "select".into(),
        Op::Extract(V::Inst(i), k) => match &m.insts[*i as usize].op {
            Op::Call(f, _) => format!("{}[{k}]", call_name(m, *f)),
            _ => format!("extract[{k}]"),
        },
        Op::Extract(..) => "extract".into(),
        Op::Call(f, _) => call_name(m, *f).into(),
        Op::Phi(_) => "phi".into(),
        Op::Gep(..) => "gep".into(),
        Op::Load(_) => "load".into(),
        Op::Store(..) => "store".into(),
        Op::AtomicRmw(..) | Op::CmpXchg(..) => "atomic".into(),
    }
}

fn succs(t: &Option<Term>) -> Vec<usize> {
    match t {
        Some(Term::Br(b)) => vec![*b],
        Some(Term::CondBr(_, a, b)) => vec![*a, *b],
        _ => vec![],
    }
}

/// Which values are per-lane; `strict` adds what divergent control flow
/// makes per-lane.
fn lanes(m: &Module, preds: &[Vec<usize>], strict: bool) -> Vec<bool> {
    // Per-lane values: a forward fixed point.
    let n = m.insts.len();
    let mut lane = vec![false; n];
    let div_term = |lane: &[bool], b: usize| match m.blocks[b].term {
        Some(Term::CondBr(V::Inst(c), ..)) => lane[c as usize],
        _ => false,
    };
    let pdom = post_dominators(m);
    loop {
    loop {
        let mut changed = false;
        for (b, bl) in m.blocks.iter().enumerate() {
            for &i in bl.phis.iter().chain(&bl.body) {
                let i = i as usize;
                if lane[i] {
                    continue;
                }
                let inst = &m.insts[i];
                let mut any = false;
                operands(&inst.op, |v| {
                    if let V::Inst(j) = v {
                        any |= lane[j as usize];
                    }
                });
                let on = match &inst.op {
                    Op::Call(f, _) => {
                        let name = call_name(m, *f);
                        lane_source(name) || (!wave_uniform(name) && any)
                    }
                    // A join of a per-lane branch.
                    Op::Phi(_) => any || preds[b].iter().any(|&p| div_term(&lane, p)),
                    Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                    _ => any,
                };
                if on {
                    lane[i] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    if !strict {
        return lane;
    }
    // As the driver's compiler sees it: below a per-lane branch, the joins
    // up to the branch's post-dominator are per-lane (sync dependence), and
    // a value made in a loop that per-lane lanes leave at different
    // iterations is per-lane where it is used after (temporal divergence).
    let mut changed = false;
    for d in 0..m.blocks.len() {
        if !div_term(&lane, d) {
            continue;
        }
        let ip = pdom[d];
        let mut region = vec![false; m.blocks.len()];
        let mut stack = succs(&m.blocks[d].term);
        while let Some(b) = stack.pop() {
            if Some(b) == ip || region[b] {
                continue;
            }
            region[b] = true;
            stack.extend(succs(&m.blocks[b].term));
        }
        let mut join = |b: usize, lane: &mut Vec<bool>| {
            for &p in &m.blocks[b].phis {
                if !lane[p as usize] {
                    lane[p as usize] = true;
                    changed = true;
                }
            }
        };
        for b in 0..m.blocks.len() {
            if region[b] {
                join(b, &mut lane);
            }
        }
        if let Some(ip) = ip {
            join(ip, &mut lane);
        }
        if region[d] {
            for (b, bl) in m.blocks.iter().enumerate() {
                if region[b] {
                    continue;
                }
                for &i in bl.phis.iter().chain(&bl.body) {
                    operands(&m.insts[i as usize].op, |v| {
                        if let V::Inst(j) = v
                            && region.get(block_of_inst(m, j)).copied().unwrap_or(false)
                            && !lane[j as usize]
                        {
                            lane[j as usize] = true;
                            changed = true;
                        }
                    });
                }
            }
        }
    }
    if !changed {
        return lane;
    }
    }
}


fn block_of_inst(m: &Module, i: u32) -> usize {
    m.blocks
        .iter()
        .position(|b| b.phis.contains(&i) || b.body.contains(&i))
        .unwrap_or(usize::MAX)
}

/// `dom[b][d]`: `d` dominates `b`.
fn dominators(m: &Module, preds: &[Vec<usize>]) -> Vec<Vec<bool>> {
    let nb = m.blocks.len();
    let mut dom = vec![vec![true; nb]; nb];
    dom[0] = vec![false; nb];
    dom[0][0] = true;
    loop {
        let mut changed = false;
        for b in 1..nb {
            let mut set = vec![true; nb];
            let mut any = false;
            for &p in &preds[b] {
                any = true;
                for d in 0..nb {
                    set[d] &= dom[p][d];
                }
            }
            if !any {
                set = vec![false; nb];
            }
            set[b] = true;
            if set != dom[b] {
                dom[b] = set;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    dom
}

/// Each block's immediate post-dominator (None: the exit).
fn post_dominators(m: &Module) -> Vec<Option<usize>> {
    let nb = m.blocks.len();
    // Sets as bit vectors; the exit is index nb.
    let words = (nb + 1).div_ceil(64);
    let full = vec![u64::MAX; words];
    let mut pd: Vec<Vec<u64>> = vec![full; nb];
    let bit = |v: &mut Vec<u64>, i: usize| v[i / 64] |= 1 << (i % 64);
    loop {
        let mut changed = false;
        for b in (0..nb).rev() {
            let ss = succs(&m.blocks[b].term);
            let mut set = if ss.is_empty() {
                let mut e = vec![0u64; words];
                bit(&mut e, nb);
                e
            } else {
                let mut acc = vec![u64::MAX; words];
                for s in ss {
                    for w in 0..words {
                        acc[w] &= pd[s][w];
                    }
                }
                acc
            };
            bit(&mut set, b);
            if set != pd[b] {
                pd[b] = set;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let has = |v: &Vec<u64>, i: usize| v[i / 64] >> (i % 64) & 1 == 1;
    let count = |v: &Vec<u64>| v.iter().map(|w| w.count_ones()).sum::<u32>();
    (0..nb)
        .map(|b| {
            // The strict post-dominator with the largest set (nearest).
            (0..nb)
                .filter(|&c| c != b && has(&pd[b], c))
                .max_by_key(|&c| count(&pd[c]))
        })
        .collect()
}

pub fn report(m: &Module) -> String {
    let n = m.insts.len();
    let nb = m.blocks.len();
    let mut preds = vec![Vec::new(); nb];
    for (b, bl) in m.blocks.iter().enumerate() {
        for s in succs(&bl.term) {
            preds[s].push(b);
        }
    }
    let mut block_of = vec![usize::MAX; n];
    for (b, bl) in m.blocks.iter().enumerate() {
        for &i in bl.phis.iter().chain(&bl.body) {
            block_of[i as usize] = b;
        }
    }

    let simple = lanes(m, &preds, false);
    let lane = lanes(m, &preds, true);
    // Live sets: backward, phi arguments live out of their predecessor.
    let uses_of = |i: u32, f: &mut dyn FnMut(u32)| {
        operands(&m.insts[i as usize].op, |v| {
            if let V::Inst(j) = v {
                f(j);
            }
        })
    };
    let mut live_in: Vec<HashSet<u32>> = vec![HashSet::new(); nb];
    let live_out_of = |live_in: &Vec<HashSet<u32>>, b: usize| -> HashSet<u32> {
        let mut out = HashSet::new();
        for s in succs(&m.blocks[b].term) {
            let phis: HashSet<u32> = m.blocks[s].phis.iter().copied().collect();
            out.extend(live_in[s].iter().filter(|v| !phis.contains(v)));
            for &p in &m.blocks[s].phis {
                if let Op::Phi(inc) = &m.insts[p as usize].op {
                    for &(v, from) in inc {
                        if from == b
                            && let V::Inst(j) = v
                        {
                            out.insert(j);
                        }
                    }
                }
            }
        }
        out
    };
    loop {
        let mut changed = false;
        for b in (0..nb).rev() {
            let mut live = live_out_of(&live_in, b);
            if let Some(Term::CondBr(V::Inst(c), ..)) = m.blocks[b].term {
                live.insert(c);
            }
            for &i in m.blocks[b].body.iter().rev() {
                live.remove(&i);
                uses_of(i, &mut |j| {
                    live.insert(j);
                });
            }
            // Phis are defined at the top; they stay in live_in so the
            // predecessor rule can strip them.
            if live.len() != live_in[b].len() || !live.iter().all(|v| live_in[b].contains(v)) {
                live_in[b] = live;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let weight = |i: u32| dwords(m, m.insts[i as usize].ty);
    let origin = |i: u32| m.origins.get(i as usize).copied().unwrap_or((u32::MAX, ""));
    // The peak point of each block: (lane dwords, all dwords, block, position, set).
    let peaks_for = |lane: &[bool]| {
    let mut peaks = Vec::new();
    for b in 0..nb {
        let mut live = live_out_of(&live_in, b);
        if let Some(Term::CondBr(V::Inst(c), ..)) = m.blocks[b].term {
            live.insert(c);
        }
        let score = |s: &HashSet<u32>| -> (u32, u32) {
            s.iter().fold((0, 0), |(l, a), &v| {
                let w = weight(v);
                (l + if lane[v as usize] { w } else { 0 }, a + w)
            })
        };
        let body = &m.blocks[b].body;
        let mut best = (score(&live), body.len(), live.clone());
        for (pos, &i) in body.iter().enumerate().rev() {
            live.remove(&i);
            uses_of(i, &mut |j| {
                live.insert(j);
            });
            let s = score(&live);
            if s.0 > best.0.0 {
                best = (s, pos, live.clone());
            }
        }
        peaks.push((best.0.0, best.0.1, b, best.1, best.2));
    }
    peaks.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    peaks
    };
    let peaks = peaks_for(&lane);
    let simple_peak = peaks_for(&simple).first().map_or(0, |p| p.0);

    let mut out = String::new();
    let lanes = (0..n).filter(|&i| lane[i] && block_of[i] != usize::MAX).count();
    let placed = block_of.iter().filter(|&&b| b != usize::MAX).count();
    out.push_str(&format!(
        "blocks {nb}  instructions {placed}  per-lane {lanes} (data flow alone {}); peak per-lane dwords {} (data flow alone {simple_peak})
",
        (0..n).filter(|&i| simple[i] && block_of[i] != usize::MAX).count(),
        peaks.first().map_or(0, |p| p.0),
    ));
    // Loops (a back edge: a predecessor later in block order) and the
    // per-lane branches inside each.
    let first_origin = |b: usize| {
        m.blocks[b]
            .phis
            .iter()
            .chain(&m.blocks[b].body)
            .next()
            .map_or((u32::MAX, ""), |&i| origin(i))
    };
    let dom = dominators(m, &preds);
    for h in 0..nb {
        for &l in preds[h].iter().filter(|&&l| dom[l][h]) {
            // The loop body: blocks that reach the latch without leaving through the header.
            let mut body = vec![false; nb];
            body[h] = true;
            let mut stack = vec![l];
            while let Some(b) = stack.pop() {
                if body[b] {
                    continue;
                }
                body[b] = true;
                stack.extend(preds[b].iter().copied());
            }
            let div: Vec<String> = (0..nb)
                .filter(|&b| body[b])
                .filter(|&b| matches!(m.blocks[b].term, Some(Term::CondBr(V::Inst(c), ..)) if lane[c as usize]))
                .map(|b| {
                    let Some(Term::CondBr(V::Inst(c), ..)) = m.blocks[b].term else { unreachable!() };
                    let o = origin(c);
                    format!("b{b}({:#x} {})", o.0, o.1)
                })
                .collect();
            let phis = &m.blocks[h].phis;
            let lane_phis = phis.iter().filter(|&&p| lane[p as usize]).count();
            out.push_str(&format!(
                "loop b{h} (~{:#x}) latch b{l}: {} blocks, phis {} per-lane {}, per-lane branches {}: {}\n",
                first_origin(h).0,
                body.iter().filter(|&&x| x).count(),
                phis.len(),
                lane_phis,
                div.len(),
                div.join(" ")
            ));
        }
    }
    // Instructions by the console instruction they came from (all placed ones).
    {
        let mut by: std::collections::HashMap<u32, (&str, u32)> = std::collections::HashMap::new();
        for bl in &m.blocks {
            for &i in bl.phis.iter().chain(&bl.body) {
                let (o, name) = origin(i);
                let e = by.entry(o).or_insert((name, 0));
                e.1 += 1;
            }
        }
        let mut v: Vec<_> = by.into_iter().collect();
        v.sort_by_key(|x| x.0);
        out.push_str("instructions by console offset:
");
        for (o, (name, n)) in v {
            out.push_str(&format!("  {o:#07x} {n:>6} {name}
"));
        }
    }
    out.push_str("block peaks (per-lane dwords / all dwords @ block:position, console offset there):\n");
    for (l, a, b, pos, _) in peaks.iter().take(40) {
        let at = m.blocks[*b].body.get(*pos).map_or((u32::MAX, ""), |&i| origin(i));
        out.push_str(&format!("  {l:>4} / {a:>4}  @ {b}:{pos}  ~{:#x} {}\n", at.0, at.1));
    }
    for (l, a, b, pos, set) in peaks.iter().take(3) {
        let at = m.blocks[*b].body.get(*pos).map_or((u32::MAX, ""), |&i| origin(i));
        out.push_str(&format!(
            "\npeak {l} per-lane / {a} dwords at block {b}:{pos} (~{:#x} {})\n",
            at.0, at.1
        ));
        // By the console instruction that made them.
        let mut by: BTreeMap<u32, (&str, u32, Vec<String>)> = BTreeMap::new();
        for &v in set {
            if !lane[v as usize] || weight(v) == 0 {
                continue;
            }
            let (o, name) = origin(v);
            let e = by.entry(o).or_insert((name, 0, Vec::new()));
            e.1 += weight(v);
            let def = block_of[v as usize];
            e.2.push(format!("%{v}={} b{def}", kind(m, &m.insts[v as usize].op)));
        }
        for (o, (name, w, vals)) in &by {
            out.push_str(&format!("  {o:#06x} {name:<28} {w:>3}  {}\n", vals.join(" ")));
        }
        // Uniform values held at the same point (scalar registers if the
        // driver agrees).
        let uni: u32 = set.iter().filter(|&&v| !lane[v as usize]).map(|&v| weight(v)).sum();
        out.push_str(&format!("  uniform dwords also live: {uni}\n"));
        let mut by: BTreeMap<u32, (&str, u32, Vec<String>)> = BTreeMap::new();
        for &v in set {
            if lane[v as usize] || weight(v) == 0 {
                continue;
            }
            let (o, name) = origin(v);
            let e = by.entry(o).or_insert((name, 0, Vec::new()));
            e.1 += weight(v);
            let def = block_of[v as usize];
            e.2.push(format!("%{v}={} b{def}", kind(m, &m.insts[v as usize].op)));
        }
        for (o, (name, w, vals)) in &by {
            out.push_str(&format!("  u {o:#06x} {name:<26} {w:>3}  {}\n", vals.join(" ")));
        }
    }
    out
}

fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

/// `VICTORY_PIN_JOINS=1` (an experiment): every phi (and, with `selects`,
/// every select) whose value is the same in all lanes of the host wave
/// ([`lanes`], strict) is read back with `WaveReadLaneFirst`, exact for such
/// a value. The AMD compiler turns joins of branches on float compares into
/// lane-mask selects (`v_cndmask`) and leaves even uniform results in vector
/// registers; the read puts them back in scalar ones. The number pinned.
pub fn pin_uniform_joins(m: &mut Module, selects: bool) -> usize {
    let nb = m.blocks.len();
    let mut preds = vec![Vec::new(); nb];
    for (b, bl) in m.blocks.iter().enumerate() {
        for s in succs(&bl.term) {
            preds[s].push(b);
        }
    }
    let lane = lanes(m, &preds, true);
    let i32t = m.int(32);
    let f32t = m.float();
    let mut map: std::collections::HashMap<u32, V> = std::collections::HashMap::new();
    let mut made: HashSet<u32> = HashSet::new();
    for b in 0..nb {
        // (position in body to insert before, value)
        let mut todo: Vec<(usize, u32)> = Vec::new();
        for &p in &m.blocks[b].phis {
            let i = &m.insts[p as usize];
            if lane[p as usize] || (i.ty != i32t && i.ty != f32t) {
                continue;
            }
            if let Op::Phi(inc) = &i.op
                && inc.iter().all(|&(v, _)| matches!(v, V::Const(_)) && v == inc[0].0)
            {
                continue;
            }
            todo.push((0, p));
        }
        if selects {
            for (pos, &x) in m.blocks[b].body.iter().enumerate() {
                let i = &m.insts[x as usize];
                if matches!(i.op, Op::Select(..)) && !lane[x as usize] && (i.ty == i32t || i.ty == f32t) {
                    todo.push((pos + 1, x));
                }
            }
        }
        // Insert from the back so earlier positions stay right.
        todo.sort_by(|a, b| b.0.cmp(&a.0));
        for (pos, v) in todo {
            let ty = m.insts[v as usize].ty;
            let name = if ty == f32t { "dx.op.waveReadLaneFirst.f32" } else { "dx.op.waveReadLaneFirst.i32" };
            let fty = m.func_ty(ty, vec![i32t, ty]);
            m.ptr(fty);
            let f = m.function(name, fty, Some(super::Attr::NoUnwind), false);
            let k = m.i32(118);
            let c = m.call(b, f, vec![k, V::Inst(v)]);
            let V::Inst(ci) = c else { unreachable!() };
            let body = &mut m.blocks[b].body;
            body.pop();
            body.insert(pos.min(body.len()), ci);
            made.insert(ci);
            map.insert(v, c);
        }
    }
    if map.is_empty() {
        return 0;
    }
    for i in 0..m.insts.len() {
        if made.contains(&(i as u32)) {
            continue;
        }
        map_operands(&mut m.insts[i].op, |v| match v {
            V::Inst(j) => map.get(&j).copied().unwrap_or(v),
            v => v,
        });
    }
    for bl in &mut m.blocks {
        if let Some(Term::CondBr(c, a, b2)) = bl.term
            && let V::Inst(j) = c
            && let Some(&n) = map.get(&j)
        {
            bl.term = Some(Term::CondBr(n, a, b2));
        }
    }
    map.len()
}

/// `VICTORY_SGPR_PIN=1` (an experiment): every value that is the same in all
/// lanes of the host wave ([`lanes`], strict), made by arithmetic, a select, a
/// cast or a typed read, and used outside the block that makes it, is read
/// back with `WaveReadLaneFirst` of itself XOR `laneIndex >> 7`. The shift is
/// 0 in every lane (a lane index is below 64) but the AMD compiler does not
/// see that, so it cannot drop the read as of a uniform value
/// ([`pin_uniform_joins`] it dropped): the value lands in a scalar register
/// instead of a vector one. Exact. The number pinned.
pub fn pin_uniform_values(m: &mut Module) -> usize {
    let nb = m.blocks.len();
    let mut preds = vec![Vec::new(); nb];
    for (b, bl) in m.blocks.iter().enumerate() {
        for s in succs(&bl.term) {
            preds[s].push(b);
        }
    }
    let lane = lanes(m, &preds, true);
    let i32t = m.int(32);
    let f32t = m.float();
    let n = m.insts.len();
    let mut block_of = vec![usize::MAX; n];
    for (b, bl) in m.blocks.iter().enumerate() {
        for &i in bl.phis.iter().chain(&bl.body) {
            block_of[i as usize] = b;
        }
    }
    // Used outside its block?
    let mut far = vec![false; n];
    for (b, bl) in m.blocks.iter().enumerate() {
        for &i in bl.phis.iter().chain(&bl.body) {
            let is_phi = matches!(m.insts[i as usize].op, Op::Phi(_));
            operands(&m.insts[i as usize].op, |v| {
                if let V::Inst(j) = v
                    && (block_of[j as usize] != b || is_phi)
                {
                    far[j as usize] = true;
                }
            });
        }
        if let Some(Term::CondBr(V::Inst(j), ..)) = bl.term
            && block_of[j as usize] != b
        {
            far[j as usize] = true;
        }
    }
    let wanted = |m: &Module, i: usize| -> bool {
        let inst = &m.insts[i];
        if lane[i] || !far[i] || block_of[i] == usize::MAX || (inst.ty != i32t && inst.ty != f32t) {
            return false;
        }
        match &inst.op {
            Op::Bin(..) | Op::Select(..) | Op::Cast(..) => true,
            Op::Extract(V::Inst(j), _) => matches!(&m.insts[*j as usize].op,
                Op::Call(f, _) if matches!(call_name(m, *f), "bufferLoad" | "textureLoad" | "sampleLevel")),
            Op::Call(f, _) => matches!(call_name(m, *f), "unary" | "binary" | "tertiary" | "dot2" | "dot3" | "dot4"),
            _ => false,
        }
    };
    let todo: Vec<u32> = (0..n).filter(|&i| wanted(m, i)).map(|i| i as u32).collect();
    if todo.is_empty() {
        return 0;
    }
    // The opaque zero, once at the top of the entry block.
    let lfty = m.func_ty(i32t, vec![i32t]);
    m.ptr(lfty);
    let lf = m.function("dx.op.waveGetLaneIndex", lfty, Some(super::Attr::ReadOnly), false);
    let k111 = m.i32(111);
    let li = m.call(0, lf, vec![k111]);
    let seven = m.i32(7);
    let z = m.bin(0, super::Bin::LShr, li, seven);
    let (V::Inst(li_i), V::Inst(z_i)) = (li, z) else { unreachable!() };
    {
        let body = &mut m.blocks[0].body;
        body.retain(|&x| x != li_i && x != z_i);
        body.insert(0, z_i);
        body.insert(0, li_i);
    }
    let rfty = m.func_ty(i32t, vec![i32t, i32t]);
    m.ptr(rfty);
    let rf = m.function("dx.op.waveReadLaneFirst.i32", rfty, Some(super::Attr::NoUnwind), false);
    let k118 = m.i32(118);
    let mut map: std::collections::HashMap<u32, V> = std::collections::HashMap::new();
    let mut made: HashSet<u32> = HashSet::new();
    for &v in &todo {
        let b = block_of[v as usize];
        let is_f = m.insts[v as usize].ty == f32t;
        let start = m.insts.len() as u32;
        let x = if is_f { m.cast(b, super::Cast::Bitcast, V::Inst(v), i32t) } else { V::Inst(v) };
        let t = m.bin(b, super::Bin::Xor, x, z);
        let r = m.call(b, rf, vec![k118, t]);
        let out = if is_f { m.cast(b, super::Cast::Bitcast, r, f32t) } else { r };
        let end = m.insts.len() as u32;
        // Move the new instructions right after v (or to the top of the body for a phi).
        let new: Vec<u32> = (start..end).collect();
        let body = &mut m.blocks[b].body;
        body.retain(|x| !new.contains(x));
        let at = body.iter().position(|&x| x == v).map_or(0, |p| p + 1);
        for (k, &x) in new.iter().enumerate() {
            body.insert(at + k, x);
        }
        made.extend(new);
        map.insert(v, out);
    }
    for i in 0..m.insts.len() {
        if made.contains(&(i as u32)) {
            continue;
        }
        map_operands(&mut m.insts[i].op, |v| match v {
            V::Inst(j) => map.get(&j).copied().unwrap_or(v),
            v => v,
        });
    }
    for bl in &mut m.blocks {
        if let Some(Term::CondBr(c, a, b2)) = bl.term
            && let V::Inst(j) = c
            && let Some(&nv) = map.get(&j)
        {
            bl.term = Some(Term::CondBr(nv, a, b2));
        }
    }
    map.len()
}

pub(super) fn operands_pub(op: &Op, f: impl FnMut(V)) {
    operands(op, f)
}

pub(super) fn map_operands_pub(op: &mut Op, f: impl FnMut(V) -> V) {
    map_operands(op, f)
}
