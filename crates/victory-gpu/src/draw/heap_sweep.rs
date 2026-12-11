//! Incremental bounding spans for the buffer views of one descriptor heap.
//!
//! Adapted from Foxhound PR #545 (9edee15) and Mandy d367675c7 (ubiquitarianism).
use super::HEAP_ROUND;
use crate::host::ByCopy;
use std::sync::Arc;

pub(super) type Span<T> = (Arc<T>, u64, u64);

pub(super) fn copy_key<T>(copy: &Arc<T>) -> usize {
    Arc::as_ptr(copy) as usize
}

/// Observed buffer views of one host heap, keyed by descriptor slot.
pub(super) enum HeapRanges<T> {
    Flat(Vec<Option<Span<T>>>),
    Indexed(Box<IndexedSweep<T>>),
}

impl<T> HeapRanges<T> {
    pub(super) fn new(indexed: bool) -> Self {
        if indexed {
            Self::Indexed(Box::default())
        } else {
            Self::Flat(Vec::new())
        }
    }

    pub(super) fn clear(&mut self) {
        match self {
            Self::Flat(slots) => slots.clear(),
            Self::Indexed(sweep) => sweep.clear(),
        }
    }

    pub(super) fn forget_part(&mut self, part: u32) {
        match self {
            Self::Flat(slots) => {
                for slot in slots.iter_mut().skip(part as usize).step_by(PARTS) {
                    *slot = None;
                }
            }
            Self::Indexed(sweep) => sweep.forget_part(part),
        }
    }

    pub(super) fn set(&mut self, slot: u32, range: Option<Span<T>>) {
        match self {
            Self::Flat(slots) => {
                let slot = slot as usize;
                if slot >= slots.len() {
                    if range.is_none() {
                        return;
                    }
                    slots.resize_with(slot + 1, || None);
                }
                slots[slot] = range;
            }
            Self::Indexed(sweep) => sweep.set(slot, range),
        }
    }

    pub(super) fn get(&self, slot: u32) -> Option<(&Arc<T>, u64, u64)> {
        match self {
            Self::Flat(slots) => slots
                .get(slot as usize)?
                .as_ref()
                .map(|(copy, from, to)| (copy, *from, *to)),
            Self::Indexed(sweep) => {
                let part = slot as usize % PARTS;
                let row = slot as usize / PARTS;
                sweep.member_range(*sweep.parts[part].slots.get(row)?)
            }
        }
    }

    pub(super) fn ranges(&self) -> impl Iterator<Item = (&Arc<T>, u64, u64)> {
        let (flat, indexed) = match self {
            Self::Flat(slots) => (Some(slots), None),
            Self::Indexed(sweep) => (None, Some(sweep.as_ref())),
        };
        flat.into_iter()
            .flat_map(|slots| slots.iter().flatten())
            .map(|(copy, from, to)| (copy, *from, *to))
            .chain(indexed.into_iter().flat_map(IndexedSweep::ranges))
    }

    pub(super) fn finish(&mut self) {
        if let Self::Indexed(sweep) = self {
            sweep.finish();
        }
    }

    pub(super) fn spans(&self) -> (HeapSpans<'_, T>, u32) {
        match self {
            Self::Flat(slots) => {
                let mut spans: ByCopy<Span<T>> = ByCopy::default();
                let mut views = 0;
                for (copy, from, to) in slots.iter().flatten() {
                    views += 1;
                    let span = spans
                        .entry(copy_key(copy))
                        .or_insert_with(|| (copy.clone(), *from, *to));
                    span.1 = span.1.min(*from);
                    span.2 = span.2.max(*to);
                }
                (HeapSpans::Flat(spans), views)
            }
            Self::Indexed(sweep) => (HeapSpans::Indexed(sweep), sweep.views),
        }
    }
}

pub(super) enum HeapSpans<'a, T> {
    Flat(ByCopy<Span<T>>),
    Indexed(&'a IndexedSweep<T>),
}

impl<T> HeapSpans<'_, T> {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Flat(spans) => spans.len(),
            Self::Indexed(sweep) => sweep.by_copy.len(),
        }
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &Span<T>> {
        let (flat, indexed) = match self {
            Self::Flat(spans) => (Some(spans), None),
            Self::Indexed(sweep) => (None, Some(*sweep)),
        };
        flat.into_iter()
            .flat_map(|spans| spans.values())
            .chain(indexed.into_iter().flat_map(IndexedSweep::values))
    }
}

const PARTS: usize = HEAP_ROUND as usize;
const NONE: u32 = u32::MAX;
// A slot is either vacant (0) or contains a member index plus one. The top
// bit marks a slot that was seen in the part we are currently looking at.
const SEEN: u32 = 1 << 31;

#[derive(Default)]
struct Part {
    slots: Vec<u32>,
    revisiting: bool,
}

#[derive(Clone, Copy)]
struct Member {
    copy: u32,
    previous: u32,
    next: u32,
    from: u64,
    to: u64,
}

struct CopySpan<T> {
    span: Span<T>,
    head: u32,
    low_count: u32,
    high_count: u32,
    dirty: bool,
}

impl<T> CopySpan<T> {
    fn include(&mut self, from: u64, to: u64) {
        if self.dirty {
            return;
        }
        if from < self.span.1 {
            self.span.1 = from;
            self.low_count = 0;
        }
        if self.span.2 < to {
            self.span.2 = to;
            self.high_count = 0;
        }
        self.low_count += u32::from(from == self.span.1);
        self.high_count += u32::from(to == self.span.2);
    }

    fn exclude(&mut self, from: u64, to: u64) {
        if self.dirty {
            return;
        }
        self.low_count -= u32::from(from == self.span.1);
        self.high_count -= u32::from(to == self.span.2);
        self.dirty = self.low_count == 0 || self.high_count == 0;
    }
}

/// Slots contain only compact membership indices. Each live copy owns one
/// reference, and its members form a list so losing a unique endpoint only
/// revisits the slots of that copy. Indices are reused after unlinking.
pub(super) struct IndexedSweep<T> {
    parts: [Part; PARTS],
    members: Vec<Member>,
    vacant_members: Vec<u32>,
    copies: Vec<Option<CopySpan<T>>>,
    vacant_copies: Vec<u32>,
    by_copy: ByCopy<u32>,
    views: u32,
}

impl<T> Default for IndexedSweep<T> {
    fn default() -> Self {
        Self {
            parts: std::array::from_fn(|_| Part::default()),
            members: Vec::new(),
            vacant_members: Vec::new(),
            copies: Vec::new(),
            vacant_copies: Vec::new(),
            by_copy: ByCopy::default(),
            views: 0,
        }
    }
}

impl<T> IndexedSweep<T> {
    pub(super) fn clear(&mut self) {
        for part in &mut self.parts {
            part.slots.clear();
            part.revisiting = false;
        }
        self.members.clear();
        self.vacant_members.clear();
        self.copies.clear();
        self.vacant_copies.clear();
        self.by_copy.clear();
        self.views = 0;
    }

    /// Retain the old memberships until the part is read again. At the end
    /// of the pass, remove precisely the ones that were not seen anew.
    pub(super) fn forget_part(&mut self, part: u32) {
        let part = &mut self.parts[part as usize];
        if part.revisiting {
            for slot in &mut part.slots {
                *slot &= !SEEN;
            }
        }
        part.revisiting = true;
    }

    pub(super) fn set(&mut self, slot: u32, range: Option<Span<T>>) {
        let p = slot as usize % PARTS;
        let at = slot as usize / PARTS;
        let mark = if self.parts[p].revisiting { SEEN } else { 0 };
        let old = self.parts[p].slots.get(at).copied().unwrap_or(0) & !SEEN;
        let Some((owner, from, to)) = range else {
            if old != 0 {
                self.parts[p].slots[at] = 0;
                self.unlink(old - 1);
            }
            return;
        };

        if old != 0 {
            let member = &mut self.members[(old - 1) as usize];
            let copy = self.copies[member.copy as usize].as_mut().unwrap();
            if Arc::ptr_eq(&copy.span.0, &owner) {
                if (member.from, member.to) != (from, to) {
                    copy.exclude(member.from, member.to);
                    (member.from, member.to) = (from, to);
                    copy.include(from, to);
                }
                self.parts[p].slots[at] = old | mark;
                return;
            }
            self.unlink(old - 1);
        }
        let member = self.link(owner, from, to);
        let slots = &mut self.parts[p].slots;
        if slots.len() <= at {
            slots.resize(at + 1, 0);
        }
        slots[at] = (member + 1) | mark;
    }

    fn link(&mut self, owner: Arc<T>, from: u64, to: u64) -> u32 {
        let copies = &mut self.copies;
        let vacant = &mut self.vacant_copies;
        let copy = *self.by_copy.entry(copy_key(&owner)).or_insert_with(|| {
            let new = CopySpan {
                span: (owner, u64::MAX, 0),
                head: NONE,
                low_count: 0,
                high_count: 0,
                dirty: false,
            };
            if let Some(id) = vacant.pop() {
                copies[id as usize] = Some(new);
                id
            } else {
                let id = u32::try_from(copies.len()).expect("too many heap buffer copies");
                copies.push(Some(new));
                id
            }
        });
        let span = copies[copy as usize].as_mut().unwrap();
        let node = Member {
            copy,
            previous: NONE,
            next: span.head,
            from,
            to,
        };
        let index = if let Some(index) = self.vacant_members.pop() {
            self.members[index as usize] = node;
            index
        } else {
            let index = u32::try_from(self.members.len()).expect("too many heap views");
            assert!(index < SEEN - 1, "too many addressable heap views");
            self.members.push(node);
            index
        };
        if span.head != NONE {
            self.members[span.head as usize].previous = index;
        }
        span.head = index;
        span.include(from, to);
        self.views += 1;
        index
    }

    fn unlink(&mut self, index: u32) {
        let member = self.members[index as usize];
        let slot = &mut self.copies[member.copy as usize];
        let copy = slot.as_mut().unwrap();
        if member.previous == NONE {
            copy.head = member.next;
        } else {
            self.members[member.previous as usize].next = member.next;
        }
        if member.next != NONE {
            self.members[member.next as usize].previous = member.previous;
        }
        if copy.head == NONE {
            self.by_copy.remove(&copy_key(&copy.span.0));
            *slot = None;
            self.vacant_copies.push(member.copy);
        } else {
            copy.exclude(member.from, member.to);
        }
        self.vacant_members.push(index);
        self.views -= 1;
    }

    pub(super) fn finish(&mut self) {
        for p in 0..PARTS {
            if !std::mem::take(&mut self.parts[p].revisiting) {
                continue;
            }
            for at in 0..self.parts[p].slots.len() {
                let slot = &mut self.parts[p].slots[at];
                if *slot & SEEN != 0 {
                    *slot &= !SEEN;
                } else if *slot != 0 {
                    let member = std::mem::take(slot) - 1;
                    self.unlink(member);
                }
            }
        }
        for copy in self.copies.iter_mut().flatten() {
            if !copy.dirty {
                continue;
            }
            (copy.span.1, copy.span.2) = (u64::MAX, 0);
            (copy.low_count, copy.high_count, copy.dirty) = (0, 0, false);
            let mut index = copy.head;
            while index != NONE {
                let member = self.members[index as usize];
                copy.include(member.from, member.to);
                index = member.next;
            }
        }
    }

    fn member_range(&self, slot: u32) -> Option<(&Arc<T>, u64, u64)> {
        let index = (slot & !SEEN).checked_sub(1)?;
        let member = &self.members[index as usize];
        let copy = self.copies[member.copy as usize]
            .as_ref()
            .expect("live member has a copy");
        Some((&copy.span.0, member.from, member.to))
    }

    fn ranges(&self) -> impl Iterator<Item = (&Arc<T>, u64, u64)> {
        self.parts
            .iter()
            .flat_map(|part| &part.slots)
            .filter_map(|&slot| self.member_range(slot))
    }

    fn values(&self) -> impl Iterator<Item = &Span<T>> {
        self.copies.iter().flatten().map(|copy| &copy.span)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(sweep: &HeapRanges<u32>) -> (u32, Vec<(usize, u64, u64)>) {
        let (spans, views) = sweep.spans();
        let mut bounds: Vec<_> = spans
            .values()
            .map(|(copy, from, to)| (copy_key(copy), *from, *to))
            .collect();
        bounds.sort_unstable();
        (views, bounds)
    }

    #[test]
    fn indexed_sweep_repairs_extrema_and_releases_retired_copies() {
        let copy = Arc::new(1);
        let replacement = Arc::new(1);
        let mut sweep = HeapRanges::new(true);
        sweep.set(0, Some((copy.clone(), 0, 24)));
        sweep.set(16, Some((copy.clone(), 0, 16)));
        sweep.set(5, Some((copy.clone(), 3, 24)));

        sweep.set(0, None);
        sweep.finish();
        assert_eq!(spans(&sweep), (2, vec![(copy_key(&copy), 0, 24)]));

        sweep.forget_part(0);
        sweep.set(16, Some((copy.clone(), 2, 26)));
        sweep.forget_part(0);
        sweep.set(16, Some((replacement.clone(), 4, 9)));
        sweep.set(5, Some((copy.clone(), 3, 15)));
        sweep.finish();
        let mut expected = vec![(copy_key(&copy), 3, 15), (copy_key(&replacement), 4, 9)];
        expected.sort_unstable();
        assert_eq!(spans(&sweep), (2, expected));

        sweep.set(16, None);
        sweep.set(5, None);
        sweep.finish();
        assert_eq!(spans(&sweep), (0, Vec::new()));
        assert_eq!(Arc::strong_count(&copy), 1);
        assert_eq!(Arc::strong_count(&replacement), 1);
    }

    #[test]
    fn indexed_and_flat_sweeps_agree_after_spread_writes_and_resets() {
        let copies: Vec<_> = (0..51).map(Arc::new).collect();
        let mut random_state = 3311_u32;
        let mut random = |max| {
            random_state = random_state.wrapping_mul(1664525).wrapping_add(1013904223);
            (random_state >> 12) % max
        };
        let mut flat = HeapRanges::<u32>::new(false);
        let mut index = HeapRanges::new(true);
        for pass in 0..192 {
            if pass % 53 == 0 {
                flat.clear();
                index.clear();
            }
            let part = pass % PARTS as u32;
            let rotations = if pass % 7 == 0 { 2 } else { 1 };
            for _ in 0..rotations {
                flat.forget_part(part);
                index.forget_part(part);
                for turn in 0..128 {
                    let slot = if turn < 84 {
                        random(90) * PARTS as u32 + part
                    } else {
                        random(7200)
                    };
                    let range = match random(5) {
                        0 => None,
                        1 => flat
                            .get(slot)
                            .map(|(copy, from, to)| (copy.clone(), from, to)),
                        _ => {
                            let low = u64::from(random(160));
                            Some((
                                copies[random(51) as usize].clone(),
                                low,
                                low + u64::from(random(512)),
                            ))
                        }
                    };
                    flat.set(slot, range.clone());
                    index.set(slot, range);
                }
            }
            index.finish();
            assert_eq!(spans(&index), spans(&flat), "pass {pass}");
            let ranges = |sweep: &HeapRanges<u32>| {
                let mut ranges: Vec<_> = sweep
                    .ranges()
                    .map(|(copy, from, to)| (copy_key(copy), from, to))
                    .collect();
                ranges.sort_unstable();
                ranges
            };
            assert_eq!(ranges(&index), ranges(&flat), "gap coverage at pass {pass}");
        }
        flat.clear();
        index.clear();
        assert!(copies.iter().all(|copy| Arc::strong_count(copy) == 1));
    }
}
