//! Correlate the CPU phases of a submission with its completed GPU timestamps.
//! VICTORY_P99_TRACE=first-last selects a range of title frames in a release build.
use std::cell::RefCell;
use std::sync::OnceLock;

use super::now_us;

fn bounds() -> Option<(u64, u64)> {
    static BOUNDS: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    *BOUNDS.get_or_init(|| {
        let value = victory_core::env::var("VICTORY_P99_TRACE").ok()?;
        let (first, last) = value.split_once('-')?;
        let (first, last) = (first.parse().ok()?, last.parse().ok()?);
        (first <= last).then_some((first, last))
    })
}

pub(crate) fn on() -> bool {
    bounds().is_some()
}

pub(super) fn at(frame: u64) -> bool {
    bounds().is_some_and(|(first, last)| first <= frame && frame <= last)
}

struct Capture {
    lane: &'static str,
    frame: u64,
    number: u64,
    fence: u64,
    heap_round: u64,
    requested_us: u64,
    started: u64,
    caller: &'static str,
    caller_us: u64,
    stage: &'static str,
    entered: u64,
    stages: Vec<(&'static str, u64, u64)>,
}

impl Capture {
    fn advance(&mut self, name: &'static str, now: u64) -> &'static str {
        if self.stage == name {
            return name;
        }
        self.finish_stage(now);
        self.entered = now;
        std::mem::replace(&mut self.stage, name)
    }

    fn finish_stage(&mut self, now: u64) {
        if now > self.entered {
            self.stages.push((self.stage, self.entered, now));
        }
    }
}

thread_local! {
    static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

pub(crate) struct Scope {
    active: bool,
    previous: Option<Capture>,
}

impl Scope {
    pub(crate) fn begin(lane: &'static str, stage: &'static str) -> Self {
        let frame = crate::frame::current();
        if !at(frame) {
            return Self {
                active: false,
                previous: None,
            };
        }
        let now = now_us();
        let previous = CAPTURE.with(|cell| {
            let (caller, caller_us) = cell
                .borrow()
                .as_ref()
                .map_or(("", 0), |entry| (entry.lane, entry.started));
            cell.replace(Some(Capture {
                lane,
                frame,
                number: 0,
                fence: 0,
                heap_round: 0,
                requested_us: 0,
                started: now,
                caller,
                caller_us,
                stage,
                entered: now,
                stages: Vec::with_capacity(20),
            }))
        });
        Self {
            active: true,
            previous,
        }
    }

    pub(crate) fn identify(&self, number: u64, fence: u64, heap_round: u64) {
        if self.active {
            CAPTURE.with(|cell| {
                if let Some(trace) = cell.borrow_mut().as_mut() {
                    trace.number = number;
                    trace.fence = fence;
                    trace.heap_round = heap_round;
                }
            });
        }
    }

    pub(crate) fn fence(&self, fence: u64) {
        if self.active {
            CAPTURE.with(|cell| {
                if let Some(trace) = cell.borrow_mut().as_mut() {
                    trace.fence = fence;
                }
            });
        }
    }

    pub(crate) fn requested_wait(&self, microseconds: u64) {
        if self.active {
            CAPTURE.with(|cell| {
                if let Some(trace) = cell.borrow_mut().as_mut() {
                    trace.requested_us = microseconds;
                }
            });
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let end_us = now_us();
        let Some(mut trace) = CAPTURE.with(|cell| cell.replace(self.previous.take())) else {
            return;
        };
        if end_us.saturating_sub(trace.started) < 100 {
            return;
        }
        trace.finish_stage(end_us);
        tracing::info!(target: "victory_gpu::host",
            lane = trace.lane, frame = trace.frame, submit = trace.number,
            fence = trace.fence, heap_round = trace.heap_round, begin_us = trace.started,
            end_us, caller = trace.caller, caller_us = trace.caller_us,
            thread = super::thread_id(), requested_us = trace.requested_us,
            stages = ?trace.stages, "p99 submit CPU");
    }
}

pub(crate) fn phase(name: &'static str) -> Option<&'static str> {
    if !on() {
        return None;
    }
    CAPTURE.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .map(|trace| trace.advance(name, now_us()))
    })
}

pub(crate) struct Phase(Option<&'static str>);

impl Phase {
    pub(crate) fn enter(name: &'static str) -> Self {
        Self(phase(name))
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        if let Some(name) = self.0 {
            phase(name);
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(super) struct DeferredWork {
    begin_us: u64,
    work: [Option<WorkTime>; 12],
    texture: texture_work::Capture,
}

#[cfg(feature = "diagnostics")]
#[derive(Debug)]
struct WorkTime {
    kind: &'static str,
    count: u32,
    total_ns: u64,
    // Duration, list index, step index, resource bytes.
    longest: (u64, usize, usize, usize),
}

/// Actual CPU copies, which can run inside other deferred steps' timings.
#[cfg(feature = "diagnostics")]
#[derive(Debug, Default)]
pub(super) struct UploadFills {
    batches: usize,
    copies: usize,
    parallel_batches: usize,
    total_ns: u64,
    longest_ns: u64,
}

#[cfg(feature = "diagnostics")]
impl UploadFills {
    pub(super) fn record(&mut self, copies: usize, parallel: bool, elapsed: std::time::Duration) {
        let ns = elapsed.as_nanos() as u64;
        self.batches += 1;
        self.copies += copies;
        self.parallel_batches += usize::from(parallel);
        self.total_ns += ns;
        self.longest_ns = self.longest_ns.max(ns);
    }
}

#[cfg(feature = "diagnostics")]
impl DeferredWork {
    pub(super) fn begin() -> Option<Self> {
        static ON: OnceLock<bool> = OnceLock::new();
        (*ON.get_or_init(|| crate::switch::on("VICTORY_P99_DEFERRED")) && at(crate::frame::current()))
            .then(|| Self { begin_us: now_us(), work: Default::default(), texture: texture_work::Capture::begin() })
    }

    pub(super) fn step(&mut self, step: &super::Step, list: usize, index: usize) -> TimedWork<'_> {
        use super::Step;
        let (slot, kind, bytes) = match step {
            Step::Copy(_, _, len) => (0, "title copy", *len),
            Step::Fill(_, _, len, _) => (1, "upload fill", *len),
            Step::Refresh(_, _, len) => (2, "buffer refresh request", *len),
            Step::Run(_) => (3, "title memory callback", 0),
            Step::Host(_, (from, to)) => (4, "host callback", to.saturating_sub(*from)),
            Step::GpuWrite(_, _, len, _) => (5, "flush before shader write", *len),
            Step::Texture(staging, _) => (6, "texture refresh", staging.memory().1),
            Step::TextureWrite(_, _) => (7, "publish texture writes", 0),
            Step::TextureReady(staging) => (8, "sparse texture refresh", staging.memory().1),
            Step::Plane((_, len), _) => (9, "movie plane", *len),
            Step::Placed(placed) => (10, "placed buffer copy", placed.len),
        };
        self.measure(slot, kind, list, index, bytes)
    }

    pub(super) fn final_fill(&mut self, lists: usize) -> TimedWork<'_> {
        self.measure(11, "final batched fill", lists, 0, 0)
    }

    fn measure(&mut self, slot: usize, kind: &'static str, list: usize, step: usize, bytes: usize) -> TimedWork<'_> {
        let time = self.work[slot].get_or_insert(WorkTime { kind, count: 0, total_ns: 0, longest: (0, 0, 0, 0) });
        TimedWork { time, started: std::time::Instant::now(), list, step, bytes }
    }

    pub(super) fn finish(self, submission: u64, lists: usize, fills: &UploadFills) {
        let end_us = now_us();
        let elapsed_us = end_us.saturating_sub(self.begin_us);
        let (texture, sparse) = self.texture.finish();
        if elapsed_us >= 8_000 {
            let work: Vec<_> = self.work.into_iter().flatten()
                .map(|time| (time.kind, time.count, time.total_ns, time.longest)).collect();
            tracing::info!(target: "victory_gpu::host", frame = crate::frame::current(), submission,
                lists, begin_us = self.begin_us, end_us, elapsed_us, ?work, ?texture, ?sparse, ?fills,
                "slow deferred list steps");
        }
    }
}

/// Phases on the submission thread during a timed deferred list.
pub(crate) mod texture_work {
    #[derive(Clone, Copy)]
    pub(crate) enum Phase {
        FlushPending,
        Mapping,
        Read,
        Hash,
        FullHash,
        ChooseMips,
        Detile,
    }

    #[cfg(feature = "diagnostics")]
    const NAMES: [&str; 7] = ["flush ordinary", "test mapping", "read partial", "hash partial", "hash fully mapped", "choose mips", "detile"];

    #[cfg(feature = "diagnostics")]
    #[derive(Clone, Copy, Default)]
    struct Sample {
        timings: [u64; NAMES.len()],
        tails_absent: u64,
        read_bytes: u64,
        omitted_hash_bytes: u64,
        reused_zero_bytes: u64,
    }

    #[cfg(feature = "diagnostics")]
    thread_local! {
        static CURRENT: std::cell::Cell<Option<Sample>> = const { std::cell::Cell::new(None) };
    }

    #[cfg(feature = "diagnostics")]
    pub(super) struct Capture(Option<Sample>);

    #[cfg(feature = "diagnostics")]
    impl Capture {
        pub(super) fn begin() -> Self {
            Self(CURRENT.replace(Some(Sample::default())))
        }

        pub(super) fn finish(self) -> ([(&'static str, u64); NAMES.len()], [(&'static str, u64); 4]) {
            let sample = CURRENT.get().unwrap_or_default();
            let phases = std::array::from_fn(|i| (NAMES[i], sample.timings[i]));
            (phases, [
                ("tails absent", sample.tails_absent),
                ("read bytes", sample.read_bytes),
                ("omitted hash bytes", sample.omitted_hash_bytes),
                ("zero bytes kept", sample.reused_zero_bytes),
            ])
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn reused_zero_bytes(bytes: usize) {
        if let Some(mut sample) = CURRENT.get() {
            sample.reused_zero_bytes += bytes as u64;
            CURRENT.set(Some(sample));
        }
    }

    #[cfg(feature = "diagnostics")]
    impl Drop for Capture {
        fn drop(&mut self) {
            CURRENT.set(self.0);
        }
    }

    #[inline]
    pub(crate) fn measure<T>(phase: Phase, f: impl FnOnce() -> T) -> T {
        let _time = Timer::start(phase);
        f()
    }

    pub(crate) struct Timer(
        #[cfg(feature = "diagnostics")] Option<(Phase, std::time::Instant)>,
    );

    impl Timer {
        #[inline]
        pub(crate) fn start(_phase: Phase) -> Self {
            Self(
                #[cfg(feature = "diagnostics")]
                CURRENT.get().is_some().then(|| (_phase, std::time::Instant::now())),
            )
        }
    }

    #[cfg(feature = "diagnostics")]
    impl Drop for Timer {
        fn drop(&mut self) {
            if let Some((phase, start)) = self.0
                && let Some(mut totals) = CURRENT.get()
            {
                totals.timings[phase as usize] += start.elapsed().as_nanos() as u64;
                CURRENT.set(Some(totals));
            }
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn absent_tail() {
        if let Some(mut sample) = CURRENT.get() {
            sample.tails_absent += 1;
            CURRENT.set(Some(sample));
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn partial_bytes(read: usize, omitted: usize) {
        if let Some(mut sample) = CURRENT.get() {
            sample.read_bytes += read as u64;
            sample.omitted_hash_bytes += omitted as u64;
            CURRENT.set(Some(sample));
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(super) struct TimedWork<'a> {
    time: &'a mut WorkTime,
    started: std::time::Instant,
    list: usize,
    step: usize,
    bytes: usize,
}

#[cfg(feature = "diagnostics")]
impl Drop for TimedWork<'_> {
    fn drop(&mut self) {
        let ns = self.started.elapsed().as_nanos() as u64;
        self.time.count += 1;
        self.time.total_ns += ns;
        if ns > self.time.longest.0 {
            self.time.longest = (ns, self.list, self.step, self.bytes);
        }
    }
}
