//! Optional attribution of the worker that last finished a submit-time refresh.
//! Draw preparation is recorded by resource identity, so a heap scan inserted
//! at list close cannot move a resource to a different draw.
use super::{HostList, Step};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

fn sampled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WORKER_FOOTPRINT"))
}

pub(super) fn enabled() -> bool {
    if sampled() { return super::upload_use::recording() }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_TAIL"))
        && (!super::effect_clock::enabled() || crate::frame::current() >= 3500)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Source {
    texture: bool,
    identity: usize,
    start: usize,
    bytes: usize,
}

impl Source {
    fn from_step(step: &Step) -> Option<Self> {
        match step {
            Step::Texture(staging, _) | Step::TextureReady(staging) => {
                let (start, bytes) = staging.memory();
                Some(Self { texture: true, identity: Arc::as_ptr(staging) as usize, start, bytes })
            }
            Step::Refresh(shadow, start, bytes) => Some(Self {
                texture: false, identity: Arc::as_ptr(shadow) as usize, start: *start, bytes: *bytes,
            }),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Consumers {
    commands: usize,
    attempt: usize,
    inserted_during_draw: bool,
    pending_heap: Option<usize>,
    heap_sources: HashMap<Source, usize>,
    heap_commands: HashMap<usize, Command>,
    by_source: HashMap<Source, Command>,
}

type Command = (usize, &'static str, Arc<str>);

/// Match only bytes actually sent by this batch. A copy updated for some
/// later list can have no named consumer in the current submission.
pub(super) fn snapshot(
    runs: &[&HostList],
    dirty: &[(Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)],
    us: u64,
    idle_us: u64,
) {
    if us < 80 {
        return;
    }
    let mut ready: Vec<_> = dirty
        .iter()
        .map(|(s, r)| (r.iter().map(|(a, b)| b - a).sum::<usize>(), s, r))
        .collect();
    ready.sort_unstable_by_key(|r| std::cmp::Reverse(r.0));
    let total: usize = ready.iter().map(|r| r.0).sum();
    for (bytes, shadow, ranges) in ready.into_iter().filter(|r| r.0 > 0).take(3) {
        let base = shadow.span().0 as usize;
        let identity = Arc::as_ptr(shadow) as usize;
        let mut found = None;
        for (index, list) in runs.iter().enumerate() {
            let deferred = list.deferred();
            let Some(c) = deferred.refresh_consumers.as_ref() else {
                continue;
            };
            let direct = c.by_source.iter().map(|(s, k)| (s, k, "direct"));
            let tables = c
                .heap_sources
                .iter()
                .filter_map(|(s, i)| c.heap_commands.get(i).map(|k| (s, k, "heap")));
            if let Some((source, (cmd, kind, name), origin)) = direct
                .chain(tables)
                .filter(|(s, _, _)| {
                    !s.texture
                        && s.identity == identity
                        && ranges.iter().any(|&(a, b)| {
                            base + a < s.start.saturating_add(s.bytes) && s.start < base + b
                        })
                })
                .min_by_key(|(s, k, o)| (k.0, *o, s.start, s.bytes))
            {
                found = Some((
                    index,
                    *cmd,
                    *kind,
                    name.clone(),
                    origin,
                    source.start,
                    source.bytes,
                ));
                break;
            }
        }
        let (index, command, kind, pipeline, origin, address, span) =
            found.unwrap_or((0, 0, "unknown", Arc::from(""), "unknown", 0, 0));
        tracing::info!(target:"victory_gpu::host",frame=crate::frame::current(),us,idle_us,total,base,bytes,
            index,command,kind,pipeline=%pipeline,origin,address,span,"snapshot consumer");
    }
}

impl Consumers {
    pub(super) fn begin_heap(&mut self) {
        self.pending_heap = Some(self.attempt);
    }

    pub(super) fn insert_heap(&mut self, found: &[super::aside::Refresh]) {
        let Some(attempt) = self.pending_heap.take() else { return };
        self.inserted_during_draw |= !found.is_empty();
        for (shadow, from, to) in found {
            let source = Source { texture: false, identity: Arc::as_ptr(shadow) as usize,
                start: *from as usize, bytes: (to - from) as usize };
            self.heap_sources.entry(source).or_insert(attempt);
        }
    }
}

impl HostList {
    pub(crate) fn refresh_mark(&self) -> Option<usize> {
        enabled().then(|| {
            let mut d = self.deferred();
            let consumers = d.refresh_consumers.get_or_insert_with(Box::default);
            consumers.attempt += 1;
            consumers.inserted_during_draw = false;
            d.copies.len()
        })
    }

    pub(crate) fn refresh_consumer(&self, mark: Option<usize>, kind: &'static str, pipeline: impl FnOnce() -> String) {
        let Some(mark) = mark else { return };
        let mut deferred = self.deferred();
        let super::Deferred { copies, refresh_consumers: consumers, .. } = &mut *deferred;
        let Some(consumers) = consumers else { return };
        consumers.commands += 1;
        // If a previous heap pass was spliced into this range, credit only
        // its separately tracked requester. The append index has moved.
        let additions = if consumers.inserted_during_draw { &[][..] } else { &copies[mark..] };
        let mut sources = additions.iter().filter_map(Source::from_step).peekable();
        let issued_heap = consumers.pending_heap == Some(consumers.attempt);
        if issued_heap || sources.peek().is_some() {
            let pipeline: Arc<str> = pipeline().into();
            if issued_heap {
                consumers.heap_commands.insert(consumers.attempt, (consumers.commands, kind, pipeline.clone()));
            }
            for source in sources {
                consumers.by_source.entry(source).or_insert_with(|| (consumers.commands, kind, pipeline.clone()));
            }
        }
    }
}

pub(super) struct Batch {
    start: Instant,
    idle_at_start: Option<u64>,
    jobs: Vec<OnceLock<CompletedRefresh>>,
}

struct CompletedRefresh {
    end_us: u64,
    work_us: u64,
    source: Source,
    clean: bool,
    copied: Option<usize>,
}

impl Batch {
    pub(super) fn start(count: usize) -> Option<Arc<Self>> {
        (count != 0 && enabled()).then(|| Arc::new(Self {
            jobs: (0..count).map(|_| OnceLock::new()).collect(),
            idle_at_start: crate::idle_profile::total_idle_ns(), start: Instant::now(),
        }))
    }

    pub(super) fn end(&self, index: usize, began: Instant, source: (bool, usize, usize, usize), clean: bool, copied: Option<usize>) {
        let ended = Instant::now();
        let (texture, identity, start, bytes) = source;
        let _ = self.jobs[index].set(CompletedRefresh {
            end_us: ended.duration_since(self.start).as_micros() as u64,
            work_us: ended.duration_since(began).as_micros() as u64,
            source: Source { texture, identity, start, bytes }, clean, copied,
        });
    }

    pub(super) fn report(&self, runs: &[&HostList]) {
        let idle = self.idle_at_start.zip(crate::idle_profile::total_idle_ns())
            .map(|(a,b)| b.saturating_sub(a) / 1000);
        let Some((claim, &CompletedRefresh { end_us, work_us, source, clean, copied })) = self.jobs.iter().enumerate()
            .filter_map(|(claim, job)| job.get().map(|timing| (claim, timing)))
            .max_by_key(|(_, timing)| timing.end_us) else { return };
        if end_us < 750 { return }
        for (index, list) in runs.iter().enumerate() {
            let deferred = list.deferred();
            for step in &deferred.copies {
                let Some(s) = Source::from_step(step) else { continue };
                if s.identity != source.identity || s.texture != source.texture || s.start >= source.start.saturating_add(source.bytes)
                    || source.start >= s.start.saturating_add(s.bytes) { continue }
                let consumers = deferred.refresh_consumers.as_ref();
                let direct = consumers.and_then(|c| c.by_source.get(&s));
                let heap = consumers.and_then(|c| c.heap_sources.get(&s));
                let consumer = direct.or_else(|| consumers?.heap_commands.get(heap?));
                let origin = if direct.is_some() { "direct" } else if heap.is_some() { "heap" } else { "list" };
                let (command, kind, pipeline) = consumer.map_or((0, "list", ""), |(n,k,p)| (*n,*k,p.as_ref()));
                if sampled() && let Step::Refresh(shadow, ..) = step && crate::frame::current() % 96 == 0
                    && end_us >= 2500 && idle.unwrap_or(0) >= 1000 {
                    super::upload_use::watch_tail(shadow, source.start, source.bytes, end_us, work_us, index, command, pipeline);
                }
                tracing::info!(target: "victory_gpu::host", frame=crate::frame::current(), end_us, work_us,
                    texture=source.texture, address=source.start, bytes=source.bytes, clean, index,
                    lists=runs.len(), claim, jobs=self.jobs.len(), command, kind, pipeline, origin, idle_us=idle, copied_bytes=copied,
                    "refresh tail");
                return;
            }
        }
    }
}
