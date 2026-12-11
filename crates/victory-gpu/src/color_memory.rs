//! The external color network's committed work buffer on systems with
//! CPU-mappable local VRAM. A single D3D resource backs both addresses.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

pub(crate) const WIDTH: u64 = 0x1412200;
static CPU: AtomicUsize = AtomicUsize::new(0);
static RESOURCE: Mutex<Option<ID3D12Resource>> = Mutex::new(None);

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_COLOR_GPU_MEMORY"))
}

/// Called only inside the committed resource's original allocator callback.
/// Requests handled by the game's own allocator retain that storage.
pub fn allocate(size: usize, alignment: usize, attributes: u64) -> Option<*mut std::ffi::c_void> {
    if !enabled() || !crate::resource::allocating_color_buffer(size, attributes) {
        return None;
    }
    let mut owner = RESOURCE.lock().unwrap_or_else(|e| e.into_inner());
    if owner.is_some() {
        return None;
    }
    let host = crate::host::host()?;
    if host.video_memory().is_some_and(|[budget, used, ..]| {
        used.saturating_add(size as u64) > budget.saturating_mul(97) / 100
    }) {
        return None;
    }
    let (resource, ptr) = host.mapped_card_buffer(size as u64, true)?;
    if ptr.is_null() || !ptr.addr().is_multiple_of(alignment) {
        return None;
    }
    *owner = Some(resource);
    crate::title_memory_allocated(ptr.addr(), size);
    CPU.store(ptr.addr(), Ordering::Release);
    tracing::info!(target: "victory_gpu::host", "CPU-visible local color buffer {:#x}+{size:#x}", ptr.addr());
    Some(ptr.cast())
}

pub(crate) fn binding(start: u64, len: u64) -> Option<ID3D12Resource> {
    if len != WIDTH || CPU.load(Ordering::Acquire) != start as usize {
        return None;
    }
    let owner = RESOURCE.lock().unwrap_or_else(|e| e.into_inner());
    if CPU.load(Ordering::Relaxed) != start as usize {
        return None;
    }
    owner.clone()
}

pub fn free(at: usize) -> bool {
    if at == 0 || CPU.load(Ordering::Acquire) != at {
        return false;
    }
    let mut owner = RESOURCE.lock().unwrap_or_else(|e| e.into_inner());
    if CPU.load(Ordering::Relaxed) != at {
        return false;
    }
    CPU.store(0, Ordering::Release);
    let resource = owner.take();
    drop(owner);
    crate::title_memory_freed(at, WIDTH.next_multiple_of(64 << 10) as usize);
    drop(resource);
    true
}
