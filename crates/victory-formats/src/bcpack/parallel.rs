//! Bounded overlap for the two sequential stages of one BCPack stream.
//! The entropy state stays on one helper, and the caller alone owns the
//! output and the 256-block reconstruction history.

use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering::Relaxed},
    mpsc::sync_channel,
};

use super::{Error, Lanes, RECORD_SLACK, STUCK, Tables};

const HELPERS: usize = 2;
const MIN_BYTES: usize = 3 << 20;
const CHUNK_BLOCKS: usize = 4096;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

pub(super) struct Helper(&'static rayon::ThreadPool);

impl Helper {
    pub(super) fn pool(&self) -> &rayon::ThreadPool {
        self.0
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Relaxed);
    }
}

pub(super) fn try_helper(bytes: usize) -> Option<Helper> {
    if bytes < MIN_BYTES || ACTIVE.load(Relaxed) >= HELPERS {
        return None;
    }
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(HELPERS)
            .thread_name(|index| format!("victory-bcpack-{index}"))
            .build()
            .ok()
    }).as_ref()?;
    ACTIVE.fetch_update(Relaxed, Relaxed, |n| (n < HELPERS).then(|| n + 1)).ok()?;
    Some(Helper(pool))
}

pub(super) fn blocks(
    pool: &rayon::ThreadPool,
    tables: &Tables,
    mut lanes: Lanes<'_>,
    dst: &mut [u8],
    block: usize,
    reconstruct: &mut impl FnMut(&[u8], &mut [u8]),
) -> Result<(), Error> {
    let stride = lanes.n * lanes.per;
    let count = dst.len() / block;
    pool.in_place_scope(|scope| {
        let (send, ready) = sync_channel(2);
        let (recycle, spare) = sync_channel(2);
        let bytes = CHUNK_BLOCKS * stride + RECORD_SLACK;
        for _ in 0..2 {
            // Both slots are available before the producer starts.
            recycle.send(vec![0u8; bytes]).expect("live record buffer queue");
        }
        scope.spawn(move |_| {
            for first in (0..count).step_by(CHUNK_BLOCKS) {
                let Ok(mut records) = spare.recv() else { return };
                match lanes.run(tables, &mut records, (count - first).min(CHUNK_BLOCKS)) {
                    Ok(()) => {
                        if send.send(Ok(records)).is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = send.send(Err(error));
                        return;
                    }
                }
            }
        });
        for out in dst.chunks_mut(CHUNK_BLOCKS * block) {
            let records = ready.recv().map_err(|_| STUCK)??;
            reconstruct(&records[..out.len() / block * stride], out);
            let _ = recycle.send(records);
        }
        Ok(())
    })
}
