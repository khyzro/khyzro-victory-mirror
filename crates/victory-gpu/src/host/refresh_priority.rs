//! Feed observed queue delay back into the ordering of buffer refreshes.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crate::shadow::Shadow;

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_LATE_PRIORITY"))
}

pub(super) fn transfer_feedback() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_TRANSFER_FEEDBACK"))
}

pub(super) fn reserve_longest() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_RESERVE_LONGEST"))
}

pub(super) fn retain() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_RETAIN_LATE"))
}

const MIN_WORK_US: u64 = 400;
const MIN_QUEUE_US: u64 = 1_000;
const COMPLETION_SLACK_US: u64 = 350;
const MAX_BOOST_US: u64 = 4_000;
static LEARNED_TRANSFERS: AtomicU64 = AtomicU64::new(0);

pub(super) fn learned_transfers() -> u64 {
    LEARNED_TRANSFERS.swap(0, Relaxed)
}

struct Sample {
    shadow: Arc<Shadow>,
    finished_us: u64,
    queued_us: u32,
    work_us: u64,
    bytes: usize,
}

/// Only a buffer which finishes at the end of an idle queue's preparation
/// batch can get a temporary boost. The transfer mode admits a short copy
/// when its wait is longer than the copy and the copy moved real bytes.
pub(super) struct LateBuffer {
    began: Instant,
    latest: Mutex<Option<Sample>>,
    transfers_only: bool,
}

impl LateBuffer {
    pub(super) fn new(transfers_only: bool) -> Self {
        Self {
            began: Instant::now(),
            latest: Mutex::new(None),
            transfers_only,
        }
    }

    pub(super) fn copied(&self, shadow: &Arc<Shadow>, work_us: u64, bytes: usize) {
        let useful = if self.transfers_only { bytes != 0 && work_us != 0 } else { work_us >= MIN_WORK_US };
        if !useful {
            return;
        }
        let finished_us = self.began.elapsed().as_micros() as u64;
        let queued_us = finished_us.saturating_sub(work_us);
        if queued_us < MIN_QUEUE_US || self.transfers_only && queued_us < work_us {
            return;
        }
        let mut latest = if self.transfers_only {
            let Ok(latest) = self.latest.try_lock() else { return };
            latest
        } else {
            self.latest.lock().unwrap_or_else(|e| e.into_inner())
        };
        if latest
            .as_ref()
            .is_none_or(|other| other.finished_us < finished_us)
        {
            *latest = Some(Sample {
                shadow: shadow.clone(),
                finished_us,
                queued_us: queued_us.min(MAX_BOOST_US) as u32,
                work_us,
                bytes,
            });
        }
    }

    pub(super) fn finish(&self) {
        let finish = self.began.elapsed().as_micros() as u64;
        if !super::graphics_queue_idle() {
            return;
        }
        let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sample) = latest.take()
            && finish.saturating_sub(sample.finished_us) <= COMPLETION_SLACK_US
        {
            let frame = crate::frame::current();
            sample
                .shadow
                .refresh_queue_delay
                .store(frame << 32 | u64::from(sample.queued_us), Relaxed);
            if self.transfers_only {
                LEARNED_TRANSFERS.fetch_add(1, Relaxed);
                static LOGGED: std::sync::Once = std::sync::Once::new();
                LOGGED.call_once(|| {
                    tracing::info!(target: "victory_gpu::host", frame,
                        boost_us=sample.queued_us, work_us=sample.work_us, bytes=sample.bytes,
                        "priority feedback learned from a completed buffer transfer");
                });
            }
        }
    }
}

fn queue_delay(mark: u64, recent_at: Option<u64>) -> u32 {
    let delay = mark as u32;
    let Some(frame) = recent_at else { return delay };
    let age = (frame as u32).wrapping_sub((mark >> 32) as u32);
    match age {
        0 | 1 => delay,
        2 => delay / 2,
        3 => delay / 4,
        _ => 0,
    }
}

pub(super) fn delay(shadow: &Shadow, recent_at: Option<u64>) -> u32 {
    queue_delay(shadow.refresh_queue_delay.load(Relaxed), recent_at)
}

pub(super) fn decay(shadow: &Shadow) {
    let delay = delay(shadow, None);
    if delay != 0 {
        shadow.refresh_queue_delay.store(u64::from(delay / 2), Relaxed);
    }
}

pub(super) fn costs(shadow: &Shadow, rank_with_delay: bool, recent_at: Option<u64>) -> (u32, u32) {
    let work = shadow.refresh_cost_us.load(Relaxed);
    let score = if rank_with_delay {
        work.saturating_add(delay(shadow, recent_at))
    } else {
        work
    };
    (work, score)
}

#[test]
fn queue_delay_can_span_submissions_but_expires_after_quiet_frames() {
    let mark = 1540 << 32 | 2800;
    for (frame, delay) in [(1540, 2800), (1541, 2800), (1542, 1400), (1543, 700), (1544, 0)] {
        assert_eq!(queue_delay(mark, Some(frame)), delay);
    }
    assert_eq!(queue_delay(mark, None), 2800);
    assert_eq!(queue_delay(0, Some(1540)), 0);
}
