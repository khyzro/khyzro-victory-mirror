//! Small device-local buffers placed together. Every buffer `Host::uav_buffer`
//! makes is a committed resource, and GPU drivers (notably AMD's) round each
//! committed resource in local video memory up to 256 KiB however small it is.
//! Most small device-local buffers are:
//! - indirect batch buffers of 64 KiB, two or three per host list
//!   (`take_batch_buffer`);
//! - a list's indirect budget, 256 bytes (`HostList::make_card_budget`);
//! - indirect argument scratch buffers up to 256 KiB (`HostList::indirect_args`);
//! - a card copy's piece hashes, a few dozen bytes (`Host::card_before`).
//!
//! Buffers of [`MOST`] bytes or less are placed in [`BLOCK`]-byte heaps of
//! their own instead, at [`SLOT`] multiples (a buffer's own alignment).
//!
//! The pool keeps a reference to each buffer it placed. A slot is free again
//! once that reference is the last one: no copy, list or heap slot holds the
//! buffer, so no work recorded or in flight can read it ([`reclaim`]).
//! Owners just drop their buffers, as they did committed ones.
//!
//! `VICTORY_CARD_POOL=0`: every such buffer committed, as before.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

/// Bytes of one heap.
const BLOCK: u64 = 4 << 20;
/// Bytes of one slot: a buffer's placement alignment.
const SLOT: u64 = 64 << 10;
/// The largest buffer placed here (four slots).
pub(crate) const MOST: u64 = 256 << 10;
/// Free slots are looked for among buffers nothing holds at most this often,
/// unless there is no room without them.
const RECLAIM_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

struct Block {
    heap: Arc<ID3D12Heap>,
    slots: u32,
    used: u128,
}

struct Reservation {
    heap: Arc<ID3D12Heap>,
    first: u32,
    len: u32,
}

#[derive(Default)]
struct Pool {
    blocks: Vec<Block>,
    /// The pool's reference to each placed buffer, the heap identity and its slots.
    live: Vec<(ID3D12Resource, usize, u128)>,
    reclaimed: Option<std::time::Instant>,
    reclaiming: bool,
    growing: usize,
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);
static RESIDENT_CARD: Mutex<Option<Pool>> = Mutex::new(None);
static RESIDENT_SHARED: Mutex<Option<Pool>> = Mutex::new(None);
static RESIDENT_LARGE: Mutex<Option<Pool>> = Mutex::new(None);
const RESIDENT_CARD_BYTES: u64 = 128 << 20;
const RESIDENT_CARD_BLOCK: u64 = 8 << 20;
const RESIDENT_SHARED_MOST: u64 = 1 << 20;
const LARGE_BLOCK: u64 = 32 << 20;
const LARGE_SLOT: u64 = LARGE_BLOCK / u128::BITS as u64;

fn resident_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_RESIDENT_BUFFER_POOL").is_none_or(|v| v != "0"))
}

fn make_heap(
    device: &ID3D12Device,
    kind: D3D12_HEAP_TYPE,
    bytes: u64,
    caller: &'static std::panic::Location<'static>,
) -> Option<ID3D12Heap> {
    let properties = if kind == D3D12_HEAP_TYPE_CUSTOM {
        D3D12_HEAP_PROPERTIES {
            Type: kind,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        }
    } else {
        D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }
    };
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: properties,
        Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | crate::host::not_resident(),
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: a buffer-only heap with the device's placement alignment.
    if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
        tracing::warn!(error = %e, ?kind, "could not create buffer heap");
        return None;
    }
    let heap = heap?;
    if let Err(e) = crate::host::resident(device, &heap).and_then(|()| crate::host::mapped_at(device, caller)) {
        tracing::warn!(error = %e, ?kind, "could not make buffer heap resident");
        return None;
    }
    let card = kind == D3D12_HEAP_TYPE_DEFAULT;
    crate::ledger::note(&heap, crate::ledger::slot_at("buffer pool heaps", caller, card), bytes, || {
        format!("a {} MB buffer heap", bytes >> 20)
    });
    Some(heap)
}

/// Resident capacity reserved before the title records lists. Normal
/// allocation takes a slice with no new heap creation or residency wait.
pub(crate) fn warm(device: &ID3D12Device) {
    if !on() || !resident_on() {
        return;
    }
    let caller = std::panic::Location::caller();
    for (storage, kind, count, bytes, slot) in [
        (
            &RESIDENT_CARD,
            D3D12_HEAP_TYPE_DEFAULT,
            RESIDENT_CARD_BYTES / RESIDENT_CARD_BLOCK,
            RESIDENT_CARD_BLOCK,
            SLOT,
        ),
        (&RESIDENT_SHARED, D3D12_HEAP_TYPE_CUSTOM, 2, BLOCK, SLOT),
        (
            &RESIDENT_LARGE,
            D3D12_HEAP_TYPE_DEFAULT,
            4 * u64::from(crate::toggled!("VICTORY_LARGE_CARD_POOL")),
            LARGE_BLOCK,
            LARGE_SLOT,
        ),
    ] {
        let blocks = (0..count)
            .map_while(|_| make_heap(device, kind, bytes, caller))
            .map(|heap| Block {
                heap: Arc::new(heap),
                slots: (bytes / slot) as u32,
                used: 0,
            })
            .collect::<Vec<_>>();
        tracing::info!(
            ?kind,
            heap_mib = bytes >> 20,
            mb = (blocks.len() as u64 * bytes) >> 20,
            "resident buffer pool reserved"
        );
        let old = storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(Pool {
                blocks,
                ..Pool::default()
            });
        drop(old);
    }
}

pub(crate) fn trim_resident(host_memory: bool) {
    trim_storage(&RESIDENT_CARD, 0);
    trim_storage(&RESIDENT_LARGE, 0);
    if host_memory {
        trim_storage(&RESIDENT_SHARED, 0);
    }
}

/// Late UAV callers initialize the slices before reading them.
pub(crate) fn resident_buffer(device: &ID3D12Device, size: u64) -> Option<ID3D12Resource> {
    if size <= RESIDENT_CARD_BLOCK {
        if let Some(buffer) = resident_slice(&RESIDENT_CARD, device, size, RESIDENT_CARD_BLOCK, SLOT) {
            return Some(buffer);
        }
    }
    resident_slice(&RESIDENT_LARGE, device, size, LARGE_BLOCK, LARGE_SLOT)
}

pub(crate) fn resident_shared(device: &ID3D12Device, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let buffer = resident_slice(&RESIDENT_SHARED, device, size, RESIDENT_SHARED_MOST, SLOT)?;
    let mut data = std::ptr::null_mut();
    // SAFETY: a CPU-visible buffer leased for this caller, of size bytes.
    unsafe {
        buffer.Map(0, None, Some(&mut data)).ok()?;
        if data.is_null() {
            return None;
        }
        data.cast::<u8>().write_bytes(0, size as usize);
    }
    Some((buffer, data.cast()))
}

fn resident_slice(
    storage: &Mutex<Option<Pool>>,
    device: &ID3D12Device,
    size: u64,
    limit: u64,
    slot: u64,
) -> Option<ID3D12Resource> {
    if !resident_on() || size == 0 || size > limit {
        return None;
    }
    let reservation = reserve(storage, size.div_ceil(slot) as u32)?;
    let mut allocating = crate::timeline::span("D3D12: resident buffer slice");
    allocating.args(size, limit);
    finish_placement(storage, device, reservation, size, slot)
}

/// Whether small buffers are placed here (`VICTORY_CARD_POOL=0`: no).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_CARD_POOL").is_none_or(|v| v != "0"))
}

/// The bits of `n` slots from `first`.
fn mask(first: u32, n: u32) -> u128 {
    (if n == 128 { u128::MAX } else { (1u128 << n) - 1 }) << first
}

fn find_slots(used: u128, slots: u32, n: u32) -> Option<u32> {
    let last = slots.checked_sub(n)?;
    let mut first = 0;
    while first <= last {
        let overlap = used & mask(first, n);
        if overlap == 0 {
            return Some(first);
        }
        // No run starting at or before this occupied slot can fit here.
        first = u128::BITS - overlap.leading_zeros();
    }
    None
}

impl Pool {
    /// A block and its first slot of `n` free ones in a row, preferring the
    /// fullest block that fits so sparse blocks empty out and can be freed.
    fn room(&self, n: u32) -> Option<(usize, u32)> {
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(b, block)| {
                let first = find_slots(block.used, block.slots, n)?;
                Some((block.used.count_ones(), b, first))
            })
            .max_by_key(|&(used, _, _)| used)
            .map(|(_, b, first)| (b, first))
    }

    fn reserve(&mut self, len: u32) -> Option<Reservation> {
        let (index, first) = self.room(len)?;
        let block = &mut self.blocks[index];
        block.used |= mask(first, len);
        Some(Reservation {
            heap: block.heap.clone(),
            first,
            len,
        })
    }
}

/// Keep the slots occupied until their final COM Release has returned. Lists
/// and descriptors retain references through the fence as for committed buffers.
fn reclaim(storage: &Mutex<Option<Pool>>) {
    let mut live = {
        let mut guard = storage.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pool) = guard.as_mut() else { return };
        if pool.reclaiming || pool.live.is_empty() {
            return;
        }
        pool.reclaiming = true;
        std::mem::take(&mut pool.live)
    };
    let mut released = HashMap::<usize, u128>::new();
    live.retain(|(buffer, heap, slots)| {
        if crate::host::references(buffer) > 1 {
            return true;
        }
        *released.entry(*heap).or_default() |= *slots;
        false
    });
    let mut guard = storage.lock().unwrap_or_else(|e| e.into_inner());
    let pool = guard.as_mut().expect("the pool stays installed");
    for block in &mut pool.blocks {
        if let Some(slots) = released.get(&(Arc::as_ptr(&block.heap) as usize)) {
            block.used &= !slots;
        }
    }
    live.append(&mut pool.live);
    pool.live = live;
    pool.reclaimed = Some(std::time::Instant::now());
    pool.reclaiming = false;
}

fn reserve(storage: &Mutex<Option<Pool>>, len: u32) -> Option<Reservation> {
    {
        #[cfg(feature = "diagnostics")]
        let wait = crate::list::thin::long_ops::Span::begin("SmallCardPoolWait", false);
        let mut guard = storage.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        drop(wait);
        let pool = guard.as_mut()?;
        let fresh = pool.reclaiming
            || pool.live.is_empty()
            || pool.reclaimed.is_some_and(|t| t.elapsed() < RECLAIM_EVERY);
        if fresh && let Some(reservation) = pool.reserve(len) {
            return Some(reservation);
        }
    }
    reclaim(storage);
    storage
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()?
        .reserve(len)
}

fn finish_placement(
    storage: &Mutex<Option<Pool>>,
    device: &ID3D12Device,
    reservation: Reservation,
    size: u64,
    slot: u64,
) -> Option<ID3D12Resource> {
    let placed = place_buffer(
        device,
        &reservation.heap,
        reservation.first * (slot / SLOT) as u32,
        size,
    );
    let pool_ref = placed.clone();
    let heap = Arc::as_ptr(&reservation.heap) as usize;
    let slots = mask(reservation.first, reservation.len);
    let mut guard = storage.lock().unwrap_or_else(|e| e.into_inner());
    let pool = guard.as_mut().expect("the pool stays installed");
    if let Some(buffer) = pool_ref {
        pool.live.push((buffer, heap, slots));
    } else {
        let block = pool
            .blocks
            .iter_mut()
            .find(|block| Arc::ptr_eq(&block.heap, &reservation.heap))
            .expect("a reserved block stays live");
        block.used &= !slots;
    }
    placed
}

fn trim_storage(storage: &Mutex<Option<Pool>>, keep_empty: usize) {
    reclaim(storage);
    let dropped: Vec<_> = {
        let mut guard = storage.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pool) = guard.as_mut() else { return };
        let mut empty = 0;
        pool.blocks
            .extract_if(.., |block| {
                if block.used != 0 {
                    return false;
                }
                empty += 1;
                empty > keep_empty
            })
            .collect()
    };
    drop(dropped);
}

/// Reclaims dropped buffers and releases empty 4 MiB card buffer heaps beyond
/// `keep_empty` back to D3D12.
pub(crate) fn trim(keep_empty: usize) {
    trim_storage(&POOL, keep_empty);
}

/// Places a small GPU-writable buffer over slots the allocator owns. Callers
/// fully write or clear the buffer before reading it, as the slots are reused.
#[track_caller]
pub(crate) fn buffer(device: &ID3D12Device, size: u64) -> Option<ID3D12Resource> {
    buffer_with(device, size, MOST, usize::MAX)
}

/// Indirect scratch is initialized by the clamp before it is read. Its
/// 1 MiB chunks may spill into the existing 4 MiB heap pool under load.
#[track_caller]
pub(crate) fn batch_buffer(device: &ID3D12Device, size: u64) -> Option<ID3D12Resource> {
    buffer_with(device, size, BLOCK, 64)
}

#[track_caller]
fn buffer_with(
    device: &ID3D12Device,
    size: u64,
    most: u64,
    heap_limit: usize,
) -> Option<ID3D12Resource> {
    if !on() || size == 0 {
        return None;
    }
    if let Some(buffer) = resident_buffer(device, size) {
        return Some(buffer);
    }
    if size > most {
        return None;
    }
    let caller = std::panic::Location::caller();
    let n = size.div_ceil(SLOT) as u32;
    let reservation = reserve(&POOL, n).or_else(|| grow(device, n, heap_limit, caller))?;
    finish_placement(&POOL, device, reservation, size, SLOT)
}

fn grow(
    device: &ID3D12Device,
    len: u32,
    heap_limit: usize,
    caller: &'static std::panic::Location<'static>,
) -> Option<Reservation> {
    {
        let mut guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let pool = guard.get_or_insert_with(Pool::default);
        if let Some(reservation) = pool.reserve(len) {
            return Some(reservation);
        }
        if pool.blocks.len() + pool.growing >= heap_limit {
            return None;
        }
        pool.growing += 1;
    }
    let heap = make_heap(device, D3D12_HEAP_TYPE_DEFAULT, BLOCK, caller).map(Arc::new);
    let mut guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let pool = guard.as_mut().expect("the card pool stays installed");
    pool.growing -= 1;
    let heap = heap?;
    pool.blocks.push(Block {
        heap,
        slots: (BLOCK / SLOT) as u32,
        used: 0,
    });
    pool.reserve(len)
}

fn place_buffer(
    device: &ID3D12Device,
    heap: &ID3D12Heap,
    first: u32,
    size: u64,
) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    #[cfg(feature = "diagnostics")]
    let allocation = crate::list::thin::long_ops::Span::begin("SmallCardPoolCreatePlaced", false);
    let placing = crate::timeline::span("D3D12: CreatePlacedResource buffer pool");
    // SAFETY: a buffer at a 64 KiB multiple of a buffer heap, inside it, over
    // slots no live buffer has.
    let made = unsafe {
        device.CreatePlacedResource(
            heap,
            u64::from(first) * SLOT,
            &desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut buffer,
        )
    };
    placing.end();
    #[cfg(feature = "diagnostics")]
    drop(allocation);
    if let Err(e) = made {
        tracing::warn!(error = %e, size, "no placed small buffer; a committed one is made");
        return None;
    }
    let buffer = buffer?;
    #[cfg(feature = "diagnostics")]
    crate::book::made(&buffer, || "a pooled unordered access buffer".into());
    Some(buffer)
}

/// Blocks made, and the bytes of the slots in use.
#[cfg(test)]
fn census() -> (usize, u64) {
    [&POOL, &RESIDENT_CARD].into_iter().fold((0, 0), |(blocks, bytes), storage| {
        let guard = storage.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map_or((blocks, bytes), |pool| {
            let used: u64 = pool.blocks.iter().map(|b| u64::from(b.used.count_ones()) * SLOT).sum();
            (blocks + pool.blocks.len(), bytes + used)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_cover_the_slots_asked() {
        assert_eq!(mask(0, 1), 1);
        assert_eq!(mask(3, 2), 0b11000);
        assert_eq!(mask(0, 64), u128::from(u64::MAX));
        assert_eq!(mask(0, 128), u128::MAX);
        assert_eq!(find_slots(0, 128, 128), Some(0));
        assert_eq!(find_slots(1 << 64, 128, 128), None);
        assert_eq!(find_slots(1 << 63, 128, 64), Some(64));
        assert_eq!(mask(60, 4), 0xf << 60);
    }

    #[test]
    fn room_finds_runs_of_free_slots() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let mut pool = Pool::default();
        assert_eq!(pool.room(1), None, "no blocks");
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: BLOCK,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        unsafe { host.device.CreateHeap(&desc, &mut heap) }.unwrap();
        pool.blocks.push(Block {
            heap: Arc::new(heap.unwrap()),
            slots: 64,
            used: 0b1011,
        });
        assert_eq!(pool.room(1), Some((0, 2)));
        assert_eq!(pool.room(2), Some((0, 4)));
        pool.blocks[0].used = u128::from(u64::MAX >> 1);
        assert_eq!(pool.room(1), Some((0, 63)));
        assert_eq!(pool.room(2), None);

        // A trim between reservation and placement cannot drop the heap.
        pool.blocks[0].used = 0;
        let storage = Mutex::new(Some(pool));
        let reservation = reserve(&storage, 1).expect("reserve one slot");
        trim_storage(&storage, 0);
        assert_eq!(storage.lock().unwrap().as_ref().unwrap().blocks.len(), 1);
        let placed = finish_placement(&storage, &host.device, reservation, SLOT, SLOT)
            .expect("place the reserved slot");
        trim_storage(&storage, 0);
        assert_eq!(storage.lock().unwrap().as_ref().unwrap().blocks.len(), 1);
        drop(placed);
        trim_storage(&storage, 0);
        assert!(storage.lock().unwrap().as_ref().unwrap().blocks.is_empty());
    }

    /// A slot is placed again only once nothing but the pool holds the buffer
    /// that was there.
    #[test]
    fn a_slot_is_taken_again_only_when_nothing_holds_its_buffer() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let at = |r: &ID3D12Resource| unsafe { r.GetGPUVirtualAddress() };
        let held = buffer(&host.device, 64 << 10).expect("placed");
        let place = at(&held);
        // Many more while it is held: none lands on its slot.
        let others: Vec<_> = (0..200)
            .map(|_| buffer(&host.device, 256).expect("placed"))
            .collect();
        assert!(
            others.iter().all(|o| at(o) != place),
            "a held buffer's slot is not given out"
        );
        drop(others);
        drop(held);
        // Not held any more: its slot (and the others') come back.
        for storage in [&POOL, &RESIDENT_CARD] {
            reclaim(storage);
        }
        assert!(
            census().1 < 200 * SLOT,
            "the dropped buffers' slots are free again"
        );
    }
}
