//! `VICTORY_HEAP_LATE_COPY=1` (default off): the heap pass leaves out the
//! host copy of a buffer of one width (`VICTORY_HEAP_LATE_COPY_BYTES`, by
//! default the 11,896,236-byte buffers of the stationary boat), and that span
//! is refreshed instead in the first later submission whose lists refresh or
//! write that copy (a fixed binding), as a step of that list. Only for a
//! measured scene: `x-boat-heap-picks.json` shows no shader picking a heap
//! view of the uploaded bytes in between; nothing here checks that at run time.
//!
//! Each copy is followed on its own. A deferred span that no list consumed
//! before the next heap pass that names the copy is refreshed by that pass;
//! after [`GIVE_UP`] such passes without a consumer the copy is no longer
//! deferred (a copy only shaders picking from the heap read).
use super::{HostList, Step};
use crate::shadow::Shadow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const GIVE_UP: u32 = 8;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_HEAP_LATE_COPY").is_some_and(|v| v == "1"))
}

fn width() -> u64 {
    static WIDTH: OnceLock<u64> = OnceLock::new();
    *WIDTH.get_or_init(|| {
        victory_core::env::var("VICTORY_HEAP_LATE_COPY_BYTES").ok().and_then(|v| v.parse().ok()).unwrap_or(11_896_236)
    })
}

struct Pending {
    shadow: Arc<Shadow>,
    from: u64,
    to: u64,
    frame: u64,
    submit: u64,
}

#[derive(Default)]
struct State {
    /// By host copy.
    pending: HashMap<usize, Pending>,
    /// Unconsumed passes in a row, by host copy.
    misses: HashMap<usize, u32>,
    /// The submission being prepared, and the copies of the chosen width its
    /// lists refresh or write.
    submit: u64,
    used: Vec<usize>,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Deferred, attached to a later list, refreshed by the next pass, kept in the pass
/// because the same submission uses the copy, given up; sum of submissions deferred.
pub(crate) static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn key(shadow: &Arc<Shadow>) -> usize {
    Arc::as_ptr(shadow) as usize
}

/// At the start of submission `submit`, before its refreshes are planned.
pub(super) fn attach(runs: &[&HostList], submit: u64) {
    if !on() {
        return;
    }
    let mut state = state();
    state.submit = submit;
    state.used.clear();
    let wanted = width();
    for run in runs {
        for step in &run.deferred().copies {
            if let Step::Refresh(s, ..) | Step::GpuWrite(s, ..) = step
                && s.span().1 == wanted
                && !state.used.contains(&key(s))
            {
                state.used.push(key(s));
            }
        }
    }
    if state.pending.is_empty() {
        return;
    }
    let mut done = Vec::new();
    for (&k, p) in &state.pending {
        for (list, run) in runs.iter().enumerate() {
            let mut d = run.deferred();
            let Some(at) = d.copies.iter().position(|step| {
                matches!(step, Step::Refresh(s, ..) | Step::GpuWrite(s, ..) if Arc::ptr_eq(s, &p.shadow))
            }) else {
                continue;
            };
            // Appended: step indices planned before this (card steps) stay valid.
            // Every CPU step of the submission ends before its lists run.
            d.copies.push(Step::Refresh(p.shadow.clone(), p.from as usize, (p.to - p.from) as usize));
            COUNTS[1].fetch_add(1, Ordering::Relaxed);
            COUNTS[5].fetch_add(submit - p.submit, Ordering::Relaxed);
            tracing::info!(target:"victory_gpu::host",frame=p.frame,origin=p.submit,submit,later=submit-p.submit,list,step=at,
                id=p.shadow.id(),from=p.from,to=p.to,"heap late copy attached");
            done.push(k);
            break;
        }
    }
    for k in done {
        state.pending.remove(&k);
        state.misses.remove(&k);
    }
}

/// From the heap pass: whether the span (`from`..`to`) of `shadow` is left for its first consumer.
pub(crate) fn defer(shadow: &Arc<Shadow>, from: u64, to: u64, frame: u64) -> bool {
    if !on() || shadow.span().1 != width() || !super::aside::on() {
        return false;
    }
    let mut state = state();
    let k = key(shadow);
    if state.misses.get(&k).is_some_and(|&m| m >= GIVE_UP) {
        return false;
    }
    if let Some(p) = state.pending.remove(&k) {
        // Nobody bound it since the last pass that named it: this pass refreshes it.
        let misses = state.misses.entry(k).or_insert(0);
        *misses += 1;
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
        if *misses == GIVE_UP {
            COUNTS[4].fetch_add(1, Ordering::Relaxed);
            tracing::info!(target:"victory_gpu::host",frame,id=shadow.id(),"heap late copy given up");
        }
        tracing::info!(target:"victory_gpu::host",frame,origin=p.submit,id=shadow.id(),"heap late copy unconsumed");
        return false;
    }
    if state.used.contains(&k) {
        COUNTS[3].fetch_add(1, Ordering::Relaxed);
        return false;
    }
    let submit = state.submit;
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    tracing::info!(target:"victory_gpu::host",frame,submit,id=shadow.id(),from,to,"heap late copy deferred");
    state.pending.insert(k, Pending { shadow: shadow.clone(), from, to, frame, submit });
    true
}
