//! Fenced readback of the facade pixel probe, one buffer per recorded host list.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::sync::{Mutex, OnceLock};
use victory_shader::emit::facade_lod::{HEADER_BYTES, RECORDS, WORDS, settings, shader_name};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::host::{HostList, host, transition};

const BYTES: u64 = HEADER_BYTES as u64 + (RECORDS * WORDS * 4) as u64;
// The mesh probe reads its enable word at offset four. Unselected draws
// see a separate zero word and never append a record.
pub(crate) const DISABLED_MESH: u64 = BYTES;

#[derive(Default)]
struct SampledHeap {
    slots: std::collections::BTreeSet<u32>,
    observed: u64,
}

static HEAPS: std::sync::LazyLock<Mutex<std::collections::HashMap<usize, SampledHeap>>> =
    std::sync::LazyLock::new(Mutex::default);

pub(crate) fn observe_bound_heap(heap_id: usize) {
    if heap_id == 0 { return; }
    let frame = crate::queue::presented() + 1;
    if !frame.is_multiple_of(4) { return; }
    let slots = {
        let mut heaps = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(heap) = heaps.get_mut(&heap_id) else { return };
        if heap.observed == frame || heap.slots.is_empty() { return; }
        heap.observed = frame;
        std::mem::take(&mut heap.slots)
    };
    let heap = crate::descriptor::heap(heap_id as crate::object::This);
    let Some(host) = heap.host() else { return };
    for index in slots {
        if let Some(handle) = heap.handle(index) {
            host.facade_view(index, handle, heap_id, frame);
        }
    }
}

pub(crate) struct Trace {
    data: ID3D12Resource,
    readback: ID3D12Resource,
    list: usize,
    submission: u64,
    present: u64,
    runtime_ms: u64,
    binding: Option<([f32; 2], usize)>,
}

fn output() -> Option<&'static Mutex<BufWriter<File>>> {
    static OUTPUT: OnceLock<Option<Mutex<BufWriter<File>>>> = OnceLock::new();
    OUTPUT.get_or_init(|| {
        let settings = settings()?;
        let path = victory_core::env::var_os("VICTORY_FACADE_LOD")?;
        let mut file = match OpenOptions::new().create_new(true).write(true).open(&path) {
            Ok(file) => BufWriter::new(file),
            Err(error) => {
                tracing::warn!(?path, %error, "facade LOD output unavailable");
                return None;
            }
        };
        if writeln!(file, "present_hint\tsubmission\tlist\truntime_ms\tcompleted_present\tcount\tshader\tpc\tx\ty\tdepth\ttitle_slot\thost_slot\twidth\theight\tlevels\tlod_clamped\tlod_unclamped\tu\tv\tr\tg\tb\tmip0_r\tmip0_g\tmip0_b\tdu_dx\tdv_dx\tdu_dy\tdv_dy\tviewport_width\tviewport_height\theap\tforce0_applied\ta\tmip0_a\tdmask")
            .and_then(|()| file.flush()).is_err()
        {
            return None;
        }
        tracing::info!(?path, rects = ?settings.rects, stride = settings.stride, mip0 = settings.mip0, force0 = ?settings.force0, "facade LOD recording ready");
        Some(Mutex::new(file))
    }).as_ref()
}

fn selected(frame: u64, runtime_ms: u64) -> bool {
    static FRAMES: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    static ELAPSED: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    let range = |name| {
        let raw = victory_core::env::var(name).ok()?;
        let (min, max) = raw.split_once(',')?;
        Some((min.trim().parse().ok()?, max.trim().parse().ok()?))
    };
    let frames = FRAMES.get_or_init(|| range("VICTORY_FACADE_LOD_FRAMES"));
    let elapsed = ELAPSED.get_or_init(|| range("VICTORY_FACADE_LOD_MS"));
    frames.is_none_or(|(first, last)| (first..=last).contains(&frame))
        && elapsed.is_none_or(|(first, last)| (first..=last).contains(&runtime_ms))
}

fn color_terms_output() -> Option<&'static Mutex<BufWriter<File>>> {
    static TERMS: OnceLock<Option<Mutex<BufWriter<File>>>> = OnceLock::new();
    TERMS.get_or_init(|| {
        let path = std::path::PathBuf::from(victory_core::env::var_os("VICTORY_FACADE_LOD")?)
            .with_extension("terms.tsv");
        let mut file = BufWriter::new(File::create_new(&path).inspect_err(|error| {
            tracing::warn!(?path, %error, "wall color factors unavailable");
        }).ok()?);
        writeln!(file, "submission\tcount\tshader\tpc\tx\ty\tdepth\tviewport_width\tviewport_height\tfactor\tcolor\tproduct\taddend").ok()?;
        Some(Mutex::new(file))
    }).as_ref()
}

fn mesh_output() -> Option<&'static Mutex<BufWriter<File>>> {
    static FILE: OnceLock<Option<Mutex<BufWriter<File>>>> = OnceLock::new();
    FILE.get_or_init(|| {
        let path = std::path::PathBuf::from(victory_core::env::var_os("VICTORY_FACADE_LOD")?).with_extension("palette.tsv");
        let mut file = BufWriter::new(File::create(path).ok()?);
        writeln!(file, "submission\tcount\tshader\tpc\tgroup\tlane\tcoord\tslot\twidth\tr\tg\tb").ok()?;
        Some(Mutex::new(file))
    }).as_ref()
}

impl Trace {
    pub(crate) fn new(list: &HostList) -> Option<Self> {
        let _ = output();
        let gpu = host()?;
        let list2 = list.list.cast::<ID3D12GraphicsCommandList2>().ok()?;
        let mesh = settings()?.mesh_lookups;
        let data = gpu.uav_buffer(if mesh { BYTES + 16 } else { BYTES })?;
        let readback = gpu.read_back_buffer(BYTES)?;
        // SAFETY: open list and live private resources. Every execution
        // initializes its append counter, even if the list is replayed.
        unsafe {
            let zero = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
                Dest: data.GetGPUVirtualAddress(),
                Value: 0,
            };
            list.list.ResourceBarrier(&[transition(
                &data,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list2.WriteBufferImmediate(1, &zero, None);
            if mesh {
                let tags = [
                    D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: zero.Dest + 4, Value: 1 },
                    D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: zero.Dest + DISABLED_MESH + 4, Value: 0 },
                ];
                list2.WriteBufferImmediate(2, tags.as_ptr(), None);
            }
            list.list.ResourceBarrier(&[transition(
                &data,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
        Some(Self {
            data,
            readback,
            list: list as *const _ as usize,
            submission: 0,
            present: 0,
            runtime_ms: 0,
            binding: None,
        })
    }

    pub(crate) fn note_bind(&mut self, viewport: Option<[f32; 2]>, heap: usize) {
        let now = (viewport.unwrap_or([0.0; 2]), heap);
        if self.binding.is_some_and(|last| last != now) {
            self.binding = Some(([0.0; 2], 0));
        } else {
            self.binding = Some(now);
        }
    }

    pub(crate) fn gpu_address(&self) -> u64 {
        // SAFETY: live resource, retained through this list's fence.
        unsafe { self.data.GetGPUVirtualAddress() }
    }

    pub(crate) fn submitted(&mut self, submission: u64) {
        self.submission = submission;
        self.present = crate::queue::presented() + 1;
        self.runtime_ms = crate::host::now_ms();
    }

    pub(crate) fn copy_out(&self, list: &HostList) {
        // SAFETY: private buffer in UAV state; the copy runs after the pixel
        // writes, and restores the state expected at the next execution.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                &self.data,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.list
                .CopyBufferRegion(&self.readback, 0, &self.data, 0, BYTES);
            list.list.ResourceBarrier(&[transition(
                &self.data,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }
}

pub(crate) fn finish(trace: Option<&Trace>) {
    let Some(trace) = trace else { return };
    if !selected(trace.present, trace.runtime_ms) {
        return;
    }
    let Some(out) = output() else { return };
    let mut ptr = std::ptr::null_mut();
    // SAFETY: called only after this list completed, with its readback alive.
    unsafe {
        let range = D3D12_RANGE {
            Begin: 0,
            End: BYTES as usize,
        };
        if trace.readback.Map(0, Some(&range), Some(&mut ptr)).is_err() || ptr.is_null() {
            return;
        }
        let data = std::slice::from_raw_parts(ptr.cast::<u32>(), BYTES as usize / 4);
        let count = data[0];
        if count > RECORDS {
            tracing::warn!(
                submission = trace.submission,
                count,
                "facade LOD record cap reached"
            );
        }
        if count != 0 {
            let mut file = out.lock().unwrap_or_else(|e| e.into_inner());
            let f = f32::from_bits;
            let completed = crate::queue::presented();
            let ([view_width, view_height], heap) = trace.binding.unwrap_or_default();
            let force0 = settings().and_then(|settings| settings.force0.as_deref());
            let mut slots = std::collections::BTreeSet::new();
            let mut terms = None;
            let mut palette = None;
            for words in data[HEADER_BYTES as usize / 4..]
                .chunks_exact(WORDS as usize)
                .take(count.min(RECORDS) as usize)
            {
                let Some(shader) = shader_name(words[0]) else {
                    continue;
                };
                if words[27] == 2 && settings().is_some_and(|s| s.mesh_lookups) {
                    if palette.is_none() {
                        palette = mesh_output().map(|file| file.lock().unwrap_or_else(|e| e.into_inner()));
                    }
                    if let Some(file) = palette.as_mut() {
                        let _ = writeln!(file, "{}\t{}\t{}\t{:#x}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                            trace.submission, count, shader, words[1], words[2], words[3], words[4], words[5], words[6],
                            f(words[14]), f(words[15]), f(words[16]));
                    }
                    continue;
                }
                if words[27] == 1 {
                    if terms.is_none() {
                        terms = color_terms_output().map(|file| file.lock().unwrap_or_else(|e| e.into_inner()));
                    }
                    if let Some(file) = terms.as_mut() {
                        if let Err(error) = writeln!(file, "{}\t{}\t{}\t{:#x}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                            trace.submission, count, shader, words[1], words[2], words[3],
                            f(words[4]), view_width, view_height, f(words[14]), f(words[15]), f(words[16]), f(words[17])) {
                            tracing::warn!(%error, "wall color factors write failed");
                            break;
                        }
                    }
                    continue;
                }
                slots.insert(words[5]);
                let result = writeln!(
                    file,
                    "{}\t{}\t{:#x}\t{}\t{}\t{}\t{}\t{:#x}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:#x}\t{}\t{}\t{}\t{}",
                    trace.present,
                    trace.submission,
                    trace.list,
                    trace.runtime_ms,
                    completed,
                    count,
                    shader,
                    words[1],
                    words[2],
                    words[3],
                    f(words[4]),
                    words[5],
                    words[6],
                    words[7],
                    words[8],
                    words[9],
                    f(words[10]),
                    f(words[11]),
                    f(words[12]),
                    f(words[13]),
                    f(words[14]),
                    f(words[15]),
                    f(words[16]),
                    f(words[17]),
                    f(words[18]),
                    f(words[19]),
                    f(words[20]),
                    f(words[21]),
                    f(words[22]),
                    f(words[23]),
                    view_width,
                    view_height,
                    heap,
                    u8::from(
                        force0.is_some_and(|slots| slots.is_empty() || slots.contains(&words[5]))
                    ),
                    f(words[24]),
                    f(words[25]),
                    words[26],
                );
                if let Err(error) = result {
                    tracing::warn!(%error, "facade LOD output write failed");
                    break;
                }
            }
            let _ = file.flush();
            if let Some(mut terms) = terms { let _ = terms.flush(); }
            if let Some(mut palette) = palette { let _ = palette.flush(); }
            if heap != 0 {
                HEAPS.lock().unwrap_or_else(|e| e.into_inner()).entry(heap).or_default().slots.extend(slots);
            }
        }
        trace
            .readback
            .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
    }
}
