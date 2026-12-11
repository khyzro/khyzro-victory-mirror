use super::WRITES_MOST;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Write {
    pub backing: usize,
    pub address: u64,
    pub offset: u64,
    pub len: u64,
}

#[derive(Default)]
pub(super) struct SinceClamp(Vec<Write>);

impl SinceClamp {
    pub(super) fn extend(&mut self, writes: &[Write]) -> bool {
        for &write in writes {
            let Some(padded) = write.len.checked_add(3) else { return false };
            if write.len == 0 || write.address.checked_add(padded).is_none()
                || write.offset.checked_add(padded).is_none()
            {
                return false;
            }
            if self.0.contains(&write) {
                continue;
            }
            if self.0.len() == WRITES_MOST {
                return false;
            }
            self.0.push(write);
        }
        true
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn touches(&self, backing: usize, address: u64, offset: u64, len: u64) -> bool {
        self.0.iter().any(|w| {
            // Raw twins align the native start down to 16 bytes and the
            // end up to 4. The title address need not have the same bias.
            overlaps(w.address.saturating_sub(15), w.address + w.len + 3, address, len)
                || w.backing == backing && overlaps(w.offset & !15, (w.offset + w.len).next_multiple_of(4), offset, len)
        })
    }
}

fn overlaps(start: u64, end: u64, at: u64, len: u64) -> bool {
    start < at.saturating_add(len) && at < end
}

pub(super) struct TableCoverage<'a> {
    required: &'a [(u8, u32)],
    seen: u64,
}

impl<'a> TableCoverage<'a> {
    pub(super) fn new(required: &'a [(u8, u32)]) -> Self {
        Self { required, seen: 0 }
    }

    pub(super) fn pending(&self, slot: (u8, u32)) -> Option<usize> {
        let index = self.required.binary_search(&slot).ok()?;
        (self.seen & (1 << index) == 0).then_some(index)
    }

    pub(super) fn declared(&mut self, index: usize) {
        self.seen |= 1 << index;
    }

    pub(super) fn complete(&self) -> bool {
        self.seen.count_ones() as usize == self.required.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indirect_batch_requires_every_fixed_uav() {
        let mut proof = TableCoverage::new(&[(1, 8), (1, 16)]);
        assert_eq!(proof.pending((1, 12)), None);
        proof.declared(proof.pending((1, 16)).unwrap());
        assert!(!proof.complete());
        assert_eq!(proof.pending((1, 16)), None);
        proof.declared(proof.pending((1, 8)).unwrap());
        assert!(proof.complete());
    }

    #[test]
    fn indirect_batch_detects_shared_backing_and_title_ranges() {
        let mut since = SinceClamp::default();
        assert!(since.extend(&[Write { backing: 7, address: 0x1201, offset: 0x201, len: 12 }]));
        assert!(since.touches(7, 0x8200, 0x200, 12));
        assert!(since.touches(8, 0x1200, 0x400, 12));
        assert!(!since.touches(7, 0x8200, 0x210, 12));
        assert!(!since.touches(8, 0x1210, 0x400, 12));
    }

    #[test]
    fn indirect_batch_write_list_is_bounded() {
        let mut since = SinceClamp::default();
        let write = Write { backing: 7, address: 0x2000, offset: 0, len: 4 };
        for i in 0..WRITES_MOST as u64 {
            assert!(since.extend(&[Write { address: write.address + 64 * i, ..write }]));
        }
        assert!(since.extend(&[write]));
        assert!(!since.extend(&[Write { address: 0x4000, ..write }]));
    }
}
