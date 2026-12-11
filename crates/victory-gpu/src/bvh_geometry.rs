//! Names the indirect geometry inputs of the title's software BVH builder.
//! Source: VIctory-NVIDIA PR #3265, 6e2e3a5637b38892f0182a0861d0f30f2a3e8b9f.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};

const BATCHED: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z";
const REHYDRATE: &str = "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@PEB_K@Z";
const PLAIN_BYTES: usize = 48;
const BATCHED_BYTES: usize = 80;
const GEOMETRY_BYTES: usize = 56;
const MAX_RECORDS: u32 = 4096;
const MAX_BUFFER: u64 = 16 << 20;
const MAX_PAGES: u64 = 2_048;
const PAGE: u64 = 64 << 10;

static REAL_BATCHED: AtomicUsize = AtomicUsize::new(0);
static REAL_REHYDRATE: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
static CALLS: AtomicU64 = AtomicU64::new(0);
static ATTACHED: AtomicU64 = AtomicU64::new(0);
static APPLIED: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Capture {
    pub(crate) call: u64,
    pub(crate) pages: Vec<Range<u64>>,
}

thread_local! {
    static RECORDING: RefCell<Option<(usize, Arc<Capture>)>> = const { RefCell::new(None) };
    static DISPATCH: RefCell<Option<Arc<Capture>>> = const { RefCell::new(None) };
}

struct RecordingScope(Option<(usize, Arc<Capture>)>);

impl Drop for RecordingScope {
    fn drop(&mut self) {
        RECORDING.with(|slot| slot.replace(self.0.take()));
    }
}

pub(crate) struct DispatchScope(Option<Arc<Capture>>);

impl Drop for DispatchScope {
    fn drop(&mut self) {
        DISPATCH.with(|slot| slot.replace(self.0.take()));
    }
}

#[inline]
pub(crate) fn recording(list: usize) -> Option<Arc<Capture>> {
    if !HOOKED.load(Relaxed) {
        return None;
    }
    recording_for(list)
}

fn recording_for(list: usize) -> Option<Arc<Capture>> {
    RECORDING.with(|slot| {
        let state = slot.borrow();
        let (owner, capture) = state.as_ref()?;
        (*owner == list).then(|| capture.clone())
    })
}

pub(crate) fn dispatch_scope(capture: Arc<Capture>) -> DispatchScope {
    let count = ATTACHED.fetch_add(1, Relaxed) + 1;
    if count <= 8 || count.is_power_of_two() && count <= 1024 {
        tracing::info!(call = capture.call, attached = count, ranges = capture.pages.len(), "BVH geometry attached to dispatch");
    }
    DispatchScope(DISPATCH.with(|slot| slot.replace(Some(capture))))
}

#[inline]
pub(crate) fn current() -> Option<Arc<Capture>> {
    if !HOOKED.load(Relaxed) {
        return None;
    }
    DISPATCH.with(|slot| slot.borrow().clone())
}

pub(crate) fn applied(capture: &Capture, admitted: u64, rejected: u64, bring_up: bool) {
    let count = APPLIED.fetch_add(1, Relaxed) + 1;
    if count <= 8 || count.is_power_of_two() && count <= 1024 {
        let requested: u64 = capture.pages.iter().map(|span| span.end - span.start).sum();
        tracing::info!(call = capture.call, prepared = count, requested, admitted, rejected, bring_up,
            first_page = ?capture.pages.first().map(|span| span.start),
            "BVH geometry passed through the owning list's directory preparation");
    }
}

/// Replaces just the two concrete XboxBvhBuilder methods when RT is enabled.
/// Set VICTORY_BVH_GEOMETRY_READY=0 to use the title exports directly.
/// The title's implementation still records all GPU work.
pub fn hook(symbol: &str, real: usize) -> Option<usize> {
    if real == 0 || !matches!(symbol, BATCHED | REHYDRATE)
        || !crate::memory::rt_enabled()
        || victory_core::env::var_os("VICTORY_BVH_GEOMETRY_READY").is_some_and(|value| value != "1")
    {
        return None;
    }
    let (original, wrapper) = if symbol == BATCHED {
        (&REAL_BATCHED, build_batched as *const () as usize)
    } else {
        (&REAL_REHYDRATE, rehydrate as *const () as usize)
    };
    match original.compare_exchange(0, real, AcqRel, Acquire) {
        Ok(_) => tracing::info!(symbol, "BVH geometry export wrapped"),
        Err(previous) if previous != real => return None,
        Err(_) => {}
    }
    HOOKED.store(true, Relaxed);
    Some(wrapper)
}

extern "system" fn build_batched(this: *mut c_void, list: *mut c_void, n: u32, descs: *const c_void) {
    let _recording = capture(list as usize, n, descs as u64, BATCHED_BYTES);
    // SAFETY: set by the mapped title import resolver for this exact symbol.
    let real: extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void) = unsafe {
        std::mem::transmute(REAL_BATCHED.load(Acquire))
    };
    real(this, list, n, descs);
}

extern "system" fn rehydrate(this: *mut c_void, list: *mut c_void, n: u32, descs: *const c_void, sizes: *const u64) -> i32 {
    let _recording = capture(list as usize, n, descs as u64, PLAIN_BYTES);
    // SAFETY: set by the mapped title import resolver for this exact symbol.
    let real: extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void, *const u64) -> i32 = unsafe {
        std::mem::transmute(REAL_REHYDRATE.load(Acquire))
    };
    real(this, list, n, descs, sizes)
}

fn capture(list: usize, n: u32, descs: u64, stride: usize) -> RecordingScope {
    let call = CALLS.fetch_add(1, Relaxed) + 1;
    let mut trace = crate::timeline::span("BVH: decode geometry ranges");
    trace.args(call, u64::from(n));
    let pages = geometry_pages(n, descs, stride, |address, dest| {
        // The descriptor array may be on the title's stack. The bounded copy
        // reports unreadable bytes without making a Rust reference into it.
        crate::host::copy_mapped(dest.as_mut_ptr(), address as *const u8, dest.len(), false)
    });
    if call <= 8 || call.is_power_of_two() && call <= 1024 {
        let requested: u64 = pages.iter().map(|span| span.end - span.start).sum();
        tracing::info!(call, list, descs, count = n, stride, ranges = pages.len(), requested, "BVH geometry wrapper called");
    }
    let capture = (!pages.is_empty()).then(|| (list, Arc::new(Capture { call, pages })));
    RecordingScope(RECORDING.with(|slot| slot.replace(capture)))
}

fn dword(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn qword(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn read_at<const N: usize>(base: u64, index: u64, stride: usize, read: &mut impl FnMut(u64, &mut [u8]) -> bool) -> Option<[u8; N]> {
    let address = base.checked_add(index.checked_mul(stride as u64)?)?;
    if base < PAGE || address.checked_add(N as u64)? > 1 << 47 {
        return None;
    }
    let mut bytes = [0; N];
    read(address, &mut bytes).then_some(bytes)
}

fn geometry_pages(n: u32, descs: u64, stride: usize, mut read: impl FnMut(u64, &mut [u8]) -> bool) -> Vec<Range<u64>> {
    let mut pages = Vec::new();
    let mut remaining = MAX_RECORDS;
    for k in 0..u64::from(n.min(MAX_RECORDS)) {
        if remaining == 0 {
            break;
        }
        let Some(desc) = read_at::<PLAIN_BYTES>(descs, k, stride, &mut read) else { continue };
        let layout = dword(&desc, 20);
        if dword(&desc, 8) != 1 || layout > 1 {
            continue;
        }
        let count = dword(&desc, 16).min(remaining);
        remaining -= count;
        let geometries = qword(&desc, 24);
        for i in 0..u64::from(count) {
            let geometry = if layout == 1 {
                read_at::<8>(geometries, i, 8, &mut read)
                    .and_then(|ptr| read_at::<GEOMETRY_BYTES>(qword(&ptr, 0), 0, GEOMETRY_BYTES, &mut read))
            } else {
                read_at::<GEOMETRY_BYTES>(geometries, i, GEOMETRY_BYTES, &mut read)
            };
            let Some(geometry) = geometry else { continue };
            if dword(&geometry, 0) != 0 {
                continue;
            }
            let indices = u64::from(dword(&geometry, 24));
            let vertices = u64::from(dword(&geometry, 28));
            // Packed index format 53 and the leaf stage may look beyond the
            // nominal element bytes, so retain the donor's bounded padding.
            let index_bytes = if indices == 0 { 0 } else { (indices * 4 + PAGE).min(MAX_BUFFER) };
            let vertex_bytes = if vertices == 0 { 0 } else {
                vertices.max(indices).saturating_mul(qword(&geometry, 48).max(8)).saturating_add(PAGE).min(MAX_BUFFER)
            };
            for (address, len) in [(qword(&geometry, 8), 48), (qword(&geometry, 32), index_bytes), (qword(&geometry, 40), vertex_bytes)] {
                let Some(end) = address.checked_add(len) else { continue };
                let end_page = end.div_ceil(PAGE);
                if address >= 1 << 32 && len != 0 && end_page < u64::from(victory_shader::emit::MEMORY_PAGES) {
                    pages.push(address / PAGE..end_page);
                }
            }
        }
    }
    pages.sort_unstable_by_key(|span| span.start);
    let mut union: Vec<Range<u64>> = Vec::new();
    let mut remaining = MAX_PAGES;
    for span in pages {
        if let Some(last) = union.last_mut()
            && span.start <= last.end
        {
            let extra = span.end.saturating_sub(last.end).min(remaining);
            remaining -= extra;
            last.end += extra;
        } else {
            let size = (span.end - span.start).min(remaining);
            remaining -= size;
            union.push(span.start..span.start + size);
        }
        if remaining == 0 {
            break;
        }
    }
    union
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(layout: u32, count: u32, geometries: u64) -> [u8; PLAIN_BYTES] {
        let mut bytes = [0; PLAIN_BYTES];
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[16..20].copy_from_slice(&count.to_le_bytes());
        bytes[20..24].copy_from_slice(&layout.to_le_bytes());
        bytes[24..32].copy_from_slice(&geometries.to_le_bytes());
        bytes
    }

    fn triangles(transform: u64, index: u64, vertex: u64) -> [u8; GEOMETRY_BYTES] {
        let mut bytes = [0; GEOMETRY_BYTES];
        bytes[16..20].copy_from_slice(&53u32.to_le_bytes());
        bytes[24..28].copy_from_slice(&3u32.to_le_bytes());
        bytes[28..32].copy_from_slice(&3u32.to_le_bytes());
        bytes[8..16].copy_from_slice(&transform.to_le_bytes());
        bytes[32..40].copy_from_slice(&index.to_le_bytes());
        bytes[40..48].copy_from_slice(&vertex.to_le_bytes());
        bytes[48..56].copy_from_slice(&12u64.to_le_bytes());
        bytes
    }

    fn fixture_read<'a>(segments: &'a [(u64, &'a [u8])]) -> impl FnMut(u64, &mut [u8]) -> bool + 'a {
        move |at, dst| {
            for &(base, bytes) in segments {
                if let Some(start) = at.checked_sub(base).map(|value| value as usize)
                    && let Some(end) = start.checked_add(dst.len())
                    && let Some(src) = bytes.get(start..end)
                {
                    dst.copy_from_slice(src);
                    return true;
                }
            }
            false
        }
    }

    #[test]
    fn batched_80_byte_records_and_array_of_pointers() {
        let mut batched = [0; BATCHED_BYTES * 2];
        batched[0..PLAIN_BYTES].copy_from_slice(&desc(0, 1, PAGE * 3));
        batched[BATCHED_BYTES..BATCHED_BYTES + PLAIN_BYTES].copy_from_slice(&desc(1, 1, PAGE * 4));
        let first = triangles(PAGE * 0x1_0020 + PAGE - 24, PAGE * 0x1_0040, PAGE * 0x1_0050);
        let pointer = (PAGE * 5).to_le_bytes();
        let second = triangles(0, 0, PAGE * 0x1_0051);
        let segs: &[(u64, &[u8])] = &[(PAGE, &batched), (PAGE * 3, &first), (PAGE * 4, &pointer), (PAGE * 5, &second)];
        assert_eq!(geometry_pages(2, PAGE, BATCHED_BYTES, fixture_read(segs)),
            [0x1_0020..0x1_0022, 0x1_0040..0x1_0042, 0x1_0050..0x1_0053]);
    }

    #[test]
    fn rehydrate_reads_48_byte_records_and_rejects_invalid_ranges() {
        let mut plain = [0; PLAIN_BYTES * 2];
        plain[PLAIN_BYTES..].copy_from_slice(&desc(0, 2, PAGE * 3));
        let mut geometry = [0; GEOMETRY_BYTES * 2];
        geometry[..GEOMETRY_BYTES].copy_from_slice(&triangles(u64::MAX - 7, PAGE, PAGE * 0x1_0080));
        geometry[48..56].copy_from_slice(&u64::MAX.to_le_bytes());
        geometry[GEOMETRY_BYTES..GEOMETRY_BYTES + 4].copy_from_slice(&1u32.to_le_bytes());
        let segs: &[(u64, &[u8])] = &[(PAGE, &plain), (PAGE * 3, &geometry)];
        let first = 0x1_0080;
        assert_eq!(geometry_pages(2, PAGE, PLAIN_BYTES, fixture_read(segs)),
            [first..first + MAX_BUFFER / PAGE]);
        assert!(geometry_pages(2, u64::MAX - 2, PLAIN_BYTES, fixture_read(segs)).is_empty());
    }

    #[test]
    fn geometry_scope_follows_only_its_list_and_restores() {
        let geometry = Arc::new(Capture { call: 10, pages: vec![4..5] });
        let _recording = RecordingScope(RECORDING.with(|slot| slot.replace(Some((37, geometry.clone())))));
        let current = || DISPATCH.with(|slot| slot.borrow().clone());
        assert!(recording_for(38).is_none());
        assert!(current().is_none());
        {
            let _dispatch = dispatch_scope(recording_for(37).unwrap());
            assert!(Arc::ptr_eq(current().as_ref().unwrap(), &geometry));
        }
        assert!(current().is_none());
    }
}
