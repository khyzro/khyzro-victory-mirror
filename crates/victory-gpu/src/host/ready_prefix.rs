//! Let a closed, independent draw list reach the normal graphics queue
//! before preparing a later list's CPU uploads. Never move a list past a
//! wait, a signal, a readback, or another list.
use super::{Deferred, HostList, Step};
use std::collections::HashSet;
use std::sync::{OnceLock, atomic::Ordering};

// A second submitter must not appear between the two halves of a single
// title call. Normal submissions can still enter together when profiling.
pub(super) static TURN: std::sync::RwLock<()> = std::sync::RwLock::new(());

pub(super) fn shared_turn() -> Option<std::sync::RwLockReadGuard<'static, ()>> {
    enabled().then(|| TURN.read().unwrap_or_else(|e| e.into_inner()))
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SEND_READY_PREFIX"))
}

fn resource_range(step: &Step) -> Option<(usize, usize)> {
    let (base, bytes) = match step {
        Step::Refresh(s, ..) | Step::GpuWrite(s, ..) => {
            let (base, bytes) = s.span();
            (base as usize, bytes as usize)
        }
        Step::Texture(s, _) | Step::TextureReady(s) => s.memory(),
        _ => return None,
    };
    Some((base, base.saturating_add(bytes)))
}

fn overlaps(ranges: &[(usize, usize)], base: usize, end: usize) -> bool {
    ranges.iter().any(|&(a,b)| a < end && base < b)
}

fn writes_back(d: &Deferred) -> bool {
    !d.writes.is_empty() || !d.backs.is_empty() || !d.texture_backs.is_empty() || !d.back_wanted.is_empty()
}

pub(super) fn cut(runs: &[&HostList]) -> Option<usize> {
    let mut inputs = Vec::new();
    let mut surfaces = HashSet::new();
    let mut draws = false;
    for (i, &list) in runs.iter().take(runs.len().saturating_sub(1).min(6)).enumerate() {
        if crate::picked::may_store(list) || list.touches_mapped_color.load(Ordering::Acquire) { return None }
        {
            let d = list.deferred();
            if writes_back(&d) || inputs.len() + d.copies.len() > 24 { return None }
            for step in &d.copies {
                if !matches!(step, Step::Refresh(..) | Step::Texture(..) | Step::TextureReady(..)) { return None }
                inputs.push(resource_range(step)?);
            }
            draws |= !d.bound.is_empty();
        }
        surfaces.extend(list.states.lock().unwrap_or_else(|e| e.into_inner()).keys().copied());
        if !draws { continue }
        let suffix = &runs[i+1..];
        if !suffix.iter().any(|s| s.deferred().copies.len() >= 24) { return None }
        for list in suffix {
            if list.touches_mapped_color.load(Ordering::Acquire) ||
                list.states.lock().unwrap_or_else(|e| e.into_inner()).keys().any(|k| surfaces.contains(k)) { return None }
            let d = list.deferred();
            for step in &d.copies {
                let memory = match step {
                    Step::Copy(dst, _, len) => Some((*dst, dst.saturating_add(*len))),
                    Step::Placed(p) => Some((p.dst, p.dst.saturating_add(p.len))),
                    Step::Run(_) | Step::Host(..) | Step::TextureWrite(..) if !inputs.is_empty() => return None,
                    _ => resource_range(step),
                };
                if let Some((a,b)) = memory && overlaps(&inputs, a, b) { return None }
            }
        }
        return Some(i+1);
    }
    None
}
