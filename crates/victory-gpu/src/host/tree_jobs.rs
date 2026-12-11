//! Capture the work-group table for tree culling and the headers that table references.
use super::*;
use crate::descriptor::View;
use crate::shadow::Shadow;
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
mod bound;
pub(crate) use bound::read_bound_headers;

const HEADER: usize = 112;
const VIEW_BYTES: usize = 1024;
const TRANSFORM_BYTES: usize = 6 * 64;
const TRANSFORM_SAMPLE: usize = 4 + TRANSFORM_BYTES;

struct Transform {
    slot: u32,
    source: Arc<Shadow>,
    address: u64,
    cpu: Option<Box<[u8; TRANSFORM_BYTES]>>,
}

fn transforms(
    offsets: &[u32],
    heap_base: u64,
    descriptors: &crate::descriptor::Heap,
) -> Vec<Transform> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED
        .get_or_init(|| victory_core::env::var_os("VICTORY_TREE_TRANSFORMS").is_some_and(|v| v == "1"))
    {
        return Vec::new();
    }
    let Some(host_heap) = descriptors.host() else {
        return Vec::new();
    };
    let mut slots = std::collections::BTreeSet::new();
    for offset in offsets {
        let mut header = [0u8; HEADER];
        if !read_into((heap_base + u64::from(*offset)) as *const u8, &mut header) {
            continue;
        }
        let word = |i: usize| u32::from_le_bytes(header[4 * i..4 * i + 4].try_into().unwrap());
        if word(16) == 6 && word(10) != 0 {
            let slot = ((word(10) << 5) >> 5).min(0x1fffff);
            if slot < host_heap.count() {
                slots.insert(slot);
            }
        }
    }
    slots
        .into_iter()
        .filter_map(|slot| {
            let view = crate::descriptor::view(descriptors.handle(slot)?)?;
            let (source, address, len) = crate::descriptor::host::buffer_copy(&view)?;
            let bytes = TRANSFORM_BYTES as u64;
            if len < bytes
                || source.offset_in(address).is_none()
                || source.left(address) < bytes
                || source.offset(address).checked_add(bytes)? > source.width()
            {
                return None;
            }
            let mut cpu = Box::new([0; TRANSFORM_BYTES]);
            let captured = read_into(address as *const u8, cpu.as_mut());
            Some(Transform {
                slot,
                source,
                address,
                cpu: captured.then_some(cpu),
            })
        })
        .collect()
}

pub(crate) fn selected_shader(hash: &str) -> bool {
    static SHADER: OnceLock<Option<String>> = OnceLock::new();
    SHADER.get_or_init(|| {
        if !victory_core::env::var_os("VICTORY_TREE_JOBS").is_some_and(|v| v == "1") {
            return None;
        }
        let requested = victory_core::env::var("VICTORY_CULL_JOB_SHADER").unwrap_or_else(|_| "55679a0547649d0b".into());
        // These translations share the group-index and header loads, including
        // the same two descriptor addresses and root parameter offsets.
        matches!(requested.as_str(), "55679a0547649d0b" | "17af15c4015cb4b6" | "89d08e561897d4e5" | "fdd56d97a806bcca").then_some(requested)
    }).as_deref() == Some(hash)
}

pub(super) struct Jobs {
    readback: ID3D12Resource,
    bound_headers: Option<ID3D12Resource>,
    _sources: [Arc<Shadow>; 2],
    frame: u64,
    ms: u64,
    base: u64,
    first_lane: u32,
    shader: u64,
    index_offset: u64,
    index_bytes: u64,
    count: usize,
    offsets: Vec<u32>,
    view_offsets: Vec<u32>,
    transforms: Vec<Transform>,
    pub(super) fence: u64,
}

pub(crate) fn capture(
    list: &HostList,
    shader: &str,
    groups: u32,
    first_lane: u32,
    indices: &View,
    heap: &View,
    output: &View,
    descriptors: &crate::descriptor::Heap,
) -> Option<()> {
    let (frame, ms) = geometry_probe::selected()?;
    if !(1..=2048).contains(&groups) {
        return None;
    }
    let (table, index_base, index_bytes) = crate::descriptor::host::buffer_copy(indices)?;
    let (data, heap_base, heap_bytes) = crate::descriptor::host::buffer_copy(heap)?;
    let (base, output_bytes) = crate::descriptor::host::buffer_range(output)?;
    let table_bytes = u64::from(groups) * 4;
    if output_bytes != 512 * 1024
        || index_bytes < table_bytes
        || table.left(index_base) < table_bytes
    {
        return None;
    }
    table.offset_in(index_base)?;
    if table.offset(index_base).checked_add(table_bytes)? > table.width() {
        return None;
    }
    let mut predictions = vec![0; table_bytes as usize];
    if !read_into(index_base as *const u8, &mut predictions) {
        predictions.clear()
    }
    // A CPU index only selects where to take a copy. The reader below accepts
    // a header only for the address in the GPU's own captured index table.
    let within_heap = |o: u32, bytes: u64| {
        let Some(address) = heap_base.checked_add(u64::from(o)) else {
            return false;
        };
        u64::from(o) + bytes <= heap_bytes
            && data.offset_in(address).is_some()
            && data.left(address) >= bytes
            && data
                .offset(address)
                .checked_add(bytes)
                .is_some_and(|end| end <= data.width())
    };
    let mut offsets: Vec<u32> = predictions
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .filter(|&o| within_heap(o, HEADER as u64))
        .collect();
    offsets.sort_unstable();
    offsets.dedup();
    let views_start = table_bytes + (offsets.len() * HEADER) as u64;
    let mut view_offsets = Vec::new();
    static VIEWS: OnceLock<bool> = OnceLock::new();
    if *VIEWS.get_or_init(|| victory_core::env::var_os("VICTORY_TREE_VIEWS").is_some_and(|v| v == "1")) {
        for &o in &offsets {
            let mut ptrs = [0u8; 8];
            if read_into((heap_base + u64::from(o)) as *const u8, &mut ptrs) {
                view_offsets.extend(
                    ptrs.chunks_exact(4)
                        .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
                        .filter(|&v| within_heap(v, VIEW_BYTES as u64)),
                );
            }
        }
        view_offsets.sort_unstable();
        view_offsets.dedup();
    }
    let transforms_start = views_start + (view_offsets.len() * VIEW_BYTES) as u64;
    let mut transforms = transforms(&offsets, heap_base, descriptors);
    let strides = descriptors.host().and_then(|h| h.strides_buffer());
    if strides.is_none() {
        transforms.clear();
    }
    let size = transforms_start + (transforms.len() * TRANSFORM_SAMPLE) as u64;
    let readback = made_host()?.read_back_buffer(size)?;
    unsafe {
        list.list.CopyBufferRegion(
            &readback,
            0,
            &table.buffer,
            table.offset(index_base),
            table_bytes,
        );
        for (i, &offset) in offsets.iter().enumerate() {
            list.list.CopyBufferRegion(
                &readback,
                table_bytes + (i * HEADER) as u64,
                &data.buffer,
                data.offset(heap_base + u64::from(offset)),
                HEADER as u64,
            );
        }
        for (i, &offset) in view_offsets.iter().enumerate() {
            list.list.CopyBufferRegion(
                &readback,
                views_start + (i * VIEW_BYTES) as u64,
                &data.buffer,
                data.offset(heap_base + u64::from(offset)),
                VIEW_BYTES as u64,
            );
        }
        if let Some(strides) = strides.filter(|_| !transforms.is_empty()) {
            list.keep(strides);
            for (i, item) in transforms.iter().enumerate() {
                let start = transforms_start + (i * TRANSFORM_SAMPLE) as u64;
                list.list
                    .CopyBufferRegion(&readback, start, strides, 4 * u64::from(item.slot), 4);
                list.list.CopyBufferRegion(
                    &readback,
                    start + 4,
                    &item.source.buffer,
                    item.source.offset(item.address),
                    TRANSFORM_BYTES as u64,
                );
            }
        }
    }
    let index_offset = table.offset(index_base);
    list.deferred().tree_jobs.push(Jobs {
        readback,
        bound_headers: None,
        _sources: [table, data],
        frame,
        ms,
        base,
        first_lane,
        shader: u64::from_str_radix(shader, 16).ok()?,
        index_offset,
        index_bytes,
        count: groups as usize,
        offsets,
        view_offsets,
        transforms,
        fence: 0,
    });
    Some(())
}

pub(super) fn finish(jobs: Vec<Jobs>) {
    if jobs.is_empty() {
        return;
    }
    static FILE: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let Some(file) = FILE.get_or_init(|| {
        let dir = std::path::PathBuf::from(victory_core::env::var_os("VICTORY_GEOMETRY_PROBE")?);
        Some(Mutex::new(std::io::BufWriter::new(
            std::fs::File::create(dir.join("tree-jobs.tsv")).ok()?,
        )))
    }) else {
        return;
    };
    let mut out = file.lock().unwrap_or_else(|e| e.into_inner());
    for job in jobs {
        let _ = writeln!(out, "I\t{}\t{}\t{}\t{:x}\t{}\t{}\t{:016x}\t{}\t{}",
            job.frame, job.ms, job.fence, job.base, job.first_lane, job.count, job.shader, job.index_offset, job.index_bytes);
        if let Some(buffer) = &job.bound_headers {
            bound::write(&job, buffer, &mut *out);
        }
        let table_bytes = job.count * 4;
        let views_start = table_bytes + job.offsets.len() * HEADER;
        let transforms_start = views_start + job.view_offsets.len() * VIEW_BYTES;
        let size = transforms_start + job.transforms.len() * TRANSFORM_SAMPLE;
        let mut raw = std::ptr::null_mut();
        unsafe {
            if job
                .readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: size,
                    }),
                    Some(&mut raw),
                )
                .is_err()
                || raw.is_null()
            {
                continue;
            }
            let bytes = std::slice::from_raw_parts(raw.cast::<u8>(), size);
            let headers: BTreeMap<_, _> = job
                .offsets
                .iter()
                .copied()
                .zip(bytes[table_bytes..views_start].chunks_exact(HEADER))
                .collect();
            for (offset, view) in job
                .view_offsets
                .iter()
                .zip(bytes[views_start..transforms_start].chunks_exact(VIEW_BYTES))
            {
                let _ = write!(
                    out,
                    "V\t{}\t{}\t{}\t{:x}\t{}\t{offset:x}",
                    job.frame, job.ms, job.fence, job.base, job.first_lane
                );
                for word in view.chunks_exact(4) {
                    let _ = write!(out, "\t{:x}", u32::from_le_bytes(word.try_into().unwrap()));
                }
                let _ = writeln!(out);
            }
            for (item, sample) in job
                .transforms
                .iter()
                .zip(bytes[transforms_start..].chunks_exact(TRANSFORM_SAMPLE))
            {
                let stride = u32::from_le_bytes(sample[..4].try_into().unwrap()) & 0x3fff_ffff;
                let _ = write!(
                    out,
                    "T\t{}\t{}\t{}\t{:x}\t{}\t{}\t{:x}\t{}\t",
                    job.frame,
                    job.ms,
                    job.fence,
                    job.base,
                    job.first_lane,
                    item.slot,
                    item.address,
                    stride
                );
                for byte in &sample[4..] {
                    let _ = write!(out, "{byte:02x}");
                }
                let _ = write!(out, "\t");
                if let Some(cpu) = &item.cpu {
                    for byte in cpu.iter() {
                        let _ = write!(out, "{byte:02x}");
                    }
                } else {
                    let _ = write!(out, "-");
                }
                let _ = writeln!(out);
            }
            for (group, b) in bytes[..table_bytes].chunks_exact(4).enumerate() {
                let offset = u32::from_le_bytes(b.try_into().unwrap());
                let _ = write!(
                    out,
                    "{}\t{}\t{}\t{:x}\t{}\t{}\t{}\t{offset:x}",
                    job.frame, job.ms, job.fence, job.base, job.first_lane, job.count, group
                );
                if let Some(header) = headers.get(&offset) {
                    for word in header.chunks_exact(4) {
                        let _ = write!(out, "\t{:x}", u32::from_le_bytes(word.try_into().unwrap()));
                    }
                }
                let _ = writeln!(out);
            }
            job.readback
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
    let _ = out.flush();
}
