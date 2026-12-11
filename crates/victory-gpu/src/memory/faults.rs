//! Fence-owned reports for the RT by-address fault UAV.
//!
//! Every translated host list names its own slice. The CPU collects a
//! completed list's words without accessing slices that are still in flight.

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

use victory_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

const BYTES: usize = MEMORY_FAULTS as usize * size_of::<u32>();
const SLOTS: usize = 256;

struct Pool {
    _buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
    free: Mutex<Vec<usize>>,
}

static POOL: OnceLock<Option<Pool>> = OnceLock::new();
static COMPLETED: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        super::rt_enabled()
            && !crate::host::native_q2()
            && crate::switch::on("VICTORY_BVH_FAULT_FENCED")
    })
}

impl Pool {
    fn new() -> Option<Self> {
        let (buffer, data) = crate::host::host()?.later_shared_buffer((BYTES * SLOTS) as u64)?;
        crate::host::name(&buffer, || "RT fault report slices".into());
        // SAFETY: a live D3D12 buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        tracing::info!(
            slots = SLOTS,
            bytes = BYTES,
            "fence-owned RT fault pool ready"
        );
        Some(Self {
            _buffer: buffer,
            data: data as usize,
            gpu,
            free: Mutex::new((0..SLOTS).rev().collect()),
        })
    }

    fn take(&'static self) -> Option<Slot> {
        let index = self.free.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
        let offset = index * BYTES;
        Some(Slot {
            data: self.data + offset,
            gpu: self.gpu + offset as u64,
            recycling: Some((self, index)),
            _overflow: None,
        })
    }
}

/// One recording owns this UAV range until its last submitted use lands.
pub(crate) struct Slot {
    data: usize,
    pub(crate) gpu: u64,
    recycling: Option<(&'static Pool, usize)>,
    _overflow: Option<ID3D12Resource>,
}

impl Slot {
    pub(crate) fn new() -> Option<Self> {
        let pool = POOL.get_or_init(Pool::new).as_ref();
        let slot = if let Some(slot) = pool.and_then(Pool::take) {
            slot
        } else {
            let (buffer, data) = crate::host::host()?.later_shared_buffer(BYTES as u64)?;
            // SAFETY: a live D3D12 buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            crate::host::name(&buffer, || "RT fault report overflow".into());
            static REPORTED: std::sync::Once = std::sync::Once::new();
            REPORTED
                .call_once(|| tracing::warn!("fence-owned RT fault pool used an overflow buffer"));
            Self {
                data: data as usize,
                gpu,
                recycling: None,
                _overflow: Some(buffer),
            }
        };
        // SAFETY: this exclusive slice was returned by the last owner after
        // its GPU use, or has never been used. This list is still recording.
        unsafe { (slot.data as *mut u8).write_bytes(0, BYTES) };
        Some(slot)
    }

    /// Consumes the recording's private report only after its fence completed.
    pub(crate) unsafe fn land(self) {
        let _scan = crate::timeline::span("BVH: completed fault report scan");
        // SAFETY: the exact flight fence completed. No other list writes
        // these bytes, and self keeps ownership until the scan is done.
        let words =
            unsafe { std::slice::from_raw_parts(self.data as *const u32, MEMORY_FAULTS as usize) };
        let mut pages = valid(words).peekable();
        if pages.peek().is_some() {
            COMPLETED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend(pages);
        }
    }

    /// A fence failure must never make a potentially written slot rentable.
    pub(crate) fn quarantine(self) {
        tracing::error!("RT fault report quarantined after an unconfirmed GPU submission");
        std::mem::forget(self);
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some((pool, index)) = self.recycling {
            pool.free
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(index);
        }
    }
}

fn valid(words: &[u32]) -> impl Iterator<Item = u64> + '_ {
    words[1..].iter().filter_map(|&page| {
        (0x1_0000..MEMORY_PAGES - 1)
            .contains(&page)
            .then_some(u64::from(page))
    })
}

/// Pending reports already completed before this frame's first BVH work.
pub(super) fn take() -> Vec<u64> {
    std::mem::take(&mut *COMPLETED.lock().unwrap_or_else(|e| e.into_inner()))
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenced_fault_report_excludes_sentinel_zero_and_out_of_range() {
        let words = [
            0x1_0005,
            0,
            0x1_0000,
            MEMORY_PAGES - 1,
            0x1_0002,
            0x1_0000,
            u32::MAX,
        ];
        let report: BTreeSet<_> = valid(&words).collect();
        assert_eq!(report.into_iter().collect::<Vec<_>>(), [0x1_0000, 0x1_0002]);
    }
}
