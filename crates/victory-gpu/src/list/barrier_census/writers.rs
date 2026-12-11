//! Bounded diagnostic record of UAV ranges listed by the guest binder.
//! A listed range is positive binding evidence. Bindless stores and
//! unclassified work make absence of a listing inconclusive.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12CommandList, ID3D12CommandQueue, ID3D12GraphicsCommandList};
use windows::core::Interface;

const MAX_WRITES: usize = 512;
const MAX_PROBES: usize = 64;
const MAX_CLOSED: usize = 1024;
const QUEUE_HISTORY: usize = 64;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_BARRIER_WRITER_PROVENANCE"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Range {
    /// Unique Shadow identity, normalized to the owner for a section view.
    pub(crate) owner: u64,
    /// Offsets within the actual GPU buffer.
    pub(crate) from: u64,
    pub(crate) to: u64,
}

impl Range {
    fn intersects(self, other: Self) -> bool {
        self.owner == other.owner && self.from < other.to && other.from < self.to
    }
}

struct Probe {
    candidates: Vec<Range>,
    local: u32,
    local_unknown: bool,
    alias_unknown: bool,
}

#[derive(Default)]
struct Recording {
    writes: Vec<Range>,
    probes: Vec<Probe>,
    opaque_work: bool,
}

#[derive(Default)]
pub(crate) struct Recorder(Mutex<Recording>);

impl Recorder {
    pub(crate) fn listed(&self, range: Range) {
        let mut trace = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if trace.writes.contains(&range) {
            return;
        }
        if trace.writes.len() < MAX_WRITES {
            trace.writes.push(range);
        } else {
            trace.opaque_work = true;
        }
    }

    pub(crate) fn opaque(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).opaque_work = true;
    }

    pub(crate) fn probe(&self, candidates: Vec<Range>, alias_unknown: bool) {
        let mut trace = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if trace.probes.len() == MAX_PROBES {
            TRUNCATED.fetch_add(1, Relaxed);
            return;
        }
        let local = match_mask(&candidates, |candidate| {
            trace.writes.iter().any(|range| range.intersects(candidate))
        });
        let local_unknown = trace.opaque_work;
        trace.probes.push(Probe { candidates, local, local_unknown, alias_unknown });
    }

    pub(crate) fn close(&self, list: &ID3D12GraphicsCommandList) {
        let Some(id) = base_list_id(list) else { return };
        let trace = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed.len() >= MAX_CLOSED {
            state.closed.clear();
            TRUNCATED.fetch_add(1, Relaxed);
        }
        state.closed.insert(id, Arc::new(trace));
    }

    pub(crate) fn reset(&self, list: &ID3D12GraphicsCommandList) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Recording::default();
        if let Some(id) = base_list_id(list) {
            STATE.lock().unwrap_or_else(|e| e.into_inner()).closed.remove(&id);
        }
    }
}

fn base_list_id(list: &ID3D12GraphicsCommandList) -> Option<usize> {
    Some(list.cast::<ID3D12CommandList>().ok()?.as_raw() as usize)
}

fn match_mask(candidates: &[Range], mut contains: impl FnMut(Range) -> bool) -> u32 {
    let mut mask = 0;
    // The backing census caps its candidate set at 32.
    debug_assert!(candidates.len() <= u32::BITS as usize);
    for (i, &candidate) in candidates.iter().take(u32::BITS as usize).enumerate() {
        if contains(candidate) {
            mask |= 1 << i;
        }
    }
    mask
}

#[derive(Default)]
struct QueueHistory {
    prior: VecDeque<Arc<Recording>>,
    incomplete: bool,
    submitter: Option<std::thread::ThreadId>,
}

impl QueueHistory {
    fn listed(&self, candidates: &[Range]) -> u32 {
        match_mask(candidates, |candidate| {
            self.prior.iter().rev().any(|recording| {
                recording.writes.iter().any(|range| range.intersects(candidate))
            })
        })
    }

    fn append(&mut self, recording: Arc<Recording>) {
        if self.prior.len() == QUEUE_HISTORY {
            self.prior.pop_front();
            self.incomplete = true;
        }
        self.prior.push_back(recording);
    }

    fn submitter(&mut self, thread: std::thread::ThreadId) {
        if self.submitter.replace(thread).is_some_and(|old| old != thread) {
            // Calls can return in a different order if multiple CPU threads
            // submit to the same queue. Keep only same-thread predecessors.
            self.prior.clear();
            self.incomplete = true;
        }
    }
}

#[derive(Default)]
struct State {
    closed: HashMap<usize, Arc<Recording>>,
    queue: HashMap<usize, QueueHistory>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));
static LOCAL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static EARLIER: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static TOGETHER: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static UNKNOWN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static TRUNCATED: AtomicU64 = AtomicU64::new(0);

/// Observes actual queue order after the host submits the lists. Enqueue
/// order does not assert completion. The history records found evidence
/// only, and is never used to remove a barrier.
pub(crate) fn submitted(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let State { closed, queue: queues } = &mut *state;
    if queues.len() == 8 && !queues.contains_key(&(queue.as_raw() as usize)) {
        queues.clear();
    }
    let history = queues.entry(queue.as_raw() as usize).or_default();
    history.submitter(std::thread::current().id());
    for id in lists.iter().flatten().map(|list| list.as_raw() as usize) {
        let Some(trace) = closed.get(&id) else {
            history.incomplete = true;
            continue;
        };
        let earlier_opaque = history.prior.iter().any(|list| list.opaque_work);
        for probe in &trace.probes {
            let earlier = history.listed(&probe.candidates);
            LOCAL[probe.local.count_ones().min(2) as usize].fetch_add(1, Relaxed);
            EARLIER[earlier.count_ones().min(2) as usize].fetch_add(1, Relaxed);
            TOGETHER[(probe.local | earlier).count_ones().min(2) as usize].fetch_add(1, Relaxed);
            UNKNOWN[0].fetch_add(u64::from(probe.local_unknown), Relaxed);
            UNKNOWN[1].fetch_add(u64::from(probe.alias_unknown), Relaxed);
            UNKNOWN[2].fetch_add(u64::from(earlier_opaque), Relaxed);
            UNKNOWN[3].fetch_add(u64::from(history.incomplete), Relaxed);
        }
        history.append(trace.clone());
    }
}

pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [local_none, local_one, local_several] = LOCAL.each_ref().map(|n| n.swap(0, Relaxed));
    let [earlier_none, earlier_one, earlier_several] = EARLIER.each_ref().map(|n| n.swap(0, Relaxed));
    let [together_none, together_one, together_several] = TOGETHER.each_ref().map(|n| n.swap(0, Relaxed));
    let [local_opaque, alias_unknown, earlier_opaque, earlier_unseen] =
        UNKNOWN.each_ref().map(|n| n.swap(0, Relaxed));
    let truncated = TRUNCATED.swap(0, Relaxed);
    if local_none + local_one + local_several != 0 {
        tracing::info!(target: "victory::passes", frames,
            local_none, local_one, local_several, earlier_none, earlier_one, earlier_several,
            together_none, together_one, together_several, local_opaque, alias_unknown, earlier_opaque,
            earlier_unseen, truncated,
            "sampled multi-owner barrier listed writers");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_history_matches_only_bound_ranges_in_the_same_buffer() {
        let wanted = Range { owner: 20, from: 64, to: 128 };
        let not_yet_ordered = Range { owner: 21, from: 64, to: 128 };
        let mut history = QueueHistory::default();
        assert_eq!(history.listed(&[wanted, not_yet_ordered]), 0);
        history.append(Arc::new(Recording {
            writes: vec![
                Range { owner: 20, from: 32, to: 64 },
                Range { owner: 20, from: 128, to: 256 },
                Range { owner: 99, from: 80, to: 100 },
            ],
            ..Recording::default()
        }));
        assert_eq!(history.listed(&[wanted, not_yet_ordered]), 0);
        history.append(Arc::new(Recording {
            writes: vec![Range { owner: 20, from: 100, to: 110 }],
            ..Recording::default()
        }));
        assert_eq!(history.listed(&[wanted, not_yet_ordered]), 1);
        history.append(Arc::new(Recording {
            writes: vec![not_yet_ordered],
            ..Recording::default()
        }));
        assert_eq!(history.listed(&[wanted, not_yet_ordered]), 0b11);
    }
}
