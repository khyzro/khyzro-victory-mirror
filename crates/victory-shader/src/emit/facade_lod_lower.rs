//! Capture selected filtered 2D samples at registered material pixels.

use super::*;
use crate::emit::facade_lod::{self, HEADER_BYTES, RECORDS, SLOT, WORDS};

impl Lower<'_> {
    pub(super) fn vehicle_palette_sample(
        &mut self, pc: usize, source: &Source, image: V, uv_layer: [V; 3],
        rgba: V, guard: Option<V>,
    ) {
        let Some((shader, settings)) = facade_lod::vehicle_palette_site(pc) else { return };
        let Ok(title_slot) = self.lane_heap_index(source, false) else { return };
        let Some((mut fields, record)) = self.vehicle_record(shader, pc, 3, settings, guard) else { return };
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let undef = self.s.m.undef(self.s.t.i32);
        let dims_ty = self.s.m.named_struct("dx.types.Dimensions", vec![self.s.t.i32; 4]);
        let dims = self.s.op(c, "getDimensions", Attr::ReadOnly, dims_ty, 72, &[image, zero]);
        let [width, height, layers] = [0, 1, 2].map(|i| self.s.m.extract(c, dims, i));
        let [u, v, layer] = uv_layer;
        let [column, row, slice] = std::array::from_fn(|i| {
            let size = [width, height, layers][i];
            let one = self.s.m.i32(1);
            let size = self.s.op(c, "binary.i32", Attr::ReadNone, self.s.t.i32, 39, &[size, one]);
            let last = self.s.m.bin(c, Bin::Sub, size, one);
            let last = self.s.m.cast(c, Cast::UiToFp, last, self.s.t.f32);
            let coord = uv_layer[i];
            let texel = if i < 2 {
                let size = self.s.m.cast(c, Cast::UiToFp, size, self.s.t.f32);
                let coord = self.unary(7, coord);
                self.s.m.bin(c, Bin::Mul, coord, size)
            } else {
                let rounded = self.unary(26, coord);
                let zero = self.s.m.f32(0);
                self.binary(35, rounded, zero)
            };
            let texel = self.binary(36, texel, last);
            self.s.m.cast(c, Cast::FpToUi, texel, self.s.t.i32)
        });
        // The explicit texel read isolates the resource bytes from sampler filtering.
        let point = self.s.op(c, "textureLoad.f32", Attr::ReadOnly, self.s.t.res_ret, 66,
            &[image, zero, column, row, slice, undef, undef, undef]);
        fields[5] = title_slot;
        fields[6] = self.facade_host_slot(title_slot);
        fields[7..10].copy_from_slice(&[width, height, layers]);
        fields[10] = self.as_int(layer);
        fields[11] = self.s.m.i32(1);
        fields[12..14].copy_from_slice(&[u, v].map(|value| self.as_int(value)));
        fields[18..21].copy_from_slice(&[column, row, slice]);
        for (channel, point_field) in [21, 24, 25].into_iter().enumerate() {
            let value = self.s.m.extract(c, rgba, channel as u32);
            fields[14 + channel] = self.as_int(value);
            let value = self.s.m.extract(c, point, channel as u32);
            fields[point_field] = self.as_int(value);
        }
        fields[26] = self.s.m.i32(7);
        self.finish_facade_record(record, fields);
    }

    pub(super) fn facade_lod(
        &mut self,
        pc: usize,
        dmask: u8,
        source: &Source,
        sample: [V; 5],
        guard: Option<V>,
    ) -> Option<(V, V)> {
        let (shader, settings) = facade_lod::selected(pc, dmask)?;
        let [image, sampler, u, v, rgba] = sample;
        let uv = [u, v];
        let title_slot = self.lane_heap_index(source, false).ok()?;
        if settings.vehicle {
            if let Some((mut fields, record)) = self.vehicle_record(shader, pc, 3, settings, guard) {
                fields[5] = title_slot;
                fields[6] = self.facade_host_slot(title_slot);
                fields[12..14].copy_from_slice(&uv.map(|f| self.as_int(f)));
                fields[26] = self.s.m.i32(u32::from(dmask));
                for channel in 0..4u32 {
                    if u32::from(dmask) & (1 << channel) != 0 {
                        let component = self.s.m.extract(self.cur, rgba, channel);
                        fields[14 + channel as usize] = self.as_int(component);
                    }
                }
                self.finish_facade_record(record, fields);
            }
            return None;
        }
        let c = self.cur;
        let f32t = self.s.t.f32;
        let i32t = self.s.t.i32;
        let undef_f = self.s.m.undef(f32t);
        let undef_i = self.s.m.undef(i32t);

        // Implicit screen derivatives must run on the sample's original
        // control-flow path, before selecting individual probe pixels.
        let lod = [true, false].map(|clamped| {
            let mode = self.s.m.bool(clamped);
            self.s.op(
                c,
                "calculateLOD.f32",
                Attr::ReadOnly,
                f32t,
                81,
                &[image, sampler, uv[0], uv[1], undef_f, mode],
            )
        });
        let gradients = [(85, uv[0]), (85, uv[1]), (86, uv[0]), (86, uv[1])].map(|(opcode, v)| {
            self.s
                .op(c, "unary.f32", Attr::ReadNone, f32t, opcode, &[v])
        });
        let mip0_at = |lower: &mut Self, block: usize| {
            let level = lower.s.m.f32(0);
            let zero = lower.s.m.i32(0);
            lower.s.op(
                block,
                "sampleLevel.f32",
                Attr::ReadOnly,
                lower.s.t.res_ret,
                62,
                &[
                    image, sampler, uv[0], uv[1], undef_f, undef_f, zero, zero, undef_i, level,
                ],
            )
        };
        let forced = settings.force0.as_ref().map(|slots| {
            let mut enabled = self.s.m.bool(slots.is_empty());
            for &slot in slots {
                let slot = self.s.m.i32(slot);
                let matches = self.s.m.cmp(c, pred::EQ, title_slot, slot);
                enabled = self.s.m.bin(c, Bin::Or, enabled, matches);
            }
            (enabled, mip0_at(self, c))
        });
        let ([x, y, z], record) = self.facade_record(settings, guard)?;
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let mips = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
        let shape = self
            .s
            .op(c, "getDimensions", Attr::ReadOnly, mips, 72, &[image, zero]);
        let [width, height, levels] = [0, 1, 3].map(|i| self.s.m.extract(c, shape, i));
        let host_slot = self.facade_host_slot(title_slot);
        let sampled = [0, 1, 2, 3].map(|i| {
            let f = self.s.m.extract(c, rgba, i);
            self.as_int(f)
        });
        let mip0 = if settings.mip0 || forced.is_some() {
            let level = forced.map_or_else(|| mip0_at(self, c), |(_, result)| result);
            [0, 1, 2, 3].map(|i| {
                let f = self.s.m.extract(c, level, i);
                self.as_int(f)
            })
        } else {
            [self.s.m.i32(f32::NAN.to_bits()); 4]
        };
        let shader = self.s.m.i32(shader);
        let pc = self.s.m.i32(pc as u32);
        let fields: [V; WORDS as usize] = [
            shader,
            pc,
            x,
            y,
            z,
            title_slot,
            host_slot,
            width,
            height,
            levels,
            self.as_int(lod[0]),
            self.as_int(lod[1]),
            self.as_int(uv[0]),
            self.as_int(uv[1]),
            sampled[0],
            sampled[1],
            sampled[2],
            mip0[0],
            mip0[1],
            mip0[2],
            self.as_int(gradients[0]),
            self.as_int(gradients[1]),
            self.as_int(gradients[2]),
            self.as_int(gradients[3]),
            sampled[3],
            mip0[3],
            self.s.m.i32(u32::from(dmask)),
            zero,
        ];
        self.finish_facade_record(record, fields);
        forced
    }

    pub(super) fn facade_color_term(&mut self, pc: usize, operands: [V; 3], addend: Option<V>, guard: Option<V>) {
        let Some((id, settings)) = facade_lod::color_term(pc) else { return };
        if settings.vehicle {
            if let Some((mut fields, record)) = self.vehicle_record(id, pc, 4, settings, guard) {
                fields[14..17].copy_from_slice(&operands.map(|value| self.as_int(value)));
                if let Some(addend) = addend {
                    fields[17] = self.as_int(addend);
                }
                self.finish_facade_record(record, fields);
            }
            return;
        }
        let Some(([x, y, z], record)) = self.facade_record(settings, guard) else { return };
        let mut fields = [self.s.m.i32(0); WORDS as usize];
        fields[0] = self.s.m.i32(id);
        fields[1] = self.s.m.i32(pc as u32);
        fields[2..5].copy_from_slice(&[x,y,z]);
        let values = operands.map(|value| self.as_int(value));
        fields[14..17].copy_from_slice(&values);
        if let Some(addend) = addend {
            fields[17] = self.as_int(addend);
        }
        fields[27] = self.s.m.i32(1);
        self.finish_facade_record(record, fields);
    }

    pub(super) fn vehicle_scalar(&mut self, pc: usize, address: V, value: V) {
        let base_site = facade_lod::vehicle_palette_base_site(pc);
        let Some((id, settings)) = base_site.or_else(|| facade_lod::vehicle_scalar(pc)) else { return };
        let Some((mut fields, record)) = self.vehicle_record(id, pc, 5, settings, None) else { return };
        if base_site.is_some() {
            fields[11] = self.s.m.i32(2);
        }
        fields[14] = address;
        fields[15] = value;
        self.finish_facade_record(record, fields);
    }

    pub(super) fn vehicle_palette_word(&mut self, pc: usize, address: V, value: V, guard: Option<V>) {
        let Some((id, settings)) = facade_lod::vehicle_palette_word_site(pc) else { return };
        let Some((mut fields, record)) = self.vehicle_record(id, pc, 5, settings, guard) else { return };
        fields[11] = self.s.m.i32(1);
        fields[14] = address;
        fields[15] = value;
        self.finish_facade_record(record, fields);
    }

    fn facade_host_slot(&mut self, title_slot: V) -> V {
        let limit = super::super::shader::view_heap_limit();
        if limit == 0 { return title_slot; }
        let limit = self.s.m.i32(limit);
        self.s.op(self.cur, "binary.i32", Attr::ReadNone, self.s.t.i32, 40, &[title_slot, limit])
    }

    fn facade_pixel(&mut self) -> Option<[V; 3]> {
        let [Val::I32(x), Val::I32(y), Val::I32(z)] = [
            self.input(Input::Position(0)),
            self.input(Input::Position(1)),
            self.input(Input::Position(2)),
        ] else { return None };
        let [x, y] = [x, y].map(|bits| {
            let coord = self.s.m.cast(self.cur, Cast::Bitcast, bits, self.s.t.f32);
            self.s.m.cast(self.cur, Cast::FpToUi, coord, self.s.t.i32)
        });
        Some([x, y, z])
    }

    fn vehicle_record(
        &mut self, shader: u32, pc: usize, kind: u32, settings: &facade_lod::Settings, guard: Option<V>,
    ) -> Option<([V; WORDS as usize], FacadeRecord)> {
        let [x, y, z] = self.facade_pixel()?;
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let four = self.s.m.i32(4);
        let mask = self.s.m.i8(7);
        let undef = self.s.m.undef(self.s.t.i32);
        let output = self.s.root_uav_handle(SLOT);
        let header = self.s.op(c, "rawBufferLoad.f32", Attr::ReadOnly, self.s.t.res_ret, 139,
            &[output, four, undef, mask, four]);
        let [token, packed_origin, request] = [0, 1, 2].map(|i| {
            let word = self.s.m.extract(c, header, i);
            self.as_int(word)
        });
        let x_mask = self.s.m.i32(0xffff);
        let shift = self.s.m.i32(16);
        let left = self.s.m.bin(c, Bin::And, packed_origin, x_mask);
        let top = self.s.m.bin(c, Bin::LShr, packed_origin, shift);
        let mut selected = self.s.m.cmp(c, pred::NE, token, zero);
        let stride_mask = self.s.m.i32(settings.stride - 1);
        let side = self.s.m.i32(facade_lod::VEHICLE_SIDE);
        for (coord, origin) in [(x, left), (y, top)] {
            let relative = self.s.m.bin(c, Bin::Sub, coord, origin);
            let within = self.s.m.cmp(c, pred::IULT, relative, side);
            let phase = self.s.m.bin(c, Bin::And, relative, stride_mask);
            let grid = self.s.m.cmp(c, pred::EQ, phase, zero);
            let hit = self.s.m.bin(c, Bin::And, within, grid);
            selected = self.s.m.bin(c, Bin::And, selected, hit);
        }
        if let Some(active) = guard {
            selected = self.s.m.bin(c, Bin::And, selected, active);
        }
        let mut fields = [zero; WORDS as usize];
        fields[..5].copy_from_slice(&[self.s.m.i32(shader), self.s.m.i32(pc as u32), x, y, z]);
        fields[22] = request;
        fields[23] = token;
        fields[27] = self.s.m.i32(kind);
        Some((fields, self.begin_facade_record(selected, facade_lod::VEHICLE_RECORDS)))
    }

    fn facade_record(
        &mut self, settings: &facade_lod::Settings, guard: Option<V>,
    ) -> Option<([V; 3], FacadeRecord)> {
        let [x, y, z] = self.facade_pixel()?;
        let c = self.cur;
        let mut selected = self.s.m.bool(false);
        let stride_mask = self.s.m.i32(settings.stride - 1);
        let zero = self.s.m.i32(0);
        for &[x0, y0, x1, y1] in &settings.rects {
            let mut inside = self.s.m.bool(true);
            for (coord, first, end) in [(x, x0, x1), (y, y0, y1)] {
                let first = self.s.m.i32(first);
                let end = self.s.m.i32(end);
                let relative = self.s.m.bin(c, Bin::Sub, coord, first);
                let length = self.s.m.bin(c, Bin::Sub, end, first);
                let within = self.s.m.cmp(c, pred::IULT, relative, length);
                let phase = self.s.m.bin(c, Bin::And, relative, stride_mask);
                let grid = self.s.m.cmp(c, pred::EQ, phase, zero);
                let hit = self.s.m.bin(c, Bin::And, within, grid);
                inside = self.s.m.bin(c, Bin::And, inside, hit);
            }
            selected = self.s.m.bin(c, Bin::Or, selected, inside);
        }
        if let Some(active) = guard {
            selected = self.s.m.bin(c, Bin::And, selected, active);
        }

        let record = self.begin_facade_record(selected, RECORDS);
        Some(([x, y, z], record))
    }

    /// Both texture loads keep their original results. Sample one thread in
    /// eight on the mesh chosen by the draw recorder and read the real SRV width.
    pub(super) fn mesh_palette_lookup(&mut self, pc: usize, source: &Source, image: V, coord: V, rgba: V, guard: Option<V>) {
        if !facade_lod::mesh_lookup(pc) { return; }
        let Ok(slot) = self.lane_heap_index(source, false) else { return };
        let c = self.cur;
        let i32t = self.s.t.i32;
        let shape = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
        let zero = self.s.m.i32(0);
        let dim = self.s.op(c, "getDimensions", Attr::ReadOnly, shape, 72, &[image, zero]);
        let width = self.s.m.extract(c, dim, 0);
        let rgb = [0, 1, 2].map(|ch| {
            let v = self.s.m.extract(c, rgba, ch);
            self.as_int(v)
        });
        let lane = self.s.op(c, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let group = self.s.op(c, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        let seven = self.s.m.i32(7);
        let phase = self.s.m.bin(c, Bin::And, lane, seven);
        let sparse = self.s.m.cmp(c, pred::EQ, phase, zero);
        let out = self.s.root_uav_handle(SLOT);
        let four = self.s.m.i32(4);
        let one = self.s.m.i8(1);
        let undef = self.s.m.undef(i32t);
        let tag = self.s.op(c, "rawBufferLoad.f32", Attr::ReadOnly, self.s.t.res_ret, 139, &[out, four, undef, one, four]);
        let tag = self.s.m.extract(c, tag, 0);
        let tag = self.as_int(tag);
        let mut selected = self.s.m.cmp(c, pred::NE, tag, zero);
        selected = self.s.m.bin(c, Bin::And, selected, sparse);
        if let Some(active) = guard { selected = self.s.m.bin(c, Bin::And, selected, active); }
        let record = self.begin_facade_record(selected, RECORDS);
        let mut fields = [zero; WORDS as usize];
        fields[..7].copy_from_slice(&[four, self.s.m.i32(pc as u32), group, lane, coord, slot, width]);
        fields[14..17].copy_from_slice(&rgb);
        fields[27] = self.s.m.i32(2);
        self.finish_facade_record(record, fields);
    }

    fn begin_facade_record(&mut self, selected: V, capacity: u32) -> FacadeRecord {
        let i32t = self.s.t.i32;
        let undef_i = self.s.m.undef(i32t);
        let zero = self.s.m.i32(0);
        let output = self.s.root_uav_handle(SLOT);
        let wrote = self.begin_guarded(Some(selected));
        let one = self.s.m.i32(1);
        let index = self.s.op(
            self.cur,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            i32t,
            78,
            &[output, zero, zero, undef_i, undef_i, one],
        );
        let cap = self.s.m.i32(capacity);
        let has_room = self.s.m.cmp(self.cur, pred::IULT, index, cap);
        let bounded = self.begin_guarded(Some(has_room));
        FacadeRecord { output, index, wrote, bounded }
    }

    fn finish_facade_record(&mut self, record: FacadeRecord, fields: [V; WORDS as usize]) {
        let FacadeRecord { output, index, wrote, bounded } = record;
        let c = self.cur;
        let undef_i = self.s.m.undef(self.s.t.i32);
        let stride = self.s.m.i32(WORDS * 4);
        let start = self.s.m.bin(c, Bin::Mul, index, stride);
        let align = self.s.m.i32(4);
        let all = self.s.m.i8(15);
        for (i, part) in fields.chunks_exact(4).enumerate() {
            let offset = self.s.m.i32(HEADER_BYTES + i as u32 * 16);
            let offset = self.s.m.bin(c, Bin::Add, start, offset);
            self.s.op(
                c,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                self.s.t.void,
                140,
                &[
                    output, offset, undef_i, part[0], part[1], part[2], part[3], all, align,
                ],
            );
        }
        self.end_guarded(bounded, &[]);
        self.end_guarded(wrote, &[]);
    }
}

struct FacadeRecord {
    output: V,
    index: V,
    wrote: Option<(usize, usize)>,
    bounded: Option<(usize, usize)>,
}
