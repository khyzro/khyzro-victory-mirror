//! Player-requested captures of the composed swap-chain image.
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};

/// F9 belongs to the player screenshot command and is consumed before game input.
pub const SCREENSHOT_KEY: u8 = 0x78;
static REQUESTS: AtomicU32 = AtomicU32::new(0);
static RESULT: std::sync::Mutex<Option<(std::time::Instant, bool)>> = std::sync::Mutex::new(None);

const MATERIAL_COOLDOWN: Duration = Duration::from_secs(5);
const MATERIAL_LIFETIME: Duration = Duration::from_millis(1500);
const MATERIAL_TOTAL_LIFETIME: Duration = Duration::from_secs(4);
const MATERIAL_FRAME_LIMIT: u64 = 8;
const MATERIAL_LOCATE: u8 = 1;
const MATERIAL_CAPTURE: u8 = 2;

#[derive(Clone, Copy)]
struct MaterialKey {
    id: u64,
    after_present: u64,
    pressed_title_frame: u64,
    unix_us: u128,
}

#[derive(Clone, Copy)]
pub(crate) struct PlayerRequest {
    key: Option<MaterialKey>,
}

/// A lighting draw recorded shortly after an F9 request. The present index is
/// an estimate because deferred lists can be recorded ahead of presentation.
#[derive(Clone, Copy)]
pub(crate) struct MaterialRequest {
    pub(crate) id: u64,
    pub(crate) estimated_present: u64,
    pub(crate) title_frame: u64,
    pub(crate) roi_center: Option<[u16; 2]>,
    pub(crate) primary_identity: Option<(usize, u64)>,
}

#[derive(Clone, Copy)]
enum MaterialPhase {
    Locate,
    LocatorReadback,
    Capture { center: [u16; 2], primary: (usize, u64) },
    CaptureReadback,
}

impl MaterialPhase {
    fn ready(self) -> u8 {
        match self {
            Self::Locate => MATERIAL_LOCATE,
            Self::Capture { .. } => MATERIAL_CAPTURE,
            Self::LocatorReadback | Self::CaptureReadback => 0,
        }
    }

    fn expired_status(self) -> &'static str {
        match self {
            Self::Locate => "no_eligible_locator_draw",
            Self::LocatorReadback => "locator_readback_timed_out",
            Self::Capture { .. } => "no_eligible_target_draw",
            Self::CaptureReadback => "target_readback_timed_out",
        }
    }
}

#[derive(Clone, Copy)]
struct Arm {
    key: MaterialKey,
    expires_at: Instant,
    phase_started: Instant,
    after_title: u64,
    after_present: u64,
    phase: MaterialPhase,
}

struct MaterialState {
    screenshots: VecDeque<PlayerRequest>,
    active: Option<Arm>,
    last_arm: Option<Instant>,
    last_id: u64,
    #[cfg(feature = "diagnostics")]
    tint_request: Option<SystemTime>,
}

static MATERIAL: Mutex<MaterialState> = Mutex::new(MaterialState {
    screenshots: VecDeque::new(),
    active: None,
    last_arm: None,
    last_id: 0,
    #[cfg(feature = "diagnostics")]
    tint_request: None,
});
static MATERIAL_PENDING: AtomicU8 = AtomicU8::new(0);
static MATERIAL_AFTER_TITLE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn material_directory() -> Option<&'static Path> {
    static DIRECTORY: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIRECTORY
        .get_or_init(|| {
            victory_core::env::var_os("VICTORY_F9_MATERIAL_DIR")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
        .as_deref()
}

fn expired(arm: Arm, now: Instant, last_present: u64) -> bool {
    now >= arm.expires_at
        || now.duration_since(arm.phase_started) >= MATERIAL_LIFETIME
        || arm.phase.ready() != 0 && last_present.saturating_sub(arm.after_present) >= MATERIAL_FRAME_LIMIT
}

fn update_arm(state: &mut MaterialState, arm: Option<Arm>) {
    state.active = arm;
    if let Some(arm) = arm {
        MATERIAL_AFTER_TITLE.store(arm.after_title, Ordering::Relaxed);
    }
    MATERIAL_PENDING.store(arm.map_or(0, |arm| arm.phase.ready()), Ordering::Release);
}

fn expire_material(state: &mut MaterialState, now: Instant, last_present: u64) {
    if let Some(arm) = state.active.filter(|arm| expired(*arm, now, last_present)) {
        update_arm(state, None);
        let _ = enqueue_write(WriteJob::Missing(arm.key, arm.phase.expired_status()));
    }
}

fn request_material() {
    let mut state = MATERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let last_present = crate::frame::current();
    expire_material(&mut state, now, last_present);
    let key = arm_material(&mut state, now, last_present);
    state.screenshots.push_back(PlayerRequest { key });
}

fn arm_material(state: &mut MaterialState, now: Instant, last_present: u64) -> Option<MaterialKey> {
    if state.last_arm.is_some_and(|last| now.duration_since(last) < MATERIAL_COOLDOWN) {
        return None;
    }
    state.last_id += 1;
    state.last_arm = Some(now);
    let key = MaterialKey {
        id: state.last_id,
        after_present: last_present,
        pressed_title_frame: crate::frame::current(),
        unix_us: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros(),
    };
    update_arm(state, Some(Arm {
        key, expires_at: now + MATERIAL_TOTAL_LIFETIME, phase_started: now,
        after_title: key.pressed_title_frame, after_present: last_present, phase: MaterialPhase::Locate,
    }));
    let _ = enqueue_write(WriteJob::Armed);
    Some(key)
}

/// An opt-in tint measurement can arm the GPU trace without a player screenshot.
#[cfg(feature = "diagnostics")]
pub(crate) fn request_tint_material() {
    if material_directory().is_none() {
        return;
    }
    let mut state = MATERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let last_present = crate::frame::current();
    expire_material(&mut state, now, last_present);
    if state.active.is_some() || state.last_arm.is_some_and(|last| now.duration_since(last) < MATERIAL_COOLDOWN) {
        return;
    }
    static REQUEST: OnceLock<Option<PathBuf>> = OnceLock::new();
    if let Some(path) = REQUEST.get_or_init(|| victory_core::env::var_os("VICTORY_TINT_REQUEST").map(PathBuf::from)) {
        let Some(stamp) = std::fs::metadata(path).ok().and_then(|m| m.modified().ok()) else { return };
        if state.tint_request != Some(stamp) && arm_material(&mut state, now, last_present).is_some() {
            state.tint_request = Some(stamp);
        }
    } else if state.last_id < 4 {
        let _ = arm_material(&mut state, now, last_present);
    }
}

fn material_request(consume: bool) -> Option<MaterialRequest> {
    let pending = if consume { material_pending() } else { material_producer_pending() };
    if !pending {
        return None;
    }
    let mut state = MATERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let last_present = crate::frame::current();
    expire_material(&mut state, now, last_present);
    let arm = state.active?;
    let title_frame = crate::frame::current();
    if title_frame <= arm.after_title {
        return None;
    }
    let (roi_center, primary_identity, next_phase) = match arm.phase {
        MaterialPhase::Locate if consume => (None, None, MaterialPhase::LocatorReadback),
        MaterialPhase::Capture { center, primary } => (Some(center), Some(primary), MaterialPhase::CaptureReadback),
        _ => return None,
    };
    if consume {
        update_arm(&mut state, Some(Arm { phase: next_phase, phase_started: now, ..arm }));
    }
    Some(MaterialRequest {
        id: arm.key.id,
        estimated_present: last_present + 1,
        title_frame,
        roi_center,
        primary_identity,
    })
}

/// Observe the targeted request while recording a candidate geometry producer.
pub(crate) fn material_producer() -> Option<MaterialRequest> {
    material_request(false)
}

/// Claim one lighting draw per phase of an armed F9.
pub(crate) fn claim_material() -> Option<MaterialRequest> {
    material_request(true)
}

pub(crate) fn material_pending() -> bool {
    MATERIAL_PENDING.load(Ordering::Acquire) != 0
        && crate::frame::current() > MATERIAL_AFTER_TITLE.load(Ordering::Relaxed)
}

pub(crate) fn material_producer_pending() -> bool {
    MATERIAL_PENDING.load(Ordering::Acquire) == MATERIAL_CAPTURE
        && crate::frame::current() > MATERIAL_AFTER_TITLE.load(Ordering::Relaxed)
}

/// Schedule the detailed capture on a later title frame after locating a color.
pub(crate) fn material_located(request: &MaterialRequest, center: [u16; 2], primary: (usize, u64)) -> bool {
    let mut state = MATERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let after_present = crate::frame::current();
    expire_material(&mut state, now, after_present);
    let Some(arm) = state.active.filter(|arm| arm.key.id == request.id && matches!(arm.phase, MaterialPhase::LocatorReadback)) else {
        return false;
    };
    update_arm(&mut state, Some(Arm {
        phase: MaterialPhase::Capture { center, primary }, phase_started: now,
        after_title: crate::frame::current().max(request.title_frame), after_present, ..arm
    }));
    true
}

/// Retire the owned readback phase, or report that it already expired.
pub(crate) fn material_finished(request: &MaterialRequest) -> bool {
    let mut state = MATERIAL.lock().unwrap_or_else(|e| e.into_inner());
    expire_material(&mut state, Instant::now(), crate::frame::current());
    let owns = state.active.is_some_and(|arm| {
        arm.key.id == request.id && match arm.phase {
            MaterialPhase::LocatorReadback => request.roi_center.is_none(),
            MaterialPhase::CaptureReadback => request.roi_center.is_some(),
            _ => false,
        }
    });
    if owns {
        update_arm(&mut state, None);
    }
    owns
}

pub(crate) fn completed(saved: bool) {
    *RESULT.lock().unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(), saved));
}

pub(crate) fn notice() -> &'static str {
    match *RESULT.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((time, ok)) if time.elapsed().as_secs() < 4 => if ok { " | F9 saved" } else { " | F9 save failed" },
        _ => "",
    }
}

/// Consume F9 down/up messages, and enqueue only the first down of each press.
pub fn screenshot_key(message: u32, key: usize, flags: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP};
    if key != usize::from(SCREENSHOT_KEY) || !matches!(message, WM_KEYDOWN | WM_KEYUP) {
        return false;
    }
    if message == WM_KEYDOWN && flags & (1 << 30) == 0 {
        if material_directory().is_some() {
            request_material();
        } else {
            REQUESTS.fetch_add(1, Ordering::Relaxed);
        }
    }
    true
}

pub(crate) fn requested() -> Option<PlayerRequest> {
    if material_directory().is_some() {
        let mut state = MATERIAL.lock().unwrap_or_else(|e| e.into_inner());
        expire_material(&mut state, Instant::now(), crate::frame::current());
        return state.screenshots.pop_front();
    }
    REQUESTS
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
        .ok()
        .map(|_| PlayerRequest { key: None })
}

/// A PNG of `width * height` pixels of 8-bit RGB.
pub(crate) fn png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let row = width as usize * 3;
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for line in rgb.chunks_exact(row.max(1)) {
        raw.push(0);
        raw.extend_from_slice(line);
    }
    encode(width, height, &raw)
}

/// A PNG of rows of RGB, each behind its filter byte.
pub(crate) fn encode(w: u32, h: u32, raw: &[u8]) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend(w.to_be_bytes());
    header.extend(h.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]); // 8-bit RGB
    chunk(&mut png, b"IHDR", &header);
    let mut compressed = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (idat, rc) = zlib_rs::compress_slice(&mut compressed, raw, zlib_rs::DeflateConfig::new(3));
    debug_assert_eq!(rc, zlib_rs::ReturnCode::Ok);
    chunk(&mut png, b"IDAT", idat);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend((data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let crc = crc32(&png[start..]);
    png.extend(crc.to_be_bytes());
}

pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// Records a copy of `texture` (in the copy-source state) into a
/// readback buffer.
pub(crate) fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    read_back_of(device, list, texture, 0)
}

/// As [`read_back`], of subresource `sub` (the stencil plane of a
/// one-level, one-slice depth-stencil texture is subresource 1).
pub(crate) fn read_back_of(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    sub: u32,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0;
    // SAFETY: a live texture; outputs for one subresource.
    unsafe {
        let desc = texture.GetDesc();
        device.GetCopyableFootprints(
            &desc,
            sub,
            1,
            0,
            Some(&mut footprint),
            None,
            None,
            Some(&mut total),
        );
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: total,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; an open list; locations naming live resources.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: sub,
            },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        Some((buffer, footprint))
    }
}

pub(crate) fn half(h: u16) -> f32 {
    let (sign, exp, man) = (
        (h >> 15) as u32,
        ((h >> 10) & 0x1f) as i32,
        (h & 0x3ff) as f32,
    );
    let v = match exp {
        0 => man * 2f32.powi(-24),
        31 => f32::INFINITY,
        e => (1.0 + man / 1024.0) * 2f32.powi(e - 15),
    };
    if sign == 1 { -v } else { v }
}

/// Convert swap-chain pixels to display RGB. Discard row padding and alpha.
fn display_rgb(
    format: DXGI_FORMAT,
    width: usize,
    height: usize,
    pitch: usize,
    rows: &[u8],
) -> Option<Vec<u8>> {
    let bpp = match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM => {
            4
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => 8,
        _ => return None,
    };
    let used = width.checked_mul(bpp)?;
    if used > pitch || pitch == 0 || height == 0 || width == 0 {
        return None;
    }
    let mut rgb = Vec::with_capacity(width.checked_mul(height)?.checked_mul(3)?);
    for line in rows.get(..pitch.checked_mul(height)?)?.chunks_exact(pitch) {
        for p in line[..used].chunks_exact(bpp) {
            let channels = match format {
                DXGI_FORMAT_R8G8B8A8_UNORM => [p[0], p[1], p[2]],
                DXGI_FORMAT_B8G8R8A8_UNORM => [p[2], p[1], p[0]],
                DXGI_FORMAT_R10G10B10A2_UNORM => {
                    let bits = u32::from_le_bytes(p.try_into().ok()?);
                    [0, 10, 20].map(|s| ((((bits >> s) & 1023u32) * 255 + 511) / 1023) as u8)
                }
                _ => [0, 2, 4].map(|i| {
                    let linear = half(u16::from_le_bytes([p[i], p[i + 1]])).clamp(0.0, 1.0);
                    let srgb = if linear <= 0.0031308 {
                        12.92 * linear
                    } else {
                        1.055 * linear.powf(1.0 / 2.4) - 0.055
                    };
                    (srgb * 255.0).round() as u8
                }),
            };
            rgb.extend_from_slice(&channels);
        }
    }
    Some(rgb)
}

type Taken = (ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT);
struct Job {
    taken: Taken,
    frame: u64,
    submission: u64,
    player: Option<PlayerRequest>,
    diagnostic: bool,
}

enum WriteJob {
    Screenshot(Job),
    Armed,
    Missing(MaterialKey, &'static str),
    Failed(MaterialKey, u64),
}

fn directory(player: bool) -> PathBuf {
    let specific = if player { "VICTORY_PLAYER_SCREENSHOT_DIR" } else { "VICTORY_DIAGNOSTIC_SCREENSHOT_DIR" };
    victory_core::env::var_os(specific)
        .or_else(|| victory_core::env::var_os("VICTORY_SCREENSHOT_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            victory_core::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join("Pictures")
                .join("Americas")
        })
}

fn write_frame(dir: &Path, frame: u64, width: u32, height: u32, rgb: &[u8]) -> io::Result<PathBuf> {
    use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};
    let mut time = SYSTEMTIME::default();
    unsafe { GetLocalTime(&mut time) };
    std::fs::create_dir_all(dir)?;
    let name = format!(
        "Americas-{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}-p{}-f{frame}.png",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds,
        std::process::id()
    );
    let path = dir.join(name);
    let data = png(width, height, rgb);
    let temporary = path.with_extension("part");
    let mut output = std::fs::File::create_new(&temporary)?;
    let written = output.write_all(&data);
    drop(output);
    if let Err(error) = written.and_then(|_| std::fs::rename(&temporary, &path)) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(path)
}

fn save(job: Job) -> io::Result<PathBuf> {
    while crate::host::submissions().1 < job.submission {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let (buffer, footprint) = job.taken;
    let f = footprint.Footprint;
    let len = f.RowPitch as usize * f.Height as usize;
    let mut data = std::ptr::null_mut();
    // The copy has completed. The row pitch includes the padding of the last row,
    // which is not necessarily in the allocation; provide padding only to the decoder.
    let allocation = unsafe { buffer.GetDesc() }.Width as usize;
    let offset = footprint.Offset as usize;
    let mut rows = vec![0u8; len];
    let bytes = len.min(
        allocation
            .checked_sub(offset)
            .ok_or_else(|| io::Error::other("bad footprint offset"))?,
    );
    unsafe {
        buffer
            .Map(0, None, Some(&mut data))
            .map_err(io::Error::other)?;
        std::ptr::copy_nonoverlapping(data.cast::<u8>().add(offset), rows.as_mut_ptr(), bytes);
        buffer.Unmap(0, None);
    }
    let rgb = display_rgb(
        f.Format,
        f.Width as usize,
        f.Height as usize,
        f.RowPitch as usize,
        &rows,
    )
    .ok_or_else(|| io::Error::other("invalid screenshot footprint or format"))?;
    let folder = directory(job.player.is_some());
    let result = write_frame(&folder, job.frame, f.Width, f.Height, &rgb);
    if job.player.is_some() && job.diagnostic {
        let diagnostic = directory(false);
        if diagnostic != folder
            && let Err(error) = write_frame(&diagnostic, job.frame, f.Width, f.Height, &rgb) {
            tracing::warn!(%error, "could not write diagnostic screenshot");
        }
    }
    result
}

fn write_material_event(key: MaterialKey, suffix: &str, frame: Option<u64>, png: Option<&Path>, status: &str) {
    let Some(directory) = material_directory() else { return };
    let pid = std::process::id();
    let path = directory.join(format!("p{pid}-r{}-{suffix}.json", key.id));
    let temporary = path.with_extension("part");
    let frame = frame.map(|value| value.to_string()).unwrap_or_else(|| "null".into());
    // write_frame creates an ASCII filename. Keep paths out of the event so a
    // relocated output folder can use the same record.
    let filename = png.and_then(Path::file_name).and_then(|name| name.to_str())
        .map(|name| format!("\"{name}\"")).unwrap_or_else(|| "null".into());
    let data = format!(
        "{{\"pid\":{pid},\"request_id\":{},\"pressed_after_present\":{},\"pressed_title_frame\":{},\"pressed_unix_us\":{},\"screenshot_frame\":{frame},\"screenshot\":{filename},\"status\":\"{status}\"}}\n",
        key.id, key.after_present, key.pressed_title_frame, key.unix_us,
    );
    let result = (|| -> io::Result<()> {
        std::fs::create_dir_all(directory)?;
        let mut output = std::fs::File::create_new(&temporary)?;
        let saved = output.write_all(data.as_bytes());
        drop(output);
        saved.and_then(|_| std::fs::rename(&temporary, &path))
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(temporary);
        tracing::warn!(%error, request = key.id, "could not write F9 material event");
    }
}

fn enqueue_write(job: WriteJob) -> bool {
    static WRITER: OnceLock<Option<mpsc::Sender<WriteJob>>> = OnceLock::new();
    let sender = WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<WriteJob>();
        std::thread::Builder::new().name("victory-screenshots".into()).spawn(move || {
            let mut tracking = false;
            loop {
                let job = if tracking {
                    match rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(job) => job,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let mut state = MATERIAL.lock().unwrap_or_else(|e| e.into_inner());
                            expire_material(&mut state, Instant::now(), crate::frame::current());
                            tracking = state.active.is_some();
                            continue;
                        }
                    }
                } else {
                    let Ok(job) = rx.recv() else { break };
                    job
                };
                let job = match job {
                    WriteJob::Screenshot(job) => job,
                    WriteJob::Armed => {
                        tracking = true;
                        continue;
                    }
                    WriteJob::Missing(key, status) => {
                        write_material_event(key, "capture", None, None, status);
                        continue;
                    }
                    WriteJob::Failed(key, frame) => {
                        write_material_event(key, "f9", Some(frame), None, "readback_unavailable");
                        continue;
                    }
                };
                let frame = job.frame;
                let player = job.player.is_some();
                let key = job.player.and_then(|request| request.key);
                let result = save(job);
                if player { completed(result.is_ok()); }
                if let Some(key) = key {
                    write_material_event(
                        key,
                        "f9",
                        Some(frame),
                        result.as_deref().ok(),
                        if result.is_ok() { "saved" } else { "save_failed" },
                    );
                }
                match result {
                    Ok(path) => tracing::info!(%frame, player, path = %path.display(), "screenshot saved"),
                    Err(error) => tracing::warn!(%error, player, "could not save screenshot"),
                }
            }
        }).map(|_|tx).ok()
    });
    sender.as_ref().is_some_and(|tx| tx.send(job).is_ok())
}

pub(crate) fn readback_unavailable(request: PlayerRequest, frame: u64) {
    completed(false);
    if let Some(key) = request.key {
        let _ = enqueue_write(WriteJob::Failed(key, frame));
    }
}

pub(crate) fn sent(taken: Taken, submission: u64, frame: u64, player: Option<PlayerRequest>, diagnostic: bool) {
    if !enqueue_write(WriteJob::Screenshot(Job { taken, submission, frame, player, diagnostic })) {
        if player.is_some() { completed(false); }
        tracing::warn!("screenshot writer unavailable");
    }
}
