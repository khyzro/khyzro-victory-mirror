//! Sample command bindings in execution order. A heap sweep makes a resource
//! available; it does not say which shader selected it. Keep the two separate.
use super::{HostList, Step};
use crate::shadow::Shadow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

pub(crate) fn gpu_index_probe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_BIN_GPU_PROBE"))
}

pub(crate) fn recording() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_UPLOAD_FIRST_USE")) && {
        let frame = crate::frame::current();
        static FOOTPRINT: OnceLock<bool> = OnceLock::new();
        let period = if *FOOTPRINT.get_or_init(|| crate::switch::on("VICTORY_WORKER_FOOTPRINT")) { 96 } else { 192 };
        let pos = frame % period;
        frame >= 3500 && (pos <= 4 || pos >= period - 2)
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) struct View {
    id: u64,
    start: u64,
    end: u64,
    via: &'static str,
}

impl View {
    pub(crate) fn new(s: &Shadow, start: u64, len: u64, via: &'static str) -> Self {
        Self {
            id: s.id(),
            start,
            end: start.saturating_add(len),
            via,
        }
    }
}

struct Command {
    number: usize,
    name: String,
    kind: &'static str,
    views: Vec<View>,
    dynamic: bool,
    /// The view heap a shader picking from it by index used (0: none).
    heap: usize,
    /// Reads title memory by raw address (`SLOT_MEMORY`).
    memory: bool,
}

#[derive(Default)]
pub(super) struct Recorded {
    commands: Vec<Command>,
    seen: HashSet<View>,
}

impl HostList {
    pub(crate) fn upload_command(
        &self,
        name: &str,
        kind: &'static str,
        dynamic: bool,
        mut views: Vec<View>,
        heap: usize,
        memory: bool,
    ) {
        let mut d = self.deferred();
        let rec = d.upload_uses.get_or_insert_with(Box::default);
        views.retain(|v| rec.seen.insert(*v));
        rec.commands.push(Command {
            number: rec.commands.len() + 1,
            name: name.to_owned(),
            kind,
            views,
            dynamic,
            heap,
            memory,
        });
    }
}

type Ranges = Vec<(u64, u64)>;
type Dirty = (Arc<Shadow>, Vec<(usize, usize)>);

/// Remove exactly the bytes intersecting a view or superseded by a newer upload.
fn take(ranges: &mut Ranges, start: u64, end: u64) -> u64 {
    if start >= end || !ranges.iter().any(|&(a, b)| a < end && start < b) {
        return 0;
    }
    let mut left = Vec::with_capacity(ranges.len() + 1);
    let mut found = 0;
    for (a, b) in ranges.drain(..) {
        let (lo, hi) = (a.max(start), b.min(end));
        if lo >= hi {
            left.push((a, b));
            continue;
        }
        found += hi - lo;
        if a < lo {
            left.push((a, lo));
        }
        if hi < b {
            left.push((hi, b));
        }
    }
    *ranges = left;
    found
}

#[derive(Default)]
struct Sample {
    started: u64,
    submission: u64,
    remaining: HashMap<u64, Ranges>,
}

struct TailWatch {
    resource: Arc<Shadow>,
    frame: u64,
    submit: u64,
    id: u64,
    range: (u64, u64),
    versions: Ranges,
    initialized: bool,
    dynamic_before: usize,
    unknown_lists: usize,
}
static TAIL_WATCHES: Mutex<Vec<TailWatch>> = Mutex::new(Vec::new());

pub(super) fn watch_tail(
    shadow: &Arc<Shadow>,
    start: usize,
    bytes: usize,
    group_us: u64,
    job_us: u64,
    list: usize,
    n: usize,
    heap_owner: &str,
) {
    let frame = crate::frame::current();
    let submit = super::STARTED.load(std::sync::atomic::Ordering::Acquire);
    let id = shadow.id();
    let (base, width) = shadow.span();
    let mut watches = TAIL_WATCHES.lock().unwrap_or_else(|p| p.into_inner());
    if watches.iter().any(|w| w.submit == submit && w.id == id) {
        return;
    }
    tracing::info!(target:"victory_gpu::host",frame,submit,id,base,width,start,bytes,group_us,job_us,list,n,heap_owner,"worker tail candidate");
    watches.push(TailWatch {
        resource: shadow.clone(),
        frame,
        submit,
        id,
        range: (start as u64, start.saturating_add(bytes) as u64),
        versions: Vec::new(),
        initialized: false,
        dynamic_before: 0,
        unknown_lists: 0,
    });
}

fn match_tail(runs: &[&HostList], dirty: &[Dirty]) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| crate::switch::on("VICTORY_WORKER_FOOTPRINT")) {
        return;
    }
    let frame = crate::frame::current();
    let submit = super::STARTED.load(std::sync::atomic::Ordering::Acquire);
    let mut watches = TAIL_WATCHES.lock().unwrap_or_else(|p| p.into_inner());
    if super::worker_gpu::enabled() && frame >= 4600 && frame % 192 == 0 {
        // Select the actual upload even when another worker happens to finish last.
        // Only the first changed version of this specific subrange in each sampled
        // frame is tracked. Further uploads retire superseded bytes in the loop below.
        for (s, ranges) in dirty {
            let (base, width) = s.span();
            let Some(range) = super::worker_gpu::target_span(base, width) else { continue };
            if !ranges.iter().any(|&(lo,hi)| base+(lo as u64)<range.1 && range.0<base+hi as u64) {
                continue;
            }
            static LAST_FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if LAST_FRAME.swap(frame,std::sync::atomic::Ordering::Relaxed)==frame {
                break;
            }
            if let Some(w)=watches.iter_mut().find(|w|w.submit==submit && w.id==s.id()) {
                w.range=range;
            } else {
                watches.push(TailWatch {resource:s.clone(),frame,submit,id:s.id(),range,versions:Vec::new(),
                    initialized:false,dynamic_before:0,unknown_lists:0});
            }
            tracing::info!(target:"victory_gpu::host",frame,submit,id=s.id(),base,width,"worker selected upload candidate");
            break;
        }
    }
    watches.retain_mut(|w|{
        if frame.saturating_sub(w.frame)>2 {
            tracing::info!(target:"victory_gpu::host",frame,origin=w.submit,id=w.id,unknown_lists=w.unknown_lists,dynamic_before=w.dynamic_before,"worker tail observation expired");
            return false
        }
        let origin=w.submit;
        let id=w.id;
        if let Some((s,ranges))=dirty.iter().find(|(s,_)|s.id()==id) {
            let base=s.span().0;
            for &(a,b) in ranges {
                let lo=(base+a as u64).max(w.range.0); let hi=(base+b as u64).min(w.range.1);
                if lo<hi {
                    if !w.initialized { w.versions.push((lo,hi)); } else { take(&mut w.versions,lo,hi); }
                }
            }
        }
        if !w.initialized {
            w.initialized=true;
            let changed:u64=w.versions.iter().map(|(a,b)|b-a).sum();
            tracing::info!(target:"victory_gpu::host",frame,origin,submit,id,changed,"worker tail submitted bytes");
        }
        if w.versions.is_empty() {
            return false
        }
        if super::worker_gpu::enabled() { super::worker_gpu::observe(origin,submit,&w.resource,&w.versions); }
        // `VICTORY_HEAP_PICKS`: what else in this submission could read the
        // surviving versions before the first fixed binding.
        let scan = super::heap_picks::on();
        let dynamic_at_start = w.dynamic_before;
        let mut found = None;
        // (list, heap, names, dynamic commands, binding command)
        let mut lists: Vec<(usize, usize, Vec<String>, usize, Option<usize>)> = Vec::new();
        let mut heaps: Vec<usize> = Vec::new();
        let (mut memory, mut placed, mut unrecorded, mut empty) = (0usize, 0usize, 0usize, 0usize);
        let mut memory_names: Vec<String> = Vec::new();
        let overlaps = |w: &TailWatch, a: u64, b: u64| w.versions.iter().any(|&(lo, hi)| a < hi && lo < b);
        'runs: for (list,run) in runs.iter().enumerate(){
            let d=run.deferred();
            if scan {
                placed += d.copies.iter().filter(|step| matches!(step, Step::Placed(p)
                    if overlaps(w, p.src as u64, p.src.saturating_add(p.len) as u64))).count();
            }
            let Some(rec)=d.upload_uses.as_ref() else {
                w.unknown_lists+=1;
                if d.bound.is_empty() { empty += 1 } else { unrecorded += 1 }
                continue
            };
            let (mut heap, mut names, mut dynamic) = (0usize, Vec::new(), 0usize);
            for cmd in &rec.commands{
                for v in &cmd.views{
                    if v.id==id && let Some(&(a,b))=w.versions.iter().find(|&&(a,b)|a<v.end && v.start<b) {
                        found = Some((list, cmd.number, a.max(v.start), b.min(v.end), cmd.kind, cmd.name.clone(), v.via));
                        lists.push((list, heap, names, dynamic, Some(cmd.number)));
                        break 'runs;
                    }
                }
                w.dynamic_before+=usize::from(cmd.dynamic);
                if scan && cmd.dynamic {
                    dynamic += 1;
                    memory += usize::from(cmd.memory);
                    if cmd.memory && memory_names.len() < 6 && !memory_names.contains(&cmd.name) {
                        memory_names.push(cmd.name.clone());
                    }
                    if names.len() < 6 && !names.contains(&cmd.name) { names.push(cmd.name.clone()); }
                    if cmd.heap != 0 {
                        if heap == 0 { heap = cmd.heap; }
                        if !heaps.contains(&cmd.heap) { heaps.push(cmd.heap); }
                    }
                }
            }
            lists.push((list, heap, names, dynamic, None));
        }
        if scan {
            let mut slots = 0;
            let mut found_slots: Vec<(usize, Arc<Vec<(u32, u64, u64)>>)> = Vec::new();
            for &h in &heaps {
                let (n, hits) = super::heap_picks::overlapping(h, &w.versions);
                slots += n;
                found_slots.push((h, Arc::new(hits)));
            }
            let overlap: usize = found_slots.iter().map(|f| f.1.len()).sum();
            let first = found_slots.iter().flat_map(|f| f.1.iter()).next().copied();
            let widest = found_slots.iter().flat_map(|f| f.1.iter()).max_by_key(|h| h.2 - h.1).copied();
            let mut noted = 0;
            let mut missing = 0;
            for (list, heap, names, dynamic, binding) in lists {
                let watched = found_slots.iter().find(|f| f.0 == heap).map(|f| f.1.clone()).unwrap_or_default();
                let mut d = runs[list].deferred();
                if let Some(t) = d.heap_picks.as_mut() {
                    noted += 1;
                    t.notes.push(super::heap_picks::Note { frame, origin, submit, id, list, heap, overlap: watched,
                        dynamic, names, binding });
                } else if dynamic > 0 {
                    missing += 1;
                }
            }
            tracing::info!(target:"victory_gpu::host",frame,origin,submit,id,dynamic=w.dynamic_before-dynamic_at_start,
                heaps=heaps.len(),buffer_slots=slots,overlap,first=?first,widest=?widest,memory,memory_names=?memory_names,
                memory_holds=crate::memory::holds(&w.resource),placed,unrecorded,empty,
                noted,missing,bound=found.is_some(),versions=w.versions.len(),
                version_bytes=w.versions.iter().map(|(a,b)|b-a).sum::<u64>(),"worker tail submission scan");
        }
        if let Some((list, n, start, end, kind, shader, via)) = found {
            tracing::info!(target:"victory_gpu::host",frame,origin,submit,id,list,n,
                kind,shader=%shader,via,start,end,dynamic_before=w.dynamic_before,
                unknown_lists=w.unknown_lists,"worker tail first bound bytes");
            return false
        }
        true
    });
}

pub(super) fn observe(runs: &[&HostList], dirty: &[Dirty]) {
    match_tail(runs,dirty);
    static STATE: OnceLock<Mutex<Sample>> = OnceLock::new();
    let state = STATE.get_or_init(Default::default);
    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    let frame = crate::frame::current();
    let total = dirty
        .iter()
        .flat_map(|(_, r)| r)
        .map(|&(a, b)| b - a)
        .sum::<usize>();
    let skin = runs.iter().position(|l| l.deferred().skin_dispatch);
    // Placement can split the original 27 MB upload group. Identify the same dispatch
    // sequence independently, then record the bytes that really changed in this submit.
    if super::bin_select::enabled() {
        static SPAN: OnceLock<Option<(u64,u64)>> = OnceLock::new();
        let wanted = *SPAN.get_or_init(|| {
            let address = u64::from_str_radix(&victory_core::env::var("VICTORY_BIN_TARGET_START").ok()?,16).ok()?;
            let width = victory_core::env::var("VICTORY_BIN_TARGET_BYTES").ok()?.parse().ok()?;
            Some((address,width))
        });
        if let Some((base,width))=wanted {
            let changed = dirty.iter().find(|(shadow,_)|shadow.span()==(base,width));
            let bytes = changed.map_or(0, |(_,r)|r.iter().map(|(a,b)|b-a).sum::<usize>());
            if let Some((target,_))=changed {
                tracing::info!(target:"victory_gpu::host",frame,base,width,bytes,total,skin=?skin,id=target.id(),"bin target upload batch");
            }
            static PREFIX: OnceLock<Mutex<(u64,usize,bool)>>=OnceLock::new();
            let mut seq=PREFIX.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner());
            let mut skip=0;
            if seq.0/192!=frame/192 && frame%192<=1 {
                // The initial skin-preparation pass may now be in a separate submission.
                let start=runs.iter().position(|l| l.deferred().upload_uses.as_ref().is_some_and(|u|
                    u.commands.iter().any(|c|c.name.contains("ce684a9201818f3f"))));
                if let Some(start)=start {
                    let target=crate::shadow::peek(base,width).filter(|v|v.span()==(base,width));
                    let native=target.as_ref().map_or(0,|t|unsafe {t.buffer.GetGPUVirtualAddress()});
                    let id=target.as_ref().map_or(0,|t|t.id());
                    skip=start;
                    *seq=(frame,0,true);
                    tracing::info!(target:"victory_gpu::host",frame,cut=0,base,width,bytes,native,id,"bin prefix target");
                }
            }
            if seq.2 && frame.saturating_sub(seq.0)<=1 {
                let sample=seq.0;
                for run in runs.iter().skip(skip) {
                    let mut d=run.deferred();
                    let i=seq.1;
                    d.index_prefix=Some((sample,i));
                    tracing::info!(target:"victory_gpu::host",frame=sample,list=i,issued=d.index_gpu_commands,bindings=d.upload_uses.as_ref().map_or(0,|u|u.commands.len()),"bin prefix list");
                    seq.1+=1;
                    if d.skin_dispatch {
                        tracing::info!(target:"victory_gpu::host",frame=sample,cut=i,"bin prefix end");
                        seq.2=false;
                        break;
                    }
                }
            }
        }
    }
    if s.started != 0 && frame.saturating_sub(s.started) > 2 {
        *s = Sample::default();
    }
    if s.started == 0
        && matches!(frame % 192, 0 | 1)
        && total >= 16 << 20
        && let Some(cut) = skin
    {
        s.started = frame;
        for (shadow, r) in dirty {
            let bytes = r.iter().map(|&(a, b)| b - a).sum::<usize>();
            if bytes < 512 << 10 {
                continue;
            }
            let (base, width) = shadow.span();
            if gpu_index_probe() && !super::bin_select::enabled() && width == 11_896_236 && bytes == 7_012_352 {
                let native = unsafe { shadow.buffer.GetGPUVirtualAddress() };
                tracing::info!(target:"victory_gpu::host",frame,cut,base,width,bytes,native,"bin prefix target");
                for (i, run) in runs[..=cut].iter().enumerate() {
                    let mut data = run.deferred();
                    data.index_prefix = Some((frame,i));
                    tracing::info!(target:"victory_gpu::host",frame,list=i,issued=data.index_gpu_commands,bindings=data.upload_uses.as_ref().map_or(0,|u|u.commands.len()),"bin prefix list");
                }
            }
            let pending: Ranges = r
                .iter()
                .map(|&(a, b)| (base + a as u64, base + b as u64))
                .collect();
            let mut after = pending.clone();
            // Can the regular submitter move this work by splitting the original
            // group after the skin list? Anything already refreshed by its prefix
            // is captured by card_dirty on the first half even after such a cut.
            for run in &runs[..=cut] {
                for step in &run.deferred().copies {
                    if let Step::Refresh(other, at, len) = step
                        && Arc::ptr_eq(other, shadow)
                    {
                        take(&mut after, *at as u64, at.saturating_add(*len) as u64);
                    }
                }
            }
            let outside = after.iter().map(|(a, b)| b - a).sum::<u64>();
            tracing::info!(target:"victory_gpu::host",frame,cut,total,id=shadow.id(),base,width,bytes,outside,"large upload origin");
            s.remaining.insert(shadow.id(), pending);
        }
    } else if s.started != 0 {
        for (shadow, r) in dirty {
            if let Some(old) = s.remaining.get_mut(&shadow.id()) {
                let base = shadow.span().0;
                let bytes = r
                    .iter()
                    .map(|&(a, b)| take(old, base + a as u64, base + b as u64))
                    .sum::<u64>();
                if bytes > 0 {
                    tracing::info!(target:"victory_gpu::host",frame,sample=s.started,id=shadow.id(),bytes,"large upload superseded");
                }
            }
        }
    }
    if s.started == 0 {
        return;
    }
    let sample = s.started;
    let submit = s.submission;
    s.submission += 1;
    for (list, run) in runs.iter().enumerate() {
        let d = run.deferred();
        let Some(rec) = &d.upload_uses else { continue };
        for c in &rec.commands {
            if submit == 0 && skin.is_some_and(|cut| list <= cut) && c.dynamic && (gpu_index_probe() || c.number <= 4) {
                tracing::info!(target:"victory_gpu::host",sample,submit,list,n=c.number,pipeline=%c.name,"large upload dynamic access");
            }
            for v in &c.views {
                if let Some(r) = s.remaining.get_mut(&v.id) {
                    let bytes = take(r, v.start, v.end);
                    if bytes > 0 {
                        tracing::info!(target:"victory_gpu::host",sample,submit,list,n=c.number,kind=c.kind,pipeline=%c.name,via=v.via,id=v.id,at=v.start,bytes,"large upload first binding");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn first_use_accounts_for_each_version_once() {
        let mut p = vec![(10, 30), (40, 70)];
        assert_eq!(super::take(&mut p, 20, 60), 30);
        assert_eq!(super::take(&mut p, 20, 60), 0);
        assert_eq!(super::take(&mut p, 62, 64), 2);
        assert_eq!(p, [(10, 20), (60, 62), (64, 70)]);
    }
}
