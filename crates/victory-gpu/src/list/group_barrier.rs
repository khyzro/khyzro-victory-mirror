//! Stage-scoped global barriers for the shader-only part of the title's barrier ABI.
//!
//! Adapted from ReVIctory's precise barriers. Host textures still use legacy
//! state transitions, so only texture groups with no layout change qualify.
//! The global barrier handles aliases without passing title resources to D3D12.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::host::HostList;

const UAV: u32 = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32;
const SHADER_ACCESS: u32 = UAV
    | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 as u32
    | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0 as u32;
const SHADER_SYNC: u32 = D3D12_BARRIER_SYNC_ALL_SHADING.0 as u32
    | D3D12_BARRIER_SYNC_VERTEX_SHADING.0 as u32
    | D3D12_BARRIER_SYNC_NON_PIXEL_SHADING.0 as u32
    | D3D12_BARRIER_SYNC_PIXEL_SHADING.0 as u32
    | D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32;

#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    items: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Scopes {
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
}

impl Scopes {
    fn include(&mut self, s: Self) -> Option<()> {
        if s.sync_before == 0
            || s.sync_after == 0
            || (s.sync_before | s.sync_after) & !SHADER_SYNC != 0
            || s.access_before == 0
            || s.access_after == 0
            || (s.access_before | s.access_after) & !SHADER_ACCESS != 0
        {
            return None;
        }
        self.sync_before |= s.sync_before;
        self.sync_after |= s.sync_after;
        self.access_before |= s.access_before;
        self.access_after |= s.access_after;
        Some(())
    }

    fn native(self) -> Option<D3D12_GLOBAL_BARRIER> {
        if (self.access_before | self.access_after) & UAV == 0 {
            return None;
        }
        let mut after = self.sync_after;
        if after
            & (D3D12_BARRIER_SYNC_VERTEX_SHADING.0 | D3D12_BARRIER_SYNC_NON_PIXEL_SHADING.0) as u32
            != 0
        {
            // Host expansion and argument preparation can consume shader
            // resources before the graphics stage.
            after |= D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32;
        }
        Some(D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC(self.sync_before as i32),
            SyncAfter: D3D12_BARRIER_SYNC(after as i32),
            AccessBefore: D3D12_BARRIER_ACCESS(self.access_before as i32),
            AccessAfter: D3D12_BARRIER_ACCESS(self.access_after as i32),
        })
    }
}

/// Decode only shader barriers. Copies, split barriers, layout transitions,
/// and unknown requests retain the established barrier for the whole call.
///
/// # Safety
/// `groups` and its item arrays must be readable for the title's ABI counts.
unsafe fn decode(count: u32, groups: *const u8) -> Option<D3D12_GLOBAL_BARRIER> {
    if groups.is_null() || count > 64 {
        return None;
    }
    let mut combined = Scopes::default();
    for i in 0..count as usize {
        // SAFETY: this index is inside the supplied group array.
        let group = unsafe { groups.cast::<Group>().add(i).read_unaligned() };
        let stride = match group.kind {
            0 => 16,
            1 => 64,
            2 => 40,
            _ => return None,
        };
        if group.count > 4096 || (group.count != 0 && group.items.is_null()) {
            return None;
        }
        for j in 0..group.count as usize {
            // SAFETY: the title provides this record. All kinds start with Scopes.
            let item = unsafe { group.items.add(j * stride) };
            if group.kind == 1 {
                // SAFETY: the texture ABI has two layout words and a flags word.
                let word = |offset| unsafe { item.add(offset).cast::<u32>().read_unaligned() };
                if word(16) != word(20) || word(56) != 0 {
                    return None;
                }
            }
            // SAFETY: every record contains the four scope words.
            combined.include(unsafe { item.cast::<Scopes>().read_unaligned() })?;
        }
    }
    combined.native()
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_PRECISE_BARRIERS").is_some_and(|v| v == "1"))
}

static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// # Safety
/// The list is open and `groups` obeys `decode`'s contract.
pub(super) unsafe fn record(list: &HostList, count: u32, groups: *const u8) -> bool {
    if !enabled() {
        return false;
    }
    let native = crate::host::host()
        .filter(|host| crate::host::enhanced_barriers(host))
        // SAFETY: as required by the caller.
        .and_then(|_| unsafe { decode(count, groups) })
        .and_then(|barrier| {
            Some((
                barrier,
                list.list.cast::<ID3D12GraphicsCommandList7>().ok()?,
            ))
        });
    let Some((barrier, native)) = native else {
        COUNTS[0].fetch_add(1, Relaxed);
        return false;
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 {
            pGlobalBarriers: &barrier,
        },
    };
    // SAFETY: the list is open and the barrier is valid for this call.
    list.clock_compatibility("title-barrier-group", || unsafe {
        native.Barrier(&[group])
    });
    COUNTS[1].fetch_add(1, Relaxed);
    true
}

pub(crate) fn line(frames: f64) {
    if enabled() {
        let [legacy, precise] = COUNTS
            .each_ref()
            .map(|v| v.swap(0, Relaxed) as f64 / frames);
        tracing::info!(
            target: "victory_gpu::host",
            "title barrier calls per frame (VICTORY_PRECISE_BARRIERS): {precise:.1} scoped, {legacy:.1} legacy"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPUTE_TO_PIXEL: Scopes = Scopes {
        sync_before: D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32,
        sync_after: D3D12_BARRIER_SYNC_PIXEL_SHADING.0 as u32,
        access_before: UAV,
        access_after: D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 as u32,
    };

    fn plan(items: &[Scopes]) -> Option<D3D12_GLOBAL_BARRIER> {
        let group = Group {
            kind: 0,
            count: items.len() as u32,
            items: items.as_ptr().cast(),
        };
        // SAFETY: the group points to `items` for its full length.
        unsafe { decode(1, (&raw const group).cast()) }
    }

    #[test]
    fn joins_shader_scopes_without_waiting_other_stages() {
        let second = Scopes {
            access_after: UAV,
            ..COMPUTE_TO_PIXEL
        };
        let barrier = plan(&[COMPUTE_TO_PIXEL, second]).unwrap();
        assert_eq!(barrier.SyncBefore, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        assert_eq!(barrier.SyncAfter, D3D12_BARRIER_SYNC_PIXEL_SHADING);
        assert_eq!(barrier.AccessBefore, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS);
        assert_eq!(
            barrier.AccessAfter.0,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 | UAV as i32
        );
    }

    #[test]
    fn keeps_the_legacy_barrier_for_mixed_access() {
        let render_target = Scopes {
            sync_before: D3D12_BARRIER_SYNC_RENDER_TARGET.0 as u32,
            access_before: D3D12_BARRIER_ACCESS_RENDER_TARGET.0 as u32,
            ..COMPUTE_TO_PIXEL
        };
        assert!(plan(&[COMPUTE_TO_PIXEL, render_target]).is_none());
    }

    #[test]
    fn keeps_the_legacy_barrier_for_texture_layout_change() {
        #[repr(C)]
        struct Texture {
            scopes: Scopes,
            layout_words: [u32; 12],
        }
        let mut item = Texture {
            scopes: COMPUTE_TO_PIXEL,
            layout_words: [0; 12],
        };
        let group = Group {
            kind: 1,
            count: 1,
            items: (&raw const item).cast(),
        };
        let groups = (&raw const group).cast();
        // SAFETY: the texture record has the 64-byte title layout.
        assert!(unsafe { decode(1, groups) }.is_some());
        item.layout_words[1] = 5;
        std::hint::black_box(&item);
        // SAFETY: the same live texture now asks for a layout change.
        assert!(unsafe { decode(1, groups) }.is_none());
    }
}
