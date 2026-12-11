//! One pre/post tiled-lighting sample when the player presses F9.
use crate::host::{Host, HostList};
use crate::resource::HostTexture;
use crate::screenshot::MaterialRequest;
use std::{io, path::Path, sync::Arc};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

pub(crate) const LIGHTING_SHADER: &str = "1cd9bc634417a981";
pub(crate) const PRIMARY_DWORD: u32 = 584;
pub(crate) const BASE_DWORD: u32 = 752;
const GRID: [u32; 2] = [320, 180];

#[derive(Clone, Copy)]
pub(crate) struct Surface {
    pub width: u32,
    pub height: u32,
    resource_format: i32,
    view_format: i32,
    bytes: u32,
}

fn color_layout(resource: i32, view: i32) -> Option<u32> {
    Some(match (resource, view) {
        (1 | 2, 2) => 16,
        (9 | 10, 10) => 8,
        (26, 26) | (27..=29, 28 | 29) | (87 | 90 | 91, 87 | 91) => 4,
        _ => return None,
    })
}

impl Surface {
    /// The view must be on plane zero, mip zero. The caller verifies the
    /// actual bound descriptors and supplies their typed formats.
    pub(crate) fn new(copy: &HostTexture, format: Option<i32>) -> Option<Self> {
        // SAFETY: a live host texture retained by the caller.
        let desc = unsafe { copy.texture.GetDesc() };
        if copy.base != 0
            || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || desc.DepthOrArraySize != 1
            || desc.SampleDesc.Count != 1
            || !(320..=3840).contains(&desc.Width)
            || !(180..=2160).contains(&desc.Height)
        {
            return None;
        }
        let resource_format = desc.Format.0;
        let view_format = format.filter(|&f| f != 0).unwrap_or(resource_format);
        let bytes = color_layout(resource_format, view_format)?;
        Some(Self { width: desc.Width as u32, height: desc.Height, resource_format, view_format, bytes })
    }

    pub(crate) fn is_base(self) -> bool {
        matches!(self.view_format, 28 | 29)
    }

    pub(crate) fn formats(self) -> (i32, i32) {
        (self.resource_format, self.view_format)
    }

    fn metadata(self, filename: &str) -> String {
        format!(
            r#"{{"file":"{filename}","width":{},"height":{},"resource_format":{},"view_format":{},"bytes_per_pixel":{}}}"#,
            self.width, self.height, self.resource_format, self.view_format, self.bytes,
        )
    }
}

fn center(sample: u32, source_len: u32, samples: u32) -> u32 {
    (2 * sample + 1) * source_len / (2 * samples)
}

pub(crate) struct Sample {
    surface: Surface,
    buffer: ID3D12Resource,
    row_stride: u32,
    identity: (usize, u64),
}

impl Sample {
    /// The list has the texture in COPY_SOURCE. Transfer one native row per
    /// grid row. The remaining texels are selected after the fence so the GPU
    /// retains original format bits and the capture allocates few MiB.
    pub(crate) fn record(host: &Host, list: &HostList, copy: &HostTexture, surface: Surface) -> Option<Self> {
        let pitch = (surface.width * surface.bytes).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
        let row_stride = pitch.next_multiple_of(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT);
        let buffer = host.read_back_buffer(u64::from(row_stride) * u64::from(GRID[1]))?;
        let src = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: the copy is held by the list, and this descriptor is a borrow.
            pResource: unsafe { std::mem::transmute_copy(&copy.texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        for y in 0..GRID[1] {
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: the result retains the buffer through the list's fence.
                pResource: unsafe { std::mem::transmute_copy(&buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: u64::from(y) * u64::from(row_stride),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(surface.resource_format),
                            Width: surface.width,
                            Height: 1,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            let top = center(y, surface.height, GRID[1]);
            let row = D3D12_BOX { left: 0, top, front: 0, right: surface.width, bottom: top + 1, back: 1 };
            // SAFETY: the list owns both resources through completion. Each
            // native color row fits its separately aligned readback footprint.
            unsafe { list.list.CopyTextureRegion(&dst, 0, 0, 0, &src, Some(&row)); }
        }
        list.keep(&buffer);
        let identity = (copy.texture.as_raw() as usize, copy.serial);
        Some(Self { surface, buffer, row_stride, identity })
    }

    /// Call only once the owning command list's fence completes.
    fn read(&self) -> io::Result<Vec<u8>> {
        let mut data = std::ptr::null_mut();
        // SAFETY: the producer fence is complete, and the range covers all
        // recorded rows of the readback buffer.
        unsafe {
            self.buffer.Map(0, None, Some(&mut data)).map_err(io::Error::other)?;
            if data.is_null() {
                self.buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                return Err(io::Error::other("material readback map is null"));
            }
            let bytes = self.surface.bytes as usize;
            let mut out = Vec::with_capacity((GRID[0] * GRID[1]) as usize * bytes);
            for y in 0..GRID[1] {
                let row = data.cast::<u8>().add((y * self.row_stride) as usize);
                for x in 0..GRID[0] {
                    let column = center(x, self.surface.width, GRID[0]) as usize * bytes;
                    out.extend_from_slice(std::slice::from_raw_parts(row.add(column), bytes));
                }
            }
            self.buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            Ok(out)
        }
    }
}

#[derive(Clone, Copy)]
enum PaintHue {
    Green,
    Red,
}

impl PaintHue {
    fn name(self) -> &'static str {
        match self { Self::Green => "green", Self::Red => "red" }
    }

    fn matches(self, rgba: &[u8]) -> bool {
        let (main, other) = match self {
            Self::Green => (rgba[1], rgba[0].max(rgba[2])),
            Self::Red => (rgba[0], rgba[1].max(rgba[2])),
        };
        main >= 160 && other <= 55 && main - other >= 120
    }
}

struct ColorTarget {
    cell: [u32; 2],
    pixels: usize,
    hue: PaintHue,
}

impl ColorTarget {
    fn native_point(&self, surface: Surface) -> [u32; 2] {
        [center(self.cell[0], surface.width, GRID[0]), center(self.cell[1], surface.height, GRID[1])]
    }

    fn normalized(&self, surface: Surface) -> [u16; 2] {
        let [x, y] = self.native_point(surface);
        [(x * 65535 / (surface.width - 1)) as u16, (y * 65535 / (surface.height - 1)) as u16]
    }
}

fn locate_color(bytes: &[u8]) -> Option<ColorTarget> {
    locate_hue(bytes, PaintHue::Green).or_else(|| locate_hue(bytes, PaintHue::Red))
}

/// Choose a representative texel inside a coherent patch. Weight red patches
/// toward the middle of the view, above the usual player-vehicle position.
fn locate_hue(bytes: &[u8], hue: PaintHue) -> Option<ColorTarget> {
    let [width, height] = GRID.map(|len| len as usize);
    if bytes.len() != width * height * 4 {
        return None;
    }
    let mut unseen: Vec<bool> = bytes.chunks_exact(4).map(|p| hue.matches(p)).collect();
    let mut visited = Vec::new();
    let mut best = None;
    let mut best_score = 0.0;
    for start in 0..unseen.len() {
        if !unseen[start] {
            continue;
        }
        unseen[start] = false;
        visited.clear();
        visited.push(start);
        let mut head = 0;
        let (mut sum_x, mut sum_y) = (0, 0);
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (width, 0, height, 0);
        while let Some(&at) = visited.get(head) {
            head += 1;
            let (x, y) = (at % width, at / width);
            sum_x += x;
            sum_y += y;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
            for neighbor in [
                x.checked_sub(1).map(|x| y * width + x),
                (x + 1 < width).then_some(at + 1),
                y.checked_sub(1).map(|y| y * width + x),
                (y + 1 < height).then_some(at + width),
            ].into_iter().flatten() {
                if unseen[neighbor] {
                    unseen[neighbor] = false;
                    visited.push(neighbor);
                }
            }
        }
        let pixels = visited.len();
        if pixels < 4 || min_x == max_x || min_y == max_y {
            continue;
        }
        let score = match hue {
            PaintHue::Green => pixels as f64,
            PaintHue::Red => {
                let dx = (sum_x / pixels).abs_diff(width / 2) as f64 / width as f64;
                let dy = (sum_y / pixels).abs_diff(height * 2 / 5) as f64 / height as f64;
                pixels as f64 / (1.0 + 64.0 * (dx * dx + dy * dy))
            }
        };
        if score <= best_score { continue; }
        if let Some(&at) = visited.iter().min_by_key(|&&at| {
            let dx = (at % width).abs_diff(sum_x / pixels);
            let dy = (at / width).abs_diff(sum_y / pixels);
            dx * dx + dy * dy
        }) {
            best_score = score;
            best = Some(ColorTarget { cell: [(at % width) as u32, (at / width) as u32], pixels, hue });
        }
    }
    best
}

fn hue_in_region(bytes: &[u8], surface: Surface, bounds: [u32; 4], hue: PaintHue) -> bool {
    let [left, top, width, height] = bounds;
    bytes.chunks_exact(4).enumerate().filter(|&(i, rgba)| {
        let i = i as u32;
        let x = center(i % GRID[0], surface.width, GRID[0]);
        let y = center(i / GRID[0], surface.height, GRID[1]);
        (left..left + width).contains(&x) && (top..top + height).contains(&y) && hue.matches(rgba)
    }).nth(1).is_some()
}

/// Both halves come from the same recorded draw in a single command list.
pub(crate) struct Pending {
    pub request: MaterialRequest,
    pub primary: Sample,
    pub base: Sample,
    pub lit_before: Sample,
    pub output: Arc<HostTexture>,
    pub output_surface: Surface,
    pub viewport: [f32; 4],
    pub scissor: [i32; 4],
    pub record_ms: u64,
}

pub(crate) struct Pair {
    pub request: MaterialRequest,
    pub primary: Sample,
    pub base: Sample,
    pub lit_before: Sample,
    pub lit: Sample,
    pub viewport: [f32; 4],
    pub scissor: [i32; 4],
    pub record_ms: u64,
}

impl Pair {
    pub(crate) fn save(self) {
        let Some(folder) = crate::screenshot::material_directory() else { return };
        if let Err(error) = self.save_to(folder) {
            tracing::warn!(request = self.request.id, %error, "could not save F9 material samples");
            missing(&self.request, "material_save_failed");
        }
    }

    fn save_to(&self, folder: &Path) -> io::Result<()> {
        let pid = std::process::id();
        let MaterialRequest { id, estimated_present, title_frame, roi_center, primary_identity } = self.request;
        let primary = self.primary.read()?;
        let surface = self.primary.surface;
        let mut detected = None;
        let region = super::vehicle_writer::Region::for_request(surface, &self.request).map(|region| region.bounds());
        let locator_status = if roi_center.is_none() {
            let status = if surface.is_base() {
                detected = locate_color(&primary);
                if let Some(target) = detected.as_ref() {
                    if crate::screenshot::material_located(&self.request, target.normalized(surface), self.primary.identity) {
                        "target_armed"
                    } else {
                        "locator_readback_expired"
                    }
                } else {
                    "no_strong_color_region"
                }
            } else {
                "locator_format_unsupported"
            };
            if matches!(status, "no_strong_color_region" | "locator_format_unsupported") {
                missing(&self.request, status);
            }
            Some(status)
        } else {
            None
        };
        let base = self.base.read()?;
        let lit_before = self.lit_before.read()?;
        let lit = self.lit.read()?;
        let (suffix, receipt, roi_status) = if let Some(status) = locator_status {
            ("-locate", "locate", status)
        } else if !crate::screenshot::material_finished(&self.request) {
            ("-late", "late", "target_readback_expired")
        } else {
            let status = match region.filter(|_| surface.is_base()) {
                Some(region) if hue_in_region(&primary, surface, region, PaintHue::Green) => "green_near_target",
                Some(region) if hue_in_region(&primary, surface, region, PaintHue::Red) => "red_near_target",
                Some(_) => "target_moved_or_disappeared",
                None => "target_region_unavailable",
            };
            ("", "pair", status)
        };
        let stem = format!("p{pid}-r{id}{suffix}");
        let primary_file = format!("{stem}-primary.bin");
        let base_file = format!("{stem}-base.bin");
        let lit_before_file = format!("{stem}-lit_before.bin");
        let lit_file = format!("{stem}-lit.bin");
        let locate_target = detected.as_ref().map_or_else(|| "null".into(), |target| {
            format!(r#"{{"grid_cell":{:?},"native_point":{:?},"normalized":{:?},"component_pixels":{},"hue":"{}"}}"#,
                target.cell, target.native_point(surface), target.normalized(surface), target.pixels, target.hue.name())
        });
        let (actual_pointer, actual_serial) = self.primary.identity;
        let roi_center = json_optional(roi_center);
        let roi_native_bounds = json_optional(region);
        let d584_identity_matches_locator = json_optional(primary_identity.map(|identity| identity == self.primary.identity));
        let metadata = format!(
            concat!(
                r#"{{"schema":2,"pid":{pid},"request_id":{id},"estimated_present":{estimated_present},"title_frame":{title_frame},"record_ms":{record_ms},"lighting_shader":"{shader}","source_slot":0,"primary_dword":{primary_dword},"source_dword":{base_dword},"output_rtv":0,"viewport":{viewport:?},"scissor":{scissor:?},"grid":{grid:?},"roi_status":"{roi_status}","roi_center":{roi_center},"roi_native_bounds":{roi_native_bounds},"locate_target":{locate_target},"d584_identity":["{actual_pointer:x}",{actual_serial}],"d584_identity_matches_locator":{d584_identity_matches_locator},"primary":{primary},"base":{base},"lit_before":{lit_before},"lit":{lit}}}"#,
                "\n",
            ),
            pid = pid, id = id, estimated_present = estimated_present, title_frame = title_frame,
            record_ms = self.record_ms, shader = LIGHTING_SHADER, primary_dword = PRIMARY_DWORD, base_dword = BASE_DWORD,
            viewport = self.viewport, scissor = self.scissor, grid = GRID,
            roi_status = roi_status, roi_center = roi_center, roi_native_bounds = roi_native_bounds, locate_target = locate_target,
            actual_pointer = actual_pointer, actual_serial = actual_serial, d584_identity_matches_locator = d584_identity_matches_locator,
            primary = self.primary.surface.metadata(&primary_file), base = self.base.surface.metadata(&base_file),
            lit_before = self.lit_before.surface.metadata(&lit_before_file), lit = self.lit.surface.metadata(&lit_file),
        );
        std::fs::create_dir_all(folder)?;
        std::fs::write(folder.join(primary_file), primary)?;
        std::fs::write(folder.join(base_file), base)?;
        std::fs::write(folder.join(lit_before_file), lit_before)?;
        std::fs::write(folder.join(lit_file), lit)?;
        let receipt = format!("p{pid}-r{id}-{receipt}");
        let temporary = folder.join(format!("{receipt}.tmp"));
        std::fs::write(&temporary, metadata)?;
        std::fs::rename(temporary, folder.join(format!("{receipt}.json")))?;
        tracing::info!(target: "victory_gpu::host", request = id, estimated_present, title_frame, roi_status, "F9 material samples saved");
        Ok(())
    }
}

fn json_optional<T: std::fmt::Debug>(value: Option<T>) -> String {
    value.map_or_else(|| "null".into(), |value| format!("{value:?}"))
}

/// A request claimed by an eligible draw did not produce four readbacks.
pub(crate) fn missing(request: &MaterialRequest, status: &'static str) {
    if !crate::screenshot::material_finished(request) {
        return;
    }
    super::vehicle_writer::expire(request.id);
    let Some(folder) = crate::screenshot::material_directory() else { return };
    let pid = std::process::id();
    let MaterialRequest { id, estimated_present, title_frame, .. } = *request;
    let stem = format!("p{pid}-r{id}-capture");
    let data = format!(
        "{{\"schema\":2,\"pid\":{pid},\"request_id\":{id},\"estimated_present\":{estimated_present},\"title_frame\":{title_frame},\"status\":\"{status}\"}}\n",
    );
    let temporary = folder.join(format!("{stem}.tmp"));
    let result = std::fs::create_dir_all(folder)
        .and_then(|()| std::fs::write(&temporary, data))
        .and_then(|()| std::fs::rename(temporary, folder.join(format!("{stem}.json"))));
    if let Err(error) = result {
        tracing::warn!(request = id, %error, "could not write F9 material capture status");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f9_grid_uses_center_of_each_native_cell() {
        assert_eq!(center(0, 2560, GRID[0]), 4);
        assert_eq!(center(319, 2560, GRID[0]), 2556);
        assert_eq!(center(0, 1440, GRID[1]), 4);
        assert_eq!(center(179, 1440, GRID[1]), 1436);
    }

    #[test]
    fn f9_only_reads_compatible_color_views() {
        assert_eq!(color_layout(27, 29), Some(4));
        assert_eq!(color_layout(9, 10), Some(8));
        assert_eq!(color_layout(28, 10), None);
        assert_eq!(color_layout(40, 41), None);
        assert_eq!(color_layout(71, 71), None);
    }

    #[test]
    fn f9_locates_a_coherent_patch_and_detects_when_it_leaves_the_roi() {
        let [width, height] = GRID;
        let surface = Surface { width, height, resource_format: 28, view_format: 28, bytes: 4 };
        let mut bytes = vec![0; (width * height * 4) as usize];
        bytes[..4].copy_from_slice(&[0, 254, 0, 255]);
        assert!(locate_color(&bytes).is_none());
        for y in 45..48 {
            for x in 210..213 {
                let offset = ((y * width + x) * 4) as usize;
                bytes[offset..offset + 4].copy_from_slice(&[0, 254, 0, 255]);
            }
        }
        let target = locate_color(&bytes).expect("a connected green patch");
        assert_eq!(target.cell, [211, 46]);
        assert_eq!(target.hue.name(), "green");
        assert!(hue_in_region(&bytes, surface, [209, 44, 5, 5], PaintHue::Green));
        assert!(!hue_in_region(&bytes, surface, [0, 0, 100, 100], PaintHue::Green));
        for pixel in bytes.chunks_exact_mut(4) { pixel.swap(0, 1); }
        let target = locate_color(&bytes).expect("a connected red patch");
        assert_eq!(target.hue.name(), "red");
        assert_eq!(target.cell, [211, 46]);
        assert!(hue_in_region(&bytes, surface, [209, 44, 5, 5], PaintHue::Red));
    }
}
