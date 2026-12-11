//! Sparse, same-command-list samples of the color and history surfaces of a
//! temporal pass. Preserve the original texel bits for offline comparisons.
//! Quality captures use the upcoming present number as a search key. Queued
//! lists can already contain the next shot; confirm the camera or surface
//! before comparing separate draws or the final present. Inputs and outputs
//! taken together after a single dispatch belong to that invocation.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;

struct Window {
    start_ms: u64,
    frames: Vec<(u64, u16)>,
}

struct Settings {
    dir: PathBuf,
    frames_per_window: usize,
    windows: Mutex<Vec<Window>>,
}

fn settings() -> Option<&'static Settings> {
    // Keep the first delivery of the measured model free of lighting readbacks.
    // This check must be outside SETTINGS so that capture can start later.
    static AFTER_VIEW: OnceLock<bool> = OnceLock::new();
    if *AFTER_VIEW.get_or_init(|| crate::switch::on("VICTORY_PASS_AFTER_MESH_VIEW"))
        && !crate::host::geometry_probe::has_followed_view()
    {
        return None;
    }
    static SETTINGS: OnceLock<Option<Settings>> = OnceLock::new();
    SETTINGS
        .get_or_init(|| {
            let dir = PathBuf::from(victory_core::env::var_os("VICTORY_PASS_IMAGES")?);
            let starts = victory_core::env::var("VICTORY_PASS_TIMES_MS").ok()?;
            let quality = native_quality();
            let frames_per_window = if quality {
                victory_core::env::var("VICTORY_PASS_FRAMES").ok().and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(4).clamp(1, if color_sequence() { 48 } else { 4 })
            } else { 4 };
            let windows: Vec<_> = starts
                .split(',')
                .filter_map(|s| s.trim().parse().ok())
                .take(if quality { 32 } else { 4 })
                .map(|start_ms| Window {
                    start_ms,
                    frames: Vec::new(),
                })
                .collect();
            if windows.is_empty() {
                return None;
            }
            std::fs::create_dir_all(&dir).ok()?;
            Some(Settings {
                dir,
                frames_per_window,
                windows: Mutex::new(windows),
            })
        })
        .as_ref()
}

pub(crate) fn native_quality() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_QUALITY_NATIVE").is_some_and(|v| v == "1"))
}

/// Dense paired color captures omit auxiliary history and motion resources.
pub(crate) fn color_sequence() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_PASS_COLOR_SEQUENCE").is_some_and(|v| v == "1"))
}

pub(crate) fn sample(shader: &str) -> Option<u64> {
    let bit = match shader {
        "ba578b59c8c28a57" => 1,
        "6a6c7b7fde59134f" => 2,
        "fdce2a0a9fb1521a" => 4,
        _ => return None,
    };
    if bit != 4 && color_sequence() { return None; }
    let frame = if native_quality() { crate::queue::presented() + 1 } else { crate::frame::current() };
    sample_at(frame, bit)
}

pub(crate) fn lighting_frame() -> Option<u64> {
    if color_sequence() { return None; }
    sample_at(crate::queue::presented() + 1, 8)
}

pub(crate) fn ambient_frame() -> Option<u64> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_CAPTURE_AMBIENT").is_some_and(|v| v == "1")) {
        return None;
    }
    let frame = crate::queue::presented() + 1;
    static BURST: OnceLock<Option<(u64,u64)>> = OnceLock::new();
    if let Some((start,end)) = BURST.get_or_init(|| {
        let value = victory_core::env::var("VICTORY_AMBIENT_BURST").ok()?;
        let (start,end) = value.split_once('-')?;
        Some((start.parse().ok()?,end.parse().ok()?))
    }) {
        settings()?;
        let now = crate::host::now_ms();
        if now < *start || now > *end { return None }
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        return (LAST.fetch_max(frame, std::sync::atomic::Ordering::Relaxed) < frame).then_some(frame);
    }
    sample_at(frame, 32)
}

pub(crate) fn radiance_frame() -> Option<u64> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_CAPTURE_RADIANCE").is_some_and(|v| v == "1")) {
        return None;
    }
    sample_at(crate::queue::presented() + 1, 64)
}

/// One sample of each of the ray-miss, opaque, and alpha reflection passes.
pub(crate) fn reflection_frame(phase: u32) -> Option<u64> {
    if color_sequence() || !crate::ambient::capture_reflections() {
        return None;
    }
    sample_at(crate::queue::presented() + 1, 1 << phase)
}

pub(crate) fn capture_present(frame: u64) -> bool {
    native_quality() && sample_at(frame, 16).is_some()
}

fn sample_at(frame: u64, bit: u16) -> Option<u64> {
    let settings = settings()?;
    let now = crate::host::now_ms();
    let mut windows = settings.windows.lock().unwrap_or_else(|e| e.into_inner());
    sample_windows(&mut windows, settings.frames_per_window, now, frame, bit)
}

fn sample_windows(windows: &mut [Window], limit: usize, now: u64, frame: u64, bit: u16) -> Option<u64> {
    let active = |w: &Window| now.checked_sub(w.start_ms).is_some_and(|age| age < 2000);
    // Keep the other passes for a previously selected frame together, including
    // when a second requested start falls between that frame's passes.
    for window in windows.iter_mut().filter(|w| active(w)) {
        if let Some((_, seen)) = window.frames.iter_mut().find(|(n, _)| *n == frame) {
            if *seen & bit != 0 { return None; }
            *seen |= bit;
            return Some(frame);
        }
    }
    // An earlier, full window must not hide an explicitly requested later one.
    let window = windows
        .iter_mut()
        .filter(|w| active(w))
        .max_by_key(|w| w.start_ms)?;
    if window.frames.len() >= limit { return None; }
    window.frames.push((frame, bit));
    Some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_starts_keep_passes_together_and_capture_the_next_frame() {
        let mut windows = [1000, 1250].map(|start_ms| Window { start_ms, frames: Vec::new() });
        assert_eq!(sample_windows(&mut windows, 1, 999, 9, 32), None);
        assert_eq!(sample_windows(&mut windows, 1, 1230, 10, 32), Some(10));
        assert_eq!(sample_windows(&mut windows, 1, 1251, 10, 64), Some(10));
        assert_eq!(sample_windows(&mut windows, 1, 1252, 10, 32), None);
        assert_eq!(sample_windows(&mut windows, 1, 1260, 11, 32), Some(11));
        assert_eq!(sample_windows(&mut windows, 1, 1300, 12, 32), None);
        assert_eq!(sample_windows(&mut windows, 1, 3250, 11, 64), None);
        assert_eq!(windows[0].frames, [(10, 96)]);
        assert_eq!(windows[1].frames, [(11, 32)]);
    }
}

pub(crate) struct Image {
    pub label: String,
    pub buffer: ID3D12Resource,
    pub footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

// Uncompressed formats only. Each output texel is sampled from mip zero.
fn bytes(format: i32) -> Option<usize> {
    Some(match format {
        1..=4 => 16,
        9..=18 => 8,
        23..=43 | 67 | 87..=93 => 4,
        48..=59 => 2,
        60..=65 => 1,
        _ => return None,
    })
}

pub(crate) fn facade_depth_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_FACADE_DEPTH_DIR").is_some())
        && (54_000..=108_000).contains(&crate::host::now_ms())
}

impl Image {
    pub(crate) fn supports(texture: &ID3D12Resource) -> bool {
        // SAFETY: the list holds a live texture.
        let d = unsafe { texture.GetDesc() };
        d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
            && d.SampleDesc.Count == 1
            && d.DepthOrArraySize == 1
            && (320..=3840).contains(&d.Width)
            && (180..=2160).contains(&d.Height)
            && bytes(d.Format.0).is_some()
    }

    pub(crate) fn save(self) {
        let f = self.footprint.Footprint;
        if self.label.ends_with("-facade-depth") {
            let Some(folder) = victory_core::env::var_os("VICTORY_FACADE_DEPTH_DIR") else { return };
            let Some(config) = victory_shader::emit::facade_lod::settings() else { return };
            if !matches!(f.Format.0, 39..=41) || f.Width != 1280 || f.Height != 720 || f.RowPitch < 1280 * 4 {
                tracing::warn!(target:"victory_gpu::host", format=f.Format.0, width=f.Width, height=f.Height, "unexpected facade depth plane");
                return;
            }
            let mut data = std::ptr::null_mut();
            let mut result = String::from("x,y,depth_rel_to_camera\n");
            // The producing list's fence completed. D32 is plane zero of this two-plane texture.
            unsafe {
                if self.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() { return; }
                let base = data.cast::<u8>().add(self.footprint.Offset as usize);
                for &[left,top,right,bottom] in &config.rects {
                    for y in (top..bottom).step_by(config.stride as usize) {
                        for x in (left..right).step_by(config.stride as usize) {
                            use std::fmt::Write;
                            let pixel = base.add((y*f.RowPitch + x*4) as usize).cast::<f32>().read_unaligned();
                            let _ = writeln!(result,"{x},{y},{pixel}");
                        }
                    }
                }
                self.buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            }
            let path = PathBuf::from(folder).join(format!("{}.csv", self.label));
            if let Err(error) = std::fs::write(&path, result) {
                tracing::warn!(target:"victory_gpu::host", ?path, %error, "could not save facade lighting depth");
            }
            return;
        }
        let Some(n) = bytes(f.Format.0) else { return };
        let (w, h) = (f.Width as usize, f.Height as usize);
        if w * n > f.RowPitch as usize {
            return;
        }
        let mut data = std::ptr::null_mut();
        // SAFETY: the submission fence completed and every index lies within
        // the copied footprint. The map is released before touching the disk.
        let mut pixels = Vec::with_capacity(320 * 180 * n);
        static COMPACT: OnceLock<bool> = OnceLock::new();
        let compact = *COMPACT.get_or_init(|| victory_core::env::var_os("VICTORY_PASS_COMPACT").is_some_and(|v| v == "1"));
        let keep_native = native_quality() && !compact && (self.label.contains("-lighting-rt")
            || self.label.ends_with("-before-guard-s0-d16")
            || self.label.ends_with("fdce2a0a9fb1521a-srv-s1-d24")
            || self.label.ends_with("fdce2a0a9fb1521a-uav-s0-d16"));
        let mut native = keep_native.then(|| Vec::with_capacity(w * h * n));
        // A 1080p sample lies at (6*x+3,6*y+3). The 2x2 current-color
        // neighborhood used at that pixel in a 720p input starts at
        // (4*x+1,4*y+1). Keep all four native texels for the CPU comparison.
        let mut neighbors = (w == 1280 && h == 720 && f.Format.0 == 10
            && self.label.ends_with("fdce2a0a9fb1521a-srv-s1-d24")
            && victory_core::env::var_os("VICTORY_GUARD_PROOF").is_some_and(|v| v == "1"))
            .then(|| Vec::with_capacity(320 * 180 * 4 * n));
        unsafe {
            if self.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
                return;
            }
            let base = data.cast::<u8>().add(self.footprint.Offset as usize);
            if let Some(rows) = &mut native {
                for y in 0..h {
                    let row = base.add(y * f.RowPitch as usize);
                    rows.extend_from_slice(std::slice::from_raw_parts(row, w * n));
                }
            }
            for y in 0..180 {
                let row = base.add(((2 * y + 1) * h / 360) * f.RowPitch as usize);
                for x in 0..320 {
                    let at = row.add(((2 * x + 1) * w / 640) * n);
                    pixels.extend_from_slice(std::slice::from_raw_parts(at, n));
                    if let Some(samples) = &mut neighbors {
                        for dy in [1, 2] {
                            let at = base.add((4 * y + dy) * f.RowPitch as usize + (4 * x + 1) * n);
                            samples.extend_from_slice(std::slice::from_raw_parts(at, 2 * n));
                        }
                    }
                }
            }
            self.buffer.Unmap(0, None);
        }
        if let Some(settings) = settings() {
            if let Some(rows) = native {
                let file = settings.dir.join(format!("{}-{w}x{h}-fmt{}-native.bin", self.label, f.Format.0));
                if let Err(error) = std::fs::write(&file, rows) {
                    tracing::warn!(?file, %error, "could not save native pass pixels");
                }
            }
            if let Some(samples) = neighbors {
                let file = settings.dir.join(format!("{}-neighbors.bin", self.label));
                if let Err(error) = std::fs::write(&file, samples) {
                    tracing::warn!(?file, %error, "could not save current-color neighborhood");
                }
            }
            let file = settings
                .dir
                .join(format!("{}-{w}x{h}-fmt{}.bin", self.label, f.Format.0));
            if let Err(error) = std::fs::write(&file, pixels) {
                tracing::warn!(?file, %error, "could not save temporal pass sample");
            }
        }
    }
}
