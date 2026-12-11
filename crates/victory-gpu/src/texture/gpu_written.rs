//! Preserve GPU copy results when lists are recorded and submitted in a different
//! order. Subresource tracking follows lobomfz/VIctory-xmem #47 (GPL-3.0-or-later).
//! This renderer records uploads in the main list, so their existing positions
//! use list-owned predicates filled when that list is prepared for submission.
use crate::host::HostList;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use windows::Win32::Graphics::Direct3D12::*;

pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_KEEP_GPU_WRITTEN").is_some_and(|v| v == "1"))
}

pub(crate) fn skip_written_staging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| enabled() && crate::switch::on("VICTORY_SKIP_WRITTEN_STAGING"))
}

pub(crate) struct GpuWritten {
    recorded: AtomicU64,
    submitted: AtomicU64,
    reshown: AtomicBool,
    whole_from: AtomicU32,
    levels: u32,
    layers: u32,
}

impl GpuWritten {
    /// Disabled experiments must not allocate tracking state or query the GPU resource.
    pub(crate) fn for_texture(texture: &ID3D12Resource) -> Option<Arc<Self>> {
        if !enabled() {
            return None;
        }
        // SAFETY: the caller retains this live texture while reading its description.
        Some(Arc::new(Self::of(&unsafe { texture.GetDesc() })))
    }

    pub(crate) fn of(desc: &D3D12_RESOURCE_DESC) -> Self {
        let levels = u32::from(desc.MipLevels).max(1);
        Self {
            recorded: AtomicU64::new(0),
            submitted: AtomicU64::new(0),
            reshown: AtomicBool::new(false),
            whole_from: AtomicU32::new(levels),
            levels,
            layers: if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
                1
            } else {
                u32::from(desc.DepthOrArraySize).max(1)
            },
        }
    }

    fn all(&self) -> u64 {
        let count = self.levels * self.layers;
        if count <= 64 {
            low_bits(count as usize)
        } else {
            0
        }
    }

    pub(super) fn record(&self, sub: Option<u32>) -> u64 {
        let all = self.all();
        let bits = match sub {
            None => all,
            Some(sub) if sub < self.levels * self.layers => {
                all & 1u64.checked_shl(sub).unwrap_or(0)
            }
            Some(_) => 0,
        };
        let now = self.recorded.fetch_or(bits, Ordering::Relaxed) | bits;
        if bits != 0 {
            let mut first = self.levels;
            while first > 0
                && (0..self.layers).all(|a| now & (1 << (a * self.levels + first - 1)) != 0)
            {
                first -= 1;
            }
            self.whole_from.fetch_min(first, Ordering::Relaxed);
        }
        bits
    }

    pub(crate) fn submit(&self, bits: u64) {
        self.submitted.fetch_or(bits, Ordering::Relaxed);
    }

    fn submitted_of(&self, first: u32, count: usize) -> u64 {
        self.submitted
            .load(Ordering::Relaxed)
            .checked_shr(first)
            .unwrap_or(0)
            & low_bits(count)
    }

    /// Full coverage of the upload by submitted or strictly earlier lists.
    fn covers_upload(&self, first: u32, count: usize, earlier: u64) -> bool {
        if !(1..=64).contains(&count) {
            return false;
        }
        let mask = low_bits(count);
        let earlier = earlier.checked_shr(first).unwrap_or(0) & mask;
        (self.submitted_of(first, count) | earlier) == mask
    }

    pub(super) fn submitted_copy(&self, sub: Option<u32>) -> bool {
        let bits = self.submitted.load(Ordering::Relaxed);
        sub.map_or(bits != 0, |index| bits.checked_shr(index).unwrap_or(0) & 1 != 0)
    }

    pub(super) fn reshow_after_submission(&self, address: u64) {
        if !self.reshown.swap(true, Ordering::Relaxed) {
            crate::descriptor::host::levels_changed_after(address);
        }
    }

    pub(super) fn title_levels_left(&self, first: u32) -> bool {
        let first = first.min(self.levels - 1);
        self.recorded.load(Ordering::Relaxed) != 0
            && (self.whole_from.load(Ordering::Relaxed) > first
                || (0..self.layers).any(|a| {
                    self.submitted_of(a * self.levels + first, (self.levels - first) as usize)
                        != low_bits((self.levels - first) as usize)
                }))
    }
}

fn low_bits(count: usize) -> u64 {
    if count >= 64 {
        u64::MAX
    } else {
        (1u64 << count) - 1
    }
}

pub(super) fn publish_copy(list: &HostList, written: &Arc<GpuWritten>, sub: Option<u32>) {
    if !enabled() {
        return;
    }
    let bits = written.record(sub);
    if bits != 0 {
        list.defer_texture_write(written.clone(), bits);
    }
}

/// The predicate allocation belongs to the recording until its GPU fence and
/// reset, as do the list's existing per-recording scratch and upload buffers.
pub(crate) struct UploadGuard {
    buffer: ID3D12Resource,
    offset: u64,
    skipped: Arc<AtomicU64>,
    written: Arc<GpuWritten>,
    first: u32,
    parts: usize,
}

impl UploadGuard {
    pub(super) fn new(
        list: &HostList,
        written: &Arc<GpuWritten>,
        first: u32,
        parts: usize,
    ) -> Option<Self> {
        if !enabled() || written.all() == 0 || parts == 0 {
            return None;
        }
        let (buffer, gpu, data) = list.scratch_held(parts as u64 * 8).unwrap_or_else(|| {
            crate::host::fail(format_args!("no list memory for texture upload predicates"))
        });
        // SAFETY: list-owned mapped upload bytes, initialized before submission.
        unsafe {
            std::ptr::write_bytes(data, 0, parts * 8);
        }
        let offset = gpu - unsafe { buffer.GetGPUVirtualAddress() };
        let skipped = Arc::new(AtomicU64::new(0));
        let result = Self {
            buffer,
            offset,
            skipped: skipped.clone(),
            written: written.clone(),
            first,
            parts,
        };
        let written = written.clone();
        let destination = data as usize;
        list.defer_host(move || {
            let bits = written.submitted_of(first, parts);
            skipped.store(bits, Ordering::Relaxed);
            // SetPredication skips the copy when its selected 64-bit word is
            // nonzero. Only preceding copies in submission order set a bit.
            for i in 0..parts {
                let skip = u64::from(i < 64 && bits & (1 << i) != 0);
                // SAFETY: these scratch bytes are owned by this recording.
                unsafe {
                    (destination as *mut u64).add(i).write(skip);
                }
            }
            if bits != 0 {
                static COUNT: AtomicU64 = AtomicU64::new(0);
                let n = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 40 || n.is_multiple_of(1000) {
                    tracing::info!(
                        target: "victory_gpu::host", uploads = n, first,
                        skipped = bits.count_ones(), parts,
                        "texture upload preserves subresources written by earlier GPU copies"
                    );
                }
            }
        });
        Some(result)
    }

    pub(super) fn bind(&self, list: &HostList, part: usize) {
        // SAFETY: offset is eight-byte aligned; GENERIC_READ includes PREDICATION.
        unsafe {
            list.list.SetPredication(
                &self.buffer,
                self.offset + part as u64 * 8,
                D3D12_PREDICATION_OP_NOT_EQUAL_ZERO,
            );
        }
    }

    pub(super) fn clear(list: &HostList) {
        // SAFETY: only the upload copies above used our private predicate.
        unsafe {
            list.list
                .SetPredication(None::<&ID3D12Resource>, 0, D3D12_PREDICATION_OP_EQUAL_ZERO);
        }
    }

    pub(crate) fn uploaded_any(&self) -> bool {
        self.skipped.load(Ordering::Relaxed) != low_bits(self.parts)
    }

    pub(crate) fn needs_staging(&self, earlier: &crate::host::ByCopy<u64>) -> bool {
        let key = Arc::as_ptr(&self.written) as usize;
        let earlier = earlier.get(&key).copied().unwrap_or(0);
        !self.written.covers_upload(self.first, self.parts, earlier)
    }

    pub(super) fn untouched(&self) -> bool {
        self.skipped.load(Ordering::Relaxed) == 0
    }
}

#[cfg(test)]
mod tests;
