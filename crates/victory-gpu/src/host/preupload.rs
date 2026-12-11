//! Private source and detile work before a submission reaches the lane.
//! The lane never waits for these jobs. Existing uploads keep their fences
//! and remain the only path writing the GPU destination.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};

use crate::{
    shadow::Shadow,
    texture::{PreparedTexture, Staging},
};

const MIN: usize = 512 << 10;
const MAX: usize = 8 << 20;
const CACHE_LIMIT: usize = 24 << 20;
const CACHE_ENTRIES: usize = 8;
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PREUPLOAD"))
}

pub(crate) fn admissible_len(len: usize) -> bool {
    (MIN..=MAX).contains(&len)
}

/// Source proof for the whole interval. Unrelated remaps do not invalidate
/// it. Overlapping mappings are excluded while copying and while accepting a
/// result. The soft/write-watch stamps and runtime write buckets detect
/// changes to its bytes between those two uses.
pub(crate) struct Source {
    from: usize,
    to: usize,
    asking: u64,
    writes: u64,
}

impl Source {
    pub(crate) fn asking(&self) -> u64 {
        self.asking
    }

    fn valid(&self, from: usize, to: usize) -> bool {
        !crate::soft::coming(from, to)
            && !crate::soft::leaving(from, to)
            && !crate::watch::gpu_only(from, to)
            && crate::watch::preupload_unchanged(from, to, self.asking)
            && crate::watch::our_any_writes_clean(from, to, self.writes)
    }

    pub(crate) fn accept(&self, from: usize, to: usize) -> Option<crate::watch::Reading> {
        if from < self.from || to > self.to || from >= to {
            return None;
        }
        let guard = crate::watch::title_memory_reading_now_of(from, to - from)?;
        self.valid(from, to).then_some(guard)
    }

    pub(crate) fn capture(from: usize, len: usize) -> Option<(Self, Vec<u8>)> {
        if !admissible_len(len) {
            return None;
        }
        let to = from.checked_add(len)?;
        if super::touches(&super::flying_written_snapshot(), from, to) {
            return None;
        }
        let _guard = crate::watch::title_memory_reading_now_of(from, len)?;
        let proof = Self {
            from,
            to,
            asking: crate::watch::next_asking(),
            writes: crate::watch::our_write_gen(),
        };
        if !proof.valid(from, to) {
            return None;
        }
        let mut bytes = vec![0; len];
        if !super::read_into(from as *const u8, &mut bytes) || !proof.valid(from, to) {
            return None;
        }
        Some((proof, bytes))
    }
}

enum Job {
    Shadow(Arc<Shadow>, usize, usize),
    Texture(Arc<Staging>),
}

pub(crate) struct PreparedShadow {
    id: u64,
    source: Source,
    bytes: Vec<u8>,
}

impl PreparedShadow {
    pub(crate) fn bytes(&self, from: usize, to: usize) -> &[u8] {
        &self.bytes[from - self.source.from..to - self.source.from]
    }
}

enum Ready {
    Shadow(Arc<PreparedShadow>),
    Texture(Weak<Staging>, PreparedTexture),
}

impl Ready {
    fn bytes(&self) -> usize {
        match self {
            Self::Shadow(item) => item.bytes.len(),
            Self::Texture(_, item) => item.len(),
        }
    }
}

static READY: Mutex<VecDeque<Ready>> = Mutex::new(VecDeque::new());

fn publish(item: Ready, count: usize) {
    COUNTS[count].fetch_add(item.bytes() as u64, Relaxed);
    let mut ready = READY.lock().unwrap_or_else(|error| error.into_inner());
    let mut total = ready.iter().map(Ready::bytes).sum::<usize>();
    while ready.len() >= CACHE_ENTRIES || total + item.bytes() > CACHE_LIMIT {
        if let Some(old) = ready.pop_front() {
            total -= old.bytes();
        }
    }
    ready.push_back(item);
}

fn request(job: Job) -> bool {
    static SEND: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();
    let sender = SEND.get_or_init(|| {
        let (send, queue) = mpsc::sync_channel(4);
        std::thread::Builder::new()
            .name("victory-preupload".into())
            .spawn(move || {
                crate::queue::no_drain_here();
                for job in queue {
                    let _span = crate::timeline::span("private upload preparation");
                    match job {
                        Job::Shadow(shadow, from, to) => {
                            if shadow.private_upload_eligible()
                                && let Some((source, bytes)) = Source::capture(from, to - from)
                            {
                                publish(
                                    Ready::Shadow(Arc::new(PreparedShadow {
                                        id: shadow.id(),
                                        source,
                                        bytes,
                                    })),
                                    2,
                                );
                            }
                        }
                        Job::Texture(staging) => {
                            if let Some(image) = staging.prepare_upload() {
                                publish(Ready::Texture(Arc::downgrade(&staging), image), 3);
                            }
                        }
                    }
                }
            })
            .ok()
            .map(|_| send)
    });
    let sent = sender
        .as_ref()
        .is_some_and(|sender| sender.try_send(job).is_ok());
    COUNTS[usize::from(!sent)].fetch_add(1, Relaxed);
    sent
}

pub(super) fn queue_shadow(shadow: &Arc<Shadow>, from: usize, to: usize) -> bool {
    admissible_len(to.saturating_sub(from))
        && shadow.private_upload_eligible()
        && !shadow.nothing_new_fast(from, to - from)
        && request(Job::Shadow(shadow.clone(), from, to))
}

pub(super) fn queue_texture(staging: &Arc<Staging>) -> bool {
    staging.private_upload_eligible() && request(Job::Texture(staging.clone()))
}

pub(crate) fn use_shadow(
    shadow: &Shadow,
    from: usize,
    to: usize,
) -> Option<(Arc<PreparedShadow>, crate::watch::Reading)> {
    if !enabled() || !shadow.private_upload_eligible() {
        return None;
    }
    let ready = READY.try_lock().ok()?;
    let item = ready.iter().rev().find_map(|item| match item {
        Ready::Shadow(item)
            if item.id == shadow.id() && item.source.from <= from && to <= item.source.to =>
        {
            Some(item.clone())
        }
        _ => None,
    })?;
    drop(ready);
    let guard = item.source.accept(from, to);
    COUNTS[if guard.is_some() { 4 } else { 6 }].fetch_add((to - from) as u64, Relaxed);
    Some((item, guard?))
}

pub(crate) fn take_texture(staging: &Staging) -> Option<PreparedTexture> {
    if !enabled() {
        return None;
    }
    let mut ready = READY.try_lock().ok()?;
    let at = ready.iter().rposition(
        |item| matches!(item, Ready::Texture(owner, _) if std::ptr::eq(owner.as_ptr(), staging)),
    )?;
    match ready.remove(at)? {
        Ready::Texture(_, image) => Some(image),
        _ => unreachable!(),
    }
}

pub(crate) fn texture_finished(bytes: usize, used: bool) {
    COUNTS[if used { 5 } else { 6 }].fetch_add(bytes as u64, Relaxed);
}

pub(super) fn line(frames: f64) {
    if !enabled() {
        return;
    }
    let [
        queued,
        full,
        shadow_staged,
        texture_staged,
        shadow_used,
        texture_used,
        rejected,
    ] = COUNTS.each_ref().map(|value| value.swap(0, Relaxed));
    tracing::info!(target: "victory::passes", frames, queued, full,
        shadow_staged, texture_staged, shadow_used, texture_used, rejected,
        "private upload preparation");
}
