//! A fenced, per-draw comparison of a short row of a G-buffer attachment.
use super::*;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const WIDTH: u32 = 256;
const ROW: usize = 4096;
const PAIRS: usize = 32;
const RECORD: usize = 2 * ROW + 512;
const PALETTE_PITCH: usize = 2048;
const BUFFER_SAMPLES: usize = 15;
const STATS_OFFSET: usize = 2 * ROW + 256;
const PASSED_OFFSET: usize = 2 * ROW + 384;
const _: () = assert!(STATS_OFFSET + size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>() <= PASSED_OFFSET && PASSED_OFFSET + 8 <= RECORD);

pub(crate) fn palette_contents() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_MESH_PALETTE_BYTES").is_some_and(|v| v == "1"))
}

fn record_size() -> usize {
    if palette_contents() { RECORD + PALETTE_PITCH } else { RECORD }
}

struct Settings {
    dir: PathBuf,
    trigger: Option<PathBuf>,
    start: u64,
    end: u64,
    x: u32,
    y: u32,
    fixed_x: Vec<u32>,
    scale_scene_point: bool,
    sample: Mutex<(u64, u64)>,
}
fn settings() -> Option<&'static Settings> {
    static S: OnceLock<Option<Settings>> = OnceLock::new();
    S.get_or_init(|| {
        let dir = PathBuf::from(victory_core::env::var_os("VICTORY_GEOMETRY_PROBE")?);
        let fields = victory_core::env::var("VICTORY_GEOMETRY_WINDOW").ok()?;
        let (start, end) = fields.split_once('-')?;
        let point = victory_core::env::var("VICTORY_GEOMETRY_POINT").ok()?;
        let (x, y) = point.split_once(',')?;
        std::fs::create_dir_all(&dir).ok()?;
        let before = now_ms();
        let utc = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_micros();
        let after = now_ms();
        let _ = std::fs::write(dir.join("clock.tsv"), format!("{before}\t{utc}\t{after}\n"));
        Some(Settings {
            dir,
            trigger: victory_core::env::var_os("VICTORY_GEOMETRY_TRIGGER").map(PathBuf::from),
            start: start.parse().ok()?,
            end: end.parse().ok()?,
            fixed_x: victory_core::env::var("VICTORY_GEOMETRY_SAMPLES").unwrap_or_default()
                .split(',').filter_map(|word| word.trim().parse().ok()).collect(),
            scale_scene_point: victory_core::env::var_os("VICTORY_GEOMETRY_SCALE_SCENE_POINT").is_some_and(|v| v == "1"),
            x: x.parse().ok()?,
            y: y.parse().ok()?,
            sample: Mutex::new((0, 0)),
        })
    })
    .as_ref()
}
pub(crate) fn tracked(hash: &str) -> bool {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES
        .get_or_init(|| {
            victory_core::env::var("VICTORY_GEOMETRY_SHADER")
                .unwrap_or_default()
                .split(',')
                .filter(|h| !h.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .iter()
        .any(|h| h == hash)
}

pub(crate) fn cpu_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_CPU_ONLY").is_some_and(|v| v == "1"))
}

/// The packed description (or index and generation) survives copied tables.
static VIEW_TIMES: OnceLock<Mutex<std::collections::HashMap<[u32; 2], u64>>> = OnceLock::new();

pub(crate) fn bound_history() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_BIND_HISTORY").is_some_and(|v| v == "1"))
}

pub(crate) fn remember_view(token: [u32; 2]) {
    if !bound_history() { return; }
    let Some(settings) = settings() else { return };
    let now = now_ms();
    if now > settings.end { return; }
    let mut map = VIEW_TIMES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if map.len() < 1_000_000 {
        map.entry(token).or_insert(now);
    }
}

pub(crate) fn first_view_ms(token: [u32; 2]) -> Option<u64> {
    VIEW_TIMES.get()?.lock().ok()?.get(&token).copied()
}

pub(crate) fn broad_inputs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_ALL_INPUTS").is_some_and(|v| v == "1"))
}

static COPY_EVENTS: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();

/// A fixed-width event stream lets a subsequently identified pixel writer be
/// joined to its buffer's actual staging copy even when character LOD varies.
/// Source 1 is a completed host-memory fill. Source 2 is a recorded GPU upload.
pub(crate) fn copy_event(source: u64, buffer: u64, from: usize, to: usize) {
    super::mesh_asset::copied(source,buffer,from,to);
    crate::rpf_trace::buffer_copy(source, buffer, from, to);
    if !broad_inputs() || from >= to { return; }
    let Some(s) = settings() else { return };
    let now = now_ms();
    if !(s.start.saturating_sub(12_000)..=s.end).contains(&now) { return; }
    let Some(file) = COPY_EVENTS.get_or_init(|| Some(Mutex::new(std::io::BufWriter::new(
        std::fs::File::create(s.dir.join("mesh-copies.bin")).ok()?
    )))) else { return };
    let mut record = [0u8; 40];
    for (word, dst) in [now, source, buffer, from as u64, to as u64].iter().zip(record.chunks_exact_mut(8)) {
        dst.copy_from_slice(&word.to_le_bytes());
    }
    let _ = file.lock().unwrap_or_else(|e| e.into_inner()).write_all(&record);
}

/// A short camera-matched capture of one known material can afford every frame.
pub(crate) fn tracked_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_TRACKED_ONLY").is_some_and(|v| v == "1"))
}

pub(crate) fn rtv_slot() -> Option<usize> {
    static SLOT: OnceLock<Option<usize>> = OnceLock::new();
    *SLOT.get_or_init(|| victory_core::env::var("VICTORY_GEOMETRY_RTV_SLOT").ok()?.parse().ok())
}

/// CPU-side recording order and declared writable ranges, for matching a
/// later indirect draw to the compute passes that can populate its record.
pub(crate) fn producer(list_binding: bool, write: impl FnOnce(&mut dyn std::io::Write, u64, u64)) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static BINDINGS: OnceLock<bool> = OnceLock::new();
    let full = *ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_PRODUCERS").is_some_and(|v| v == "1"));
    let filtered = list_binding && *BINDINGS.get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_LIST_BINDINGS").is_some_and(|v| v == "1"));
    if !full && !filtered {
        return;
    }
    let Some((frame, time)) = selected() else { return };
    static FILE: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    if let Some(file) = FILE.get_or_init(|| {
        Some(Mutex::new(std::io::BufWriter::new(std::fs::File::create(settings()?.dir.join("producers.tsv")).ok()?)))
    }) {
        let mut out = file.lock().unwrap_or_else(|e| e.into_inner());
        write(&mut *out, frame, time);
        if producer_span_mode() == "tint" {
            let _ = out.flush();
        }
    }
}

pub(crate) fn wanted_view_bytes() -> Option<u64> {
    static LENGTH: OnceLock<Option<u64>> = OnceLock::new();
    *LENGTH.get_or_init(|| {
        victory_core::env::var("VICTORY_GEOMETRY_VIEW_BYTES")
            .ok()?
            .parse()
            .ok()
    })
}

fn followed_header() -> Option<&'static [u8; 24]> {
    static HEADER: OnceLock<Option<[u8; 24]>> = OnceLock::new();
    HEADER.get_or_init(|| {
        let hex = victory_core::env::var("VICTORY_GEOMETRY_VIEW_HEADER").ok()?;
        if hex.len() != 48 || !hex.is_ascii() { return None; }
        let mut result = [0u8; 24];
        for (i, b) in result.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(result)
    }).as_ref()
}

#[derive(PartialEq, Eq)]
struct FollowedView { handle: u64, address: u64, words: [u32; 3] }

static FOLLOWED: Mutex<Vec<FollowedView>> = Mutex::new(Vec::new());
static HAVE_FOLLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn has_followed_view() -> bool {
    HAVE_FOLLOWED.load(Ordering::Relaxed)
}

/// Record the title's table selection even if the following draw has no
/// ready pipeline. Root 1 dword 16 is the measured meshlet view.
pub(crate) fn mesh_table_set(table: u64) {
    if !HAVE_FOLLOWED.load(Ordering::Relaxed) { return; }
    let Some((lo,hi)) = mesh_draw_window() else { return };
    let ms = now_ms();
    if !(lo..=hi).contains(&ms) { return; }
    let Some(slot) = table.checked_add(16 * 4).filter(|_| table != 0) else { return };
    let mut bytes = [0u8; 12];
    if !super::read_into(slot as *const u8, &mut bytes) { return; }
    let words = std::array::from_fn(|i| u32::from_le_bytes(bytes[i*4..i*4+4].try_into().unwrap()));
    let views = FOLLOWED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(view) = views.iter().find(|v| v.words == words) else { return };
    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    if let Some(file) = FILE.get_or_init(|| Some(Mutex::new(
        std::fs::File::create(settings()?.dir.join("mesh-table.tsv")).ok()?
    ))) {
        let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
        let frame=crate::queue::presented()+1;
        let _=writeln!(file,"{frame}\t{ms}\t{table:x}\t{:x}\t{:x}",view.handle,view.address);
    }
}

pub(crate) fn follow_bindings() -> bool {
    followed_header().is_some()
}

/// Narrow the per-draw GPU capture to the observed mesh, while its descriptor
/// and the output images are still observed throughout the longer time window.
pub(crate) fn mesh_draw_window() -> Option<(u64, u64)> {
    static RANGE: OnceLock<Option<(u64,u64)>> = OnceLock::new();
    *RANGE.get_or_init(|| {
        followed_header()?;
        let value = victory_core::env::var("VICTORY_GEOMETRY_MESH_WINDOW").ok()?;
        let (lo, hi) = value.split_once('-')?;
        let range = (lo.parse().ok()?, hi.parse().ok()?);
        (range.0 <= range.1).then_some(range)
    })
}

pub(crate) fn follows_mesh(view: &crate::descriptor::View) -> bool {
    let Some((address, len)) = crate::descriptor::host::buffer_range(view) else { return false };
    Some(len) == wanted_view_bytes()
        && FOLLOWED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|v| v.address == address)
}

pub(crate) fn follow_view(handle: u64, address: u64, words: [u32; 3]) {
    let record = FollowedView { handle, address, words };
    let mut list = FOLLOWED.lock().unwrap_or_else(|e| e.into_inner());
    if list.contains(&record) { return; }
    list.push(record);
    HAVE_FOLLOWED.store(true, Ordering::Relaxed);
    if let Some((section, offset)) = crate::inplace::geometry_location(address as usize) {
        static BACKING: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
        if let Some(file) = BACKING.get_or_init(|| Some(Mutex::new(
            std::fs::File::create(settings()?.dir.join("view-backing.tsv")).ok()?
        ))) {
            let mut out = file.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(out, "{}\t{handle:x}\t{address:x}\t{section:x}\t{offset:x}", now_ms());
        }
    }
}

/// Sample both the original descriptor record and its underlying bytes. They
/// can be independently replaced or unmapped between creation and the camera.
pub(crate) fn sample_views(frame: u64) {
    let Some(header) = followed_header() else { return };
    let Some(s) = settings() else { return };
    let ms = now_ms();
    if !(s.start..=s.end).contains(&ms) { return; }
    let views = FOLLOWED.lock().unwrap_or_else(|e| e.into_inner());
    if views.is_empty() { return; }
    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    let Some(file) = FILE.get_or_init(|| Some(Mutex::new(
        std::fs::File::create(s.dir.join("view-lifetime.tsv")).ok()?
    ))) else { return };
    let mut out = file.lock().unwrap_or_else(|e| e.into_inner());
    for v in views.iter() {
        let mut slot = [0u8; 12];
        let mut geom = [0u8; 24];
        let slot_read = super::read_into(v.handle as *const u8, &mut slot);
        let data_read = super::read_into(v.address as *const u8, &mut geom);
        let unchanged = slot_read && v.words.iter().zip(slot.chunks_exact(4))
            .all(|(word, bytes)| word.to_le_bytes().as_slice() == bytes);
        let live = crate::descriptor::view_at(v.words[1], v.words[2]).is_some();
        let same_data = data_read && &geom == header;
        let _ = writeln!(out, "{frame}\t{ms}\t{:x}\t{:x}\t{slot_read}\t{unchanged}\t{live}\t{data_read}\t{same_data}", v.handle, v.address);
    }
}

// Count the other buffer views on the same thread while the title is preparing
// the measured mesh. The address of the measured view is logged in views.tsv.
pub(crate) struct DescriptorSample {
    started: std::time::Instant,
    ms: u64,
    len: u64,
    target: bool,
}

impl Drop for DescriptorSample {
    fn drop(&mut self) {
        let ns = self.started.elapsed().as_nanos() as u64;
        // Per-thread cumulative totals keep the probe off the shared writer
        // in hot bursts. The target snapshot excludes the target call itself.
        thread_local! { static TOTALS: std::cell::Cell<(u64,u64,u64)> = const { std::cell::Cell::new((0,0,0)) }; }
        let (last, count, time) = TOTALS.get();
        if self.target || self.ms / 25 != last / 25 {
            static FILE: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
            if let Some(file) = FILE.get_or_init(|| {
                let f = std::fs::File::create(settings()?.dir.join("buffer-totals.tsv")).ok()?;
                Some(Mutex::new(std::io::BufWriter::new(f)))
            }) {
                let mut out = file.lock().unwrap_or_else(|e| e.into_inner());
                let target_len = if self.target { self.len } else { 0 };
                let _ = writeln!(out,"{}\t{}\t{count}\t{time}\t{target_len}", self.ms, super::thread_id());
                if self.target { let _ = out.flush(); }
            }
        }
        TOTALS.set((self.ms, count + 1, time + ns));
    }
}

fn descriptor_sample(ms: u64, len: u64, wanted: u64) -> Option<DescriptorSample> {
    static ON: OnceLock<bool> = OnceLock::new();
    ON.get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_THREAD_LOG").is_some())
        .then(|| DescriptorSample { started: std::time::Instant::now(), ms, len, target: len == wanted })
}

/// Observe the same measured view at the CPU draw request, without scheduling
/// any extra GPU work. Join the address to the contents in views.tsv.
pub(crate) fn view_bound(stamp: (u64, u64), hash: &str, view: &crate::descriptor::View) {
    let Some((address, len)) = crate::descriptor::host::buffer_range(view) else {
        return;
    };
    if Some(len) != wanted_view_bytes() {
        return;
    }
    static FILE: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let Some(file) = FILE.get_or_init(|| {
        Some(Mutex::new(std::io::BufWriter::new(
            std::fs::File::create(settings()?.dir.join("bound.tsv")).ok()?,
        )))
    }) else {
        return;
    };
    let mut out = file.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(out, "{}\t{}\t{hash}\t{address:x}", stamp.0, stamp.1);
    // Sparse observations can be the last ones before the camera moves on.
    let _ = out.flush();
}

/// Correlate the creation of a buffer SRV with the first draw that uses its
/// contents. An address alone can belong to several streamed objects over time.
pub(crate) fn view_created(handle: u64, view: &crate::descriptor::View, follow_address: &mut Option<u64>) -> Option<DescriptorSample> {
    let wanted = wanted_view_bytes()?;
    let buffer = match view {
        crate::descriptor::View::Placed(false, resource, desc) => resource[0] == 1 && desc[1] == 1,
        crate::descriptor::View::Shader(_, Some(desc)) => desc[1] == 1,
        _ => false,
    };
    if !buffer {
        return None;
    }
    let s = settings()?;
    let now = now_ms();
    if !(s.start..=s.end).contains(&now) {
        return None;
    }
    let (address, len) = crate::descriptor::host::buffer_range(view)?;
    if len != wanted || len < 24 {
        return descriptor_sample(now, len, wanted);
    }
    let mut bytes = [0u8; 24];
    let read = crate::host::read_into(address as *const u8, &mut bytes);
    if read && followed_header() == Some(&bytes) { *follow_address = Some(address); }
    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    let Some(file) = FILE.get_or_init(|| {
        Some(Mutex::new(
            std::fs::File::create(s.dir.join("views.tsv")).ok()?,
        ))
    }) else {
        return descriptor_sample(now, len, wanted);
    };
    let mut out = file.lock().unwrap_or_else(|e| e.into_inner());
    let frame = crate::queue::presented() + 1;
    let _ = writeln!(
        out,
        "{frame}\t{now}\t{handle:x}\t{address:x}\t{len}\t{read}\t{bytes:02x?}"
    );
    descriptor_sample(now, len, wanted)
}
pub(crate) fn shader_bytes(hash: &str, bytes: &[u8]) {
    static SAVED: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    if SAVED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(hash.to_owned())
    {
        if let Some(s) = settings() {
            let _ = std::fs::write(s.dir.join(format!("mesh-{hash}.dxil")), bytes);
        }
    }
}
pub(crate) fn selected() -> Option<(u64, u64)> {
    let s = settings()?;
    let now = now_ms();
    if !(s.start..=s.end).contains(&now) {
        return None;
    }
    if let Some((lo, hi)) = mesh_draw_window()
        && !(lo..=hi).contains(&now) { return None; }
    if let Some(trigger) = &s.trigger {
        static ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if !ARMED.load(Ordering::Relaxed) {
            let next = NEXT.load(Ordering::Relaxed);
            if now < next || NEXT.compare_exchange(next, now + 50, Ordering::Relaxed, Ordering::Relaxed).is_err() {
                return None;
            }
            if !trigger.is_file() {
                return None;
            }
            ARMED.store(true, Ordering::Relaxed);
        }
    }
    let frame = crate::queue::presented() + 1;
    if cpu_only() || tracked_only() {
        return Some((frame, now));
    }
    let mut sample = s.sample.lock().unwrap_or_else(|e| e.into_inner());
    if sample.0 != frame && now.saturating_sub(sample.1) >= 260 {
        *sample = (frame, now);
    }
    (sample.0 == frame).then_some((frame, now))
}
static REQUESTS: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();

pub(crate) fn request(stamp: (u64, u64), shader: &str, args: u64, constants: &[u32], phase: &str) {
    let Some(file) = REQUESTS.get_or_init(|| {
        let path = settings()?.dir.join("requests.tsv");
        Some(Mutex::new(std::io::BufWriter::new(
            std::fs::File::create(path).ok()?,
        )))
    }) else {
        return;
    };
    let mut out = file.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(
        out,
        "{}\t{}\t{shader}\t{args:x}\t{constants:x?}\t{phase}",
        stamp.0, stamp.1
    );
    // Native captures can finish before the buffer fills, including when
    // the very draw we are tracking was refused and has no GPU receipt.
    static LAST_FLUSH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
    if phase != "requested" || LAST_FLUSH.swap(stamp.0, Ordering::Relaxed) != stamp.0 {
        let _ = out.flush();
    }
}

struct Entry {
    frame: u64,
    recorded: u64,
    details: String,
    bpp: usize,
    target: usize,
    format: DXGI_FORMAT,
    slots: u16,
    palette_len: usize,
    row_x: u32,
    row_y: u32,
    extent: (u32, u32),
    mesh_asset: Option<(u64, u64, std::sync::Arc<crate::shadow::Shadow>)>,
}
pub(super) struct Chunk {
    buffer: ID3D12Resource,
    queries: DrawQueries,
    entries: Vec<Entry>,
    pub(super) submit: u64,
    pub(super) submitted_ms: u64,
}
pub(crate) struct Marker {
    copy: std::sync::Arc<crate::resource::HostTexture>,
    state: u32,
    buffer: ID3D12Resource,
    offset: usize,
    format: DXGI_FORMAT,
    slots: u16,
    palette_len: usize,
    chunk: usize,
    queries: DrawQueries,
    row_x: u32,
    row_y: u32,
}

#[derive(Clone, Default)]
struct DrawQueries {
    pipeline: Option<ID3D12QueryHeap>,
    passed: Option<ID3D12QueryHeap>,
}

impl DrawQueries {
    fn new(device: &ID3D12Device) -> Self {
        static ON: OnceLock<bool> = OnceLock::new();
        if !*ON.get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_RASTER_COUNTS").is_some_and(|v| v=="1")) {
            return Self::default();
        }
        let heap = |kind| {
            let mut result = None;
            let desc = D3D12_QUERY_HEAP_DESC { Type: kind, Count: PAIRS as u32, NodeMask: 0 };
            unsafe { device.CreateQueryHeap(&desc, &mut result).ok()? };
            result
        };
        static MESH: OnceLock<bool> = OnceLock::new();
        let supported = *MESH.get_or_init(|| {
            let mut caps = D3D12_FEATURE_DATA_D3D12_OPTIONS9::default();
            unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS9,
                (&raw mut caps).cast(), size_of_val(&caps) as u32).is_ok() && caps.MeshShaderPipelineStatsSupported.as_bool() }
        });
        Self {
            pipeline: if supported { heap(D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS1) } else { None },
            passed: heap(D3D12_QUERY_HEAP_TYPE_OCCLUSION),
        }
    }

    fn enabled(&self) -> impl Iterator<Item=(&ID3D12QueryHeap,D3D12_QUERY_TYPE,usize)> {
        self.pipeline.iter().map(|h|(h,D3D12_QUERY_TYPE_PIPELINE_STATISTICS1,STATS_OFFSET))
            .chain(self.passed.iter().map(|h|(h,D3D12_QUERY_TYPE_OCCLUSION,PASSED_OFFSET)))
    }
}
impl HostList {
    pub(crate) fn geometry_start(
        &self,
        target: crate::object::This,
        stamp: (u64, u64),
        details: impl FnOnce() -> String,
    ) -> Option<Marker> {
        let s = settings()?;
        let copy = crate::resource::host_copy(target)?;
        let d = unsafe { copy.texture.GetDesc() };
        let w = u32::try_from(d.Width).ok()?;
        let h = d.Height;
        let scene_size = if s.scale_scene_point {
            w >= 1280 && u64::from(w) * 9 == u64::from(h) * 16
        } else {
            (w, h) == (1280, 720)
        };
        if !scene_size {
            return None;
        }
        let row_x = u32::try_from(u64::from(s.x) * u64::from(w) / 1280).ok()?;
        let row_y = u32::try_from(u64::from(s.y) * u64::from(h) / 720).ok()?;
        if d.SampleDesc.Count != 1
            || d.DepthOrArraySize != 1
            || row_x.checked_add(WIDTH)? > w
            || row_y >= h
        {
            return None;
        }
        let bpp = match d.Format.0 {
            1..=4 => 16,
            5..=8 => 12,
            9..=18 => 8,
            23..=43 | 67 | 87..=93 => 4,
            48..=59 => 2,
            60..=65 => 1,
            _ => return None,
        };
        let key = std::sync::Arc::as_ptr(&copy) as usize;
        let state = self
            .states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)?
            .1;
        let mut deferred = self.deferred();
        let chunks = &mut deferred.geometry_rows;
        if chunks.last().is_none_or(|c| c.entries.len() == PAIRS) {
            chunks.push(Chunk {
                buffer: made_host()?.read_back_buffer((record_size() * PAIRS) as u64)?,
                queries: DrawQueries::new(&made_host()?.device),
                entries: Vec::new(),
                submit: 0,
                submitted_ms: 0,
            });
        }
        let index = chunks.len() - 1;
        let chunk = chunks.last_mut()?;
        let offset = chunk.entries.len() * record_size();
        let mark = Marker {
            copy,
            state,
            buffer: chunk.buffer.clone(),
            offset,
            format: d.Format,
            chunk: index,
            queries: chunk.queries.clone(),
            slots: 0,
            palette_len: 0,
            row_x, row_y,
        };
        let mesh_asset = super::mesh_asset::sample(stamp.1);
        if let Some((address,len,shadow))=&mesh_asset {
            let src=shadow.offset(*address);
            let dst=(mark.offset+2*ROW+400) as u64;
            // The ordinary SRV backing stays alive in the entry until this
            // list's completion. Both ranges are inside the measured view.
            unsafe {
                self.list.CopyBufferRegion(&mark.buffer,dst,&shadow.buffer,src,64);
                self.list.CopyBufferRegion(&mark.buffer,dst+64,&shadow.buffer,src+len-32,32);
            }
        }
        chunk.entries.push(Entry {
            mesh_asset,
            frame: stamp.0,
            recorded: stamp.1,
            details: details(),
            bpp,
            target: key,
            format: d.Format,
            slots: 0,
            palette_len: 0,
            row_x, row_y, extent: (w, h),
        });
        drop(deferred);
        self.geometry_copy(&mark, 0);
        let at = (mark.offset / record_size()) as u32;
        for (heap,kind,_) in mark.queries.enabled() {
            unsafe { self.list.BeginQuery(heap,kind,at) };
        }
        Some(mark)
    }
    /// Snapshot small prefixes from the buffers used by this draw on its own list.
    pub(crate) fn geometry_buffer(
        &self,
        mark: &mut Marker,
        slot: u32,
        src: &ID3D12Resource,
        offset: u64,
        bytes: u64,
        scratch: bool,
    ) {
        let len = bytes
            .min(16)
            .min(unsafe { src.GetDesc() }.Width.saturating_sub(offset))
            & !3;
        if slot as usize >= BUFFER_SAMPLES || len == 0 {
            return;
        }
        unsafe {
            if scratch {
                self.list.ResourceBarrier(&[transition(
                    src,
                    D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
            self.list.CopyBufferRegion(
                &mark.buffer,
                (mark.offset + 2 * ROW) as u64 + 16 * u64::from(slot),
                src,
                offset,
                len,
            );
            if scratch {
                self.list.ResourceBarrier(&[transition(
                    src,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                )]);
            }
        }
        // Each recorded sample contains at least three complete 32-bit words.
        if len >= 12 {
            mark.slots |= 1 << slot;
        }
    }
    pub(crate) fn geometry_end(&self, mark: Option<Marker>) {
        if let Some(mark) = mark {
            let at = (mark.offset / record_size()) as u32;
            for (heap,kind,delta) in mark.queries.enabled() {
                unsafe {
                    self.list.EndQuery(heap,kind,at);
                    self.list.ResolveQueryData(heap,kind,at,1,&mark.buffer,(mark.offset+delta) as u64);
                }
            }
            self.geometry_copy(&mark, ROW);
            let mut deferred = self.deferred();
            let entry = &mut deferred.geometry_rows[mark.chunk].entries[mark.offset / record_size()];
            entry.slots = mark.slots;
            entry.palette_len = mark.palette_len;
        }
    }
    fn geometry_copy(&self, m: &Marker, delta: usize) {
        self.settle(&m.copy, D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32);
        let rect = D3D12_BOX { left: m.row_x, right: m.row_x + WIDTH, top: m.row_y, bottom: m.row_y + 1, front: 0, back: 1 };
        self.copy_geometry_row(&m.copy.texture, &m.buffer, (m.offset + delta) as u64, m.format, rect, ROW as u32);
        self.settle(&m.copy, m.state);
    }

    pub(crate) fn geometry_palette(&self, m: &mut Marker, copy: &std::sync::Arc<crate::resource::HostTexture>) {
        if !palette_contents() { return; }
        let d = unsafe { copy.texture.GetDesc() };
        if d.Width == 0 || d.Width > PALETTE_PITCH as u64 / 4 || d.Height != 1 || d.DepthOrArraySize != 1
            || d.MipLevels != 1 || d.SampleDesc.Count != 1 || !matches!(d.Format.0, 27..=29)
            || !(d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D || d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D) { return; }
        let state = self.states.lock().unwrap_or_else(|e| e.into_inner()).get(&(std::sync::Arc::as_ptr(copy) as usize))
            .map_or(D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE.0 as u32, |s| s.1);
        self.settle(copy, D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32);
        let rect = D3D12_BOX { left: 0, right: d.Width as u32, top: 0, bottom: 1, front: 0, back: 1 };
        self.copy_geometry_row(&copy.texture, &m.buffer, (m.offset + RECORD) as u64, d.Format, rect, PALETTE_PITCH as u32);
        self.settle(copy, state);
        m.palette_len = d.Width as usize * 4;
    }

    pub(crate) fn copy_geometry_row(&self, src: &ID3D12Resource, dest: &ID3D12Resource, offset: u64, format: DXGI_FORMAT, rect: D3D12_BOX, pitch: u32) {
        // The list owns both resources until its fence completes. Copy one row of mip zero.
        unsafe {
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(src),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(dest),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: offset,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: rect.right - rect.left,
                            Height: 1,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            self.list
                .CopyTextureRegion(&to, 0, 0, 0, &from, Some(&rect));
        }
    }
}
pub(super) fn finish(chunks: Vec<Chunk>) {
    let Some(s) = settings() else { return };
    if chunks.is_empty() {
        return;
    }
    if let Some(Some(file)) = COPY_EVENTS.get() {
        let _ = file.lock().unwrap_or_else(|e| e.into_inner()).flush();
    }
    if let Some(Some(file)) = REQUESTS.get() {
        let _ = file.lock().unwrap_or_else(|e| e.into_inner()).flush();
    }
    static OUT: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let Some(file) = OUT.get_or_init(|| {
        Some(Mutex::new(std::io::BufWriter::new(
            std::fs::File::create(s.dir.join("geometry.tsv")).ok()?,
        )))
    }) else {
        return;
    };
    let done = now_ms();
    let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
    for ch in chunks {
        let mut ptr = std::ptr::null_mut();
        let len = ch.entries.len() * record_size();
        unsafe {
            if ch
                .buffer
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: len }), Some(&mut ptr))
                .is_err()
                || ptr.is_null()
            {
                continue;
            }
            let data = std::slice::from_raw_parts(ptr.cast::<u8>(), len);
            for (i, e) in ch.entries.into_iter().enumerate() {
                let row = &data[i * record_size()..][..record_size()];
                if let Some((address, _, shadow))=&e.mesh_asset {
                    let at=2*ROW+400;
                    super::mesh_asset::fenced(*address,shadow,&row[at..at+64],&row[at+64..at+96],e.recorded,ch.submitted_ms);
                }
                let a = &row[..WIDTH as usize * e.bpp];
                let b = &row[ROW..][..a.len()];
                let changes: Vec<_> = a
                    .chunks_exact(e.bpp)
                    .zip(b.chunks_exact(e.bpp))
                    .enumerate()
                    .filter(|(_, v)| v.0 != v.1)
                    .map(|(x, _)| x)
                    .collect();
                // Preserve rejected coverage for the tracked material as well as
                // writes, so a zero indirect launch can be distinguished from no request.
                if !changes.is_empty() || e.details.contains(" tracked ") {
                    let first = changes.first().copied().unwrap_or(0);
                    let last = changes.last().copied().unwrap_or(0);
                    let mid = changes.get(changes.len() / 2).copied().unwrap_or(0) * e.bpp;
                    let mut words = String::new();
                    if ch.queries.pipeline.is_some() {
                        use std::fmt::Write as _;
                        let stats = row.as_ptr().add(STATS_OFFSET).cast::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>().read_unaligned();
                        let _ = write!(words," ms_inv={} ms_prim={} clip_in={} clip_out={} ps_inv={}",
                            stats.MSInvocations,stats.MSPrimitives,stats.CInvocations,stats.CPrimitives,stats.PSInvocations);
                    }
                    if ch.queries.passed.is_some() {
                        use std::fmt::Write as _;
                        let passed = u64::from_le_bytes(row[PASSED_OFFSET..PASSED_OFFSET+8].try_into().unwrap());
                        let _ = write!(words," samples_passed={passed}");
                    }
                    if e.palette_len != 0 {
                        use std::fmt::Write;
                        words.push_str(" palette_rgba=");
                        for byte in &row[RECORD..RECORD + e.palette_len] { let _ = write!(words, "{byte:02x}"); }
                    }
                    if !s.fixed_x.is_empty() {
                        use std::fmt::Write as _;
                        let _ = write!(words, " rt={:x}/{}", e.target, e.format.0);
                        if s.scale_scene_point {
                            let _ = write!(words, " size={}x{} y={}",e.extent.0,e.extent.1,e.row_y);
                        }
                        for &reference_x in &s.fixed_x {
                            let x = u64::from(reference_x) * u64::from(e.extent.0) / 1280;
                            if let Some(dx) = x.checked_sub(u64::from(e.row_x)).filter(|&dx| dx < u64::from(WIDTH)) {
                                let at = dx as usize * e.bpp;
                                let _ = write!(words, " p{x}={:02x?}>{:02x?}", &a[at..at+e.bpp], &b[at..at+e.bpp]);
                            }
                        }
                    }
                    for slot in 0..BUFFER_SAMPLES {
                        if e.slots & (1 << slot) != 0 {
                            use std::fmt::Write;
                            let off = 2 * ROW + 16 * slot;
                            let v: Vec<_> = row[off..off + 12]
                                .chunks_exact(4)
                                .map(|x| u32::from_le_bytes(x.try_into().unwrap()))
                                .collect();
                            let _ = write!(words, " s{slot}={v:x?}");
                        }
                    }
                    let _ = writeln!(
                        file,
                        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:02x?}\t{:02x?}\t{}",
                        e.frame,
                        e.recorded,
                        ch.submit,
                        ch.submitted_ms,
                        done,
                        e.row_x + first as u32,
                        e.row_x + last as u32,
                        changes.len(),
                        &a[mid..mid + e.bpp],
                        &b[mid..mid + e.bpp],
                        format_args!("{}{}", e.details, words)
                    );
                }
            }
            ch.buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
    let _ = file.flush();
}

/// Two copies of the same dispatch record on its own list. This probe also
/// sees compute-only lists that never bind any G-buffer attachments.
pub(super) struct Args {
    readback: ID3D12Resource,
    records: Vec<(u64, u64, String, u64, Option<(u64,u64)>, bool, Option<CandidateInput>)>,
    pub(super) submit: u64,
    pub(super) submitted_ms: u64,
}

struct CandidateInput {
    buffer: ID3D12Resource,
    _source: ID3D12Resource,
    address: u64,
    bytes: usize,
    first: u32,
    stride: u32,
}

pub(crate) fn candidate_inputs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_CANDIDATES").is_some_and(|v| v == "1"))
}

impl CandidateInput {
    fn capture(list: &HostList, view: &crate::descriptor::View, first: u32, stride: u32) -> Option<Self> {
        let (shadow, base, len) = crate::descriptor::host::buffer_copy(view)?;
        let skip = u64::from(first) * 16;
        let address = base.checked_add(skip)?;
        let bytes = len.checked_sub(skip)?.min(384*1024).min(shadow.left(address));
        shadow.offset_in(address)?;
        let offset = shadow.offset(address);
        if bytes < 16 || offset.checked_add(bytes)? > shadow.width() { return None }
        static SAMPLES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if SAMPLES.fetch_add(1, Ordering::Relaxed) >= 144 { return None }
        let buffer = made_host()?.read_back_buffer(bytes)?;
        // Like the input of the indirect clamp, this is already a readable buffer.
        unsafe { list.list.CopyBufferRegion(&buffer, 0, &shadow.buffer, offset, bytes) };
        Some(Self { buffer, _source: shadow.buffer.clone(), address, bytes: bytes as usize, first, stride })
    }

    fn save(&self, metadata: [u64;6]) {
        static OUT: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
        let Some(out) = OUT.get_or_init(|| Some(Mutex::new(std::io::BufWriter::new(
            std::fs::File::create(settings()?.dir.join("candidates.bin")).ok()?,
        )))) else { return };
        let mut ptr = std::ptr::null_mut();
        unsafe {
            if self.buffer.Map(0,Some(&D3D12_RANGE{Begin:0,End:self.bytes}),Some(&mut ptr)).is_err() || ptr.is_null() { return }
            let mut file = out.lock().unwrap_or_else(|e|e.into_inner());
            for value in metadata.into_iter().chain([self.address,u64::from(self.first),u64::from(self.stride),self.bytes as u64]) {
                let _ = file.write_all(&value.to_le_bytes());
            }
            let _ = file.write_all(std::slice::from_raw_parts(ptr.cast::<u8>(),self.bytes));
            self.buffer.Unmap(0,Some(&D3D12_RANGE{Begin:0,End:0}));
        }
    }
}

pub(super) struct Span {
    readback: ID3D12Resource,
    source: ID3D12Resource,
    offset: u64,
    len: u64,
    header: [u64; 6],
    pub(super) submit: u64,
    pub(super) submitted_ms: u64,
    pub(super) list_index: usize,
    tint_destination: bool,
}

pub(crate) fn producer_span_mode() -> &'static str {
    static MODE: OnceLock<String> = OnceLock::new();
    MODE.get_or_init(|| victory_core::env::var("VICTORY_GEOMETRY_SPANS").unwrap_or_default()).as_str()
}

pub(crate) fn tint_order() -> u64 {
    static ORDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    ORDER.fetch_add(1, Ordering::Relaxed)
}

const TINT_GROUP_BYTES: usize = 3 * 76;
const TINT_TABLE_BYTES: u64 = 110_016 * TINT_GROUP_BYTES as u64;
static TINT_TABLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Identify the title's three-record vehicle tint table from an actual buffer
/// copy. The address may change on the next game start.
pub(crate) fn note_tint_table(base: u64, width: u64, offset: u64, len: u64) {
    if width == TINT_TABLE_BYTES && offset % TINT_GROUP_BYTES as u64 == 0
        && len != 0 && len % TINT_GROUP_BYTES as u64 == 0
    {
        TINT_TABLE.store(base, Ordering::Relaxed);
    }
}

fn tint_copy_table(dst: usize, len: usize) -> Option<u64> {
    if producer_span_mode() != "tint" || len == 0 || len > 512 * 1024 {
        return None;
    }
    let base = TINT_TABLE.load(Ordering::Relaxed);
    let offset = (dst as u64).checked_sub(base)?;
    (base != 0 && offset.checked_add(len as u64)? <= TINT_TABLE_BYTES
        && offset % TINT_GROUP_BYTES as u64 == 0 && len % TINT_GROUP_BYTES == 0).then_some(base)
}

pub(super) fn tint_copy_order(dst: usize, len: usize) -> Option<u64> {
    tint_copy_table(dst, len)?;
    selected()?;
    Some(tint_order())
}

/// The upload memory given to the real PC copy, or the bytes visible in title
/// memory after a CPU copy. These two cases have different provenance.
pub(super) fn tint_copy_bytes(
    dst: usize, src: usize, submit: (u64, usize), placed: Option<(u64, u64)>, bytes: &[u8],
) {
    let Some(base) = tint_copy_table(dst, bytes.len()) else { return };
    let Some((frame, time)) = selected() else { return };
    static LIMIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if LIMIT.fetch_add(1, Ordering::Relaxed) >= 512 {
        return;
    }
    static OUT: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let Some(out) = OUT.get_or_init(|| {
        let path = settings()?.dir.join("tint-copies.bin");
        Some(Mutex::new(std::io::BufWriter::new(std::fs::File::create(path).ok()?)))
    }) else { return };
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    let (shadow, order) = placed.unwrap_or((0, u64::MAX));
    let header = [
        frame, time, submit.0, submit.1 as u64, base, dst as u64, src as u64, bytes.len() as u64,
        u64::from(placed.is_some()), shadow, order,
    ];
    for word in header {
        let _ = out.write_all(&word.to_le_bytes());
    }
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

pub(super) fn tint_copy_cpu_result(dst: usize, src: usize, len: usize, submit: (u64, usize)) {
    if tint_copy_table(dst, len).is_none() || selected().is_none() {
        return;
    }
    let mut bytes = vec![0; len];
    if read_into(dst as *const u8, &mut bytes) {
        tint_copy_bytes(dst, src, submit, None, &bytes);
    }
}

impl HostList {
    pub(crate) fn producer_before(&self, hash: &str, view: &crate::descriptor::View, candidates: bool) -> Option<usize> {
        self.producer_range(hash, view, None, |len| {
            if candidates {
                // The consumer launches at most 16,384 measured entries here.
                (len == 512 * 1024).then_some((0, len / 2))
            } else {
                Some((0, len))
            }
        })
    }

    pub(crate) fn tint_group_before(
        &self, hash: &str, view: &crate::descriptor::View, group: u32, count: u32,
        dispatch: u64, destination: bool,
    ) -> Option<usize> {
        let from = u64::from(group) * TINT_GROUP_BYTES as u64;
        let bytes = u64::from(count.min(256)) * TINT_GROUP_BYTES as u64;
        self.producer_range(hash, view, Some((dispatch, destination)), |len| {
            (from.checked_add(bytes)? <= len).then_some((from, bytes))
        })
    }

    fn producer_range(
        &self,
        hash: &str,
        view: &crate::descriptor::View,
        tint: Option<(u64, bool)>,
        range: impl FnOnce(u64) -> Option<(u64, u64)>,
    ) -> Option<usize> {
        let (frame, ms) = selected()?;
        let (shadow, base, bytes) = crate::descriptor::host::buffer_copy(view)?;
        let (from, len) = range(bytes)?;
        let start = base.checked_add(from)?;
        shadow.offset_in(start)?;
        let offset = shadow.offset(start);
        if !(16..=256*1024).contains(&len) || shadow.left(start) < len || offset.checked_add(len)? > shadow.width() { return None }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        if sequence >= 176 { return None }
        let (order, tint_destination) = tint.unwrap_or((sequence, false));
        let span = Span {
            readback: made_host()?.read_back_buffer(len*2)?, source: shadow.buffer.clone(),
            offset, len, header: [frame, ms, order, u64::from_str_radix(hash,16).ok()?, start, shadow.id()],
            submit: 0, submitted_ms: 0, list_index: 0, tint_destination,
        };
        self.copy_span(&span, 0);
        let mut pending = self.deferred();
        let index = pending.geometry_spans.len();
        pending.geometry_spans.push(span);
        Some(index)
    }

    fn copy_span(&self, s: &Span, to: u64) {
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
        unsafe {
            self.list.ResourceBarrier(&[transition(&s.source, uav, copy)]);
            self.list.CopyBufferRegion(&s.readback, to, &s.source, s.offset, s.len);
            self.list.ResourceBarrier(&[transition(&s.source, copy, uav)]);
        }
    }

    pub(crate) fn producer_after(&self, index: Option<usize>) {
        if let Some(i) = index {
            let pending = self.deferred();
            let span = &pending.geometry_spans[i];
            self.copy_span(span, span.len);
        }
    }
    pub(crate) fn geometry_arg_id(&self, mark: &Marker, id: u64) {
        use std::fmt::Write;
        let entry = &mut self.deferred().geometry_rows[mark.chunk].entries[mark.offset / record_size()];
        let _ = write!(entry.details, " arg_id={id:x}");
    }
}

pub(super) fn finish_spans(spans: Vec<Span>) {
    if spans.is_empty() { return }
    let tint = producer_span_mode() == "tint";
    let filename = if tint { "tint-spans.bin" } else { "producer-spans.bin" };
    static OUT: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let Some(out) = OUT.get_or_init(|| Some(Mutex::new(std::io::BufWriter::new(
        std::fs::File::create(settings()?.dir.join(filename)).ok()?,
    )))) else { return };
    let mut file = out.lock().unwrap_or_else(|e| e.into_inner());
    for s in spans {
        let mut ptr = std::ptr::null_mut();
        let size = (2*s.len) as usize;
        unsafe {
            if s.readback.Map(0, Some(&D3D12_RANGE{Begin:0, End:size}), Some(&mut ptr)).is_err() || ptr.is_null() {
                continue
            }
            let data = std::slice::from_raw_parts(ptr.cast::<u8>(), size);
            for n in s.header.into_iter().chain([s.submit,s.submitted_ms,s.len]) {
                let _ = file.write_all(&n.to_le_bytes());
            }
            if tint {
                let _ = file.write_all(&(s.list_index as u64).to_le_bytes());
                let _ = file.write_all(&u64::from(s.tint_destination).to_le_bytes());
            }
            let _ = file.write_all(data);
            s.readback.Unmap(0, Some(&D3D12_RANGE{Begin:0, End:0}));
        }
    }
    let _ = file.flush();
}

impl HostList {
    pub(crate) fn probe_dispatch_args(
        &self,
        shader: &str,
        arg: u64,
        source: &ID3D12Resource,
        src: u64,
        bounded: &ID3D12Resource,
        at: u64,
        count: Option<(&ID3D12Resource, u64)>,
        bindings: impl FnOnce() -> Option<((u64,u64), Option<(crate::descriptor::View,u32,u32)>)>,
    ) {
        static ON: OnceLock<bool> = OnceLock::new();
        if !*ON
            .get_or_init(|| victory_core::env::var_os("VICTORY_GEOMETRY_DISPATCH").is_some_and(|v| v == "1"))
        {
            return;
        }
        static FILTER: OnceLock<Option<String>> = OnceLock::new();
        if FILTER.get_or_init(|| victory_core::env::var("VICTORY_GEOMETRY_DISPATCH_SHADER").ok()).as_ref().is_some_and(|hash| hash != shader) {
            return;
        }
        let Some((frame, time)) = selected() else {
            return;
        };
        const COUNT: usize = 256;
        if src + 12 > unsafe { source.GetDesc() }.Width
            || at + 12 > unsafe { bounded.GetDesc() }.Width
        {
            return;
        }
        let views = bindings();
        let output = views.as_ref().map(|v| v.0);
        let input = views.and_then(|v| v.1).and_then(|(view,first,stride)| CandidateInput::capture(self,&view,first,stride));
        let mut pending = self.deferred();
        let chunks = &mut pending.geometry_args;
        if chunks.last().is_none_or(|a| a.records.len() == COUNT) {
            let Some(readback) = made_host().and_then(|h| h.read_back_buffer((32 * COUNT) as u64))
            else {
                return;
            };
            chunks.push(Args {
                readback,
                records: Vec::with_capacity(COUNT),
                submit: 0, submitted_ms: 0,
            });
        }
        let chunk = chunks.last_mut().unwrap();
        let off = (chunk.records.len() * 32) as u64;
        chunk.records.push((frame, time, shader.to_owned(), arg, output, count.is_some(), input));
        // The clamp's result is an indirect argument. Restore it before
        // ExecuteIndirect. The source is the same readable shadow the clamp saw.
        unsafe {
            self.list
                .CopyBufferRegion(&chunk.readback, off, source, src, 12);
            if let Some((counter, where_)) = count {
                self.list.CopyBufferRegion(&chunk.readback, off + 28, counter, where_, 4);
            }
            self.list.ResourceBarrier(&[transition(
                bounded,
                D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            self.list
                .CopyBufferRegion(&chunk.readback, off + 16, bounded, at, 12);
            self.list.ResourceBarrier(&[transition(
                bounded,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            )]);
        }
    }
}

pub(super) fn finish_args(chunks: Vec<Args>) {
    if chunks.is_empty() {
        return;
    }
    static FILE: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let Some(file) = FILE.get_or_init(|| {
        Some(Mutex::new(std::io::BufWriter::new(
            std::fs::File::create(settings()?.dir.join("dispatch.tsv")).ok()?,
        )))
    }) else {
        return;
    };
    let mut out = file.lock().unwrap_or_else(|e| e.into_inner());
    for chunk in chunks {
        let mut p = std::ptr::null_mut();
        let size = 32 * chunk.records.len();
        unsafe {
            if chunk
                .readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: size,
                    }),
                    Some(&mut p),
                )
                .is_err()
                || p.is_null()
            {
                continue;
            }
            let bytes = std::slice::from_raw_parts(p as *const u32, size / 4);
            for ((frame, time, shader, va, output, counted, input), words) in
                chunk.records.iter().zip(bytes.chunks_exact(8))
            {
                let _ = write!(
                    out,
                    "{frame}\t{time}\t{shader}\t{va:x}\t{:x?}\t{:x?}",
                    &words[..3],
                    &words[4..7]
                );
                if let Some((base,len)) = output {
                    let count = if *counted { Some(words[7]) } else { None };
                    let _ = write!(out, "\t{base:x}:{len:x}\t{count:?}\t{}\t{}", chunk.submit, chunk.submitted_ms);
                    if let Some(input) = input {
                        input.save([*frame,*time,*va,*base,chunk.submit,u64::from(words[4])]);
                    }
                }
                let _ = writeln!(out);
            }
            chunk
                .readback
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
    let _ = out.flush();
}
