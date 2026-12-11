//! Paired GPU readbacks around a sampled title submission. Both copies read the
//! same surviving upload version. The normal frame path allocates no probes.
use super::*;
use crate::shadow::Shadow;
use std::collections::VecDeque;
use std::sync::Arc;

const OFFSET: u64 = 8_781_824;
const BYTES: usize = 131_072;
const WIDTH: u64 = 11_896_236;

pub(super) fn target_span(base: u64, width: u64) -> Option<(u64, u64)> {
    static BASE: OnceLock<Option<u64>> = OnceLock::new();
    let expected = BASE.get_or_init(|| {
        u64::from_str_radix(&victory_core::env::var("VICTORY_BIN_TARGET_START").ok()?, 16).ok()
    });
    (expected == &Some(base) && width == WIDTH)
        .then_some((base + OFFSET, base + OFFSET + BYTES as u64))
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WORKER_GPU"))
}
struct Interest {
    origin: u64,
    submit: u64,
    frame: u64,
    source: Arc<Shadow>,
    ranges: Vec<(usize, usize)>,
}
static CURRENT: Mutex<Option<Interest>> = Mutex::new(None);

pub(super) fn observe(origin: u64, submit: u64, source: &Arc<Shadow>, versions: &[(u64, u64)]) {
    let (base, width) = source.span();
    let frame = crate::frame::current();
    if target_span(base, width).is_none() || frame < 4600 || frame % 192 > 3 {
        return;
    }
    let start = base + OFFSET;
    let end = start + BYTES as u64;
    let ranges: Vec<_> = versions
        .iter()
        .filter_map(|&(lo, hi)| {
            let lo = lo.max(start);
            let hi = hi.min(end);
            (lo < hi).then(|| ((lo - start) as usize, (hi - start) as usize))
        })
        .collect();
    if !ranges.is_empty() {
        *CURRENT.lock().unwrap_or_else(|p| p.into_inner()) = Some(Interest {
            origin,
            submit,
            frame,
            source: source.clone(),
            ranges,
        });
    }
}

pub(super) struct Pair {
    interest: Interest,
    readback: ID3D12Resource,
    lists: [Prelude; 2],
    commands: [ID3D12CommandList; 2],
}

impl Pair {
    fn new(host: &Host, interest: Interest) -> Option<Self> {
        let readback = host.read_back_buffer(2 * BYTES as u64)?;
        let lists = [host.make_prelude()?, host.make_prelude()?];
        for (i, (allocator, list)) in lists.iter().enumerate() {
            // A D3D12 buffer decays to COMMON at an ExecuteCommandLists boundary.
            // Each standalone copy implicitly promotes it to COPY_SOURCE and decays it.
            unsafe {
                allocator.Reset().ok()?;
                list.Reset(allocator, None).ok()?;
                list.CopyBufferRegion(
                    &readback,
                    (i * BYTES) as u64,
                    &interest.source.buffer,
                    OFFSET,
                    BYTES as u64,
                );
                list.Close().ok()?;
            }
        }
        let commands = [lists[0].1.cast().ok()?, lists[1].1.cast().ok()?];
        Some(Self {
            interest,
            readback,
            lists,
            commands,
        })
    }

    pub(super) fn copy(&self, host: &Host, index: usize) {
        crate::host::before_send(&host.queue);
        unsafe {
            host.queue
                .ExecuteCommandLists(&[Some(self.commands[index].clone())])
        }
    }

    pub(super) fn submitted(self, fence: u64) {
        pending()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push_back((fence, self));
    }

    fn report(self) {
        let mut ptr = std::ptr::null_mut();
        let total = 2 * BYTES;
        let interest = &self.interest;
        // Both execution lists and both allocators remain owned until the fence retires.
        let _keep = &self.lists;
        unsafe {
            if self
                .readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: total,
                    }),
                    Some(&mut ptr),
                )
                .is_err()
                || ptr.is_null()
            {
                tracing::warn!(submit = interest.submit, "worker GPU readback failed");
                return;
            }
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), total);
            let (before, after) = bytes.split_at(BYTES);
            let mut changed = 0;
            let mut checked = 0;
            let mut first = None;
            let mut nonzero_before = 0;
            let mut nonzero_after = 0;
            for &(lo, hi) in &interest.ranges {
                for i in lo..hi {
                    checked += 1;
                    nonzero_before += usize::from(before[i] != 0);
                    nonzero_after += usize::from(after[i] != 0);
                    if before[i] != after[i] {
                        changed += 1;
                        first.get_or_insert((OFFSET + i as u64, before[i], after[i]));
                    }
                }
            }
            self.readback
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            let (base, _) = interest.source.span();
            tracing::info!(target:"victory_gpu::host",frame=interest.frame,origin=interest.origin,submit=interest.submit,id=interest.source.id(),base,native=interest.source.buffer.GetGPUVirtualAddress(),checked,changed,nonzero_before,nonzero_after,first=?first,"worker GPU submission bytes");
        }
    }
}

type Flights = Mutex<VecDeque<(u64, Pair)>>;
fn pending() -> &'static Flights {
    static FLIGHTS: OnceLock<Flights> = OnceLock::new();
    FLIGHTS.get_or_init(Default::default)
}

pub(super) fn begin(host: &Host, submit: u64) -> Option<Pair> {
    let done = unsafe { host.fence.GetCompletedValue() };
    {
        let mut flights = pending().lock().unwrap_or_else(|p| p.into_inner());
        while flights.front().is_some_and(|(f, _)| *f <= done) {
            if let Some((_, pair)) = flights.pop_front() {
                pair.report();
            }
        }
    }
    let interest = CURRENT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
        .filter(|i| i.submit == submit)?;
    Pair::new(host, interest)
}
