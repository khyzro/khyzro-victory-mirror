//! Private CPU snapshots for read-only, software-mapped Shadow ranges.
//! The R2 worker queues work without extending its submission wait phase.
//! An unfinished, stale, or unverifiable snapshot leaves the normal copy in charge.

use super::{Shadow, copy_filter};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

const MIN_BYTES: usize = 512 << 10;
const MAX_BYTES: usize = 8 << 20;
const CACHE_BYTES: usize = 32 << 20;
const CACHE_ENTRIES: usize = 16;

struct Job {
    shadow: Arc<Shadow>,
    from: usize,
    to: usize,
}

pub(super) struct Snapshot {
    shadow: u64,
    from: usize,
    bytes: Box<[u8]>,
    asking: u64,
    writes: u64,
    mapping: u64,
}

#[derive(Default)]
struct Cache {
    entries: VecDeque<Arc<Snapshot>>,
    bytes: usize,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    entries: VecDeque::new(),
    bytes: 0,
});
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::switch::on("VICTORY_SHADOW_STAGE"))
}

fn eligible(shadow: &Shadow) -> bool {
    shadow.window
        && shadow.card.is_none()
        && shadow.place.is_none()
        && shadow.physical.is_none()
        && shadow.physical_view.is_none()
        && !shadow.gpu_only
        && !shadow.written()
        && !shadow.pending_any.load(Ordering::Acquire)
        && !shadow.changes_only.load(Ordering::Relaxed)
}

pub(crate) fn try_queue(shadow: &Arc<Shadow>, from: usize, to: usize) -> bool {
    static WORKER: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();
    if !enabled()
        || !(MIN_BYTES..=MAX_BYTES).contains(&to.saturating_sub(from))
        || !eligible(shadow)
        || copy_filter() != 1
        || !crate::soft::all(from, to)
    {
        return false;
    }
    let worker = WORKER.get_or_init(|| {
        let (send, queue) = mpsc::sync_channel(4);
        std::thread::Builder::new()
            .name("victory-shadow-stage".into())
            .spawn(move || {
                crate::cores::keep_helper_on_fast_cores("victory-shadow-stage");
                crate::queue::no_drain_here();
                for job in queue {
                    capture(job);
                }
            })
            .ok()
            .map(|_| send)
    });
    let queued = worker.as_ref().is_some_and(|send| {
        send.try_send(Job {
            shadow: shadow.clone(),
            from,
            to,
        })
        .is_ok()
    });
    COUNTS[usize::from(!queued)].fetch_add(1, Ordering::Relaxed);
    queued
}

fn current(from: usize, to: usize, asking: u64, writes: u64, mapping: u64) -> bool {
    mapping & 1 == 0
        && crate::watch::changes() == mapping
        && crate::soft::all(from, to)
        && !crate::soft::coming(from, to)
        && !crate::soft::leaving(from, to)
        && crate::watch::nothing_new_quick(from, to, asking) == Some(true)
        && crate::watch::our_any_writes_clean(from, to, writes)
        && crate::watch::changes() == mapping
}

fn capture(Job { shadow, from, to }: Job) {
    let mapping = crate::watch::changes();
    let writes = crate::watch::our_write_gen();
    let asking = crate::watch::next_asking();
    if !eligible(&shadow) || !current(from, to, asking, writes, mapping) {
        return;
    }
    let mut span = crate::timeline::span("Shadow: stage mapped source");
    span.args(from as u64, (to - from) as u64);
    let mut bytes = vec![0u8; to - from].into_boxed_slice();
    if !crate::host::copy_mapped(bytes.as_mut_ptr(), from as *const u8, bytes.len(), false)
        || !eligible(&shadow)
        || !current(from, to, asking, writes, mapping)
    {
        return;
    }
    COUNTS[2].fetch_add(bytes.len() as u64, Ordering::Relaxed);
    let mut cache = CACHE.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(at) = cache
        .entries
        .iter()
        .position(|old| old.shadow == shadow.id())
        && let Some(old) = cache.entries.remove(at)
    {
        cache.bytes -= old.bytes.len();
    }
    while cache.entries.len() >= CACHE_ENTRIES || cache.bytes + bytes.len() > CACHE_BYTES {
        let old = cache.entries.pop_front().expect("bounded snapshot cache");
        cache.bytes -= old.bytes.len();
    }
    cache.bytes += bytes.len();
    cache.entries.push_back(Arc::new(Snapshot {
        shadow: shadow.id(),
        from,
        bytes,
        asking,
        writes,
        mapping,
    }));
}

pub(super) fn find(shadow: &Shadow, from: usize, to: usize) -> Option<Arc<Snapshot>> {
    if !enabled() || !eligible(shadow) {
        return None;
    }
    let cache = CACHE.try_lock().ok()?;
    cache
        .entries
        .iter()
        .rev()
        .find(|item| item.shadow == shadow.id() && item.covers(from, to))
        .cloned()
}

impl Snapshot {
    fn covers(&self, from: usize, to: usize) -> bool {
        self.from <= from && from < to && to <= self.from + self.bytes.len()
    }

    pub(super) fn input(&self, from: usize, to: usize) -> Option<&[u8]> {
        if !self.covers(from, to) {
            return None;
        }
        if !current(from, to, self.asking, self.writes, self.mapping) {
            COUNTS[4].fetch_add((to - from) as u64, Ordering::Relaxed);
            return None;
        }
        COUNTS[3].fetch_add((to - from) as u64, Ordering::Relaxed);
        Some(&self.bytes[from - self.from..to - self.from])
    }
}

pub(crate) fn line(frames: f64) {
    if enabled() {
        let [queued, saturated, staged, reused, stale] = COUNTS
            .each_ref()
            .map(|count| count.swap(0, Ordering::Relaxed));
        tracing::info!(target: "victory::passes", frames, queued, saturated, staged, reused, stale,
            "early shadow snapshots");
    }
}
