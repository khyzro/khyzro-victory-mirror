//! A submission's required refreshes always finish. This frame budget
//! limits only read-ahead holes in widened Shadow envelopes.
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use super::{ByCopy, HostList, Step};
use crate::shadow::Shadow;

pub(super) type Range = (usize, usize);
type Span = (Arc<Shadow>, usize, usize);
const PAGE: usize = crate::watch::PAGE;
const MIN_SPAN: usize = 2 << 20;
const OPTIONAL_SLICE: usize = 256 << 10;
const MIN_GAP: usize = OPTIONAL_SLICE;

struct Meter {
    frame: u64,
    spent: u64,
}

static METER: Mutex<Meter> = Mutex::new(Meter { frame: 0, spent: 0 });

fn cap() -> Option<u64> {
    static CAP: OnceLock<Option<u64>> = OnceLock::new();
    *CAP.get_or_init(|| {
        victory_core::env::var("VICTORY_SHADOW_REFRESH_BUDGET_US")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|&us| us > 0)
    })
}

pub(super) struct Budget {
    frame: u64,
    started: Instant,
    before: u64,
    cap: u64,
}

impl Budget {
    pub(super) fn begin() -> Option<Self> {
        let cap = cap()?;
        let frame = crate::frame::current();
        let meter = METER.lock().unwrap_or_else(|error| error.into_inner());
        let before = if meter.frame == frame { meter.spent } else { 0 };
        Some(Self {
            frame,
            started: Instant::now(),
            before,
            cap,
        })
    }

    fn elapsed(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }

    /// A non-front refresh is mandatory and consumes the same frame budget.
    pub(super) fn finish_required(self) {
        self.complete(self.elapsed(), 0, &Optional::default());
    }

    /// Advance the optional holes only while there is frame budget left.
    /// Discarding a hole here does not advance any Shadow/journal stamp.
    pub(super) fn finish(self, plan: &Plan, update: impl FnMut(&Shadow, usize, usize) -> usize) {
        let mandatory = self.elapsed();
        let optional = self.advance(&plan.gaps, update);
        self.complete(mandatory, plan.required_bytes, &optional);
    }

    fn advance(
        &self,
        gaps: &[Span],
        mut update: impl FnMut(&Shadow, usize, usize) -> usize,
    ) -> Optional {
        let mut totals = Optional::default();
        for (shadow, first, to) in gaps {
            let (mut from, to) = (*first, *to);
            while from < to
                && self.before.saturating_add(self.elapsed()) < self.cap
                && shadow.front_budget_eligible()
            {
                let end = to.min(from.saturating_add(OPTIONAL_SLICE));
                if !shadow.nothing_new_fast(from, end - from) {
                    totals.copied += update(shadow, from, end) as u64;
                }
                totals.considered += (end - from) as u64;
                from = end;
            }
            if from < to {
                totals.deferred += (to - from) as u64;
                // Expensive evidence is opt-in via the diagnostic event target.
                // Guarded/soft pages with no journal coverage remain unknown.
                #[cfg(feature = "diagnostics")]
                if tracing::enabled!(target: "victory::shadow_budget_detail", tracing::Level::INFO)
                {
                    match shadow.front_budget_known_dirty(from, to) {
                        Some(bytes) => totals.dirty += bytes as u64,
                        None => totals.unknown += (to - from) as u64,
                    }
                } else {
                    totals.unknown += (to - from) as u64;
                }
                #[cfg(not(feature = "diagnostics"))]
                {
                    totals.unknown += (to - from) as u64;
                }
            }
        }
        totals
    }

    fn complete(&self, mandatory: u64, required_bytes: u64, optional: &Optional) {
        let total = self.elapsed();
        let after = {
            let mut meter = METER.lock().unwrap_or_else(|error| error.into_inner());
            if meter.frame > self.frame {
                return;
            }
            if meter.frame != self.frame {
                meter.frame = self.frame;
                meter.spent = 0;
            }
            meter.spent = meter.spent.saturating_add(total);
            meter.spent
        };
        let mandatory_overrun = self
            .before
            .saturating_add(mandatory)
            .saturating_sub(self.cap)
            .saturating_sub(self.before.saturating_sub(self.cap));
        if optional.deferred != 0 || mandatory_overrun != 0 || total >= 1_000 {
            tracing::info!(target: "victory::shadow_budget",
                frame = self.frame, cap_us = self.cap, before_us = self.before,
                after_us = after, mandatory_us = mandatory,
                mandatory_overrun_us = mandatory_overrun, required_bytes,
                optional_us = total.saturating_sub(mandatory),
                optional_considered_bytes = optional.considered, optional_copied_bytes = optional.copied,
                deferred_range_bytes = optional.deferred, deferred_known_stale_page_bytes = optional.dirty,
                deferred_unknown_bytes = optional.unknown, "Shadow refresh frame budget");
        }
    }
}

#[derive(Default)]
struct Optional {
    considered: u64,
    copied: u64,
    deferred: u64,
    dirty: u64,
    unknown: u64,
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) required: ByCopy<Arc<[Range]>>,
    gaps: Vec<Span>,
    required_bytes: u64,
}

impl Plan {
    pub(super) fn for_front(spans: &[Span], runs: &[&HostList]) -> Self {
        let mut exact: ByCopy<Vec<Range>> = Default::default();
        for (shadow, from, to) in spans {
            if to.saturating_sub(*from) >= MIN_SPAN && shadow.front_budget_eligible() {
                exact.insert(Arc::as_ptr(shadow) as usize, Vec::new());
            }
        }
        if !exact.is_empty() {
            // Inspect only eligible Shadow identities. A refresh after a
            // write/part boundary can over-protect the front here but cannot
            // take any earlier range out of the mandatory set.
            for list in runs {
                let deferred = list.deferred_read();
                for step in &deferred.copies {
                    if let Step::Refresh(shadow, from, len) = step
                        && let Some(ranges) = exact.get_mut(&(Arc::as_ptr(shadow) as usize))
                    {
                        ranges.push((*from, from.saturating_add(*len)));
                    }
                }
            }
        }
        let mut plan = Self::default();
        for (shadow, from, to) in spans {
            let key = Arc::as_ptr(shadow) as usize;
            if let Some(ranges) = exact.remove(&key)
                && let Some((required, gaps)) = separate((*from, *to), ranges)
            {
                plan.required_bytes += required.iter().map(|(a, b)| (b - a) as u64).sum::<u64>();
                plan.required.insert(key, required.into());
                plan.gaps
                    .extend(gaps.into_iter().map(|(a, b)| (shadow.clone(), a, b)));
            } else {
                plan.required_bytes += (to - from) as u64;
            }
        }
        plan
    }
}

/// Keep complete covered pages, including bytes at the edges of a descriptor.
/// Only an aligned interior hole large enough to merit a split is optional.
fn separate((from, to): Range, exact: Vec<Range>) -> Option<(Vec<Range>, Vec<Range>)> {
    let mut exact: Vec<_> = exact
        .into_iter()
        .filter(|&(a, b)| a < to && from < b && a < b)
        .map(|(a, b)| {
            (
                (a / PAGE * PAGE).max(from),
                b.div_ceil(PAGE).saturating_mul(PAGE).min(to),
            )
        })
        .collect();
    exact.sort_unstable();
    let mut required: Vec<Range> = Vec::new();
    let mut gaps = Vec::new();
    for (a, b) in exact {
        if let Some(last) = required.last_mut() {
            if a.saturating_sub(last.1) < MIN_GAP {
                last.1 = last.1.max(b);
                continue;
            }
            gaps.push((last.1, a));
        }
        required.push((a, b));
    }
    // If the original ends are not explained by explicit reads, do not
    // infer that their missing record can be elided.
    if required.first()?.0 != from || required.last()?.1 != to || gaps.is_empty() {
        return None;
    }
    Some((required, gaps))
}

#[cfg(test)]
mod tests {
    use super::{PAGE, separate};

    #[test]
    fn disputed_or_tiny_ranges_stay_whole() {
        assert_eq!(
            separate(
                (0, 16 * PAGE),
                vec![(PAGE, 2 * PAGE), (12 * PAGE, 16 * PAGE)]
            ),
            None
        );
        assert_eq!(
            separate((0, 8 * PAGE), vec![(0, 4 * PAGE), (5 * PAGE, 8 * PAGE)]),
            None
        );
    }

    #[test]
    fn only_whole_gap_pages_become_optional() {
        assert_eq!(
            separate(
                (1, 32 * PAGE),
                vec![(1, PAGE + 20), (12 * PAGE + 3, 32 * PAGE)]
            ),
            Some((
                vec![(1, 2 * PAGE), (12 * PAGE, 32 * PAGE)],
                vec![(2 * PAGE, 12 * PAGE)]
            ))
        );
    }
}
