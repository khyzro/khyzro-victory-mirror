//! Measure the character-skinning submission and the byte ranges bound to it.
use super::HostList;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

pub(crate) const SKIN: &str = "3a79195f06d3ed85";

fn skin_mode() -> &'static str {
    static MODE: OnceLock<String> = OnceLock::new();
    MODE.get_or_init(|| victory_core::env::var("VICTORY_SKIN_SUBMIT").unwrap_or_default())
}

pub(crate) fn skin_tracking() -> bool {
    matches!(skin_mode(), "trace" | "ab" | "1")
}

fn pack_mode() -> &'static str {
    static MODE: OnceLock<String> = OnceLock::new();
    MODE.get_or_init(|| victory_core::env::var("VICTORY_SKIN_PACK").unwrap_or_default())
}

pub(crate) fn mark_dispatches() -> bool {
    skin_tracking() || matches!(pack_mode(), "1" | "ab")
}

pub(super) fn overlap_upload(runs: &[&HostList]) -> bool {
    let enabled = match pack_mode() {
        "1" => true,
        "ab" => matches!((crate::frame::current() / 48) % 4, 1 | 2),
        _ => false,
    };
    enabled && runs.iter().any(|l| l.deferred().skin_dispatch)
}

pub(crate) fn skin_sample() -> bool {
    let frame = crate::frame::current();
    (skin_tracking() && frame >= 3500 && frame % 96 <= 1) || (super::upload_use::gpu_index_probe() && super::upload_use::recording())
}

pub(super) struct SkinView {
    kind: victory_shader::ResourceType,
    slot: u8,
    dwords: u32,
    base: u64,
    address: u64,
    bytes: u64,
    identity: usize,
}

impl HostList {
    pub(crate) fn mark_skin(&self) {
        self.deferred().skin_dispatch = true;
    }

    pub(crate) fn skin_view(
        &self,
        kind: victory_shader::ResourceType,
        slot: u8,
        dwords: u32,
        shadow: Option<&Arc<crate::shadow::Shadow>>,
        address: u64,
        bytes: u64,
    ) {
        let mut d = self.deferred();
        let identity = shadow.map_or(0, |s| Arc::as_ptr(s) as usize);
        if !d.skin_views.iter().any(|v| {
            (v.kind, v.slot, v.dwords, v.identity, v.address, v.bytes)
                == (kind, slot, dwords, identity, address, bytes)
        }) {
            d.skin_views.push(SkinView {
                kind,
                slot,
                dwords,
                base: shadow.map_or(address, |s| s.span().0),
                identity,
                address,
                bytes,
            });
        }
    }
}

/// Only decline an optional join. Both original queue submissions, their
/// ordering, their waits/signals and all dynamic descriptor inputs survive.
pub(crate) fn send_skin_now<'a>(lists: impl Iterator<Item = &'a HostList>) -> bool {
    let frame = crate::frame::current();
    let active = match skin_mode() {
        "ab" => matches!((frame / 48) % 4, 1 | 2),
        "1" => true,
        _ => false,
    };
    if !active || !lists.into_iter().any(|l| l.deferred().skin_dispatch) {
        return false;
    }
    tracing::debug!(target:"victory_gpu::host", frame, "skinning kept its original queue boundary");
    SKIN_CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

static SKIN_CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) fn cuts() -> u64 {
    SKIN_CUTS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn skin_start(runs: &[&HostList]) -> Option<(Instant, Option<u64>, usize)> {
    if !skin_tracking() {
        return None;
    }
    let index = runs.iter().position(|l| l.deferred().skin_dispatch)?;
    Some((Instant::now(), crate::idle_profile::total_idle_ns(), index))
}

pub(super) fn skin_sent(
    start: Option<(Instant, Option<u64>, usize)>,
    lists: usize,
    parts: &[usize],
) {
    if let Some((began, idle, index)) = start {
        let us = began.elapsed().as_micros() as u64;
        let idle_us = idle
            .zip(crate::idle_profile::total_idle_ns())
            .map_or(0, |(a, b)| b.saturating_sub(a) / 1000);
        tracing::info!(target:"victory_gpu::host", frame=crate::frame::current(), us, idle_us, index, lists, ?parts, cuts=cuts(), "skinning queued");
    }
}

pub(super) fn skin_snapshot(
    runs: &[&HostList],
    dirty: &[(Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)],
) {
    let frame = crate::frame::current();
    for (list, run) in runs.iter().enumerate() {
        let d = run.deferred();
        if d.skin_views.is_empty() {
            continue;
        }
        let total: usize = dirty
            .iter()
            .flat_map(|(_, rs)| rs)
            .map(|(a, b)| b - a)
            .sum();
        let mut touched: [HashMap<usize, Vec<(u64, u64)>>; 5] = Default::default();
        for v in &d.skin_views {
            let mut spans = Vec::new();
            if let Some((s, ranges)) = dirty
                .iter()
                .find(|(s, _)| Arc::as_ptr(s) as usize == v.identity)
            {
                let base = s.span().0;
                for &(a, b) in ranges {
                    let lo = (base + a as u64).max(v.address);
                    let hi = (base + b as u64).min(v.address.saturating_add(v.bytes));
                    if lo < hi {
                        spans.push((lo - v.address, hi - v.address));
                        let class = match v.slot {
                            250 | 253 => 3,
                            251 | 252 => 1,
                            _ if v.kind == victory_shader::ResourceType::Uav => 2,
                            _ => 0,
                        };
                        touched[class].entry(v.identity).or_default().push((lo, hi));
                        if class <= 1 {
                            touched[4].entry(v.identity).or_default().push((lo, hi));
                        }
                    }
                }
            }
            let changed: u64 = spans.iter().map(|(a, b)| b - a).sum();
            tracing::info!(target:"victory_gpu::host", frame,list,total,kind=?v.kind,slot=v.slot,dword=v.dwords,
                base=v.base,address=v.address,bytes=v.bytes,changed,ranges=spans.len(),first=?spans.get(..spans.len().min(8)).unwrap_or_default(),
                "skinning bound range");
        }
        let [fixed, indexed, outputs, scalar_reads, all_inputs] = touched.map(|resources| {
            resources
                .into_values()
                .map(|mut ranges| {
                    ranges.sort_unstable();
                    let mut end = 0;
                    let mut total = 0;
                    for (a, b) in ranges {
                        total += b.saturating_sub(a.max(end));
                        end = end.max(b);
                    }
                    total
                })
                .sum::<u64>()
        });
        tracing::info!(target:"victory_gpu::host",frame,list,total,fixed,indexed,outputs,scalar_reads,all_inputs,"skinning changed footprint");
    }
}
