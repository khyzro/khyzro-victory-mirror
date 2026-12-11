//! Diagnostic-only evidence for joining archive payloads to actual draw inputs.

use std::collections::HashSet;
use std::fmt::Write;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;

type Texture = (u64, u32);
type Buffer = (u64, u64, u64, u64, u64);
static SOURCES: Mutex<Option<HashSet<Texture>>> = Mutex::new(None);
static TEXTURES: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
static BUFFERS: Mutex<Option<HashSet<Buffer>>> = Mutex::new(None);
static COPIES: Mutex<Option<HashSet<Texture>>> = Mutex::new(None);

struct Focus {
    kind: u8,
    bytes: usize,
    samples: Vec<(usize, [u8; 32])>,
}

fn focus() -> &'static [Focus] {
    static FOCUS: OnceLock<Vec<Focus>> = OnceLock::new();
    FOCUS.get_or_init(|| {
        let Some(path) = victory_core::env::var_os("VICTORY_RPF_FOCUS") else { return Vec::new(); };
        let Ok(rows) = std::fs::read_to_string(&path) else { return Vec::new(); };
        rows.lines().filter_map(|line| {
            let mut values = line.split('\t');
            let kind = values.next()?.bytes().next()?;
            let bytes = values.next()?.parse::<usize>().ok()?;
            let samples = values.next()?.split(',').map(|sample| {
                let (offset, value) = sample.split_once(':')?;
                let offset = offset.parse::<usize>().ok()?;
                if value.len() != 64 || offset + 32 > bytes { return None; }
                let mut read = [0; 32];
                for (i, word) in read.iter_mut().enumerate() {
                    *word = u8::from_str_radix(value.get(i * 2..i * 2 + 2)?, 16).ok()?;
                }
                Some((offset, read))
            }).collect::<Option<Vec<_>>>()?;
            (samples.len() >= 2).then_some(Focus { kind, bytes, samples })
        }).collect()
    })
}

pub(crate) fn focused() -> bool {
    enabled() && !focus().is_empty()
}

fn accepts_size(kind: u8, bytes: usize) -> bool {
    focus().is_empty() || focus().iter().any(|f| f.kind == kind && f.bytes == bytes)
}

fn accepts(kind: u8, address: usize, bytes: usize) -> bool {
    focus().is_empty() || focus().iter().any(|f| {
        f.kind == kind && f.bytes == bytes && f.samples.iter().all(|(offset, expected)| {
            let mut word = [0; 32];
            address.checked_add(*offset).is_some_and(|at| {
                crate::host::read_into(at as *const u8, &mut word) && word == *expected
            })
        })
    })
}

/// Find the same model bytes in a completed staging log entry. The
/// allocation belongs to the submission and is immutable during recording.
pub(crate) fn staged_model(data: &[u8], at: usize) -> Option<(usize, usize)> {
    focus().iter().filter(|f| f.kind == b'm').find_map(|f| {
        let (offset, sample) = f.samples.first()?;
        let aligned = (8 - (at + offset) % 8) % 8;
        data.get(aligned..)?.chunks_exact(8).enumerate().find_map(|(i, word)| {
            if word != &sample[..8] { return None; }
            let base = (aligned + i * 8).checked_sub(*offset)?;
            let content = data.get(base..base.checked_add(f.bytes)?)?;
            f.samples.iter().all(|(offset, expected)| content.get(*offset..*offset + 32) == Some(expected))
                .then_some((at + base, f.bytes))
        })
    })
}

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::switch::on("VICTORY_RPF_TRACE"))
}

pub(crate) fn in_window() -> bool {
    enabled() && crate::frame::current() <= 1550
}

pub(crate) fn epoch_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0)
}

pub(crate) struct Calibration {
    card: u64,
    epoch: f64,
    frequency: u64,
}

impl Calibration {
    pub(crate) fn sample(queue: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue, frequency: u64) -> Option<Self> {
        use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
        let (mut card, mut cpu, mut counter, mut cpu_frequency) = (0, 0, 0, 0);
        // SAFETY: The counter APIs only fill these local scalars.
        unsafe {
            queue.GetClockCalibration(&mut card, &mut cpu).ok()?;
            QueryPerformanceFrequency(&mut cpu_frequency);
            let before = epoch_ms();
            QueryPerformanceCounter(&mut counter);
            let after = epoch_ms();
            if cpu_frequency <= 0 || frequency == 0 || after - before > 0.25 { return None; }
            let epoch = (before + after) / 2.0 + 1000.0 * (cpu as f64 - counter as f64) / cpu_frequency as f64;
            Some(Self { card, epoch, frequency })
        }
    }

    pub(crate) fn at(&self, tick: u64) -> f64 {
        self.epoch + (tick as f64 - self.card as f64) * 1000.0 / self.frequency as f64
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Transfer {
    Texture(u64),
    Model { id: u64, at: usize, bytes: usize, staged_ms: f64, route: &'static str, group_bytes: usize },
}

/// Small timestamp heap for commands recorded outside a title HostList.
/// The owner keeps it alive until the fence covering resolve has completed.
pub(crate) struct Transfers {
    heap: ID3D12QueryHeap,
    readback: ID3D12Resource,
    rows: Vec<Transfer>,
}

impl Transfers {
    const CAPACITY: usize = 64;

    pub(crate) fn new(copy_queue: bool) -> Option<Self> {
        let host = crate::host::host()?;
        let mut heap = None;
        // SAFETY: Plain object creation, with queue-specific query support.
        unsafe {
            if copy_queue {
                let mut support = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
                host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3,
                    (&raw mut support).cast(), size_of_val(&support) as u32).ok()?;
                if !support.CopyQueueTimestampQueriesSupported.as_bool() { return None; }
            }
            host.device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC {
                Type: if copy_queue { D3D12_QUERY_HEAP_TYPE_COPY_QUEUE_TIMESTAMP } else { D3D12_QUERY_HEAP_TYPE_TIMESTAMP },
                Count: (Self::CAPACITY * 2) as u32,
                NodeMask: 0,
            }, &mut heap).ok()?;
        }
        Some(Self { heap: heap?, readback: host.read_back_buffer((Self::CAPACITY * 16) as u64)?, rows: Vec::new() })
    }

    pub(crate) fn changed(&mut self, list: &ID3D12GraphicsCommandList, target: Transfer, record: impl FnOnce()) {
        if self.rows.len() == Self::CAPACITY { return record(); }
        let slot = self.rows.len() as u32 * 2;
        self.rows.push(target);
        // SAFETY: Open list of the correct type; the heap stays alive.
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, slot) };
        record();
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, slot + 1) };
    }

    pub(crate) fn resolve(&self, list: &ID3D12GraphicsCommandList) {
        if self.rows.is_empty() { return; }
        // SAFETY: The rows name pairs of timestamp queries in this list.
        unsafe { list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0,
            (self.rows.len() * 2) as u32, &self.readback, 0) };
    }

    pub(crate) fn report(&self, queue: &ID3D12CommandQueue) {
        if self.rows.is_empty() { return; }
        let Ok(frequency) = (unsafe { queue.GetTimestampFrequency() }) else { return; };
        let Some(calibration) = Calibration::sample(queue, frequency) else { return; };
        let mut raw = std::ptr::null_mut();
        // SAFETY: The caller waited for the command list's resolve before
        // calling this. The mapped extent holds one pair per row.
        unsafe {
            if self.readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 16 * self.rows.len() }), Some(&mut raw)).is_err() {
                return;
            }
            let stamps = std::slice::from_raw_parts(raw.cast::<[u64; 2]>(), self.rows.len());
            for (&label, &[start, end]) in self.rows.iter().zip(stamps) {
                if start == 0 || end < start { continue; }
                let begin_ms = calibration.at(start);
                let end_ms = calibration.at(end);
                let us = (end - start) as f64 * 1e6 / frequency as f64;
                match label {
                    Transfer::Texture(serial) => tracing::info!(target:"victory_gpu::host", serial, begin_ms, end_ms, us, "rpf texture upload stamps"),
                    Transfer::Model { id, at, bytes, staged_ms, route, group_bytes } => tracing::info!(target:"victory_gpu::host",
                        id, at, bytes, staged_ms, route, group_bytes, begin_ms, end_ms, us, "rpf model upload stamps"),
                }
            }
            self.readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
}

/// Search in ordinary CPU memory, then check only the matched bytes against
/// the actual send log. Reading every send-log byte through a mapped VRAM
/// region would substantially delay the very submission being measured.
pub(crate) fn log_model(title: usize, from: usize, len: usize, staged: *const u8) -> Option<(usize, usize, f64)> {
    if !in_window() || crate::frame::current() < 750 || !focused()
        || !focus().iter().any(|f| f.kind == b'm' && f.bytes <= len)
    {
        return None;
    }
    let ready = epoch_ms();
    thread_local! {
        static CONTENT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    CONTENT.with_borrow_mut(|scratch| {
        scratch.resize(len, 0);
        if !crate::host::read_into(title as *const u8, scratch) { return None; }
        let (at, bytes) = staged_model(scratch, from)?;
        let actual = (staged as usize).checked_add(at.checked_sub(from)?)?;
        accepts(b'm', actual, bytes).then_some((at, bytes, ready))
    })
}

pub(crate) fn traced_log(
    shadow: u64, entry: &crate::shadow::LogEntry, route: &'static str, group_bytes: usize,
) -> Option<Transfer> {
    let (at, bytes, staged_ms) = entry.rpf_model?;
    Some(Transfer::Model { id: shadow, at, bytes, staged_ms, route, group_bytes })
}

/// Independent signatures with known relative offsets. The analyzer checks
/// them against the same decompressed request. Padding cannot supply a match.
fn signatures(address: usize, bytes: usize) -> Option<String> {
    let mut result = String::new();
    let mut found = 0;
    for offset in [0, (bytes / 3) & !31, (bytes * 2 / 3) & !31] {
        let mut pattern = [0; 32];
        if !crate::host::read_into(address.checked_add(offset)? as *const u8, &mut pattern) {
            continue;
        }
        let mut seen = [false; 256];
        for byte in pattern {
            seen[usize::from(byte)] = true;
        }
        if seen.into_iter().filter(|v| *v).count() < 9 {
            continue;
        }
        if found != 0 {
            result.push(',');
        }
        write!(result, "{offset}:").ok()?;
        for byte in pattern {
            write!(result, "{byte:02x}").ok()?;
        }
        found += 1;
    }
    (found >= 2).then_some(result)
}

fn location(address: usize, len: usize) -> (u64, String) {
    let mapped = crate::inplace::texture_mapped_at(address, len).unwrap_or(u64::MAX);
    let place = crate::inplace::geometry_location(address)
        .map_or_else(|| "private".to_owned(), |(section, offset)| format!("{section:x}:{offset:x}"));
    (mapped, place)
}

pub(crate) fn texture_candidate(staging: &crate::texture::Staging) -> bool {
    let (width, height, _, _) = staging.trace_shape();
    in_window() && staging.trace_key().1 == 0 && (4096..=8 << 20).contains(&staging.memory().1)
        && width >= 64 && height >= 32 && accepts_size(b't', staging.memory().1)
}

pub(crate) fn texture_source(staging: &crate::texture::Staging, prepared_us: u64) {
    if !texture_candidate(staging) { return; }
    let (width, height, mips, block) = staging.trace_shape();
    let (address, bytes) = staging.memory();
    let (serial, first) = staging.trace_key();
    let mut sources = SOURCES.lock().unwrap_or_else(|e| e.into_inner());
    let sources = sources.get_or_insert_with(HashSet::new);
    if sources.contains(&(serial, first)) { return; }
    if !accepts(b't', address, bytes) { return; }
    let Some(signature) = signatures(address, bytes) else { return; };
    sources.insert((serial, first));
    let (mapped_ms, physical) = location(address, bytes);
    tracing::info!(target: "victory_gpu::host", frame = crate::frame::current(), serial,
        address = format_args!("{address:x}"), bytes, width, height, mips, block, prepared_us,
        clock_ms = crate::host::now_ms(), mapped_ms, %physical, %signature, "rpf texture source");
}

pub(crate) fn texture_copy(serial: u64, first: u32, count: usize, queue: &'static str) -> bool {
    if !COPIES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new)
        .insert((serial, first)) { return false; }
    tracing::info!(target: "victory_gpu::host", frame = crate::frame::current(), serial, count, queue,
        "rpf texture copy recorded");
    true
}

pub(crate) fn first_texture(serial: u64, draw: u64, shader: &str, input: &'static str, handle: u64) -> bool {
    if focused() {
        if !SOURCES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(&(serial, 0)))
        { return false; }
    } else if !COPIES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(&(serial, 0)))
        || !TEXTURES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(serial)
    { return false; }
    tracing::info!(target: "victory_gpu::host", frame = crate::frame::current(), serial, draw, shader, input,
        handle = format_args!("{handle:x}"), "rpf texture draw input");
    true
}

pub(crate) fn first_buffer(address: u64, bytes: u64, draw: u64, shader: &str, input: &'static str) -> bool {
    if !(8 << 10..=16 << 20).contains(&bytes) || !accepts_size(b'm', bytes as usize) { return false; }
    let Some(shadow) = crate::shadow::peek(address, bytes) else { return false; };
    let (frame, draw_key) = if focused() { (crate::frame::current(), draw) } else { (0, 0) };
    let key = (shadow.id(), address, bytes, frame, draw_key);
    let mut buffers = BUFFERS.lock().unwrap_or_else(|e| e.into_inner());
    let buffers = buffers.get_or_insert_with(HashSet::new);
    if buffers.contains(&key) { return false; }
    if !accepts(b'm', address as usize, bytes as usize) { return false; }
    let Some(signature) = signatures(address as usize, bytes as usize) else { return false; };
    buffers.insert(key);
    let (mapped_ms, physical) = location(address as usize, bytes as usize);
    tracing::info!(target: "victory_gpu::host", frame = crate::frame::current(), id = shadow.id(), draw,
        address = format_args!("{address:x}"), bytes, at = shadow.offset(address), in_place = shadow.in_place(),
        carded = shadow.carded(), shader, input, clock_ms = crate::host::now_ms(), mapped_ms, %physical,
        %signature, "rpf model draw input");
    true
}

/// Cover preceding uploads as well as uploads recorded after a draw is built.
pub(crate) fn buffer_copy(stage: u64, id: u64, from: usize, to: usize) {
    if in_window() && !focused() && to.saturating_sub(from) >= 4096 {
        tracing::info!(target: "victory_gpu::host", frame = crate::frame::current(), stage, id, from, to,
            "rpf buffer transfer");
    }
}
