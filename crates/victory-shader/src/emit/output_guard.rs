//! Limits only the color sent to the game, at its existing store. Recurrent
//! state and the raw history output keep the values computed by the program.
use super::*;
use std::cell::Cell;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn enabled() -> bool {
    ACTIVE.get()
}

pub(crate) fn with_output_guard<R>(work: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.set(self.0);
        }
    }
    let _restore = Restore(ACTIVE.replace(true));
    work()
}

impl Lower<'_> {
    pub(super) fn guard_external_color(
        &mut self,
        output: V,
        coords: &[V],
        color: &mut [V],
    ) -> Result<(), Why> {
        let view = self
            .x
            .native
            .used
            .iter()
            .find(|u| {
                u.root == RootType::Table
                    && u.slot == 1
                    && u.kind == ResourceType::Srv
                    && u.lower_bound == 3
                    && u.table_offset_dwords == 24
            })
            .ok_or("current color descriptor for the external output")?;
        let param = self
            .x
            .native
            .layout
            .iter()
            .position(|p| p.root == RootType::Table && p.slot == view.slot)
            .ok_or("current color table for the external output")?;
        let Val::I32(base) = self.user(param, 0) else {
            return Err("current color table address");
        };
        let block = self.cur;
        let offset = self.s.m.i32(view.table_offset_dwords * 4);
        let address = self.s.m.bin(block, Bin::Add, base, offset);
        let shift = self.s.m.i32(5);
        let index = self.s.m.bin(block, Bin::LShr, address, shift);
        let current = self
            .s
            .heap_handle_at(block, index, false, false, (2, 0x409), false);
        let (int, float) = (self.s.t.i32, self.s.t.f32);
        let mip = self.s.m.i32(0);
        let undef = self.s.m.undef(int);
        let dims = self.s.m.named_struct("dx.types.Dimensions", vec![int; 4]);
        let src = self.s.op(
            block,
            "getDimensions",
            Attr::ReadOnly,
            dims,
            72,
            &[current, mip],
        );
        let dst = self.s.op(
            block,
            "getDimensions",
            Attr::ReadOnly,
            dims,
            72,
            &[output, undef],
        );
        // A null view has zero extent. Keep the shader's original color
        // while a scene changes its bindings, and do no coordinate math
        // against a zero-sized image.
        let extents =
            [src, dst].map(|image| [0, 1].map(|axis| self.s.m.extract(block, image, axis)));
        let [valid_src, valid_dst] = extents.map(|[w, h]| {
            let w = self.s.m.cmp(block, pred::NE, w, mip);
            let h = self.s.m.cmp(block, pred::NE, h, mip);
            self.s.m.bin(block, Bin::And, w, h)
        });
        let both = self.s.m.bin(block, Bin::And, valid_src, valid_dst);
        let bound = self.begin_guarded(Some(both));
        let block = self.cur;
        let half = self.s.m.f32(0.5f32.to_bits());
        let one = self.s.m.f32(1f32.to_bits());
        let zero = self.s.m.f32(0);
        let mut x_y = [[undef; 2]; 2];
        for axis in 0..2 {
            let sw = extents[0][axis];
            let dw = extents[1][axis];
            let sw = self.s.m.cast(block, Cast::UiToFp, sw, float);
            let dw = self.s.m.cast(block, Cast::UiToFp, dw, float);
            let pos = self.s.m.cast(block, Cast::UiToFp, coords[axis], float);
            let center = self.s.m.bin(block, Bin::Add, pos, half);
            let scaled = self.s.m.bin(block, Bin::Mul, center, sw);
            let pixel = self.s.m.bin(block, Bin::SDiv, scaled, dw);
            let origin = self.s.m.bin(block, Bin::Sub, pixel, half);
            let first = self.unary(27, origin); // floor
            let next = self.s.m.bin(block, Bin::Add, first, one);
            let last = self.s.m.bin(block, Bin::Sub, sw, one);
            for (k, p) in [first, next].into_iter().enumerate() {
                let p = self.binary(35, p, zero);
                let p = self.binary(36, p, last);
                x_y[axis][k] = self.s.m.cast(block, Cast::FpToSi, p, int);
            }
        }
        let read = |s: &mut Self, x: usize, y: usize| {
            let b = s.cur;
            let texel = s.s.op(
                b,
                "textureLoad.f32",
                Attr::ReadOnly,
                s.s.t.res_ret,
                66,
                &[
                    current, mip, x_y[0][x], x_y[1][y], undef, undef, undef, undef,
                ],
            );
            [0, 1, 2].map(|k| s.s.m.extract(b, texel, k))
        };
        let a = read(self, 0, 0);
        let bias = self.s.m.f32(0.0015f32.to_bits());
        // In HDR sky, ten percent of the absolute channel value preserved
        // several old silhouettes even after the source footprint was clear.
        // Keep headroom for RGB9E5 quantization; reserve reconstruction
        // overshoot for places where the current texels actually vary.
        let relative = self.s.m.f32(0.004f32.to_bits());
        let span = self.s.m.f32(0.35f32.to_bits());
        let outside = [0, 1, 2].map(|k| {
            let error = self.s.m.bin(block, Bin::Sub, color[k], a[k]);
            let abs = self.unary(6, error);
            let margin = self.s.m.bin(block, Bin::Mul, relative, a[k]);
            let margin = self.s.m.bin(block, Bin::Add, bias, margin);
            self.s.m.cmp(block, pred::OGT, abs, margin)
        });
        let any = self.s.m.bin(block, Bin::Or, outside[0], outside[1]);
        let any = self.s.m.bin(block, Bin::Or, any, outside[2]);
        let guarded = self.begin_guarded(Some(any));
        let b = read(self, 1, 0);
        let c = read(self, 0, 1);
        let d = read(self, 1, 1);
        let block = self.cur;
        let pairs = [0, 1, 2].map(|k| {
            let lo1 = self.binary(36, a[k], b[k]);
            let lo2 = self.binary(36, c[k], d[k]);
            let lo = self.binary(36, lo1, lo2);
            let hi1 = self.binary(35, a[k], b[k]);
            let hi2 = self.binary(35, c[k], d[k]);
            let hi = self.binary(35, hi1, hi2);
            let range = self.s.m.bin(block, Bin::Sub, hi, lo);
            let width = self.s.m.bin(block, Bin::Mul, range, span);
            let base = self.s.m.bin(block, Bin::Add, bias, width);
            let headroom = self.s.m.bin(block, Bin::Mul, relative, hi);
            let margin = self.s.m.bin(block, Bin::Add, base, headroom);
            let low = self.s.m.bin(block, Bin::Sub, lo, margin);
            let low = self.binary(35, zero, low);
            let high = self.s.m.bin(block, Bin::Add, hi, margin);
            let inside = self.binary(35, color[k], low);
            (self.binary(36, inside, high), color[k])
        });
        let limited = self.end_guarded(guarded, &pairs);
        let with_input = [0, 1, 2].map(|k| (limited[k], color[k]));
        color[..3].copy_from_slice(&self.end_guarded(bound, &with_input));
        Ok(())
    }
}
