//! GPU snapshots of arguments on both sides of a measured writer.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::batch;
use crate::host::{HostList, host, transition};

fn first_frame() -> Option<u64> {
    static FIRST: OnceLock<Option<u64>> = OnceLock::new();
    *FIRST.get_or_init(|| {
        victory_core::env::var("VICTORY_BATCH_COMPARE_FRAME")
            .ok()?
            .parse()
            .ok()
    })
}

pub(crate) fn enabled() -> bool {
    crate::draw::check_batch_writes() && first_frame().is_some()
}

pub(crate) fn claim() -> Option<u64> {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let first = first_frame()?;
    let frame = crate::frame::current();
    if !(first..first.saturating_add(8)).contains(&frame) {
        return None;
    }
    COUNT
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
            (count < 6).then_some(count + 1)
        })
        .ok()
        .map(|_| frame)
}

pub(crate) struct Comparison {
    readback: ID3D12Resource,
    frame: u64,
    argument: u64,
    kind: u32,
    words: usize,
}

pub(crate) fn record(
    list: &HostList,
    before: (&ID3D12Resource, u64),
    after: (&ID3D12Resource, u64),
    frame: u64,
    argument: u64,
    kind: u32,
) -> Option<Comparison> {
    let words = batch::words(kind)? as usize;
    let bytes = (words * 4) as u64;
    let readback = host()?.read_back_buffer(4 * bytes)?;
    let same = before.0.as_raw() == after.0.as_raw();
    let barrier = |resource, from, to| transition(resource, from, to);
    let copy = [
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    ];
    let delta = u64::from(batch::JOBS * batch::SLOT);
    // SAFETY: both ranges are reserved slots in the diagnostic scratch
    // buffers held by the list. Both clamps precede these copies.
    unsafe {
        list.list
            .ResourceBarrier(&[barrier(before.0, copy[0], copy[1])]);
        if !same {
            list.list
                .ResourceBarrier(&[barrier(after.0, copy[0], copy[1])]);
        }
        list.list
            .CopyBufferRegion(&readback, 0, before.0, before.1, bytes);
        list.list
            .CopyBufferRegion(&readback, bytes, after.0, after.1, bytes);
        list.list
            .CopyBufferRegion(&readback, 2 * bytes, before.0, before.1 - delta, bytes);
        list.list
            .CopyBufferRegion(&readback, 3 * bytes, after.0, after.1 - delta, bytes);
        list.list
            .ResourceBarrier(&[barrier(before.0, copy[1], copy[0])]);
        if !same {
            list.list
                .ResourceBarrier(&[barrier(after.0, copy[1], copy[0])]);
        }
    }
    Some(Comparison {
        readback,
        frame,
        argument,
        kind,
        words,
    })
}

impl Comparison {
    pub(crate) fn finish(self) {
        let end = self.words * 16;
        let mut data = std::ptr::null_mut();
        // SAFETY: called after this list has finished, with an owned
        // readback resource of exactly these four records or larger.
        unsafe {
            if self
                .readback
                .Map(
                    0,
                    Some(&D3D12_RANGE { Begin: 0, End: end }),
                    Some(&mut data),
                )
                .is_err()
                || data.is_null()
            {
                return;
            }
            let bytes = std::slice::from_raw_parts(data.cast::<u32>(), self.words * 4);
            let [old, new, old_clamped, new_clamped] =
                std::array::from_fn(|i| &bytes[i * self.words..(i + 1) * self.words]);
            tracing::info!(
                target: "victory_gpu::host", frame = self.frame, kind = self.kind,
                argument = format_args!("{:#x}", self.argument), changed = old != new,
                clamped_changed = old_clamped != new_clamped, ?old, ?new, ?old_clamped, ?new_clamped,
                "indirect clamp argument comparison"
            );
            self.readback
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
}
