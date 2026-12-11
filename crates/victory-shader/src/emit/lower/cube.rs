//! Cube and cube array image accesses as the console compiler writes them.
//!
//! A `TextureCube` access is a cube one (`dim:SQ_RSRC_IMG_CUBE`) whose
//! address is the face coordinates (`v_cubesc`/`v_cubetc` over
//! `|v_cubema|`, plus 1.5) and the face (`v_cubeid`); the host takes a
//! direction instead ([`Lower::cube_direction`]). A `TextureCubeArray`
//! access is a 2D-array one through the cube array's descriptor, its face
//! operand `v_cubeid` plus 8 times the rounded slice ([`Lower::cube_array`]):
//! the host's view of that descriptor is a cube array, so the access is
//! lowered as one (DXIL kind 9).

use std::collections::{HashMap, HashSet};

use super::{Bin, Cast, Fields, Inst, Lower, Operand, Reg, Site, Source, V, Value, pred};

thread_local! {
    /// The resource kinds (DXIL's) the console compiler noted for some of
    /// the program's descriptor loads, by the load's byte offset in the code
    /// ([`with_view_kinds`], `crate::native::ProgramNotes`).
    static VIEW_KINDS: std::cell::RefCell<Vec<(u32, u8)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether `v` is a cube face as the console compiler computes one for a
/// cube array access ([`Lower::cube_array`]): `v_cubeid_f32`, a copy of
/// one, or one plus 8.0 times something (`v_mac_f32`/`v_fmac_f32` into it,
/// `v_fma_f32`/`v_mad_f32` with it as the addend), with no modifiers.
fn cube_face(defs: &HashMap<Value, &Inst>, v: Value, depth: u8) -> bool {
    const EIGHT: u32 = 0x4100_0000;
    let Some(inst) = defs.get(&v).filter(|_| depth < 6) else {
        return false;
    };
    let Fields::Valu(x) = &inst.fields else {
        return false;
    };
    if x.neg != 0 || x.abs != 0 || x.omod != 0 || x.clamp || x.dpp.is_some() || x.sdwa.is_some() {
        return false;
    }
    let value = |op: &Operand| match *op {
        Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
        Operand::Scalar { code, .. } => inst.read(Reg::S(code)),
        _ => None,
    };
    let eight = |op: Option<&Operand>| match op {
        Some(Operand::Literal(EIGHT)) => true,
        Some(op @ Operand::Scalar { .. }) => value(op).and_then(|w| defs.get(&w)).is_some_and(|d| {
            d.name() == "s_mov_b32" && matches!(&d.fields, Fields::Sop { src, .. } if src.first() == Some(&Operand::Literal(EIGHT)))
        }),
        _ => false,
    };
    let face = |op: Option<&Operand>| op.and_then(value).is_some_and(|w| cube_face(defs, w, depth + 1));
    match inst.name() {
        "v_cubeid_f32" => true,
        "v_mov_b32" => face(x.src.first()),
        "v_mac_f32" | "v_fmac_f32" => (eight(x.src.first()) || eight(x.src.get(1))) && face(x.dst.as_ref()),
        "v_fma_f32" | "v_mad_f32" => (eight(x.src.first()) || eight(x.src.get(1))) && face(x.src.get(2)),
        _ => false,
    }
}

/// The console value an operand of `inst` reads.
fn read_value(inst: &Inst, op: &Operand) -> Option<Value> {
    match *op {
        Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
        Operand::Scalar { code, .. } => inst.read(Reg::S(code)),
        _ => None,
    }
}

/// A direction as the cube instructions read it: three source values and
/// the negations on them (bit k: source k negated).
pub(super) type Dir = ([Value; 3], u8);

/// `v`'s defining VALU instruction when it is `name` (seen through plain
/// `v_mov_b32` copies), with no modifier but negations of its sources
/// (`VICTORY_CUBE_DIRECT`: the console compiler negates the direction's
/// parts on all four cube instructions alike): its three source values and
/// the negations.
fn cube_op(defs: &HashMap<Value, &Inst>, v: Value, name: &str, depth: u8) -> Option<Dir> {
    let inst = defs.get(&v).filter(|_| depth < 6)?;
    let Fields::Valu(x) = &inst.fields else { return None };
    if x.abs != 0 || x.omod != 0 || x.clamp || x.dpp.is_some() || x.sdwa.is_some() {
        return None;
    }
    if inst.name() == "v_mov_b32" {
        if x.neg != 0 {
            return None;
        }
        return cube_op(defs, read_value(inst, x.src.first()?)?, name, depth + 1);
    }
    if inst.name() != name || x.src.len() < 3 || x.neg & !7 != 0 || (x.neg != 0 && !cube_neg_on()) {
        return None;
    }
    Some(([read_value(inst, &x.src[0])?, read_value(inst, &x.src[1])?, read_value(inst, &x.src[2])?], x.neg & 7))
}

/// `VICTORY_CUBE_NEG` (on; `0`: as before): [`cube_op`] takes cube
/// instructions whose sources are negated.
fn cube_neg_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_CUBE_NEG").is_none_or(|v| v != "0"))
}

/// `v` is `v_rcp_f32(|v_cubema(x, y, z)|)`: the direction.
fn rcp_ma(defs: &HashMap<Value, &Inst>, v: Value) -> Option<Dir> {
    let inst = defs.get(&v)?;
    let Fields::Valu(x) = &inst.fields else { return None };
    if inst.name() != "v_rcp_f32" || x.neg != 0 || x.abs & 1 == 0 || x.omod != 0 || x.clamp || x.dpp.is_some() || x.sdwa.is_some() {
        return None;
    }
    cube_op(defs, read_value(inst, x.src.first()?)?, "v_cubema_f32", 0)
}

/// `v` is a cube face coordinate as the console compiler writes one:
/// `v_cubesc`/`v_cubetc` (`which`) of the direction times `v_rcp_f32` of
/// `|v_cubema|` of it, plus 1.5 (`v_fma`/`v_mad`/`v_fmaak`/`v_madak`).
fn face_coord(defs: &HashMap<Value, &Inst>, v: Value, which: &str, depth: u8) -> Option<Dir> {
    const ONE_AND_HALF: u32 = 0x3FC0_0000;
    let inst = defs.get(&v).filter(|_| depth < 6)?;
    let Fields::Valu(x) = &inst.fields else { return None };
    if x.neg != 0 || x.abs != 0 || x.omod != 0 || x.clamp || x.dpp.is_some() || x.sdwa.is_some() {
        return None;
    }
    // 1.5 itself, or a value moved from it (`v_mov_b32`/`s_mov_b32`).
    fn one_and_half(defs: &HashMap<Value, &Inst>, inst: &Inst, op: &Operand, depth: u8) -> bool {
        if *op == Operand::Literal(ONE_AND_HALF) {
            return true;
        }
        let Some(d) = read_value(inst, op).and_then(|v| defs.get(&v)).filter(|_| depth < 4) else {
            return false;
        };
        match (d.name(), &d.fields) {
            ("v_mov_b32", Fields::Valu(x)) if x.neg == 0 && x.abs == 0 && x.omod == 0 && !x.clamp && x.dpp.is_none() && x.sdwa.is_none() => {
                x.src.first().is_some_and(|o| one_and_half(defs, d, o, depth + 1))
            }
            ("s_mov_b32", Fields::Sop { src, .. }) => src.first().is_some_and(|o| one_and_half(defs, d, o, depth + 1)),
            _ => false,
        }
    }
    let addend_ok = match inst.name() {
        "v_mov_b32" => return face_coord(defs, read_value(inst, x.src.first()?)?, which, depth + 1),
        "v_fma_f32" | "v_mad_f32" | "v_fmaak_f32" | "v_madak_f32" => {
            x.src.len() >= 3 && one_and_half(defs, inst, &x.src[2], 0)
        }
        // dst = src0 × src1 + dst: the addend is the destination's value before.
        "v_mac_f32" | "v_fmac_f32" => x.src.len() >= 2 && x.dst.as_ref().is_some_and(|d| one_and_half(defs, inst, d, 0)),
        _ => return None,
    };
    if !addend_ok {
        return None;
    }
    let (a, b) = (read_value(inst, &x.src[0])?, read_value(inst, &x.src[1])?);
    for (c, r) in [(a, b), (b, a)] {
        if let (Some(d1), Some(d2)) = (cube_op(defs, c, which, 0), rcp_ma(defs, r))
            && d1 == d2
        {
            return Some(d1);
        }
    }
    None
}

/// `VICTORY_CUBE_DIRECT=1`: a cube sample whose face coordinates and face
/// the console compiler made from one direction (`v_cubesc`/`v_cubetc` over
/// `|v_cubema|` plus 1.5, `v_cubeid`) takes that direction as the host's
/// coordinates, without the face coordinates and their way back
/// ([`Lower::cube_direction`]); the hardware works the face out as the
/// console's instructions do. Not with explicit gradients (of the face
/// coordinates). Part of the shader cache's key.
pub fn cube_direct() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_CUBE_DIRECT").is_some_and(|v| v == "1"))
}

/// Runs `lower` with the descriptor loads' noted resource kinds
/// ([`crate::native::DescriptorLoad`]: byte offset, kind).
pub(crate) fn with_view_kinds<R>(kinds: Vec<(u32, u8)>, lower: impl FnOnce() -> R) -> R {
    let before = VIEW_KINDS.replace(kinds);
    let result = lower();
    VIEW_KINDS.set(before);
    result
}

/// Whether a 2D-array image access whose descriptor is a cube array's is
/// lowered as a cube array access (the default; `VICTORY_CUBE_ARRAYS=0`:
/// as a 2D array access, as before).
fn cube_arrays_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_CUBE_ARRAYS").is_none_or(|v| v != "0"))
}

impl Lower<'_> {
    /// The resource kind an image access of `kind` (DXIL's) takes: a 2D
    /// array's sample, gather, level query or size through a cube array's
    /// descriptor ([`Self::cube_array`]) is a cube array's (9).
    pub(super) fn cube_array_kind(&mut self, kind: u32, uav: bool, name: &str, src: &Source) -> u32 {
        let read = name.starts_with("image_sample")
            || name.starts_with("image_gather")
            || name == "image_get_resinfo"
            || name == "image_get_lod";
        if kind == 7 && !uav && read && self.cube_array(src) { 9 } else { kind }
    }

    /// A sample's coordinates as the host takes them, for a cube (kind 5)
    /// or a cube array (9); others are left.
    pub(super) fn cube_coords(&mut self, kind: u32, cs: &mut [V], level_query: bool) {
        match kind {
            5 => {
                // Diagnostics (`VICTORY_CUBE_REPORT=1`, `translate --warm`):
                // which programs sample a cube by face coordinates.
                if victory_core::env::var_os("VICTORY_CUBE_REPORT").is_some() {
                    eprintln!("cube-direction {}", crate::emit::live::label().unwrap_or_default());
                }
                let dir = self.cube_direction(cs[0], cs[1], cs[2]);
                cs[..3].copy_from_slice(&dir);
            }
            9 => self.cube_array_coords(cs, level_query),
            _ => {}
        }
    }

    /// The direction (host values) a cube sample's console address values
    /// `s`, `t` and `face` were made from ([`cube_direct`]), if they were.
    /// `VICTORY_CUBE_REPORT`: why [`Lower::cube_source`] did not match, as the
    /// defining instructions of s, t and the face (two levels).
    pub(super) fn cube_why(&mut self, s: Value, t: Value, face: Value) -> String {
        let _ = self.cube_source(s, t, face);
        let defs = self.cube_defs.as_ref().expect("made by cube_source");
        let show = |v: Value| -> String {
            let Some(i) = defs.get(&v) else { return "-".into() };
            let mut out = i.name().to_string();
            if let Fields::Valu(x) = &i.fields {
                if x.neg != 0 || x.abs != 0 { out.push_str(&format!("[n{}a{}]", x.neg, x.abs)); }
                let subs: Vec<String> = x.src.iter().take(3).map(|o| match read_value(i, o).and_then(|w| defs.get(&w)) {
                    Some(d) => d.name().to_string(),
                    None => format!("{o:?}").chars().take(18).collect(),
                }).collect();
                out.push_str(&format!("({})", subs.join(",")));
            }
            out
        };
        let parts = [
            face_coord(defs, s, "v_cubesc_f32", 0).is_some(),
            face_coord(defs, t, "v_cubetc_f32", 0).is_some(),
            cube_op(defs, face, "v_cubeid_f32", 0).is_some(),
        ];
        format!("ok={}{}{} s={} t={} f={}", u8::from(parts[0]), u8::from(parts[1]), u8::from(parts[2]), show(s), show(t), show(face))
    }

    pub(super) fn cube_source(&mut self, s: Value, t: Value, face: Value) -> Option<[V; 3]> {
        if self.cube_defs.is_none() {
            let mut defs: HashMap<Value, &Inst> = HashMap::new();
            for block in &self.x.p.blocks {
                for inst in &block.insts {
                    for &(_, v) in &inst.writes {
                        defs.insert(v, inst);
                    }
                }
            }
            self.cube_defs = Some(defs);
        }
        let defs = self.cube_defs.as_ref().expect("just made");
        let ds = face_coord(defs, s, "v_cubesc_f32", 0)?;
        let dt = face_coord(defs, t, "v_cubetc_f32", 0)?;
        let df = cube_op(defs, face, "v_cubeid_f32", 0)?;
        if ds != dt || ds != df {
            return None;
        }
        let (values, neg) = ds;
        let mut out = [V::Const(0); 3];
        for (k, (o, v)) in out.iter_mut().zip(values).enumerate() {
            *o = self.float_of(v).ok()?;
            if neg >> k & 1 != 0 {
                let z = self.s.m.f32(0x8000_0000);
                *o = self.s.m.bin(self.cur, Bin::Sub, z, *o);
            }
        }
        Some(out)
    }

    /// A cube array access's coordinates as the host takes them: `cs[2]`,
    /// the face plus 8 × the cube's index (the slice the code rounded),
    /// becomes the direction and the cube's index (none for a level query).
    fn cube_array_coords(&mut self, cs: &mut [V], level_query: bool) {
        let c = self.cur;
        let (eighth, eight) = (self.s.m.f32(0.125f32.to_bits()), self.s.m.f32(8.0f32.to_bits()));
        let cube = self.s.m.bin(c, Bin::Mul, cs[2], eighth);
        let cube = self.unary(27, cube); // round toward -inf
        let base = self.s.m.bin(c, Bin::Mul, cube, eight);
        let face = self.s.m.bin(c, Bin::Sub, cs[2], base);
        let dir = self.cube_direction(cs[0], cs[1], face);
        cs[..3].copy_from_slice(&dir);
        cs[3] = if level_query { self.s.m.undef(self.s.t.f32) } else { cube };
    }

    /// Whether the descriptor `src` of a 2D-array image access is a cube
    /// array's. The console compiler writes every access of a
    /// `TextureCubeArray` (samples, gathers, level queries, sizes) as one of
    /// a 2D array (`dim:SQ_RSRC_IMG_2D_ARRAY`) with the face coordinates
    /// (`v_cubesc`/`v_cubetc` over `|v_cubema|`, plus 1.5) and the face
    /// `v_cubeid` plus 8 × the rounded slice; the descriptor is a cube's
    /// (checked against its compiler, GDK 2610, for every such method). Its
    /// `TextureCube` accesses are cube ones (`dim:SQ_RSRC_IMG_CUBE`) with the
    /// bare face, so a cube array is never read through those.
    ///
    /// A descriptor is a cube array's when the compiler's notes say so for
    /// the load it comes from ([`with_view_kinds`]), or when some 2D-array
    /// access through it takes an address the face makes (`v_cubeid`, alone
    /// or plus 8 × something); a note of another kind says it is not.
    fn cube_array(&mut self, src: &Source) -> bool {
        if !cube_arrays_on() {
            return false;
        }
        if self.cube_arrays.is_none() {
            self.cube_arrays = Some(self.find_cube_arrays());
        }
        let set = self.cube_arrays.as_ref().expect("just made");
        src.leaves().iter().any(|l| matches!(l, Source::Loaded { load, .. } if set.contains(load)))
    }

    fn find_cube_arrays(&self) -> HashSet<Site> {
        let p = self.x.p;
        let kinds = VIEW_KINDS.with_borrow(Clone::clone);
        let mut defs: HashMap<Value, &Inst> = HashMap::new();
        let mut noted: HashMap<Site, u8> = HashMap::new();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    defs.insert(v, inst);
                }
                if inst.name().starts_with("s_load_dword")
                    && let Some(&(_, kind)) = kinds.iter().find(|k| k.0 as usize == inst.machine.offset)
                {
                    noted.insert((b, i), kind);
                }
            }
        }
        let mut found: HashSet<Site> =
            noted.iter().filter(|(_, k)| **k == crate::native::KIND_TEXTURE_CUBE_ARRAY).map(|(s, _)| *s).collect();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let Fields::Image { dim: 5, addr, a16: false, .. } = &inst.fields else {
                    continue;
                };
                let face = addr.iter().any(|a| match *a {
                    Operand::Vector { reg, dwords } => (0..dwords)
                        .filter_map(|k| inst.read(Reg::V(reg + k)))
                        .any(|v| cube_face(&defs, v, 0)),
                    _ => false,
                });
                if !face {
                    continue;
                }
                if let Some(src) = self.descriptors.get(&((b, i), false)) {
                    for leaf in src.leaves() {
                        if let Source::Loaded { load, .. } = leaf {
                            found.insert(*load);
                        }
                    }
                }
            }
        }
        found.retain(|s| noted.get(s).is_none_or(|&k| k == crate::native::KIND_TEXTURE_CUBE_ARRAY));
        found
    }

    /// `v_cubeid/sc/tc/ma_f32` of `(x, y, z)` (`VICTORY_CUBE_LEAN=1`): the
    /// major axis (z when |z| >= |x| and |z| >= |y|, else y when |y| >= |x|,
    /// else x), its coordinate `m` and whether `m < 0`, made once for the
    /// four in a block, and each result from them:
    /// - id: 4, 2 or 0 by the axis, plus 1 where `m < 0`;
    /// - sc: x (z or y major) or -z (x major), its sign flipped where
    ///   `m < 0` unless y is major;
    /// - tc: -y, or where y is major z with its sign flipped where `m < 0`;
    /// - ma: 2 m.
    /// The same results as the separate forms (`isa_tests`).
    pub(super) fn cube_lean(&mut self, name: &str, x: V, y: V, z: V) -> V {
        let c = self.cur;
        let key = (c, x, y, z);
        let parts = match self.cube_parts.get(&key) {
            Some(p) => *p,
            None => {
                let (ax, ay, az) = (self.unary(6, x), self.unary(6, y), self.unary(6, z));
                let zx = self.s.m.cmp(c, pred::OGE, az, ax);
                let zy = self.s.m.cmp(c, pred::OGE, az, ay);
                let zmaj = self.s.m.bin(c, Bin::And, zx, zy);
                let yx = self.s.m.cmp(c, pred::OGE, ay, ax);
                let t = self.s.m.bool(true);
                let nz = self.s.m.bin(c, Bin::Xor, zmaj, t);
                // y major: not z major and |y| >= |x|; x major: neither.
                let ymaj = self.s.m.bin(c, Bin::And, nz, yx);
                let yz = self.s.m.bin(c, Bin::Or, zmaj, ymaj);
                let xmaj = self.s.m.bin(c, Bin::Xor, yz, t);
                let m = self.s.m.select(c, ymaj, y, x);
                let m = self.s.m.select(c, zmaj, z, m);
                let zero = self.s.m.f32(0);
                let neg = self.s.m.cmp(c, pred::OLT, m, zero);
                let p = [zmaj, ymaj, xmaj, m, neg];
                self.cube_parts.insert(key, p);
                p
            }
        };
        let [zmaj, ymaj, xmaj, m, neg] = parts;
        let k = |l: &mut Self, v: f32| l.s.m.f32(v.to_bits());
        let minus = |l: &mut Self, v: V| {
            let z = l.s.m.f32(0x8000_0000);
            l.s.m.bin(c, Bin::Sub, z, v)
        };
        match name {
            "v_cubeid_f32" => {
                let (f4, f2, f0) = (k(self, 4.0), k(self, 2.0), k(self, 0.0));
                let base = self.s.m.select(c, ymaj, f2, f0);
                let base = self.s.m.select(c, zmaj, f4, base);
                let (one, zero) = (k(self, 1.0), k(self, 0.0));
                let add = self.s.m.select(c, neg, one, zero);
                self.s.m.bin(c, Bin::Add, base, add)
            }
            "v_cubesc_f32" => {
                let mz = minus(self, z);
                let t = self.s.m.select(c, xmaj, mz, x);
                let tr = self.s.m.bool(true);
                let not_y = self.s.m.bin(c, Bin::Xor, ymaj, tr);
                let flip = self.s.m.bin(c, Bin::And, neg, not_y);
                let mt = minus(self, t);
                self.s.m.select(c, flip, mt, t)
            }
            "v_cubetc_f32" => {
                let (my, mz) = (minus(self, y), minus(self, z));
                let yf = self.s.m.select(c, neg, mz, z);
                self.s.m.select(c, ymaj, yf, my)
            }
            _ => {
                let two = k(self, 2.0);
                self.s.m.bin(c, Bin::Mul, m, two)
            }
        }
    }

    /// The direction a cube sample's face coordinates stand for: the
    /// console takes s and t in [1, 2] (`v_cubesc`/`v_cubetc` over
    /// `|v_cubema|`, plus 1.5) and the face id (`v_cubeid`), which the
    /// host's cube sampling turns back into the same texel. A cube array's
    /// face operand adds 8 × the slice ([`Lower::cube_array`]); the caller
    /// takes that apart first.
    pub(super) fn cube_direction(&mut self, s: V, t: V, face: V) -> [V; 3] {
        let c = self.cur;
        let k = |l: &mut Self, v: f32| l.s.m.f32(v.to_bits());
        let (two, three) = (k(self, 2.0), k(self, 3.0));
        let u = self.s.m.bin(c, Bin::Mul, s, two);
        let u = self.s.m.bin(c, Bin::Sub, u, three);
        let v = self.s.m.bin(c, Bin::Mul, t, two);
        let v = self.s.m.bin(c, Bin::Sub, v, three);
        let z = self.s.m.f32(0x8000_0000);
        let (nu, nv) = (
            self.s.m.bin(c, Bin::Sub, z, u),
            self.s.m.bin(c, Bin::Sub, z, v),
        );
        let (one, mone) = (k(self, 1.0), k(self, -1.0));
        let f = self.s.m.cast(c, Cast::FpToUi, face, self.s.t.i32);
        // Per face +x, -x, +y, -y, +z, -z.
        let table = [
            [one, mone, u, u, u, nu],
            [nv, nv, one, mone, nv, nv],
            [nu, u, v, nv, one, mone],
        ];
        table.map(|row| {
            let mut r = row[0];
            for (n, &x) in row.iter().enumerate().skip(1) {
                let kn = self.s.m.i32(n as u32);
                let is = self.s.m.cmp(c, pred::EQ, f, kn);
                r = self.s.m.select(c, is, x, r);
            }
            r
        })
    }
}
