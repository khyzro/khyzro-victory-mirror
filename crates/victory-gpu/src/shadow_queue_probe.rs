//! Measures jobs already waiting in the shared FIFO when an upload publishes
//! its staging copies. The FIFO and its dequeue rules are left as they are.
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGING_QUEUE_AHEAD"))
}
static COUNTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

pub(crate) struct Publication {
    published: Instant,
    owner: std::thread::ThreadId,
    ahead: bool,
    started: AtomicBool,
}

impl Publication {
    /// Called with the actual FIFO locked immediately before the batch is appended.
    pub(crate) fn new(waiting: usize, jobs: usize) -> Arc<Self> {
        COUNTS[0].fetch_add(1, Ordering::Relaxed);
        COUNTS[1].fetch_add(jobs as u64, Ordering::Relaxed);
        COUNTS[2].fetch_add(u64::from(waiting > 0), Ordering::Relaxed);
        COUNTS[3].fetch_add(waiting as u64, Ordering::Relaxed);
        COUNTS[4].fetch_max(waiting as u64, Ordering::Relaxed);
        Arc::new(Self {
            published: Instant::now(),
            owner: std::thread::current().id(),
            ahead: waiting > 0,
            started: AtomicBool::new(false),
        })
    }
    pub(crate) fn first_start(&self) {
        if self.started.swap(true, Ordering::Relaxed) {
            return;
        }
        let ns = self.published.elapsed().as_nanos() as u64;
        COUNTS[5].fetch_add(1, Ordering::Relaxed);
        COUNTS[6].fetch_add(ns, Ordering::Relaxed);
        COUNTS[7].fetch_max(ns, Ordering::Relaxed);
        COUNTS[8].fetch_add(if self.ahead { ns } else { 0 }, Ordering::Relaxed);
        COUNTS[9].fetch_add(
            u64::from(std::thread::current().id() != self.owner),
            Ordering::Relaxed,
        );
    }
}
pub(crate) fn header(w: &mut impl Write) -> io::Result<()> {
    if enabled() {
        write!(
            w,
            ",stage_queue_frame,stage_queue_batches,stage_queue_jobs,stage_queue_blocked,stage_queue_ahead,stage_queue_max_ahead,stage_queue_started,stage_queue_start_ns,stage_queue_max_start_ns,stage_queue_blocked_start_ns,stage_queue_helper_first"
        )?;
    }
    Ok(())
}
pub(crate) fn frame(w: &mut impl Write) -> io::Result<()> {
    if enabled() {
        write!(w, ",{}", crate::frame::current())?;
        for c in &COUNTS {
            write!(w, ",{}", c.swap(0, Ordering::Relaxed))?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_counts() -> [u64; 10] {
    std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed))
}
