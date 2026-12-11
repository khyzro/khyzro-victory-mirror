//! Intersect the graphics queue's observed empty intervals with submission
//! stages. Elapsed time includes waits for workers inside each stage.
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use crate::host::p99_trace;

struct State {
    previous: Instant,
    idle: bool,
    working: bool,
    idle_ns: u64,
    stage: &'static str,
    elapsed: BTreeMap<&'static str, u64>,
}

fn state() -> Option<&'static Mutex<State>> {
    static STATE: OnceLock<Option<Mutex<State>>> = OnceLock::new();
    STATE
        .get_or_init(|| {
            crate::switch::on("VICTORY_IDLE_PROFILE").then(|| {
                Mutex::new(State {
                    previous: Instant::now(),
                    idle: false,
                    working: false,
                    idle_ns: 0,
                    stage: "other",
                    elapsed: BTreeMap::new(),
                })
            })
        })
        .as_ref()
}

fn change<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    let mut s = state()?.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let ns = now.duration_since(s.previous).as_nanos() as u64;
    let stage = s.stage;
    if s.idle {
        s.idle_ns += ns;
    }
    if s.idle && s.working {
        *s.elapsed.entry(stage).or_default() += ns;
    }
    s.previous = now;
    Some(f(&mut s))
}

pub(crate) fn idle(on: bool) {
    change(|s| s.idle = on);
}
pub(crate) fn total_idle_ns() -> Option<u64> {
    change(|s| s.idle_ns)
}
pub(crate) fn working(on: bool) {
    change(|s| s.working = on);
}

pub(crate) struct Stage {
    aggregate: Option<&'static str>,
    trace: Option<&'static str>,
}
impl Stage {
    pub(crate) fn enter(name: &'static str) -> Self {
        Self {
            aggregate: change(|s| std::mem::replace(&mut s.stage, name)),
            trace: p99_trace::phase(name),
        }
    }
    pub(crate) fn next(&mut self, name: &'static str) {
        if self.aggregate.is_some() {
            change(|s| s.stage = name);
        }
        if self.trace.is_some() {
            p99_trace::phase(name);
        }
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(previous) = self.aggregate {
            change(|s| s.stage = previous);
        }
        if let Some(previous) = self.trace {
            p99_trace::phase(previous);
        }
    }
}

pub(crate) fn report(frames: u32) {
    if let Some(elapsed) = change(|s| std::mem::take(&mut s.elapsed)) {
        let us: BTreeMap<_, _> = elapsed.into_iter().map(|(k, v)| (k, v / 1000)).collect();
        tracing::info!(target: "victory_gpu::host", frames, ?us, "idle submission stages");
    }
}
