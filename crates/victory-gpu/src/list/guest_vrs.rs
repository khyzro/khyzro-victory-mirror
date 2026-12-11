//! Observe the newer Scarlett VRS ABI without enabling an unproved mask.

use super::host_list;
use crate::object::This;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UINT;
use windows::core::Interface;

pub(super) fn enabled() -> bool {
    static REQUESTED: OnceLock<bool> = OnceLock::new();
    *REQUESTED.get_or_init(|| {
        crate::switch::on("VICTORY_NATIVE60_GUEST_VRS")
            && victory_core::env::var("VICTORY_RENDER_SCALE")
                .is_ok_and(|scale| scale.trim().parse::<f32>() == Ok(1.0))
            && victory_core::env::var("VICTORY_OUTPUT")
                .is_ok_and(|output| output.trim().eq_ignore_ascii_case("2560x1440"))
    }) && victory_core::config::native_1440p60_defaults()
        && !crate::memory::rt_enabled()
}

// The guest state flush passes a stack pair in R8. Copy the pair now, not
// when a thin-list worker eventually translates the command.
pub(super) fn copy_combiners(combiners: *const u32) -> u64 {
    let mut bytes = [0; 8];
    if !combiners.is_null() && !crate::host::read_into(combiners.cast(), &mut bytes) {
        return u64::MAX;
    }
    u64::from_le_bytes(bytes)
}

// Capture values while the title owns the argument. No guest pointer is
// followed later and an observation never creates or retains a host image.
pub(super) fn image_words(resource: This) -> [u64; 6] {
    let mut words = [resource as u64, 0, 0, 0, 0, 0];
    if !resource.is_null()
        && crate::resource::is_resource(resource)
        && let Some(copy) = crate::resource::made_copy(resource)
    {
        // SAFETY: `copy` holds the live host texture for this query.
        let d = unsafe { copy.texture.GetDesc() };
        let allowed =
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
        let shape = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
            && d.Format == DXGI_FORMAT_R8_UINT
            && d.DepthOrArraySize == 1
            && d.MipLevels == 1
            && d.SampleDesc.Count == 1
            && d.SampleDesc.Quality == 0
            && d.Layout == D3D12_TEXTURE_LAYOUT_UNKNOWN
            && d.Flags.0 & !allowed.0 == 0
            && copy.tiled.is_none()
            && copy.base == 0;
        words = [
            words[0],
            copy.serial,
            d.Width,
            u64::from(d.Height),
            d.Format.0 as u64,
            u64::from(shape),
        ];
    }
    words
}

pub(super) extern "system" fn rate(this: This, rate: u32, combiners: *const u32) {
    if enabled() {
        record_rate(this, rate, copy_combiners(combiners));
    }
}

pub(super) extern "system" fn image(this: This, resource: This) {
    if enabled() {
        let [resource, serial, width, height, format, shape] = image_words(resource);
        record_image(this, resource, serial, width, height, format, shape);
    }
}

pub(super) extern "system" fn record_rate(this: This, rate: u32, combiners: u64) {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let calls = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    let first = combiners as u32;
    let second = (combiners >> 32) as u32;
    let base_valid = matches!(rate, 0 | 1 | 4 | 5 | 6 | 9 | 10) && first <= 4 && second <= 4;
    let tile = keep_fine(this);
    if calls <= 12 || calls.is_power_of_two() {
        tracing::info!(target: "victory_gpu::guest_vrs", calls, frame = crate::frame::current(),
            list = this as usize, rate, first, second, base_valid, tile, "guest VRS rate request");
    }
}

pub(super) extern "system" fn record_image(
    this: This,
    resource: u64,
    serial: u64,
    width: u64,
    height: u64,
    format: u64,
    shape: u64,
) {
    static EMPTY: AtomicU64 = AtomicU64::new(0);
    static NAMED: AtomicU64 = AtomicU64::new(0);
    let count = if resource == 0 { &EMPTY } else { &NAMED };
    let calls = count.fetch_add(1, Ordering::Relaxed) + 1;
    let tile = keep_fine(this);
    if calls <= 12 || calls.is_power_of_two() {
        // Shape is useful for finding a producer, never a proof of its
        // writes, freshness, texture state, or treatment of geometry edges.
        let exact_size = match tile {
            8 => width == 320 && height == 180,
            16 => width == 160 && height == 90,
            _ => false,
        };
        tracing::info!(target: "victory_gpu::guest_vrs", calls, frame = crate::frame::current(),
            list = this as usize, resource, serial, width, height, format, shape = shape != 0,
            tile, exact_size, "guest VRS image request kept at 1x1");
    }
}

/// Both setters currently leave the host's default dynamic state intact.
/// No actual mask consumer exists until producer and edge coverage are proven.
fn keep_fine(this: This) -> u32 {
    static TILE: OnceLock<u32> = OnceLock::new();
    let Some(list) = host_list(this) else {
        return 0;
    };
    let tile = *TILE.get_or_init(|| {
        let Some(host) = crate::host::host() else {
            return 0;
        };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        // SAFETY: the feature record and its exact writable size are supplied.
        if unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS6,
                std::ptr::from_mut(&mut options).cast(),
                std::mem::size_of_val(&options) as u32,
            )
        }
        .is_err()
            || options.VariableShadingRateTier != D3D12_VARIABLE_SHADING_RATE_TIER_2
        {
            return 0;
        }
        options.ShadingRateImageTileSize
    });
    if matches!(tile, 8 | 16)
        && !list.list.compute()
        && let Ok(host) = list.list.quiet().cast::<ID3D12GraphicsCommandList5>()
        && unsafe { host.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT
    {
        // SAFETY: a recording DIRECT list on an adapter with Tier 2 support.
        let combiners = [D3D12_SHADING_RATE_COMBINER_PASSTHROUGH; 2];
        unsafe {
            host.RSSetShadingRate(D3D12_SHADING_RATE_1X1, Some(combiners.as_ptr()));
            host.RSSetShadingRateImage(None::<&ID3D12Resource>);
        }
        static NOTED: std::sync::Once = std::sync::Once::new();
        NOTED.call_once(|| tracing::info!(target: "victory_gpu::guest_vrs", tile, "guest VRS List5 fine state recorded"));
    }
    tile
}
