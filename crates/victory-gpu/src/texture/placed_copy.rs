//! Mirror GPU copies to existing views of the same compressed guest memory.
//! Adapted from VIctory-xmem #67 (GPL-3.0-or-later).

use super::*;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::core::Interface;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLACED_COPIED") && gpu_written::enabled())
}

// Each transfer ends in COMMON and runs on the host graphics queue. Replaced
// buffers remain alive through any outstanding recordings that hold them.
static SCRATCH: Mutex<Option<(u64, ID3D12Resource)>> = Mutex::new(None);

fn scratch(host: &crate::host::Host, bytes: u64) -> Option<ID3D12Resource> {
    let mut current = SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((capacity, buffer)) = &*current
        && *capacity >= bytes
    {
        return Some(buffer.clone());
    }
    let capacity = bytes.checked_next_power_of_two()?;
    let buffer = host.uav_buffer(capacity)?;
    *current = Some((capacity, buffer.clone()));
    Some(buffer)
}

fn subresource(texture: &ID3D12Resource, index: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the list retains the texture and the location borrows it.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    }
}

fn placed(
    buffer: &ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the list retains the buffer and the location borrows it.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: footprint,
        },
    }
}

fn footprint(
    host: &crate::host::Host,
    desc: &D3D12_RESOURCE_DESC,
    index: u32,
) -> (D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u64) {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut bytes = 0;
    // SAFETY: one valid subresource and space for one footprint.
    unsafe {
        host.device.GetCopyableFootprints(
            desc,
            index,
            1,
            0,
            Some(&mut footprint),
            None,
            None,
            Some(&mut bytes),
        );
    }
    (footprint, bytes)
}

/// Same-kind BC copies use texel coordinates on both sides. Casts between
/// compressed and uncompressed footprints may use different units.
pub(crate) fn destination_region(
    origin_format: u32,
    destination_format: u32,
    extent: [u32; 3],
    bounds: Option<D3D12_BOX>,
    [x, y, z]: [u32; 3],
) -> Option<D3D12_BOX> {
    let element = crate::resource::element(origin_format);
    if !matches!(element, Some((_, 4))) || element != crate::resource::element(destination_format) {
        return None;
    }
    let [width, height, depth] = extent;
    let b = bounds.unwrap_or(D3D12_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: width,
        bottom: height,
        back: depth,
    });
    if b.right > width || b.bottom > height || b.back > depth {
        return None;
    }
    Some(D3D12_BOX {
        left: x,
        top: y,
        front: z,
        right: x.checked_add(b.right.checked_sub(b.left)?)?,
        bottom: y.checked_add(b.bottom.checked_sub(b.top)?)?,
        back: z.checked_add(b.back.checked_sub(b.front)?)?,
    })
}

/// Called only after the title copy was recorded. An optional box specifies
/// destination texel coordinates within one mip. Whole resource copies use
/// no box.
pub(crate) fn after_write(
    list: &HostList,
    source: This,
    destination: &ID3D12Resource,
    region: Option<(u32, D3D12_BOX)>,
) {
    if !enabled() {
        return;
    }
    let views = crate::resource::placed_copy_views(source);
    if views.is_empty() {
        return;
    }
    let (Some(host), Some(written)) = (host(), crate::resource::made_copy(source)) else {
        return;
    };
    if written.base != 0 || written.texture.as_raw() != destination.as_raw() {
        return;
    }
    // SAFETY: the host copy is retained by the list.
    let a = unsafe { written.texture.GetDesc() };
    let levels = u32::from(a.MipLevels);
    let layers = u32::from(a.DepthOrArraySize);
    let sub = region.map(|(index, _)| index);
    if levels == 0 || sub.is_some_and(|index| index >= levels * layers) {
        return;
    }
    let mut copied = 0;
    for view in views {
        crate::resource::want_level(view, 0);
        let Some(sampled) = crate::resource::host_copy(view) else {
            continue;
        };
        let Some(tracker) = &sampled.gpu_written else {
            continue;
        };
        if sampled.base != 0 || sampled.texture.as_raw() == destination.as_raw() {
            continue;
        }
        // SAFETY: sampled holds the live resource through the calls.
        let b = unsafe { sampled.texture.GetDesc() };
        let view_levels = u32::from(b.MipLevels);
        if !(1..=levels).contains(&view_levels)
            || u32::from(b.DepthOrArraySize) != layers
            || b.Width != a.Width
            || b.Height != a.Height
            || b.Dimension != a.Dimension
        {
            continue;
        }
        let indices = sub.map_or(0..levels * layers, |index| index..index + 1);
        let mut view_copies = 0;
        for from in indices {
            let level = from % levels;
            if level >= view_levels {
                continue;
            }
            let to = from / levels * view_levels + level;
            let (read, read_bytes) = footprint(host, &a, from);
            let (write, write_bytes) = footprint(host, &b, to);
            let (r, w) = (read.Footprint, write.Footprint);
            if read_bytes == 0
                || read_bytes != write_bytes
                || (r.Width, r.Height, r.Depth, r.RowPitch)
                    != (w.Width, w.Height, w.Depth, w.RowPitch)
            {
                continue;
            }
            let area = if let Some((_, area)) = region {
                let width = (a.Width as u32 >> level).max(1);
                let height = (a.Height >> level).max(1);
                if area.front != 0
                    || area.back != 1
                    || area.left >= area.right
                    || area.top >= area.bottom
                    || area.right > width
                    || area.bottom > height
                    || area.left % 4 != 0
                    || area.top % 4 != 0
                    || (area.right % 4 != 0 && area.right != width)
                    || (area.bottom % 4 != 0 && area.bottom != height)
                {
                    continue;
                }
                (area.left != 0 || area.top != 0 || area.right != width || area.bottom != height)
                    .then_some(area)
            } else {
                None
            };
            let prior_upload = sampled
                .holds
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|(first, _)| *first);
            // A partial copy can't take ownership of a mip if its untouched
            // blocks are still undefined. A submitted write or a complete
            // prior upload of this level is needed.
            if area.is_some()
                && !tracker.submitted_copy(Some(to))
                && !prior_upload.is_some_and(|first| first <= level && sampled.tiled.is_none())
            {
                continue;
            }
            let Some(buffer) = scratch(host, read_bytes) else {
                continue;
            };
            let first_in_list = list.first_use(Arc::as_ptr(&sampled) as usize | 4);
            if first_in_list {
                if crate::pool::on()
                    && sampled.tiled.is_none()
                    && prior_upload.is_none()
                    && !tracker.submitted_copy(None)
                {
                    super::activate_placed(list, &sampled.texture);
                }
                if let Some((address, _)) = crate::resource::texture_memory(view) {
                    let address = address as u64;
                    let tracker = tracker.clone();
                    list.defer_host(move || tracker.reshow_after_submission(address));
                }
            }
            super::card_writes(list, view, &sampled.texture, Some(to));
            list.settle(&written, D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32);
            list.settle(&sampled, D3D12_RESOURCE_STATE_COPY_DEST.0 as u32);
            let (common, src, dst) = (
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            // Use the same rectangle in scratch and the two textures; the
            // rest of the sampled mip is never overwritten.
            let (x, y) = area.map_or((0, 0), |b| (b.left, b.top));
            let bounds = area.as_ref().map(std::ptr::from_ref);
            // SAFETY: both footprints fit the retained buffer. The resources
            // are retained by list state tracking and have the copy states.
            unsafe {
                list.list
                    .ResourceBarrier(&[crate::host::transition(&buffer, common, dst)]);
                list.list.CopyTextureRegion(
                    &placed(&buffer, read),
                    x,
                    y,
                    0,
                    &subresource(destination, from),
                    bounds,
                );
                list.list
                    .ResourceBarrier(&[crate::host::transition(&buffer, dst, src)]);
                list.list.CopyTextureRegion(
                    &subresource(&sampled.texture, to),
                    x,
                    y,
                    0,
                    &placed(&buffer, write),
                    bounds,
                );
                list.list
                    .ResourceBarrier(&[crate::host::transition(&buffer, src, common)]);
            }
            list.keep(&buffer);
            gpu_written::publish_copy(list, tracker, Some(to));
            view_copies += 1;
        }
        if view_copies == 0 {
            continue;
        }
        // Keeping the view prevents the idle sweep from rebuilding it from
        // guest memory. The per-mip tracker still allows untouched mips to
        // upload in order, even on lists recorded before this copy.
        HOST_WRITTEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(view as usize);
        copied += view_copies;
    }
    if copied != 0 {
        list.settle(&written, D3D12_RESOURCE_STATE_COPY_DEST.0 as u32);
        static COPIES: AtomicU64 = AtomicU64::new(0);
        let count = COPIES.fetch_add(1, Relaxed) + 1;
        if count <= 16 || count.is_power_of_two() {
            tracing::info!(target: "victory_gpu::host", count, copied, ?sub, format = a.Format.0,
                "GPU copy mirrored to existing placed texture views");
        }
    }
}
