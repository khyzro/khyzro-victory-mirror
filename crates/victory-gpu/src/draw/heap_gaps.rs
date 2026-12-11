//! A full-heap sweep is triggered by the first shader that can pick a buffer.
//! Two descriptors of one allocation need not cover everything between them.
//! For read-only card buffers leave a large uncovered interval for whichever
//! ordinary resource binding first requests it.
use super::heap_sweep::{HeapRanges, HeapSpans, copy_key};
use crate::shadow::Shadow;
use std::sync::{Arc, Mutex, OnceLock};

fn policy(frame: u64) -> Option<bool> {
    static MODE: OnceLock<String> = OnceLock::new();
    match MODE
        .get_or_init(|| victory_core::env::var("VICTORY_HEAP_LATE_GAPS").unwrap_or_default())
        .as_str()
    {
        "1" => Some(true),
        "ab" if frame >= 3500 => Some(matches!((frame / 48) % 4, 1 | 2)),
        _ => None,
    }
}

struct Cover {
    start: u64,
    end: u64,
    stride: u64,
    used: u64,
}

impl Cover {
    fn new(start: u64, end: u64) -> Self {
        let stride = (end - start)
            .div_ceil(64)
            .next_multiple_of(65536)
            .max(65536);
        Self {
            start,
            end,
            stride,
            used: 0,
        }
    }
    fn include(&mut self, a: u64, b: u64) {
        let (a, b) = (a.max(self.start), b.min(self.end));
        if a >= b {
            return;
        }
        let first = (a - self.start) / self.stride;
        let end = (b - self.start).div_ceil(self.stride);
        self.used |= (u64::MAX >> (64 - (end - first))) << first;
    }
    fn largest(&self) -> Option<(u64, u64)> {
        let cells = (self.end - self.start).div_ceil(self.stride);
        let mut open = 0;
        let mut largest = None;
        for i in 0..=cells {
            if i < cells && self.used & (1u64 << i) == 0 {
                continue;
            }
            if open < i {
                let a = self.start + open * self.stride;
                let b = (self.start + i * self.stride).min(self.end);
                if b - a >= 512 << 10 && largest.is_none_or(|(s, e)| b - a > e - s) {
                    largest = Some((a, b));
                }
            }
            open = i + 1;
        }
        largest
    }
}

struct Probe {
    frame: u64,
    active: bool,
    gaps: std::collections::HashMap<u64, (u64, u64)>,
}

static PROBES: Mutex<Vec<Probe>> = Mutex::new(Vec::new());

pub(crate) fn observe(skin: bool, dirty: &[(Arc<Shadow>, Vec<(usize, usize)>)]) {
    let frame = crate::frame::current();
    if policy(frame).is_none() || !matches!(frame % 192,24..=27 | 72..=75) {
        return;
    }
    let probes = PROBES.lock().unwrap_or_else(|e| e.into_inner());
    for probe in probes
        .iter()
        .filter(|p| p.frame <= frame && frame - p.frame <= 2)
    {
        let mut bytes = 0;
        for (s, r) in dirty {
            if let Some(&(a, b)) = probe.gaps.get(&s.id()) {
                let base = s.span().0;
                bytes += r
                    .iter()
                    .map(|&(lo, hi)| {
                        b.min(base + hi as u64)
                            .saturating_sub(a.max(base + lo as u64))
                    })
                    .sum::<u64>();
            }
        }
        if skin || bytes > 0 {
            let batch = dirty
                .iter()
                .flat_map(|(_, r)| r)
                .map(|&(a, b)| b - a)
                .sum::<usize>();
            tracing::info!(target:"victory_gpu::host",frame,recorded=probe.frame,active=probe.active,skin,bytes,batch,"heap upload gap dirty");
        }
    }
}

pub(super) fn select(
    ranges: &HeapRanges<Shadow>,
    spans: &HeapSpans<'_, Shadow>,
    frame: u64,
) -> crate::host::ByCopy<(u64, u64)> {
    let mut selected = crate::host::ByCopy::default();
    let Some(active) = policy(frame) else {
        return selected;
    };
    let mut covers: crate::host::ByCopy<(Cover, &Shadow)> = spans
        .values()
        .filter_map(|(s, a, b)| {
            let end = (*b).min(a.saturating_add(s.left(*a)));
            (end.saturating_sub(*a) >= 2 << 20 && s.carded() && !s.written())
                .then(|| (copy_key(s), (Cover::new(*a, end), s.as_ref())))
        })
        .collect();
    for (s, a, b) in ranges.ranges() {
        if let Some((cover, _)) = covers.get_mut(&copy_key(s)) {
            cover.include(a, b);
        }
    }
    let sample = matches!(frame % 192, 24 | 72);
    let mut probe = Probe {
        frame,
        active,
        gaps: Default::default(),
    };
    for (key, (cover, s)) in covers {
        if let Some((a, b)) = cover.largest() {
            if sample {
                probe.gaps.insert(s.id(), (a, b));
                tracing::info!(target:"victory_gpu::host",frame,id=s.id(),base=s.span().0,a,b,active,"heap upload gap");
            }
            if active {
                selected.insert(key, (a, b));
            }
        }
    }
    if sample {
        let mut probes = PROBES.lock().unwrap_or_else(|e| e.into_inner());
        probes.retain(|p| frame.saturating_sub(p.frame) <= 2);
        probes.push(probe);
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::Cover;
    #[test]
    fn partial_cells_and_overlaps_keep_every_view_byte() {
        let mut c = Cover::new(9, 9 + (4 << 20));
        c.include(8, 10);
        c.include(9 + (1 << 20), 16 + (1 << 20));
        c.include(12 + (1 << 20), 9 + (2 << 20));
        c.include(c.end - 7, c.end + 3);
        let (a, b) = c.largest().unwrap();
        assert_eq!(a, 9 + (2 << 20));
        assert_eq!(b, c.end - 65536);
        c.include(c.start, c.end);
        assert_eq!(c.largest(), None);
    }
}
