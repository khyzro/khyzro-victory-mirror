//! `VICTORY_HEAP_PICKS=1`: the view-heap slots that shaders picking
//! descriptors by a computed index really loaded, per host list
//! ([`victory_shader::emit::SLOT_PICKS`]). A list recorded in the sampled
//! frames ([`super::upload_use::recording`]) gets a zeroed bitmask of its own,
//! copied out when it closes and read after its fence. Other lists write a
//! shared sink. The tail watch ([`super::upload_use`]) gives each list of a
//! watched submission the title slots whose buffer views overlap the watched
//! upload, so the report says whether a picked slot could read those bytes.
use super::*;
use std::sync::Arc;

/// One bit per title slot of the strides table's range.
const BYTES: u64 = (victory_shader::emit::SLOT_STRIDES_COUNT / 8) as u64;

pub(crate) fn on() -> bool {
    victory_shader::emit::heap_picks()
}

/// What the tail watch knew about one list of a watched submission.
pub(super) struct Note {
    pub(super) frame: u64,
    pub(super) origin: u64,
    pub(super) submit: u64,
    pub(super) id: u64,
    pub(super) list: usize,
    pub(super) heap: usize,
    /// Title slots of `heap` whose buffer view overlaps a surviving version:
    /// slot, view start, view end (title addresses).
    pub(super) overlap: Arc<Vec<(u32, u64, u64)>>,
    /// Commands of this list, before the first fixed binding, that pick from the heap.
    pub(super) dynamic: usize,
    pub(super) names: Vec<String>,
    /// The first fixed binding's command number, if it is in this list.
    pub(super) binding: Option<usize>,
}

pub(super) struct Trace {
    data: ID3D12Resource,
    readback: ID3D12Resource,
    heaps: Vec<usize>,
    pub(super) notes: Vec<Note>,
}

fn sink() -> Option<u64> {
    static SINK: OnceLock<Option<u64>> = OnceLock::new();
    *SINK.get_or_init(|| {
        let buffer = host()?.uav_buffer(BYTES)?;
        // SAFETY: a live buffer; it is kept for the life of the process.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        std::mem::forget(buffer);
        Some(gpu)
    })
}

impl HostList {
    /// The GPU address for root UAV `SLOT_PICKS` of a command recorded now
    /// with view heap `heap`.
    pub(crate) fn heap_picks_address(&self, heap: usize) -> Option<u64> {
        if !super::upload_use::recording() {
            return sink();
        }
        let mut d = self.deferred();
        if d.heap_picks.is_none() {
            let gpu = host()?;
            let data = gpu.uav_buffer(BYTES)?;
            let readback = gpu.read_back_buffer(BYTES)?;
            // SAFETY: an open list; a committed buffer starts zeroed in COMMON.
            unsafe {
                self.list.ResourceBarrier(&[transition(
                    &data,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            d.heap_picks = Some(Box::new(Trace { data, readback, heaps: Vec::new(), notes: Vec::new() }));
        }
        let t = d.heap_picks.as_mut()?;
        if !t.heaps.contains(&heap) {
            t.heaps.push(heap);
        }
        // SAFETY: a live buffer the list owns until it is reset.
        Some(unsafe { t.data.GetGPUVirtualAddress() })
    }
}

/// At list close: the bitmask goes to the readback buffer.
pub(super) fn close(list: &HostList) {
    let d = list.deferred();
    let Some(t) = d.heap_picks.as_ref() else { return };
    // SAFETY: an open list; the bitmask is in UAV state since its creation.
    unsafe {
        list.list.ResourceBarrier(&[transition(
            &t.data,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list.CopyBufferRegion(&t.readback, 0, &t.data, 0, BYTES);
        list.list.ResourceBarrier(&[transition(
            &t.data,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
}

/// After the list's fence: which watched slots were picked.
pub(super) fn report(list: &HostList) {
    let Some(t) = list.deferred().heap_picks.take() else { return };
    if t.notes.is_empty() {
        return;
    }
    let mut ptr = std::ptr::null_mut();
    // SAFETY: the list completed; the readback buffer is ours.
    unsafe {
        let range = D3D12_RANGE { Begin: 0, End: BYTES as usize };
        if t.readback.Map(0, Some(&range), Some(&mut ptr)).is_err() || ptr.is_null() {
            tracing::warn!(target:"victory_gpu::host", "heap picks readback failed");
            return;
        }
        let words = std::slice::from_raw_parts(ptr.cast::<u32>(), (BYTES / 4) as usize);
        let picked: u32 = words.iter().map(|w| w.count_ones()).sum();
        let bit = |s: u32| words.get((s >> 5) as usize).is_some_and(|w| w & (1 << (s & 31)) != 0);
        for n in &t.notes {
            let hits: Vec<(u32, u64, u64)> = n.overlap.iter().copied().filter(|&(s, ..)| bit(s)).collect();
            tracing::info!(target:"victory_gpu::host",frame=n.frame,origin=n.origin,submit=n.submit,id=n.id,
                list=n.list,heap=n.heap,heaps=t.heaps.len(),same_heap=t.heaps.contains(&n.heap),picked,
                overlap=n.overlap.len(),hits=hits.len(),first=?hits.first(),slots=?hits.iter().take(8).map(|h|h.0).collect::<Vec<_>>(),
                dynamic=n.dynamic,binding=?n.binding,names=?n.names,"heap picks watched list");
        }
        t.readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
    }
}

/// Title slots of view heap `heap` whose buffer view overlaps `versions`
/// (title addresses), and how many buffer slots the heap has.
pub(super) fn overlapping(heap: usize, versions: &[(u64, u64)]) -> (usize, Vec<(u32, u64, u64)>) {
    use crate::descriptor::View;
    if heap == 0 || versions.is_empty() {
        return (0, Vec::new());
    }
    let heap = crate::descriptor::heap(heap as crate::object::This);
    let Some(host) = heap.host() else { return (0, Vec::new()) };
    let slots = host.buffer_slots();
    let mut hits = Vec::new();
    for &i in &slots {
        let Some(view) = heap.handle(i).and_then(crate::descriptor::view) else { continue };
        let range = match &view {
            View::Constant(a, len) => Some((*a, u64::from(*len))),
            View::Shader(r, None) | View::Unordered(r, _, None) => {
                crate::resource::buffer_bytes(*r as crate::object::This).map(|(p, len)| (p as u64, len))
            }
            _ => crate::descriptor::host::buffer_range(&view),
        };
        let Some((a, len)) = range else { continue };
        let b = a.saturating_add(len);
        if versions.iter().any(|&(lo, hi)| a < hi && lo < b) {
            hits.push((i, a, b));
        }
    }
    (slots.len(), hits)
}
