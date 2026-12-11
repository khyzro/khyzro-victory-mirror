//! Fenced snapshots of writes to the G-buffer identified by the player's F9.
use super::material::{LIGHTING_SHADER, Surface};
use crate::host::{Host, HostList, now_ms};
use crate::resource::HostTexture;
use crate::screenshot::MaterialRequest;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

// Keep the whole shader probe inside a single 256-byte RGBA8 row pitch.
const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const PROBE_SIDE: u32 = victory_shader::emit::facade_lod::VEHICLE_SIDE;
const PITCH: u32 = (WIDTH * 4).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
const SAMPLE_BYTES: usize = (HEIGHT * PITCH) as usize;
const CANDIDATES_PER_CHUNK: usize = 32;

fn names() -> &'static HashMap<String, String> {
    static NAMES: OnceLock<HashMap<String, String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let Some(file) = victory_core::env::var_os("VICTORY_F9_VEHICLE_SHADERS") else {
            return HashMap::new();
        };
        let raw = match std::fs::read_to_string(file) {
            Ok(raw) => raw,
            Err(error) => {
                tracing::warn!(%error, "could not read F9 vehicle shader names");
                return HashMap::new();
            }
        };
        raw.lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\t');
                let hash = fields.next()?;
                let kind = fields.next()?;
                let name = fields.next()?;
                (kind == "dxbc" && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| (hash.into(), name.into()))
            })
            .collect()
    })
}

pub(crate) fn name(shader: &str) -> Option<&'static str> {
    names().get(shader).map(String::as_str)
}

#[derive(Default)]
struct Counts {
    candidates: AtomicUsize,
    recorded: AtomicUsize,
}

struct Batch {
    counts: Arc<Counts>,
    // The outer option records whether an allocation was already attempted.
    chunks: Mutex<Vec<Option<Option<ID3D12Resource>>>>,
}

impl Batch {
    fn new() -> Self {
        Self {
            counts: Arc::new(Counts::default()),
            chunks: Mutex::new(Vec::new()),
        }
    }

    fn reserve(&self, host: &Host) -> Option<(usize, ID3D12Resource, usize)> {
        let candidate = self.counts.candidates.fetch_add(1, Relaxed);
        let chunk = candidate / CANDIDATES_PER_CHUNK;
        let local_offset = (candidate % CANDIDATES_PER_CHUNK) * 2 * SAMPLE_BYTES;
        let mut chunks = self.chunks.lock().unwrap_or_else(|e| e.into_inner());
        if chunk >= chunks.len() {
            let additional = chunk + 1 - chunks.len();
            chunks.try_reserve(additional).ok()?;
            chunks.resize_with(chunk + 1, || None);
        }
        let size = (CANDIDATES_PER_CHUNK * 2 * SAMPLE_BYTES) as u64;
        let buffer = chunks[chunk].get_or_insert_with(|| host.read_back_buffer(size)).clone()?;
        Some((candidate, buffer, local_offset))
    }
}

struct Active {
    frame: (u64, u64),
    batch: Option<Arc<Batch>>,
}

static ACTIVE: Mutex<Active> = Mutex::new(Active { frame: (0, 0), batch: None });

fn batch(request: &MaterialRequest) -> Option<Arc<Batch>> {
    let frame = (request.id, request.title_frame);
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if active.frame < frame {
        *active = Active { frame, batch: Some(Arc::new(Batch::new())) };
    }
    (active.frame == frame).then(|| active.batch.clone()).flatten()
}

fn close_batch(request: &MaterialRequest) -> Arc<Counts> {
    let frame = (request.id, request.title_frame);
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if active.frame == frame {
        return active.batch.take().map_or_else(Arc::default, |batch| batch.counts.clone());
    }
    if active.frame < frame {
        *active = Active { frame, batch: None };
    }
    Arc::default()
}

pub(crate) fn expire(request_id: u64) {
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if active.frame.0 <= request_id {
        *active = Active { frame: (request_id, u64::MAX), batch: None };
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Region {
    left: u32,
    top: u32,
    center: [u32; 2],
}

impl Region {
    pub(crate) fn for_request(surface: Surface, request: &MaterialRequest) -> Option<Self> {
        let [x, y] = request.roi_center?;
        let coordinate = |word: u16, len: u32| (u32::from(word) * (len - 1) + 32767) / 65535;
        let center = [coordinate(x, surface.width), coordinate(y, surface.height)];
        Some(Self {
            left: center[0].saturating_sub(WIDTH / 2).min(surface.width - WIDTH),
            top: center[1].saturating_sub(HEIGHT / 2).min(surface.height - HEIGHT),
            center,
        })
    }

    pub(crate) fn bounds(self) -> [u32; 4] {
        [self.left, self.top, WIDTH, HEIGHT]
    }

    fn center_byte_offset(self) -> usize {
        ((self.center[1] - self.top) * WIDTH * 4 + (self.center[0] - self.left) * 4) as usize
    }

    fn probe_origin(self) -> [u32; 2] {
        [
            self.center[0].saturating_sub(PROBE_SIDE / 2).clamp(self.left, self.left + WIDTH - PROBE_SIDE),
            self.center[1].saturating_sub(PROBE_SIDE / 2).clamp(self.top, self.top + HEIGHT - PROBE_SIDE),
        ]
    }

    pub(crate) fn covered_by(
        self,
        viewport: &D3D12_VIEWPORT,
        scissor: &windows::Win32::Foundation::RECT,
    ) -> bool {
        let left = self.left as f32;
        let top = self.top as f32;
        let right = (self.left + WIDTH) as f32;
        let bottom = (self.top + HEIGHT) as f32;
        viewport.TopLeftX < right
            && left < viewport.TopLeftX + viewport.Width
            && viewport.TopLeftY < bottom
            && top < viewport.TopLeftY + viewport.Height
            && (scissor.left as f32) < right
            && left < scissor.right as f32
            && (scissor.top as f32) < bottom
            && top < scissor.bottom as f32
    }
}

pub(crate) struct Command {
    pub shader: String,
    pub shader_name: &'static str,
    pub kind: &'static str,
    pub count: u32,
    pub inputs: String,
}

enum Kind {
    Writer(Command),
    Consumer(Descriptor),
}

#[derive(Default)]
pub(crate) struct Descriptor {
    pub host_slot: Option<u32>,
    pub proof: Option<&'static str>,
}

#[derive(Default)]
struct PipelineDrops {
    frame: (u64, u64),
    reasons: BTreeMap<String, u64>,
    omitted: u64,
}

static PIPELINE_DROPS: Mutex<Option<PipelineDrops>> = Mutex::new(None);

pub(crate) fn note_pipeline_drop(reason: &str) {
    if !crate::screenshot::material_producer_pending() {
        return;
    }
    let Some(request) = crate::screenshot::material_producer() else { return };
    let frame = (request.id, request.title_frame);
    let mut active = PIPELINE_DROPS.lock().unwrap_or_else(|e| e.into_inner());
    if active.as_ref().is_some_and(|drops| drops.frame > frame) { return; }
    if active.as_ref().is_none_or(|drops| drops.frame != frame) {
        *active = Some(PipelineDrops { frame, ..PipelineDrops::default() });
    }
    let drops = active.as_mut().expect("the current F9 frame was initialized above");
    if let Some(count) = drops.reasons.get_mut(reason) {
        *count += 1;
    } else if drops.reasons.len() < 48 {
        drops.reasons.insert(reason.to_owned(), 1);
    } else {
        drops.omitted += 1;
    }
}

fn take_pipeline_drops(request: &MaterialRequest) -> PipelineDrops {
    let mut active = PIPELINE_DROPS.lock().unwrap_or_else(|e| e.into_inner());
    if active.as_ref().is_some_and(|drops| drops.frame == (request.id, request.title_frame)) {
        active.take().unwrap_or_default()
    } else {
        PipelineDrops::default()
    }
}

/// A producer marker owns the exact texture used for both copies, even if the
/// title reallocates that texture's backing or changes its descriptor later.
pub(crate) struct Event {
    counts: Arc<Counts>,
    buffer: ID3D12Resource,
    request: MaterialRequest,
    texture: Arc<HostTexture>,
    surface: Surface,
    region: Region,
    kind: Kind,
    sample_index: usize,
    offset: usize,
    record_ms: u64,
    probe_root: Option<u32>,
    rtv_slot: Option<usize>,
    pipeline_drops: Option<PipelineDrops>,
}

impl Event {
    pub(crate) fn writer(
        host: &Host,
        request: MaterialRequest,
        texture: Arc<HostTexture>,
        surface: Surface,
        region: Region,
        command: impl FnOnce() -> Command,
    ) -> Option<Self> {
        if !surface.is_base()
            || request.primary_identity != Some((texture.texture.as_raw() as usize, texture.serial))
        {
            return None;
        }
        let batch = batch(&request)?;
        let (sample_index, buffer, offset) = batch.reserve(host)?;
        Some(Self {
            counts: batch.counts.clone(),
            buffer,
            request,
            texture,
            surface,
            region,
            kind: Kind::Writer(command()),
            sample_index,
            offset,
            record_ms: now_ms(),
            probe_root: None,
            rtv_slot: None,
            pipeline_drops: None,
        })
    }

    pub(crate) fn consumer(
        host: &Host,
        request: MaterialRequest,
        texture: Arc<HostTexture>,
        surface: Surface,
        descriptor: Descriptor,
    ) -> Option<Self> {
        let region = Region::for_request(surface, &request)?;
        let counts = close_batch(&request);
        let pipeline_drops = Some(take_pipeline_drops(&request));
        let buffer = host.read_back_buffer(SAMPLE_BYTES as u64)?;
        Some(Self {
            counts,
            buffer,
            request,
            texture,
            surface,
            region,
            kind: Kind::Consumer(descriptor),
            sample_index: 0,
            offset: 0,
            record_ms: now_ms(),
            probe_root: None,
            rtv_slot: None,
            pipeline_drops,
        })
    }

    pub(crate) fn texture(&self) -> &Arc<HostTexture> {
        &self.texture
    }

    pub(crate) fn set_rtv_slot(&mut self, slot: usize) {
        self.rtv_slot = Some(slot);
    }

    pub(crate) fn arm_probe(&mut self, list: &HostList, root_param: u32) {
        let Ok(request) = u32::try_from(self.request.id) else { return };
        let Ok(token) = u32::try_from(self.sample_index + 1) else { return };
        if list.vehicle_probe_arm(root_param, request, token, self.region.probe_origin()) {
            self.probe_root = Some(root_param);
        }
    }

    pub(crate) fn disarm_probe(&self, list: &HostList) {
        if let Some(root_param) = self.probe_root {
            list.vehicle_probe_disarm(root_param);
        }
    }

    fn offset(&self, after: bool) -> usize {
        self.offset + usize::from(after && matches!(self.kind, Kind::Writer(_))) * SAMPLE_BYTES
    }

    /// The caller transitions subresource zero to COPY_SOURCE and restores its
    /// prior state. Each chunk allocates disjoint ranges to its owning lists.
    pub(crate) fn record(&self, list: &HostList, after: bool) {
        let src = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: the Event and list state retain the native texture.
            pResource: unsafe { std::mem::transmute_copy(&self.texture.texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: the Event and list retain the batch's readback buffer.
            pResource: unsafe { std::mem::transmute_copy(&self.buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: self.offset(after) as u64,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT(self.surface.formats().0),
                        Width: WIDTH,
                        Height: HEIGHT,
                        Depth: 1,
                        RowPitch: PITCH,
                    },
                },
            },
        };
        let Region { left, top, .. } = self.region;
        let area = D3D12_BOX {
            left,
            top,
            front: 0,
            right: left + WIDTH,
            bottom: top + HEIGHT,
            back: 1,
        };
        // SAFETY: the source and destination are live, the patch fits the
        // validated 4-byte format, and each placed footprint is aligned.
        unsafe {
            list.list
                .CopyTextureRegion(&dst, 0, 0, 0, &src, Some(&area));
        }
        list.keep(&self.buffer);
        if after && matches!(self.kind, Kind::Writer(_)) {
            self.counts.recorded.fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn pixels(&self, after: bool) -> io::Result<Vec<u8>> {
        let offset = self.offset(after);
        let range = D3D12_RANGE {
            Begin: offset,
            End: offset + SAMPLE_BYTES,
        };
        let mut data = std::ptr::null_mut();
        // SAFETY: the owning list has fenced. Other lists use disjoint ranges.
        unsafe {
            self.buffer
                .Map(0, Some(&range), Some(&mut data))
                .map_err(io::Error::other)?;
            if data.is_null() {
                self.buffer.Unmap(0, None);
                return Err(io::Error::other("F9 vehicle readback map is null"));
            }
            let read = std::slice::from_raw_parts(data.cast::<u8>().add(offset), SAMPLE_BYTES);
            let mut pixels = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
            for row in read.chunks_exact(PITCH as usize) {
                pixels.extend_from_slice(&row[..(WIDTH * 4) as usize]);
            }
            self.buffer
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            Ok(pixels)
        }
    }

    fn save(
        &self,
        stem: &str,
        submit: u64,
        list_index: usize,
        command_index: usize,
        io: &mut impl Write,
        folder: &std::path::Path,
    ) -> io::Result<()> {
        let command_stem = format!("{stem}-c{command_index}");
        let before = format!("{command_stem}-before.bin");
        let after = format!("{command_stem}-after.bin");
        let other = match &self.kind {
            Kind::Writer(cmd) => {
                let old = self.pixels(false)?;
                let new = self.pixels(true)?;
                let center = self.region.center_byte_offset();
                let [x, y] = self.region.center;
                let sampled = format!(
                    r#","center_pixel":{{"xy":[{x},{y}],"before":{:?},"after":{:?}}}"#,
                    &old[center..center + 4],
                    &new[center..center + 4],
                );
                let changed = old != new;
                let paths = if changed {
                    std::fs::write(folder.join(&before), old)?;
                    std::fs::write(folder.join(&after), new)?;
                    format!(r#","before":"{before}","after":"{after}""#)
                } else if self.probe_root.is_some() {
                    // The shader can supply useful fragment evidence even when
                    // the render target already contained the same color.
                    std::fs::write(folder.join(&after), new)?;
                    format!(r#","after":"{after}""#)
                } else {
                    String::new()
                };
                let probe = self.probe_root.map_or_else(String::new, |_| {
                    let [left, top] = self.region.probe_origin();
                    format!(r#","shader_probe_region":[{left},{top},{PROBE_SIDE},{PROBE_SIDE}]"#)
                });
                let slot = self.rtv_slot.map_or_else(String::new, |slot| format!(r#","rtv_slot":{slot}"#));
                let inputs = if changed || self.probe_root.is_some() { &cmd.inputs } else { "" };
                format!(
                    r#""kind":"writer","shader":{},"shader_name":{},"command":"{}","count":{},"inputs":{},"changed":{changed}{paths}{probe}{slot}{sampled}"#,
                    json_string(&cmd.shader),
                    json_string(cmd.shader_name),
                    cmd.kind,
                    cmd.count,
                    json_string(inputs)
                )
            }
            Kind::Consumer(descriptor) => {
                std::fs::write(folder.join(&after), self.pixels(true)?)?;
                let candidate_count = self.counts.candidates.load(Relaxed);
                let recorded_candidates = self.counts.recorded.load(Relaxed);
                let capture_failures = candidate_count.saturating_sub(recorded_candidates);
                let locator_identity_match = self.request.primary_identity
                    == Some((self.texture.texture.as_raw() as usize, self.texture.serial));
                let proof = descriptor.proof.unwrap_or("unverified");
                let host_slot = descriptor
                    .host_slot
                    .map_or_else(|| "null".to_string(), |slot| slot.to_string());
                let pipeline_drops = self.pipeline_drops.as_ref().map_or_else(String::new, |drops| {
                    let reasons = drops.reasons.iter().map(|(reason, count)| {
                        format!("{}:{count}", json_string(reason))
                    }).collect::<Vec<_>>().join(",");
                    format!(r#", "pipeline_drops_before_lighting":{{{reasons}}},"pipeline_drops_omitted":{}"#, drops.omitted)
                });
                format!(
                    r#""kind":"consumer","shader":"{LIGHTING_SHADER}","after":"{after}","candidate_count":{candidate_count},"candidate_limit":null,"recorded_candidates":{recorded_candidates},"capture_failures":{capture_failures},"truncated":false,"locator_identity_match":{locator_identity_match},"descriptor_proof":"{proof}","host_slot":{host_slot}{pipeline_drops}"#,
                )
            }
        };
        let MaterialRequest {
            id,
            estimated_present,
            title_frame,
            ..
        } = self.request;
        let record_ms = self.record_ms;
        let pid = std::process::id();
        let resource = self.texture.texture.as_raw() as usize;
        let resource_serial = self.texture.serial;
        let (resource_format, view_format) = self.surface.formats();
        let Surface { width, height, .. } = self.surface;
        let [left, top, _, _] = self.region.bounds();
        let sample_index = self.sample_index;
        writeln!(
            io,
            r#"{{"schema":1,"pid":{pid},"request_id":{id},"estimated_present":{estimated_present},"title_frame":{title_frame},"submit":{submit},"list_index":{list_index},"command_index":{command_index},"record_ms":{record_ms},"resource":"{resource:x}","resource_serial":{resource_serial},"subresource":0,"width":{width},"height":{height},"resource_format":{resource_format},"view_format":{view_format},"region":[{left},{top},{WIDTH},{HEIGHT}],"sample_index":{sample_index},{other}}}"#,
        )
    }
}

fn json_string(value: &str) -> String {
    use std::fmt::Write;
    let mut result = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\0'..='\u{1f}' => {
                let _ = write!(result, "\\u{:04x}", u32::from(ch));
            }
            _ => result.push(ch),
        }
    }
    result.push('"');
    result
}

pub(crate) fn finish(events: Vec<Event>, order: Option<(u64, usize)>) {
    let Some((submit, list_index)) = order else {
        return;
    };
    let Some(folder) = crate::screenshot::material_directory() else {
        return;
    };
    if events.is_empty() {
        return;
    }
    let mut groups = BTreeMap::<u64, Vec<(usize, Event)>>::new();
    for (i, event) in events.into_iter().enumerate() {
        groups.entry(event.request.id).or_default().push((i, event));
    }
    let result = (|| -> io::Result<()> {
        std::fs::create_dir_all(folder)?;
        for (id, group) in groups {
            let stem = format!("p{}-r{id}-s{submit}-l{list_index}", std::process::id());
            let temporary = folder.join(format!("{stem}-writers.tmp"));
            let mut metadata = std::io::BufWriter::new(std::fs::File::create(&temporary)?);
            for (i, event) in group {
                event.save(&stem, submit, list_index, i, &mut metadata, folder)?;
            }
            metadata.flush()?;
            drop(metadata);
            std::fs::rename(temporary, folder.join(format!("{stem}-writers.jsonl")))?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        tracing::warn!(submit, list_index, %error, "could not save F9 vehicle writers");
    }
}
