//! Scratch, shared-resident, and list-upload buffer pools.

use super::*;

/// One in [`ALIVE`]`[0]` while it lives (a host list), and one in
/// [`LISTS`]`[3]` until it is first reset.
pub(super) struct Counted {
    /// Not reset since it was made.
    pub(super) fresh: std::sync::atomic::AtomicBool,
    /// The list has a prelude of its own (counted in [`OWN_PRELUDES`]).
    pub(super) prelude: std::sync::atomic::AtomicBool,
}

/// Host lists alive that have a prelude of their own (an allocator and a
/// list: [`preludes`] off), for the memory line's command memory.
pub(crate) static OWN_PRELUDES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Counted {
    pub(super) fn new() -> Counted {
        ALIVE[0].fetch_add(1, Ordering::Relaxed);
        LISTS[3].fetch_add(1, Ordering::Relaxed);
        Counted {
            fresh: std::sync::atomic::AtomicBool::new(true),
            prelude: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The list made a prelude of its own.
    pub(super) fn has_prelude(&self) {
        if !self.prelude.swap(true, Ordering::Relaxed) {
            OWN_PRELUDES.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The list is reset: it is in use.
    pub(super) fn used(&self) {
        if self.fresh.swap(false, Ordering::Relaxed) {
            LISTS[3].fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        if *self.prelude.get_mut() {
            OWN_PRELUDES.fetch_sub(1, Ordering::Relaxed);
        }
        self.used();
    }
}

/// A chunk of upload memory for lists' scratch data: the buffer, its
/// mapping.
pub(super) struct Chunk {
    pub(super) buffer: ID3D12Resource,
    pub(super) data: usize,
}

// SAFETY: a D3D12 resource (free-threaded) and its persistent mapping,
// written only by the list that holds the chunk.
unsafe impl Send for Chunk {}

/// Upload chunks handed out front to back: the chunks (each with its
/// bytes), the one in use and the bytes used in it.
#[derive(Default)]
pub(super) struct Scratch {
    pub(super) chunks: Vec<(Chunk, u64)>,
    pub(super) current: usize,
    pub(super) used: u64,
}

// SAFETY: the chunk pointers are persistent mappings of upload buffers.
unsafe impl Send for Scratch {}

impl Drop for Scratch {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.chunks));
    }
}

pub(super) const SCRATCH_CHUNK: u64 = 4 << 20;
/// A list's first chunk when the chunks are shared ([`scratch_pool`]): most
/// lists put a few constants or a rectangle's corners there, and every
/// list that did took 4 MiB of the PC's memory for it.
pub(super) const SCRATCH_FIRST: u64 = 256 << 10;
pub(super) const SPARE_MOST: u64 = 32 << 20;
pub(super) const SPARE_KEPT: u64 = 128 << 20;

/// Whether lists share their scratch chunks: a list takes a chunk when it
/// first needs one, a small one first, and gives all of them back when it
/// is reset or dropped, for the next list. Before, a list kept every chunk
/// it ever took (4 MiB each) for as long as it lived, used or not, and the
/// host lists of held submissions, which live for one submission, each
/// made theirs anew: some 57 upload buffers of 4 MiB made, zeroed and
/// freed per frame of gameplay (run 60).
/// `VICTORY_SCRATCH_POOL=0`: chunks of 4 MiB kept by their list, as before.
pub(super) const fn scratch_pool() -> bool {
    true
}

/// Things of some sizes that nothing holds now, kept for whoever next asks
/// for one of the same size.
pub(super) struct Spare<T> {
    pub(super) kept: Vec<(T, u64)>,
    pub(super) bytes: u64,
}

impl<T> Spare<T> {
    pub(super) const fn new() -> Self {
        Spare { kept: Vec::new(), bytes: 0 }
    }

    /// A kept thing of `size` bytes, the one given last.
    pub(super) fn take(&mut self, size: u64) -> Option<T> {
        let at = self.kept.iter().rposition(|(_, s)| *s == size)?;
        self.bytes -= size;
        Some(self.kept.remove(at).0)
    }

    /// Keeps `thing` (`size` bytes) unless that takes the kept bytes past
    /// `most`: then it comes back.
    pub(super) fn give(&mut self, thing: T, size: u64, most: u64) -> Option<T> {
        if self.bytes + size > most {
            return Some(thing);
        }
        self.bytes += size;
        self.kept.push((thing, size));
        None
    }
}

/// Scratch chunks no list holds.
pub(super) static SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());

/// A scratch chunk of `size` bytes: one kept ([`SPARE`]) or a new one.
fn scratch_card() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = victory_core::env::var_os("VICTORY_SCRATCH_CARD").is_some_and(|v| v == "1");
        tracing::info!(on, "list scratch in the card's mapped memory (VICTORY_SCRATCH_CARD)");
        on
    })
}

pub(super) fn take_chunk(host: &Host, size: u64) -> Option<Chunk> {
    let chunk = if scratch_pool() {
        #[cfg(feature = "diagnostics")]
        let wait = crate::list::thin::long_ops::Span::begin("ListScratchPoolWait", false);
        let mut pool = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        drop(wait);
        pool.take(size)
    } else {
        None
    };
    if let Some(chunk) = chunk {
        ALIVE[3].fetch_sub(1, Ordering::Relaxed);
        ALIVE[4].fetch_sub(size, Ordering::Relaxed);
        ALIVE[5].fetch_add(1, Ordering::Relaxed);
        return Some(chunk);
    }
    if size == SCRATCH_FIRST || size == SCRATCH_CHUNK {
        super::replenish_indirect();
    }
    make_chunk(host, size)
}

pub(super) fn refill_scratch(host: &Host) {
    for (size, target) in [(SCRATCH_FIRST, 16), (SCRATCH_CHUNK, 4)] {
        for _ in 0..target {
            if crate::commit::low() || crate::residency::pressured() {
                return;
            }
            {
                let spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
                let count = spare.kept.iter().filter(|(_, kept)| *kept == size).count();
                if count >= target || spare.bytes + size > SPARE_MOST {
                    break;
                }
            }
            let Some(chunk) = make_chunk(host, size) else { break };
            give_chunks(vec![(chunk, size)]);
        }
    }
}

fn make_chunk(host: &Host, size: u64) -> Option<Chunk> {
    // `VICTORY_SCRATCH_CARD=1`: in the card's own memory the CPU maps
    // (`D3D12_HEAP_TYPE_GPU_UPLOAD`, a resizable BAR) where there is one: the
    // CPU only writes a list's scratch, and the card reads it without a trip
    // across the bus (the indirect clamp's job tables, constants).
    #[cfg(feature = "diagnostics")]
    let _allocate = crate::list::thin::long_ops::Span::begin("ListScratchAllocate", false);
    let card = scratch_card().then(|| host.mapped_card_buffer(size, false)).flatten();
    let (buffer, data) = match card {
        Some(made) => made,
        None => host.upload_buffer(size)?,
    };
    name(&buffer, || "list scratch".into());
    ALIVE[1].fetch_add(1, Ordering::Relaxed);
    ALIVE[2].fetch_add(size, Ordering::Relaxed);
    Some(Chunk {
        buffer,
        data: data as usize,
    })
}

/// A list is done with `chunks` (it was reset after its submissions ran,
/// or dropped): kept for the next list, or freed past [`SPARE_MOST`] and
/// without the pool.
pub(super) fn give_chunks(chunks: Vec<(Chunk, u64)>) {
    if chunks.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in chunks {
            let back = if scratch_pool() {
                // (Under the commit's low line, `crate::commit`, the fewer.)
                let keep = keep_freed() && !crate::residency::limited_host_ram() && !crate::commit::low();
                let limit = if keep { SPARE_KEPT } else { SPARE_MOST };
                spare.give(chunk, size, limit)
            } else {
                Some(chunk)
            };
            match back {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    // Freed outside the lock.
    drop(freed);
}

/// Lets go of the scratch chunks kept idle, when the system is short of
/// memory (`VICTORY_RESIDENCY=1`, [`crate::residency::pressured`]).
pub(super) fn trim_spare_chunks() {
    let freed: Vec<(Chunk, u64)> = {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        if spare.kept.is_empty() {
            Vec::new()
        } else {
            spare.bytes = 0;
            std::mem::take(&mut spare.kept)
        }
    };
    if !freed.is_empty() {
        let count = freed.len() as u64;
        let bytes: u64 = freed.iter().map(|(_, s)| *s).sum();
        ALIVE[1].fetch_sub(count, Ordering::Relaxed);
        ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
        ALIVE[3].fetch_sub(count, Ordering::Relaxed);
        ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
        drop(freed);
    }
    let freed_shared = {
        let mut spare = SHARED_RESIDENT_SPARE.lock().unwrap_or_else(|e| e.into_inner());
        spare.bytes = 0;
        std::mem::take(&mut spare.kept)
    };
    drop(freed_shared);
    for pool in &LIST_UPLOAD_SPARE {
        let freed_up = {
            let mut spare = pool.lock().unwrap_or_else(|e| e.into_inner());
            spare.bytes = 0;
            std::mem::take(&mut spare.kept)
        };
        drop(freed_up);
    }
}

pub(super) static SHARED_RESIDENT_SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());
pub(super) const SHARED_SPARE_MIN_BUCKET: u64 = 64 << 10;
pub(super) const SHARED_SPARE_MAX_ONE: u64 = 8 << 20;
pub(super) const SHARED_SPARE_MOST: u64 = 96 << 20;
pub(super) const SHARED_SPARE_MOST_LIMITED: u64 = 32 << 20;
const SHARED_PAGE_BYTES: u64 = 64 << 10;
const SHARED_SMALL_VIEW_BYTES: u64 = 256 << 10;
const SHARED_HOT_BYTES: u64 = 2 << 20;
const SHARED_VIEW_BYTES: u64 = 4 << 20;
const SHARED_TURN_BYTES: u64 = 8 << 20;
const SHARED_LARGE_BYTES: u64 = 16 << 20;
const SHARED_RESERVE_SIZES: [u64; 6] = [
    SHARED_HOT_BYTES,
    SHARED_VIEW_BYTES,
    SHARED_TURN_BYTES,
    SHARED_LARGE_BYTES,
    SHARED_SMALL_VIEW_BYTES,
    SHARED_PAGE_BYTES,
];

fn small_shared_size(bytes: u64) -> bool {
    matches!(bytes, SHARED_PAGE_BYTES | SHARED_SMALL_VIEW_BYTES)
}

fn shared_refill_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::toggled!("VICTORY_SHARED_REFILL"))
}

fn shared_large_on(limited: bool) -> bool {
    static LARGE: OnceLock<bool> = OnceLock::new();
    !limited && shared_refill_on() && *LARGE.get_or_init(|| crate::toggled!("VICTORY_SHARED_16M_RESERVE"))
}

fn shared_hot_target(bytes: u64, limited: bool) -> usize {
    static PAGES: OnceLock<bool> = OnceLock::new();
    static SMALL: OnceLock<bool> = OnceLock::new();
    static VIEWS: OnceLock<bool> = OnceLock::new();
    static TURN: OnceLock<bool> = OnceLock::new();
    match bytes {
        // Reserve enough for several view-worker bursts while keeping the
        // two classes together below 5 MiB, including on an unconstrained host.
        bytes if small_shared_size(bytes) && *PAGES.get_or_init(|| crate::toggled!("VICTORY_SHARED_SMALL_RESERVE")) => {
            let target = if bytes == SHARED_PAGE_BYTES { 24 } else { 12 };
            if limited { target / 2 } else { target }
        }
        SHARED_HOT_BYTES if *SMALL.get_or_init(|| crate::toggled!("VICTORY_SHARED_2M_RESERVE")) => {
            if limited { 4 } else { 12 }
        }
        SHARED_VIEW_BYTES if *VIEWS.get_or_init(|| crate::toggled!("VICTORY_SHARED_4M_RESERVE")) => {
            if limited { 1 } else { 4 }
        }
        SHARED_TURN_BYTES if shared_refill_on() && *TURN.get_or_init(|| crate::toggled!("VICTORY_SHARED_8M_RESERVE")) => {
            if limited { 1 } else { 4 }
        }
        SHARED_LARGE_BYTES if shared_large_on(limited) => 1,
        _ => 0,
    }
}

/// Map hot shadow sizes before workers request them, under the spare budget.
pub(super) fn prime_shared_hot_buffers(host: &Host) {
    let limited = crate::residency::limited_host_ram();
    for size in [SHARED_PAGE_BYTES, SHARED_SMALL_VIEW_BYTES, SHARED_HOT_BYTES, SHARED_VIEW_BYTES, SHARED_LARGE_BYTES] {
        refill_shared(host, size, shared_hot_target(size, limited));
    }
    #[cfg(feature = "diagnostics")]
    for size in [SHARED_PAGE_BYTES, SHARED_SMALL_VIEW_BYTES, SHARED_LARGE_BYTES] {
        let target = shared_hot_target(size, limited);
        if target == 0 {
            continue;
        }
        let spare = SHARED_RESIDENT_SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let ready = spare.kept.iter().filter(|(_, bytes)| *bytes == size).count();
        drop(spare);
        tracing::info!(ready, target, bytes = size, "startup shared reserve");
    }
    if shared_hot_target(SHARED_TURN_BYTES, limited) != 0 {
        // The worker starts filling once the initialized Host is published.
        request_shared_spare(SHARED_TURN_BYTES);
    }
}

pub(super) fn shared_spare_limit(limited: bool) -> u64 {
    if limited { SHARED_SPARE_MOST_LIMITED } else { SHARED_SPARE_MOST }
}

pub(crate) fn shared_bucket_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = victory_core::env::var_os("VICTORY_SHARED_BUCKET").is_none_or(|v| v != "0");
        tracing::info!(on, "shared resident buffers bucketed to powers of two (VICTORY_SHARED_BUCKET)");
        on
    })
}

pub(super) fn shared_bucket_for(size: u64, bucket: bool) -> u64 {
    if bucket && size > 0 && size <= SHARED_SPARE_MAX_ONE {
        size.max(SHARED_SPARE_MIN_BUCKET).next_power_of_two()
    } else {
        size
    }
}

fn shared_spare_eligible(size: u64, limited: bool) -> bool {
    (size != 0 && size <= SHARED_SPARE_MAX_ONE) || (size == SHARED_LARGE_BYTES && shared_large_on(limited))
}

#[cfg(feature = "diagnostics")]
fn trace_shared_reserve(alloc: u64, size: u64, ready: bool) {
    let event = match (alloc, ready) {
        (SHARED_PAGE_BYTES, true) => "Shared shadow pool: ready 64 KiB",
        (SHARED_PAGE_BYTES, false) => "Shared shadow pool: 64 KiB miss",
        (SHARED_SMALL_VIEW_BYTES, true) => "Shared shadow pool: ready 256 KiB",
        (SHARED_SMALL_VIEW_BYTES, false) => "Shared shadow pool: 256 KiB miss",
        (SHARED_HOT_BYTES, true) => "Shared shadow pool: ready 2 MiB",
        (SHARED_HOT_BYTES, false) => "Shared shadow pool: 2 MiB miss",
        (SHARED_VIEW_BYTES, true) => "Shared shadow pool: ready 4 MiB",
        (SHARED_VIEW_BYTES, false) => "Shared shadow pool: 4 MiB miss",
        (SHARED_TURN_BYTES, true) => "Shared shadow pool: ready 8 MiB",
        (SHARED_TURN_BYTES, false) => "Shared shadow pool: 8 MiB miss",
        (SHARED_LARGE_BYTES, true) => "Shared shadow pool: ready 16 MiB",
        (SHARED_LARGE_BYTES, false) => "Shared shadow pool: 16 MiB miss",
        _ => return,
    };
    crate::timeline::told(event, 0, size);
}

pub(crate) fn take_shared_buffer(host: &Host, size: u64, zero: bool) -> Option<(ID3D12Resource, *mut u8)> {
    let alloc = shared_bucket_for(size, shared_bucket_on() || victory_shader::emit::nvidia_mode());
    let limited = crate::residency::limited_host_ram();
    let eligible = shared_spare_eligible(alloc, limited);
    let spare = if eligible {
        SHARED_RESIDENT_SPARE.lock().unwrap_or_else(|e| e.into_inner()).take(alloc)
    } else {
        None
    };
    if let Some(chunk) = spare {
        if shared_hot_target(alloc, limited) != 0 {
            request_shared_spare(alloc);
        }
        #[cfg(feature = "diagnostics")]
        trace_shared_reserve(alloc, size, true);
        let data = chunk.data as *mut u8;
        if zero && size > 0 {
            // SAFETY: persistent mapping of `alloc >= size` bytes owned exclusively here.
            unsafe { std::ptr::write_bytes(data, 0, size as usize) };
        }
        return Some((chunk.buffer, data));
    }
    #[cfg(feature = "diagnostics")]
    trace_shared_reserve(alloc, size, false);
    let made = host.shared_buffer(alloc);
    if made.is_some() && eligible && alloc >= SHARED_SPARE_MIN_BUCKET {
        request_shared_spare(alloc);
    }
    made
}

/// Replace an exact-size miss ahead of the next view scan, within the
/// existing spare budget. Creating or mapping the buffer never holds the
/// spare lock, and a recording thread never waits for this worker.
fn request_shared_spare(size: u64) {
    if !shared_refill_on() {
        return;
    }
    enum Refill {
        Reserve,
        Exact(u64),
    }
    static PENDING_RESERVES: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    static WORKER: OnceLock<Option<std::sync::mpsc::SyncSender<Refill>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        std::thread::Builder::new().name("victory-shared-spare".into()).spawn(move || {
            while let Ok(request) = rx.recv() {
                if let Some(host) = super::host() {
                    let limited = crate::residency::limited_host_ram();
                    let pending = PENDING_RESERVES.swap(0, Ordering::AcqRel);
                    for (index, size) in SHARED_RESERVE_SIZES.into_iter().enumerate().rev() {
                        if pending & (1 << index) != 0 {
                            refill_shared(host, size, shared_hot_target(size, limited));
                        }
                    }
                    if let Refill::Exact(size) = request {
                        refill_shared(host, size, 1);
                    }
                }
            }
        }).ok()?;
        Some(tx)
    });
    if let Some(worker) = worker {
        if let Some(index) = SHARED_RESERVE_SIZES.iter().position(|&reserve| reserve == size)
            && shared_hot_target(size, crate::residency::limited_host_ram()) != 0
        {
            // A full channel already has an item to wake the consumer. Keep
            // the reserve request out of the bounded exact-size queue.
            if PENDING_RESERVES.fetch_or(1 << index, Ordering::AcqRel) & (1 << index) == 0 {
                let _ = worker.try_send(Refill::Reserve);
            }
        } else {
            let _ = worker.try_send(Refill::Exact(size));
        }
    }
}

fn refill_shared(host: &Host, size: u64, target: usize) {
    let limited = crate::residency::limited_host_ram();
    let limit = shared_spare_limit(limited);
    for _ in 0..target {
        if crate::commit::low() || crate::residency::pressured() {
            break;
        }
        {
            let spare = SHARED_RESIDENT_SPARE.lock().unwrap_or_else(|e| e.into_inner());
            if spare.bytes + size > shared_limit_for(&spare, size, limit, limited)
                || spare.kept.iter().filter(|(_, bytes)| *bytes == size).count() >= target
            {
                break;
            }
        }
        let mut making = crate::timeline::span("D3D12: replenish shared spare");
        making.args(size, limit);
        let made = if small_shared_size(size) && shared_hot_target(size, limited) != 0 {
            // The placed pool keeps its own resource reference. A shadow can
            // return a mapping to this spare only after its final use, with
            // one reference left, so prime these classes with committed buffers.
            host.committed_shared_buffer(size, false, std::panic::Location::caller())
        } else {
            host.shared_buffer(size)
        };
        let Some((buffer, data)) = made else { break };
        give_shared_buffer(buffer, data, size);
    }
}

fn shared_limit_for(spare: &Spare<Chunk>, size: u64, limit: u64, limited: bool) -> u64 {
    SHARED_RESERVE_SIZES.into_iter().filter(|&hot| hot != size).fold(limit, |left, hot| {
        let target = shared_hot_target(hot, limited);
        if target == 0 {
            return left;
        }
        let kept = spare.kept.iter().filter(|(_, bytes)| *bytes == hot).count();
        left.saturating_sub(target.saturating_sub(kept) as u64 * hot)
    })
}

pub(crate) fn give_shared_buffer(buffer: ID3D12Resource, data: *mut u8, size: u64) {
    let alloc = shared_bucket_for(size, shared_bucket_on() || victory_shader::emit::nvidia_mode());
    let limited = crate::residency::limited_host_ram();
    if !shared_spare_eligible(alloc, limited) || crate::residency::pressured() || crate::commit::low() {
        return;
    }
    let limit = shared_spare_limit(limited);
    let chunk = Chunk { buffer, data: data as usize };
    let back = {
        let mut spare = SHARED_RESIDENT_SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let limit = shared_limit_for(&spare, alloc, limit, limited);
        spare.give(chunk, alloc, limit)
    };
    drop(back);
}

/// Pooled list upload buffers (`HostList::upload`), indexed by `[0]` upload
/// heap (`Host::upload_buffer`) and `[1]` later shared buffer
/// (`Host::later_shared_buffer`).
pub(super) static LIST_UPLOAD_SPARE: [Mutex<Spare<Chunk>>; 2] = [Mutex::new(Spare::new()), Mutex::new(Spare::new())];
pub(super) const LIST_UPLOAD_MAX_ONE: u64 = 4 << 20;
pub(super) const LIST_UPLOAD_MOST: u64 = 32 << 20;
pub(super) const LIST_UPLOAD_MOST_LIMITED: u64 = 16 << 20;

pub(super) fn list_upload_limit(limited: bool) -> u64 {
    if limited { LIST_UPLOAD_MOST_LIMITED } else { LIST_UPLOAD_MOST }
}

pub(super) fn take_list_upload(host: &Host, size: u64, shared: bool) -> Option<(ID3D12Resource, *mut u8, u64, bool)> {
    if size <= LIST_UPLOAD_MAX_ONE {
        let alloc = size.max(4096).next_power_of_two();
        if let Some(chunk) = LIST_UPLOAD_SPARE[usize::from(shared)]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take(alloc)
        {
            return Some((chunk.buffer, chunk.data as *mut u8, alloc, true));
        }
        let (buffer, data) = if shared {
            host.later_shared_buffer(alloc)?
        } else {
            host.upload_buffer(alloc)?
        };
        return Some((buffer, data, alloc, true));
    }
    let (buffer, data) = if shared {
        host.later_shared_buffer(size)?
    } else {
        host.upload_buffer(size)?
    };
    Some((buffer, data, size, false))
}

pub(super) fn give_list_uploads(uploads: &mut Vec<HeldUpload>) {
    if uploads.is_empty() {
        return;
    }
    let can_keep = !crate::residency::pressured() && !crate::commit::low();
    let limit = list_upload_limit(crate::residency::limited_host_ram());
    let mut freed: Vec<ID3D12Resource> = Vec::new();
    let mut by_kind: [Vec<(Chunk, u64)>; 2] = [Vec::new(), Vec::new()];
    for u in uploads.drain(..) {
        if can_keep
            && let Some(shared) = u.pool
            && u.size <= LIST_UPLOAD_MAX_ONE
            && references(&u.buffer) == 1
        {
            by_kind[usize::from(shared)].push((Chunk { buffer: u.buffer, data: u.data }, u.size));
        } else {
            freed.push(u.buffer);
        }
    }
    for (kind, items) in by_kind.into_iter().enumerate() {
        if items.is_empty() {
            continue;
        }
        let mut spare = LIST_UPLOAD_SPARE[kind].lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in items {
            if let Some(rejected) = spare.give(chunk, size, limit) {
                freed.push(rejected.buffer);
            }
        }
    }
    drop(freed);
}

#[cfg(test)]
mod tests {
    use super::{SHARED_SPARE_MAX_ONE, SHARED_SPARE_MIN_BUCKET, shared_bucket_for};

    #[test]
    fn shared_bucket_rounds_small_and_mid_sizes_to_reusable_classes() {
        assert_eq!(shared_bucket_for(0, true), 0);
        assert_eq!(shared_bucket_for(4096, true), SHARED_SPARE_MIN_BUCKET);
        assert_eq!(shared_bucket_for(65_536, true), 65_536);
        assert_eq!(shared_bucket_for(196_608, true), 262_144);
        assert_eq!(shared_bucket_for(3_145_728, true), 4 << 20);
        assert_eq!(shared_bucket_for(SHARED_SPARE_MAX_ONE, true), SHARED_SPARE_MAX_ONE);
        assert_eq!(shared_bucket_for(SHARED_SPARE_MAX_ONE + 4096, true), SHARED_SPARE_MAX_ONE + 4096);
        // Idempotent when called again on `give_shared_buffer`.
        let alloc = shared_bucket_for(786_432, true);
        assert_eq!(shared_bucket_for(alloc, true), alloc);
        // Opt-out (`bucket = false`) keeps exact byte sizes.
        assert_eq!(shared_bucket_for(196_608, false), 196_608);
    }
}
