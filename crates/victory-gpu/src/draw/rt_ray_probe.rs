//! Bounded, diagnostics-only samples from the descriptor the shader actually uses.
use super::{HostList, HostPipeline, Root, State};
use crate::descriptor::{
    View,
    host::{FrozenBufferUav, buffer_range, view_elements},
};
use crate::host::{ReadBack, host, rec::GpuWork};
use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering::Relaxed},
};
use victory_shader::emit::buffer_uav::{Binding, ResourceKind};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
use windows::core::Interface;

const TRACE: &str = "f22a76fcb967ee59";
const MISS: &str = "b48d48f8304e5bd3";
const RAYS: u64 = 128;
const LIMIT: usize = 3;

struct Settings {
    probe: u64,
    compact: u64,
    start: u64,
    end: u64,
}

fn settings() -> Option<&'static Settings> {
    static SETTINGS: OnceLock<Option<Settings>> = OnceLock::new();
    SETTINGS
        .get_or_init(|| {
            if !crate::memory::rt_enabled()
                || crate::host::native_q2()
                || !crate::switch::on("VICTORY_RT_RAY_PROBE")
                || !super::frozen_uav_census::on()
            {
                return None;
            }
            let probe = victory_core::env::var("VICTORY_RT_RAY_PROBE_INDEX")
                .ok()?
                .parse::<u64>()
                .ok()?;
            let compact = victory_core::env::var("VICTORY_RT_RAY_COMPACT_BASE")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            let window = victory_core::env::var("VICTORY_RT_RAY_WINDOW_MS").ok()?;
            let (start, end) = window.split_once('-')?;
            let (start, end) = (start.parse::<u64>().ok()?, end.parse::<u64>().ok()?);
            (start < end && end - start <= 4_000 && probe < 65_536 && compact < (1 << 21))
                .then_some(Settings {
                    probe,
                    compact,
                    start,
                    end,
                })
        })
        .as_ref()
}

#[derive(Clone, Copy)]
enum Plane {
    TraceMap,
    TraceLight,
    MissDistance,
    MissLight,
}

impl Plane {
    fn binding(self) -> u32 {
        match self {
            Self::TraceMap => 320,
            Self::TraceLight => 384,
            Self::MissDistance => 416,
            Self::MissLight => 448,
        }
    }

    fn format_bytes(self, format: u32) -> Option<u64> {
        let format = DXGI_FORMAT(format as i32);
        match (self, format) {
            (Self::TraceMap, DXGI_FORMAT_R16_UINT)
            | (Self::MissDistance, DXGI_FORMAT_R16_FLOAT) => Some(2),
            (Self::TraceMap, DXGI_FORMAT_R32_UINT)
            | (Self::MissDistance, DXGI_FORMAT_R32_FLOAT)
            | (
                Self::TraceLight | Self::MissLight,
                DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
            ) => Some(4),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::TraceMap => "trace-probe-compact-index",
            Self::TraceLight => "trace-packed-radiance",
            Self::MissDistance => "miss-distance",
            Self::MissLight => "miss-packed-radiance",
        }
    }
}

struct Span {
    witness: FrozenBufferUav,
    offset: u64,
    bytes: u64,
    format: u32,
    first: u64,
    slot: u32,
    plane: Plane,
}

pub(super) struct Probe {
    kind: &'static str,
    probe: u64,
    spans: Vec<Span>,
}

impl Probe {
    pub(super) fn bound(
        state: &State,
        pipeline: &HostPipeline,
        made: &[(u8, u32)],
        values: &[u32],
    ) -> Option<Self> {
        let flags = settings()?;
        let now = crate::host::now_ms();
        if !(flags.start..flags.end).contains(&now) {
            return None;
        }
        let [stage] = pipeline.stages.as_slice() else {
            return None;
        };
        let (kind, planes, missed) = match stage.shader.hash.as_str() {
            TRACE => (
                TRACE,
                [Plane::TraceMap, Plane::TraceLight],
                &TRACE_UNAVAILABLE,
            ),
            MISS => (
                MISS,
                [Plane::MissDistance, Plane::MissLight],
                &MISS_UNAVAILABLE,
            ),
            _ => return None,
        };
        let [inventory] = pipeline.buffer_uav_inventory.as_deref()? else {
            return None;
        };
        let t = stage.translated();
        let mut spans = Vec::with_capacity(planes.len());
        for plane in planes {
            let at = plane.binding();
            let first = match plane {
                Plane::TraceLight => flags.compact,
                _ => flags.probe * RAYS,
            };
            let Some(span) = bound_span(state, &t.host, inventory, made, values, plane, first)
            else {
                if missed.fetch_add(1, Relaxed) < LIMIT {
                    tracing::info!(target: "victory_gpu::rt_ray_probe", shader = kind, table = 1, at,
                        t_ms = now, "RT ray sample unavailable: live frozen buffer or typed view could not be proven");
                }
                return None;
            };
            spans.push(span);
        }
        Some(Self {
            kind,
            probe: flags.probe,
            spans,
        })
    }

    pub(super) fn record(self, list: &HostList, work: Work) -> Option<Capture> {
        let count = if self.kind == TRACE {
            &TRACE_COUNT
        } else {
            &MISS_COUNT
        };
        let seq = count
            .fetch_update(Relaxed, Relaxed, |n| (n < LIMIT).then_some(n + 1))
            .ok()?;
        let before = self.kind == MISS;
        let bytes: u64 = self.spans.iter().map(|s| s.bytes).sum();
        let back = host()?.read_back_pooled(bytes * if before { 2 } else { 1 })?;
        let capture = Capture {
            back,
            probe: self,
            seq,
            bytes,
            work,
            list: list.id(),
            frame: crate::queue::presented() + 1,
            ms: crate::host::now_ms(),
        };
        if before && !capture.copy(list, 0) {
            list.defer_rt_ray_sample(capture, false);
            return None;
        }
        Some(capture)
    }
}

static TRACE_COUNT: AtomicUsize = AtomicUsize::new(0);
static MISS_COUNT: AtomicUsize = AtomicUsize::new(0);
static TRACE_UNAVAILABLE: AtomicUsize = AtomicUsize::new(0);
static MISS_UNAVAILABLE: AtomicUsize = AtomicUsize::new(0);

fn bound_span(
    state: &State,
    shader: &victory_shader::emit::HostShader,
    inventory: &victory_shader::emit::buffer_uav::Inventory,
    made: &[(u8, u32)],
    values: &[u32],
    plane: Plane,
    first: u64,
) -> Option<Span> {
    let at = plane.binding();
    let mut matching = inventory.uses.iter().filter_map(|usage| {
        let Binding::UserDataHeap(index) = usage.binding else {
            return None;
        };
        (usage.kind == ResourceKind::Buffer
            && usage.writes
            && index.byte_offset == at
            && shader.user_data.iter().any(|u| {
                u.index == index.dword && u.slot == 1 && u.root == victory_shader::RootType::Table
            }))
        .then_some(index)
    });
    let index = matching.next()?;
    if matching.any(|other| other != index) {
        return None;
    }
    let &(_, frozen_base) = made.iter().find(|&&(slot, _)| slot == 1)?;
    let slot = index.frozen_slot(frozen_base)?;
    let witness = super::frozen_uav_census::buffer_witness(
        state,
        Binding::UserDataHeap(index),
        shader,
        made,
        values,
    )?;
    let &Root::Table(table) = state.roots_ref(true).get(1)? else {
        return None;
    };
    let view = crate::descriptor::view(table.checked_add(u64::from(at))?)?;
    if !matches!(
        view,
        View::Unordered(_, 0, Some(_)) | View::Placed(true, ..)
    ) {
        return None;
    }
    let (base, len) = buffer_range(&view)?;
    let (stride, raw, format) = view_elements(&view)?;
    if base != witness.start || base.checked_add(len)? != witness.end || stride != 0 || raw {
        return None;
    }
    let element = plane.format_bytes(format)?;
    let bytes = RAYS * element;
    let start = base.checked_add(first.checked_mul(element)?)?;
    if start.checked_add(bytes)? > witness.end {
        return None;
    }
    witness.shadow.offset_in(start)?;
    if witness.shadow.left(start) < bytes {
        return None;
    }
    let offset = witness.shadow.offset(start);
    if offset.checked_add(bytes)? > witness.shadow.width() {
        return None;
    }
    Some(Span {
        witness,
        offset,
        bytes,
        format,
        first,
        slot,
        plane,
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Work {
    Direct([u32; 3]),
    // max is an upper bound. The GPU can skip the entire call.
    Indirect(u32),
}

pub(crate) struct Capture {
    back: ReadBack,
    probe: Probe,
    seq: usize,
    bytes: u64,
    work: Work,
    list: usize,
    frame: u64,
    ms: u64,
}

impl Capture {
    fn copy(&self, list: &HostList, mut dst: u64) -> bool {
        if self
            .probe
            .spans
            .iter()
            .any(|span| span.witness.generation != crate::shadow::barrier_mapping_generation())
        {
            return false;
        }
        for span in &self.probe.spans {
            let resource = &span.witness.shadow.buffer;
            let compute = D3D12_BARRIER_SYNC_COMPUTE_SHADING;
            let copy = D3D12_BARRIER_SYNC_COPY;
            let uav = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS;
            let source = D3D12_BARRIER_ACCESS_COPY_SOURCE;
            let mut barrier = D3D12_BUFFER_BARRIER {
                SyncBefore: compute,
                SyncAfter: copy,
                AccessBefore: uav,
                AccessAfter: source,
                pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                Offset: 0,
                Size: u64::MAX,
            };
            list.keep(resource);
            // SAFETY: the frozen UAV names this live resource and checked byte
            // interval. Both buffers remain in the recording until its fence.
            let copied = unsafe {
                if list.list.scoped(std::slice::from_ref(&barrier), &[], None) {
                    list.list
                        .typed_commands(false, GpuWork::Copy)
                        .CopyBufferRegion(&*self.back, dst, resource, span.offset, span.bytes);
                    (barrier.SyncBefore, barrier.SyncAfter) = (copy, compute);
                    (barrier.AccessBefore, barrier.AccessAfter) = (source, uav);
                    list.list.scoped(std::slice::from_ref(&barrier), &[], None)
                } else {
                    false
                }
            };
            // SAFETY: release the owned reference stored in the Windows struct.
            unsafe { std::mem::ManuallyDrop::drop(&mut barrier.pResource) };
            if !copied {
                return false;
            }
            dst += span.bytes;
        }
        true
    }

    pub(super) fn finish(self, list: &HostList) {
        let before = self.probe.kind == MISS;
        let copied = self.copy(list, if before { self.bytes } else { 0 });
        // Even if the second copy fails, the recording must own the buffer
        // while earlier sample commands may still refer to it.
        list.defer_rt_ray_sample(self, copied);
    }

    pub(crate) fn land(&self) {
        let phases = if self.probe.kind == MISS { 2 } else { 1 };
        let size = self.bytes as usize * phases;
        let mut data = std::ptr::null_mut();
        // SAFETY: the submitting list's GPU fence completed. ReadBack owns a
        // mapped-readable allocation large enough for both phases.
        unsafe {
            if self
                .back
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: size,
                    }),
                    Some(&mut data),
                )
                .is_err()
                || data.is_null()
            {
                return;
            }
            let data = std::slice::from_raw_parts(data.cast::<u8>(), size);
            let (direct_groups, indirect_max) = match self.work {
                Work::Direct(groups) => (Some(groups), None),
                Work::Indirect(max) => (None, Some(max)),
            };
            let mut pos = 0;
            for phase in 0..phases {
                for span in &self.probe.spans {
                    let bytes = &data[pos..pos + span.bytes as usize];
                    let element_bytes = span.bytes as usize / RAYS as usize;
                    let words: Vec<u32> = bytes
                        .chunks_exact(element_bytes)
                        .map(|b| {
                            if element_bytes == 2 {
                                u32::from(u16::from_le_bytes([b[0], b[1]]))
                            } else {
                                u32::from_le_bytes([b[0], b[1], b[2], b[3]])
                            }
                        })
                        .collect();
                    pos += span.bytes as usize;
                    tracing::info!(target: "victory_gpu::rt_ray_probe", shader = self.probe.kind,
                        seq = self.seq, list = self.list, frame_hint = self.frame, t_ms = self.ms, ?direct_groups, ?indirect_max,
                        probe = self.probe.probe, phase = if phases == 2 && phase == 0 { "before" } else { "after" },
                        plane = span.plane.name(), shadow = span.witness.shadow.id(), backing = span.witness.shadow.buffer.as_raw() as usize,
                        generation = span.witness.generation, slot = span.slot, guest_base = span.witness.start, gpu_offset = span.offset,
                        first = span.first, format = span.format, ?words, "RT ray GPU sample");
                }
            }
            self.back.Unmap(0, Some(&D3D12_RANGE::default()));
        }
    }
}
