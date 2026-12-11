//! Replay order across culling and meshlet argument list boundaries (ReVIctory #42).
//!
//! The title starts later recordings after closing a list that builds the
//! visible instances. A translator may take a later recording first and
//! prepare its reads against the previous contents. Park that recording
//! without keeping its worker. A split producer releases these recordings
//! only after its last part joins the first.

use super::{Arc, Mutex, Recording, This, Weak, held, micros_now};
use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::*};

const PRODUCERS_IN_ORDER: [&str; 9] = [
    "55679a0547649d0b",
    "89d08e561897d4e5",
    "f8f50ab85e7b10bb",
    "9209777e8face9dd",
    "17af15c4015cb4b6",
    "fdd56d97a806bcca",
    "42f717f1b4d18e94",
    "1c4b3c0547e3e6fa",
    "9146291b38ea9ce1", // Writes the indirect arguments for meshlet draws.
];

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_THIN_ORDER").is_some_and(|v| v == "1"))
}

/// `VICTORY_THIN_PRODUCER_FIRST=1` (off by default): a recording that makes a culling
/// dispatch is preferred from that dispatch on ([`preferred`]): its pieces go to the
/// translators' urgent list, so the ~200 recordings a frame parked behind producers wait less.
/// Measured before (street, diag): a producer waited 4.9 ms (p90 13.3) after its close for a
/// translator, and was translated in 1.7.
/// `VICTORY_THIN_PRODUCERS_FREE=1` (an experiment, off): a recording that makes a culling
/// dispatch is not parked behind earlier producers (84% of producers were, a chain of ~20 a
/// frame, each 2-6 ms behind the last); the others still are.
pub(super) fn producers_free() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_THIN_PRODUCERS_FREE").is_some_and(|v| v == "1"))
}

pub(super) fn producer_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_THIN_PRODUCER_FIRST").is_some_and(|v| v == "1"))
}

pub(super) fn culls(pipeline: This) -> bool {
    let count = PRODUCERS_IN_ORDER.len() - usize::from(!meshlets_in_order());
    crate::pipeline::has_shader(pipeline, &PRODUCERS_IN_ORDER[..count])
}

fn meshlets_in_order() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_THIN_ORDER_MESHLETS"))
}

pub(super) struct Parked {
    pub(super) recording: Arc<Recording>,
    pub(super) since: u64,
}

struct Order {
    last: u64,
    pending: BTreeMap<u64, Weak<Recording>>,
    parked: BTreeMap<u64, Parked>,
}

impl Order {
    const fn new() -> Self {
        Self {
            last: 0,
            pending: BTreeMap::new(),
            parked: BTreeMap::new(),
        }
    }

    fn stamp(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn close(&mut self, recording: &Arc<Recording>) -> u64 {
        let mark = self.stamp();
        self.pending.insert(mark, Arc::downgrade(recording));
        mark
    }

    fn producer_before(&self, began: u64) -> Option<Arc<Recording>> {
        self.pending
            .range(..began)
            .find_map(|(_, producer)| producer.upgrade())
    }

    fn release(&mut self, mark: u64) -> BTreeMap<u64, Parked> {
        self.pending.remove(&mark);
        if self.parked.is_empty() {
            return BTreeMap::new();
        }
        if let Some((&next, _)) = self.pending.first_key_value() {
            let keep = self.parked.split_off(&next);
            std::mem::replace(&mut self.parked, keep)
        } else {
            std::mem::take(&mut self.parked)
        }
    }
}

static ORDER: Mutex<Order> = Mutex::new(Order::new());
static PENDING: AtomicU64 = AtomicU64::new(0);
static PRODUCERS: AtomicU64 = AtomicU64::new(0);
static PARKED: AtomicU64 = AtomicU64::new(0);
static PREFERRED: AtomicU64 = AtomicU64::new(0);
static PARKED_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);

pub(super) fn begin() -> u64 {
    if enabled() { held(&ORDER).stamp() } else { 0 }
}

pub(super) fn close(recording: &Arc<Recording>) {
    let mut order = held(&ORDER);
    let mark = order.close(recording);
    recording.cull_close.store(mark, Relaxed);
    recording.was_producer.store(true, Relaxed);
    PENDING.fetch_add(1, Release);
    PRODUCERS.fetch_add(1, Relaxed);
}

/// Parks only a first part. Once the first part is running, any later parts
/// belong to the same already-admitted recording.
pub(super) fn park(recording: &Arc<Recording>) -> bool {
    if PENDING.load(Acquire) == 0 {
        return false;
    }
    if producers_free() && recording.producer_hint.load(Acquire) {
        return false;
    }
    let (producer, promote) = {
        let mut order = held(&ORDER);
        if recording.abandoned.load(Acquire) {
            return false;
        }
        let Some(producer) = order.producer_before(recording.order_began) else {
            return false;
        };
        recording.parked_at.store(micros_now(), Relaxed);
        order.parked.insert(
            recording.order_began,
            Parked {
                recording: recording.clone(),
                since: micros_now(),
            },
        );
        PARKED.fetch_add(1, Relaxed);
        let promote = !producer.cull_preferred.swap(true, Release);
        (producer, promote)
    };
    // In particular, never wait here for a producer on READY while workers
    // keep choosing URGENT. Give the producer and its parts an urgent turn.
    if promote {
        PREFERRED.fetch_add(1, Relaxed);
        super::hurry_cull(&producer);
    }
    true
}

pub(super) fn preferred(recording: &Recording) -> bool {
    recording.cull_preferred.load(Acquire)
        || recording
            .parent
            .get()
            .and_then(Weak::upgrade)
            .is_some_and(|parent| preferred(&parent))
}

pub(super) fn cancel(recording: &Recording) {
    if recording.order_began != 0 {
        let parked = held(&ORDER).parked.remove(&recording.order_began);
        drop(parked);
        complete(recording);
    }
}

pub(super) fn complete(recording: &Recording) {
    if recording.cull_close.load(Relaxed) == 0 {
        return;
    }
    let ready = {
        let mut order = held(&ORDER);
        let mark = recording.cull_close.swap(0, Relaxed);
        if mark == 0 {
            return;
        }
        recording.cull_preferred.store(false, Release);
        let ready = order.release(mark);
        PENDING.fetch_sub(1, Release);
        ready
    };
    if !ready.is_empty() {
        let now = micros_now();
        #[cfg(feature = "diagnostics")]
        let trace = crate::queue::dependency_trace();
        super::resume_ordered(ready.into_values().map(|waiter| {
            let wait = now.saturating_sub(waiter.since);
            PARKED_US.fetch_add(wait, Relaxed);
            LONGEST_US.fetch_max(wait, Relaxed);
            #[cfg(feature = "diagnostics")]
            if trace && wait >= 8_000 {
                tracing::info!(target: "victory::queue_dependencies",
                    producer = ?recording.trace_key(), recording = ?waiter.recording.trace_key(),
                    wait_us = wait, "culling recording released parked recording");
            }
            waiter.recording
        }));
    }
}

pub(super) fn line(frames: f64) {
    if enabled() {
        tracing::info!(
            "culling list order (VICTORY_THIN_ORDER): {:.1} producers, {:.1} recordings parked, {:.1} producer promotions, {:.2} ms parked per frame (different recordings combined), longest {:.2} ms, {} producers pending, meshlet arguments={}",
            PRODUCERS.swap(0, Relaxed) as f64 / frames,
            PARKED.swap(0, Relaxed) as f64 / frames,
            PREFERRED.swap(0, Relaxed) as f64 / frames,
            PARKED_US.swap(0, Relaxed) as f64 / (frames * 1000.0),
            LONGEST_US.swap(0, Relaxed) as f64 / 1000.0,
            PENDING.load(Relaxed),
            meshlets_in_order(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_producer_closed_before_a_consumer_began_can_hold_it() {
        let mut order = Order::new();
        let other_began = order.stamp();
        let producer = Arc::new(Recording::new(0));
        let mark = order.close(&producer);
        let consumer_began = order.stamp();
        assert!(order.producer_before(other_began).is_none());
        assert!(Arc::ptr_eq(
            &order.producer_before(consumer_began).unwrap(),
            &producer
        ));
        order.release(mark);
        assert!(order.producer_before(consumer_began).is_none());
    }

    #[test]
    fn finishing_a_newer_producer_does_not_release_work_held_by_an_older_one() {
        let mut order = Order::new();
        let first = Arc::new(Recording::new(0));
        let second = Arc::new(Recording::new(0));
        let first_mark = order.close(&first);
        let second_mark = order.close(&second);
        let began = order.stamp();
        let consumer = Arc::new(Recording::new(0));
        order.parked.insert(
            began,
            Parked {
                recording: consumer.clone(),
                since: 0,
            },
        );
        assert!(order.release(second_mark).is_empty());
        let released = order.release(first_mark);
        assert!(Arc::ptr_eq(&released[&began].recording, &consumer));
    }
}
