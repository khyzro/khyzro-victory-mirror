//! Per-list descriptor caches, pending copy batches, table templates, and thread-local MirrorCache.

use super::*;

/// The resources a list's fresh tables show, one reference each, held by the
/// list until it has run (`crate::draw::State`, `VICTORY_LIST_HOLDS`, on; `0`:
/// each dynamic slot keeps its own, [`HostHeap::keep`]). A slot keeping its
/// own took a lock, a reference and a retirement for every entry of every
/// table made afresh, the references to the same few resources from every
/// translating thread at once: in a profile while moving, a fifth of those
/// threads' time. The list's slots are made null before they are given back
/// ([`HostHeap::null_range`]), so that none shows what the list let go of.
/// (A slot made so keeps whatever it kept before until made otherwise.)
pub(crate) type Held = std::collections::HashMap<usize, ID3D12Resource, std::hash::BuildHasherDefault<crate::host::AddressHash>>;

/// Whether a list's dynamic slots are made null views before they are
/// given back (`VICTORY_NULL_RELEASED`, on; `0`: not). Done on
/// `victory-later`, before the slots are given back (`crate::draw::State`):
/// on the thread that lands flights it was a fifth of that thread's time.
/// Without it a slot given back shows what its list held, freed later, to a
/// shader that picks a slot by a wrong index (session n02).
pub(crate) const fn null_released() -> bool {
    true
}

/// Whether lists hold what their tables show ([`Held`]).
pub(crate) const fn list_holds() -> bool {
    true
}

/// `resource` held by `held`, a reference taken the first time.
pub(super) fn hold(held: &mut Held, resource: Option<&ID3D12Resource>) {
    if let Some(r) = resource {
        held.entry(windows::core::Interface::as_raw(r) as usize).or_insert_with(|| r.clone());
    }
}

/// A block of null buffer views in a heap the card does not see, copied over
/// ranges of slots ([`HostHeap::null_range`]).
pub(super) fn nulls() -> Option<(D3D12_CPU_DESCRIPTOR_HANDLE, u32)> {
    const N: u32 = 4096;
    struct Block {
        _heap: ID3D12DescriptorHeap,
        start: usize,
    }
    // SAFETY: descriptor heaps are free-threaded; the block is only read.
    unsafe impl Send for Block {}
    // SAFETY: as above.
    unsafe impl Sync for Block {}
    static BLOCK: std::sync::OnceLock<Option<Block>> = std::sync::OnceLock::new();
    let block = BLOCK.get_or_init(|| {
        let host = host()?;
        // SAFETY: plain object creation; views made in its own slots.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: N,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            for i in 0..N as usize {
                null_buffer_view(D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * step });
            }
            Some(Block { _heap: heap, start })
        }
    });
    block.as_ref().map(|b| (D3D12_CPU_DESCRIPTOR_HANDLE { ptr: b.start }, N))
}

impl HostHeap {
    /// Slots `first..first + n` and their raw twins are null views (a
    /// list's, before they are given back: [`Held`]).
    pub(crate) fn null_range(&self, first: u32, n: u32) {
        if self.sampler {
            return;
        }
        for index in first..first + n {
            self.size_is(index, 0);
        }
        let (Some(host), Some((nulls, most))) = (host(), nulls()) else {
            return;
        };
        let copy = |to: u32, count: u32| {
            let mut done = 0;
            while done < count {
                let k = (count - done).min(most);
                // SAFETY: slots of our heap, and null views of a heap the
                // card does not see.
                unsafe {
                    host.device
                        .CopyDescriptorsSimple(k, self.cpu(to + done), nulls, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                };
                done += k;
            }
        };
        copy(first, n);
        let end = (first + n).min(self.twins.len() as u32);
        if first < end {
            let mut twin_min = u32::MAX;
            let mut twin_max = 0u32;
            for (offset, made) in self.twins[first as usize..end as usize].iter().enumerate() {
                if made.load(std::sync::atomic::Ordering::Relaxed) {
                    made.store(false, std::sync::atomic::Ordering::Relaxed);
                    let idx = first + offset as u32;
                    twin_min = twin_min.min(idx);
                    twin_max = twin_max.max(idx);
                }
            }
            if twin_min <= twin_max {
                copy(self.raw + twin_min, twin_max - twin_min + 1);
            }
        }
    }
}

/// What is known of a record a list's tables hold, in that recording of the
/// list ([`HostHeap::make_listed`]).
#[derive(Clone, Copy)]
pub(crate) struct Listed {
    pub(crate) kind: Option<victory_shader::native::ResourceType>,
    pub(crate) texture: bool,
    /// Read at this epoch of the list ([`crate::host::HostList::epoch`]) with
    /// this depth target tested: up to date; and whether it is that target's.
    pub(crate) ready: (u64, usize, bool),
    /// The title's slot last noted for it, and whether the draw read it.
    pub(crate) tabled: Option<(u32, bool)>,
}

/// Stack-buffered batch of single-descriptor CBV/SRV/UAV copies flushed in one
/// `ID3D12Device::CopyDescriptors` call per fresh table or template.
pub(crate) struct PendingCopies {
    pub(super) dst: [D3D12_CPU_DESCRIPTOR_HANDLE; 64],
    pub(super) src: [D3D12_CPU_DESCRIPTOR_HANDLE; 64],
    pub(super) len: usize,
}

impl PendingCopies {
    pub(crate) const fn new() -> Self {
        Self {
            dst: [D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0 }; 64],
            src: [D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0 }; 64],
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, dst: D3D12_CPU_DESCRIPTOR_HANDLE, src: D3D12_CPU_DESCRIPTOR_HANDLE) {
        if self.len == self.dst.len() {
            self.flush();
        }
        self.dst[self.len] = dst;
        self.src[self.len] = src;
        self.len += 1;
    }

    pub(crate) fn flush(&mut self) {
        #[cfg(feature = "diagnostics")]
        let _scope = crate::list::thin::long_ops::Span::begin("CopyDescriptors", false);
        let n = self.len;
        if n == 0 {
            return;
        }
        self.len = 0;
        let Some(host) = host() else { return };
        // SAFETY: all handles are valid slots of live CBV/SRV/UAV heaps;
        // flushed before any `ListViews` switch or restart.
        unsafe {
            if n == 1 {
                host.device.CopyDescriptorsSimple(1, self.dst[0], self.src[0], D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            } else {
                host.device.CopyDescriptors(
                    n as u32,
                    self.dst.as_ptr(),
                    None,
                    n as u32,
                    self.src.as_ptr(),
                    None,
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                );
            }
        }
    }
}

impl Drop for PendingCopies {
    fn drop(&mut self) {
        self.flush();
    }
}

pub(super) struct ListView {
    pub(super) view: View,
    /// Its descriptor's slot in [`ListViews`]; its raw twin's is the next.
    pub(super) at: u32,
    pub(super) twin: bool,
    /// Its entry in the table of view sizes ([`HostHeap::size_is`]).
    pub(super) size: u32,
    pub(super) kept: Kept,
    pub(super) listed: Listed,
    #[cfg(feature = "diagnostics")]
    pub(super) frozen_uav: Option<FrozenBufferUav>,
}

/// The descriptors a thread made for one recording of a list, by the record
/// they were made from, in a heap the card does not see.
///
/// The title's culling and lighting dispatches each bind a table of their own
/// that differs in one constant buffer, and the same thirty views beside it:
/// each was found, checked, made and brought up to date anew for every
/// dispatch, some 2,500 indirect dispatches in the one recording job the
/// frame waits for last (timeline waits-2: 24 of 65 ms). Here a list makes a
/// view once, as it makes a table once (`crate::draw::State::tables`), and
/// copies its descriptor.
pub(super) struct ListViews {
    pub(super) recording: u64,
    pub(super) heap: ID3D12DescriptorHeap,
    pub(super) step: usize,
    pub(super) start: usize,
    pub(super) made: std::collections::HashMap<[u32; 3], ListView, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
}

impl ListViews {
    pub(super) const SLOTS: u32 = 8192;

    /// Emptied for another recording.
    pub(super) fn clear(&mut self) {
        self.made.clear();
    }

    pub(super) fn new() -> Option<ListViews> {
        let host = host()?;
        // SAFETY: plain object creation.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: Self::SLOTS,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some(ListViews {
                recording: 0,
                heap,
                step,
                start,
                made: Default::default(),
            })
        }
    }

    pub(super) fn slot(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(i < Self::SLOTS && !windows::core::Interface::as_raw(&self.heap).is_null());
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + i as usize * self.step }
    }
}

thread_local! {
    pub(super) static LIST_VIEWS: std::cell::RefCell<Option<ListViews>> = const { std::cell::RefCell::new(None) };
}

// A recording moves between workers, so both its cache and its completion
// marker must share a shard keyed by recording, rather than by worker.
const PARKED_SHARDS: usize = 16;
static PARKED: [Mutex<Option<Parked>>; PARKED_SHARDS] =
    [const { Mutex::new(None) }; PARKED_SHARDS];
static EMPTY_LIST_VIEWS: Mutex<Vec<ListViews>> = Mutex::new(Vec::new());

#[derive(Default)]
struct Parked {
    by_recording: std::collections::HashMap<u64, ListViews>,
    /// Recordings done while a thread held their views.
    done: std::collections::HashSet<u64>,
}

fn parked_shard(recording: u64) -> &'static Mutex<Option<Parked>> {
    &PARKED[recording as usize % PARKED_SHARDS]
}

/// Parks a recording's descriptor templates for the next translating
/// worker. Returns an already-completed cache or a capacity eviction to
/// clear after leaving the shard.
fn park_list_views(views: ListViews) -> Option<ListViews> {
    let recording = views.recording;
    let mut guard = parked_shard(recording).lock().unwrap_or_else(|e| e.into_inner());
    let parked = guard.get_or_insert_with(Parked::default);
    if parked.done.remove(&recording) {
        return Some(views);
    }
    const LIMIT: usize = 512 / PARKED_SHARDS;
    let old = parked.by_recording.insert(recording, views);
    if old.is_some() || parked.by_recording.len() <= LIMIT {
        return old;
    }
    let evict = parked.by_recording.keys().copied().find(|&id| id != recording)?;
    parked.by_recording.remove(&evict)
}

/// Caps deferred switch-path recycles so queued descriptor heaps stay bounded.
const SWITCH_RECYCLE_LIMIT: usize = 32;
static SWITCH_RECYCLE_QUEUED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Clearing can release driver resources. Call with no park or pool lock held.
fn recycle_list_views(mut views: ListViews) {
    views.clear();
    let mut empty = EMPTY_LIST_VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    if empty.len() < 64 {
        empty.push(views);
    }
}

fn recycle_list_views_deferred(views: ListViews) {
    use std::sync::atomic::Ordering;
    let reserved = SWITCH_RECYCLE_QUEUED
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < SWITCH_RECYCLE_LIMIT).then_some(n + 1))
        .is_ok();
    if reserved {
        crate::host::later(move || {
            recycle_list_views(views);
            SWITCH_RECYCLE_QUEUED.fetch_sub(1, Ordering::AcqRel);
        });
    } else {
        recycle_list_views(views);
    }
}

/// The views of `recording` for this thread, `held` (another recording's,
/// or none) put down.
pub(super) fn switch_list_views(held: Option<ListViews>, recording: u64) -> Option<ListViews> {
    #[cfg(feature = "diagnostics")]
    let _scope = crate::list::thin::long_ops::Span::begin("ListViewsSwitch", false);
    if let Some(stale) = held.and_then(park_list_views) {
        recycle_list_views_deferred(stale);
    }
    let found = parked_shard(recording)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|parked| parked.by_recording.remove(&recording));
    if let Some(found) = found {
        return Some(found);
    }
    let empty = EMPTY_LIST_VIEWS.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let mut views = empty.or_else(ListViews::new)?;
    views.recording = recording;
    Some(views)
}

/// `recording` is done: its views are emptied for another, now or when the
/// thread holding them puts them down.
pub(crate) fn list_views_done(recording: u64) {
    if recording == 0 {
        return;
    }
    let stale = {
        let mut guard = parked_shard(recording).lock().unwrap_or_else(|e| e.into_inner());
        let parked = guard.get_or_insert_with(Parked::default);
        let views = parked.by_recording.remove(&recording);
        if views.is_none() {
            if parked.done.len() >= 4096 / PARKED_SHARDS {
                parked.done.clear();
            }
            parked.done.insert(recording);
        }
        views
    };
    if let Some(stale) = stale {
        // Completed flights already recycle on the worker. The switch path
        // recycles synchronously outside its shard, limiting queued heaps.
        crate::host::later(move || recycle_list_views(stale));
    }
}

/// The view the record `words` names, as this thread made it for `recording`.
pub(crate) fn listed_view(recording: u64, words: [u32; 3]) -> Option<View> {
    LIST_VIEWS.with(|views| {
        let views = views.borrow();
        let views = views.as_ref().filter(|v| v.recording == recording)?;
        views.made.get(&words).map(|m| m.view.clone())
    })
}

/// Notes what is known of the record `words` in `recording`.
pub(crate) fn note_listed(recording: u64, words: [u32; 3], listed: Listed) {
    LIST_VIEWS.with(|views| {
        if let Some(views) = views.borrow_mut().as_mut().filter(|v| v.recording == recording)
            && let Some(made) = views.made.get_mut(&words)
        {
            made.listed = listed;
        }
    });
}

/// Views a recording's [`ListViews`] had no room left for since the last
/// line (made slot by slot instead, and its tables get no template).
pub(super) static VIEWS_FULL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`VIEWS_FULL`], taken.
pub(crate) fn views_full() -> u64 {
    VIEWS_FULL.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// Whether a list makes a view its tables hold once.
pub(crate) const fn list_views() -> bool {
    true
}

/// Buffer views a thread made for title slots, by their record (`key`: the
/// entry and its generation), in a heap the card does not see, with the host
/// copy's counts they were made at (`crate::shadow::copies_stamp`)
/// (`VICTORY_MIRROR_CACHE`, on; `0`: made every time). A draw's table lies in
/// new title slots each draw (the title's ring of tables), with the same
/// records as the draw before: each buffer view was found, checked and made
/// again (`make_twinned`, a seventh of the translating threads' time in a
/// profile with tables kept at the title's slots). Copied from here while
/// the record still names that view and no copy in its memory changed.
/// Pre-parsed metadata for a buffer view cached in [`MirrorCache`] so repeat
/// draws skip re-parsing `view_stride`, `view_kind`, `view_address`,
/// `view_size`, and `buffer_range` on cache hits.
#[derive(Clone, Copy)]
pub(super) struct BufferMeta {
    pub(super) stride: Option<u32>,
    pub(super) kind: u32,
    pub(super) address: u64,
    pub(super) size: u32,
    pub(super) stamp_range: (u64, u64),
}

impl BufferMeta {
    pub(super) fn from_view(view: &View, stamp_range: (u64, u64)) -> Self {
        Self {
            stride: view_stride(view),
            kind: view_kind(view),
            address: view_address(view).unwrap_or(0),
            size: view_size(view),
            stamp_range,
        }
    }
}

/// Title range `(address, len)` for [`MirrorCache`] stamp tracking, or `None`
/// if `view` is not a cacheable buffer view.
pub(super) fn mirror_cache_range(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Constant(..) => None,
        View::Placed(_, resource, desc) if resource[0] == 1 => {
            let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            (len > 0).then_some((address, len))
        }
        View::Placed(..) => None,
        _ if view.is_buffer() => buffer_range(view),
        _ => None,
    }
}

/// (Place, whether a twin was made, stamp, kept resource, metadata, view.)
pub(super) type MirrorEntry = (u32, bool, (u64, u64, u64), Kept, BufferMeta, View);
pub(super) type MirrorMap = std::collections::HashMap<u64, MirrorEntry, std::hash::BuildHasherDefault<crate::host::AddressHash>>;

const MIRROR_SHARD_COUNT: usize = 16;

pub(super) enum MirrorEntries {
    Single(MirrorMap),
    Sharded { maps: Box<[MirrorMap; MIRROR_SHARD_COUNT]>, len: usize },
}

impl Default for MirrorEntries {
    fn default() -> Self {
        // The runtime recognizes the profile after the title patches are
        // verified. Only the environment override is read once.
        static OVERRIDE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
        let requested = *OVERRIDE.get_or_init(|| {
            victory_core::env::var_os("VICTORY_MIRROR_CACHE_SHARDS").map(|value| value != "0")
        });
        if requested.unwrap_or_else(victory_core::config::native_1440p60_defaults) {
            static NOTED: std::sync::Once = std::sync::Once::new();
            NOTED.call_once(|| {
                let source = if requested.is_none() { "profile" } else { "environment" };
                tracing::info!(target: "victory_gpu::native60_memory", source, "descriptor mirror cache sharding enabled");
            });
            Self::Sharded { maps: Box::new(std::array::from_fn(|_| MirrorMap::default())), len: 0 }
        } else {
            Self::Single(MirrorMap::default())
        }
    }
}

impl MirrorEntries {
    fn shard(key: u64) -> usize {
        // Do not select the shard with the same hash bits as the table.
        let mixed = (key ^ key.rotate_left(31)).wrapping_mul(0xd6e8_feb8_6659_fd93);
        (mixed >> 60) as usize
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Single(map) => map.len(),
            Self::Sharded { len, .. } => *len,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn get(&self, key: &u64) -> Option<&MirrorEntry> {
        match self {
            Self::Single(map) => map.get(key),
            Self::Sharded { maps, .. } => maps[Self::shard(*key)].get(key),
        }
    }

    pub(super) fn insert(&mut self, key: u64, value: MirrorEntry) -> &MirrorEntry {
        use std::collections::hash_map::Entry;
        match self {
            Self::Single(map) => map.entry(key).insert_entry(value).into_mut(),
            Self::Sharded { maps, len } => match maps[Self::shard(key)].entry(key) {
                Entry::Occupied(mut entry) => {
                    entry.insert(value);
                    entry.into_mut()
                }
                Entry::Vacant(entry) => {
                    *len += 1;
                    entry.insert(value)
                }
            },
        }
    }
}

pub(super) struct MirrorCache {
    pub(super) heap: ID3D12DescriptorHeap,
    pub(super) start: usize,
    pub(super) step: usize,
    /// Record â†’ (place, whether a twin was made, the stamp, what it keeps, cached buffer metadata, cached View).
    pub(super) made: MirrorEntries,
    /// The frame it was last begun anew in.
    pub(super) begun: u64,
    /// [`MIRROR_ROUND`] when it was begun anew.
    pub(super) round: u64,
}

/// Moved on when the PC's memory runs short ([`mirror_caches_anew`]): every
/// thread's [`MirrorCache`] then begins anew at its next use.
pub(super) static MIRROR_ROUND: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Has every thread's [`MirrorCache`] begin anew at its next use, letting go
/// of the host copies its views keep. Each of the twelve translating threads
/// keeps up to 32,768 views for up to 240 frames (10 s), and a window of
/// title memory one of them keeps is not let go (`crate::shadow::let_go_idle`
/// sees it held): with the commit running out, that is 10 s more of windows.
pub(crate) fn mirror_caches_anew() {
    MIRROR_ROUND.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

impl MirrorCache {
    /// Room for 32,768 views a thread. With 4,096 (8,192 slots), each of the
    /// twelve translating threads made 4,500 buffer views a frame and began
    /// its cache anew about once a frame: 9,510 views a frame found in it of
    /// 64,000 (play-1127-1010), the rest made again (`make_twinned`, a
    /// seventh of the translating threads' time).
    pub(super) const SLOTS: u32 = 65536;
    /// Frames after which a cache is begun anew whether full or not, so the
    /// host copies its views keep are not held long after the title let
    /// them go.
    pub(super) const FRAMES: u64 = 240;

    pub(super) fn new() -> Option<Self> {
        let host = host()?;
        // SAFETY: plain object creation.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: Self::SLOTS,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some(MirrorCache {
                heap,
                start,
                step,
                made: Default::default(),
                begun: crate::frame::current(),
                round: MIRROR_ROUND.load(std::sync::atomic::Ordering::Relaxed),
            })
        }
    }

    pub(super) fn slot(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let _ = &self.heap;
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + i as usize * self.step }
    }
}

thread_local! {
    pub(super) static MIRROR_CACHE: std::cell::RefCell<Option<MirrorCache>> = const { std::cell::RefCell::new(None) };
}

pub(super) const fn mirror_cache_on() -> bool {
    true
}

/// What a slot made by [`made_view`] is to keep: the host resource it views,
/// as [`make_twinned`] gave it, or lent by this thread's [`MirrorCache`].
pub(super) enum KeepIt<'a> {
    Owned(Kept),
    Lent(Option<&'a ID3D12Resource>),
}

/// Whether a slot made from this thread's [`MirrorCache`] keeps the
/// resource the cache holds without a reference of its own when it keeps
/// that one already (`VICTORY_KEEP_LENT`, on; `0`: a new reference handed
/// out each time, let go again at once when the slot held the same). The
/// title's per-draw views lie in a few big buffers: the slot held the same
/// buffer nearly always, and taking and letting go of a reference to it from
/// every translating thread was one count all of them shared (3 % of their
/// time in a profile while driving).
pub(super) const fn keep_lent() -> bool {
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MadeIn {
    None,
    Staged,
    Direct { twinned: bool },
}

/// [`made_view_with`], with what the slot is to keep handed to `keep` (lent
/// where it can be, [`keep_lent`]) instead of cloned. Copies directly from
/// [`MirrorCache`] into `dst`/`dst_twin` without hopping through the staging
/// slot, returning [`MadeIn::Direct`] so the caller skips `put`/`put_twin`.
pub(super) fn made_view_keep(
    key: u64,
    view: &View,
    sampler: bool,
    dst: D3D12_CPU_DESCRIPTOR_HANDLE,
    dst_twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    keep: impl FnOnce(KeepIt<'_>),
) -> MadeIn {
    if !keep_lent() {
        let mut out = None;
        let made = made_view_with(key, view, sampler, dst, dst_twin, &mut |kept| {
            out = Some(match kept {
                KeepIt::Owned(kept) => kept,
                KeepIt::Lent(kept) => kept.cloned(),
            });
        });
        if let Some(kept) = out {
            keep(KeepIt::Owned(kept));
        }
        return made;
    }
    let mut keep = Some(keep);
    made_view_with(key, view, sampler, dst, dst_twin, &mut |kept| {
        if let Some(keep) = keep.take() {
            keep(kept);
        }
    })
}

/// [`make_twinned`] for a title slot made from record `key`, from this
/// thread's [`MirrorCache`] when it holds the view made at the same counts,
/// handing what the slot keeps to `keep` (once, if made).
pub(super) fn made_view_with(
    key: u64,
    view: &View,
    sampler: bool,
    dst: D3D12_CPU_DESCRIPTOR_HANDLE,
    dst_twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    keep: &mut dyn FnMut(KeepIt<'_>),
) -> MadeIn {
    let make_staged = |keep: &mut dyn FnMut(KeepIt<'_>)| {
        let at = staged(sampler, 0).unwrap_or(dst);
        let twin = dst_twin.map(|t| staged(sampler, 1).unwrap_or(t));
        if make_twinned_keep(view, at, twin, keep) {
            MadeIn::Staged
        } else {
            MadeIn::None
        }
    };
    let range = mirror_cache_range(view);
    let Some((address, len)) = mirror_cache_on().then_some(range).flatten() else {
        return make_staged(keep);
    };
    let Some(stamp) = crate::shadow::copies_stamp(address, len.max(1)) else {
        return make_staged(keep);
    };
    let Some(host) = host() else { return MadeIn::None };
    let copy = |from: D3D12_CPU_DESCRIPTOR_HANDLE, to: D3D12_CPU_DESCRIPTOR_HANDLE| {
        // SAFETY: a slot of a heap the card does not see, and one of ours.
        unsafe { host.device.CopyDescriptorsSimple(1, to, from, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    };
    MIRROR_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.is_none() {
            *cache = MirrorCache::new();
        }
        let Some(cache) = cache.as_mut() else {
            return make_staged(keep);
        };
        // Memory short ([`mirror_caches_anew`]): begun anew first.
        let round = MIRROR_ROUND.load(std::sync::atomic::Ordering::Relaxed);
        if cache.round != round {
            cache.round = round;
            cache.begun = crate::frame::current();
            let old = std::mem::take(&mut cache.made);
            if !old.is_empty() {
                crate::host::later(move || drop(old));
            }
        }
        if let Some((place, twinned, made_at, kept, _, _)) = cache.made.get(&key)
            && *made_at == stamp
        {
            copy(cache.slot(*place), dst);
            if *twinned && let Some(dst_twin) = dst_twin {
                copy(cache.slot(*place + 1), dst_twin);
            }
            bump(&MIRROR_HITS, 4);
            keep(KeepIt::Lent(kept.as_ref()));
            return MadeIn::Direct { twinned: *twinned };
        }
        // Full, or old: begun anew (what it kept goes with it, let go on the
        // thread of things let go later).
        let frame = crate::frame::current();
        if 2 * cache.made.len() as u32 + 2 > MirrorCache::SLOTS || frame >= cache.begun + MirrorCache::FRAMES {
            let old = std::mem::take(&mut cache.made);
            cache.begun = frame;
            if !old.is_empty() {
                crate::host::later(move || drop(old));
            }
        }
        let place = cache.made.get(&key).map_or(2 * cache.made.len() as u32, |e| e.0);
        let Some(kept) = with_own_twin(cache.slot(place + 1), || make_twinned(view, cache.slot(place), Some(cache.slot(place + 1)))) else {
            return MadeIn::None;
        };
        let twinned = twinned(view);
        let meta = BufferMeta::from_view(view, (address, len));
        copy(cache.slot(place), dst);
        if twinned && let Some(dst_twin) = dst_twin {
            copy(cache.slot(place + 1), dst_twin);
        }
        // (The cache keeps the reference made; the slot is lent it.)
        let entry = cache.made.insert(key, (place, twinned, stamp, kept, meta, view.clone()));
        keep(KeepIt::Lent(entry.3.as_ref()));
        MadeIn::Direct { twinned }
    })
}

/// Title slots made from [`MirrorCache`] since the last line.
pub(super) static MIRROR_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`MIRROR_HITS`].
pub(crate) fn mirror_hits() -> u64 {
    MIRROR_HITS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

thread_local! {
    /// Counts of this thread not added to their counters yet ([`bump`]).
    pub(super) static BUMPS: std::cell::Cell<[u32; 5]> = const { std::cell::Cell::new([0; 5]) };
}

/// One more for `counter` (the `which`th of [`BUMPS`]), added in batches of
/// 64: `note_buffer` counted each slot made, from every thread that makes
/// slots, on the same few lines (with the rest of it, a tenth of the views
/// threads' time).
pub(super) fn bump(counter: &std::sync::atomic::AtomicU64, which: usize) {
    BUMPS.with(|b| {
        let mut all = b.get();
        all[which] += 1;
        if all[which] >= 64 {
            counter.fetch_add(u64::from(all[which]), std::sync::atomic::Ordering::Relaxed);
            all[which] = 0;
        }
        b.set(all);
    });
}

/// Dynamic slots taken at a time by a translating thread (one 16-word bitmap
/// group).
pub(super) const CHUNK: u32 = 1024;
const CHUNK_WORDS: usize = (CHUNK as usize) / 64;

/// Compact 1-bit-per-slot dynamic allocation bitmap with per-chunk occupancy
/// summaries (`1` = taken, `0` = free).
///
/// Compared to `Vec<bool>`, this shrinks the locked allocator state by 8x
/// (48.8 KiB on 393K NVIDIA heaps, 130.1 KiB on uncapped 1M AMD heaps), scans
/// 64 free or full slots at once, and makes whole-chunk selection O(chunks / 64).
pub(super) struct SlotBits {
    len: usize,
    whole_chunks: usize,
    bits: Vec<u64>,
    chunk_used: Vec<u16>,
    chunk_free: Vec<u64>,
}

impl SlotBits {
    pub(super) fn new(len: usize) -> Self {
        let mut bits = vec![0u64; len.div_ceil(64)];
        if !len.is_multiple_of(64)
            && let Some(last) = bits.last_mut()
        {
            *last = !0u64 << (len % 64);
        }
        let whole_chunks = len / CHUNK as usize;
        let chunk_used = vec![0u16; whole_chunks];
        let mut chunk_free = vec![u64::MAX; whole_chunks.div_ceil(64)];
        if !whole_chunks.is_multiple_of(64)
            && let Some(last) = chunk_free.last_mut()
        {
            *last = (1u64 << (whole_chunks % 64)) - 1;
        }
        Self {
            len,
            whole_chunks,
            bits,
            chunk_used,
            chunk_free,
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(super) fn get(&self, idx: usize) -> Option<bool> {
        (idx < self.len).then(|| (self.bits[idx / 64] >> (idx % 64)) & 1 != 0)
    }

    #[inline]
    fn inc_chunk_used(&mut self, c: usize, delta: u32) {
        if c < self.whole_chunks && delta > 0 {
            if self.chunk_used[c] == 0 {
                self.chunk_free[c / 64] &= !(1u64 << (c % 64));
            }
            self.chunk_used[c] += delta as u16;
        }
    }

    #[inline]
    fn dec_chunk_used(&mut self, c: usize, delta: u32) {
        if c < self.whole_chunks && delta > 0 {
            self.chunk_used[c] -= delta as u16;
            if self.chunk_used[c] == 0 {
                self.chunk_free[c / 64] |= 1u64 << (c % 64);
            }
        }
    }

    fn update_range(&mut self, start: usize, end: usize, mark: bool) -> u32 {
        let end = end.min(self.len);
        if start >= end {
            return 0;
        }
        let first_w = start / 64;
        let last_w = (end - 1) / 64;
        let mut changed = 0u32;
        for w in first_w..=last_w {
            let lo = if w == first_w { start % 64 } else { 0 };
            let hi = if w == last_w { (end - 1) % 64 + 1 } else { 64 };
            let mask = (!0u64 << lo) & (!0u64 >> (64 - hi));
            let old = self.bits[w];
            let delta = if mark {
                (!old & mask).count_ones()
            } else {
                (old & mask).count_ones()
            };
            if delta > 0 {
                if mark {
                    self.bits[w] = old | mask;
                    self.inc_chunk_used(w / CHUNK_WORDS, delta);
                } else {
                    self.bits[w] = old & !mask;
                    self.dec_chunk_used(w / CHUNK_WORDS, delta);
                }
                changed += delta;
            }
        }
        changed
    }

    /// Marks `[start, end)` taken and returns how many previously free slots
    /// were marked.
    pub(super) fn set_range(&mut self, start: usize, end: usize) -> u32 {
        self.update_range(start, end, true)
    }

    /// Marks `[start, end)` free and returns how many previously taken slots
    /// were freed (idempotent on already-free slots).
    pub(super) fn clear_range(&mut self, start: usize, end: usize) -> u32 {
        self.update_range(start, end, false)
    }

    fn find_free_chunk_in(&self, from: usize, to: usize) -> Option<usize> {
        if from >= to {
            return None;
        }
        let first_w = from / 64;
        let last_w = (to - 1) / 64;
        for (i, &w_bits) in self.chunk_free[first_w..=last_w].iter().enumerate() {
            let mut word = w_bits;
            if i == 0 {
                word &= !0u64 << (from % 64);
            }
            if word != 0 {
                let c = (first_w + i) * 64 + word.trailing_zeros() as usize;
                if c < to {
                    return Some(c);
                }
            }
        }
        None
    }

    /// Finds the first completely free chunk starting from `start_chunk`
    /// (wrapping around `whole_chunks`), marks all its slots taken, and returns
    /// its chunk index.
    pub(super) fn take_free_chunk(&mut self, start_chunk: usize) -> Option<usize> {
        if self.whole_chunks == 0 {
            return None;
        }
        let start = start_chunk % self.whole_chunks;
        let c = self
            .find_free_chunk_in(start, self.whole_chunks)
            .or_else(|| self.find_free_chunk_in(0, start))?;
        let base = c * CHUNK_WORDS;
        self.bits[base..base + CHUNK_WORDS].fill(u64::MAX);
        self.chunk_used[c] = CHUNK as u16;
        self.chunk_free[c / 64] &= !(1u64 << (c % 64));
        Some(c)
    }

    /// Frees every slot in chunk `c` and returns how many taken slots were freed.
    pub(super) fn clear_chunk(&mut self, c: usize) -> u32 {
        if c >= self.whole_chunks {
            return 0;
        }
        let base = c * CHUNK_WORDS;
        let mut given = 0u32;
        for word in &mut self.bits[base..base + CHUNK_WORDS] {
            if *word != 0 {
                given += word.count_ones();
                *word = 0;
            }
        }
        if given > 0 {
            self.chunk_used[c] = 0;
            self.chunk_free[c / 64] |= 1u64 << (c % 64);
        }
        given
    }

    fn scan_range(&self, start: usize, end: usize, n: usize) -> Option<usize> {
        if n == 0 || end.saturating_sub(start) < n {
            return None;
        }
        let first_w = start / 64;
        let last_w = (end - 1) / 64;
        let mut run_start = 0usize;
        let mut run = 0usize;
        for (i, &taken) in self.bits[first_w..=last_w].iter().enumerate() {
            let w = first_w + i;
            let lo = if w == first_w { start % 64 } else { 0 };
            let hi = if w == last_w { (end - 1) % 64 + 1 } else { 64 };
            if lo == 0 && hi == 64 {
                if taken == u64::MAX {
                    run = 0;
                    continue;
                }
                if taken == 0 {
                    if run == 0 {
                        run_start = w * 64;
                    }
                    run += 64;
                    if run >= n {
                        return Some(run_start);
                    }
                    continue;
                }
            }
            let mut pos = lo;
            while pos < hi {
                let rem_len = hi - pos;
                let rem = taken >> pos;
                if rem & 1 != 0 {
                    let ones = (!rem).trailing_zeros() as usize;
                    pos += ones.min(rem_len);
                    run = 0;
                } else {
                    let zeros = rem.trailing_zeros() as usize;
                    let z = zeros.min(rem_len);
                    if run == 0 {
                        run_start = w * 64 + pos;
                    }
                    run += z;
                    if run >= n {
                        return Some(run_start);
                    }
                    pos += z;
                }
            }
        }
        None
    }

    /// Finds the first contiguous run of `n` free slots, searching
    /// `[cursor, len)` and then `[0, (cursor + n - 1).min(len))` without
    /// wrapping a single run past `len`.
    pub(super) fn find_free_run(&self, cursor: usize, n: usize) -> Option<usize> {
        if n == 0 || n > self.len {
            return None;
        }
        let cursor = cursor.min(self.len);
        if let Some(found) = self.scan_range(cursor, self.len, n) {
            return Some(found);
        }
        let second_end = cursor.saturating_add(n.saturating_sub(1)).min(self.len);
        self.scan_range(0, second_end, n)
    }
}

#[cfg(test)]
#[test]
pub(super) fn portable_view_heaps_reserve_enough_dynamic_slots_for_nvidia() {
    let null = PORTABLE_VIEWS - 1;
    assert_eq!(dynamic_slots_for(1_500_000, null, None, false), PORTABLE_DYNAMIC_DEFAULT);
    assert_eq!(dynamic_slots_for(1_500_000, null, None, true), PORTABLE_DYNAMIC_DEFAULT);
    assert_eq!(dynamic_slots_for(1_500_000, null, Some(400_000), true), 400_000);
    assert_eq!(dynamic_slots_for(1_500_000, null, Some(900_000), true), PORTABLE_DYNAMIC_CAP);
    // Uncapped AMD heap still scales up to 4x DYNAMIC.
    assert_eq!(dynamic_slots_for(1_000_000, UNCAPPED_VIEWS - 1, None, false), DYNAMIC << 2);
}

#[cfg(test)]
#[test]
pub(super) fn find_free_run_matches_linear_scan_with_word_skip_and_wraparound() {
    let mut taken = SlotBits::new(64);
    taken.set_range(0, 64);
    // Free run crossing cursor=5 without wrapping end.
    taken.clear_range(3, 8);
    assert_eq!(taken.find_free_run(5, 5), Some(3));
    assert_eq!(taken.find_free_run(5, 6), None);
    // Free run near end after multiple all-taken slots.
    taken.clear_range(57, 62);
    assert_eq!(taken.find_free_run(10, 5), Some(57));
    // Must not wrap a single run across index 63 -> 0.
    taken.set_range(0, 64);
    taken.clear_range(61, 64);
    taken.clear_range(0, 3);
    assert_eq!(taken.find_free_run(32, 4), None);
    assert_eq!(taken.find_free_run(32, 3), Some(61));
    assert_eq!(taken.find_free_run(62, 3), Some(0));
}

#[cfg(test)]
fn oracle_find_free_run(taken: &[bool], cursor: usize, n: usize) -> Option<usize> {
    fn scan(slice: &[bool], n: usize) -> Option<usize> {
        if n == 0 || slice.len() < n {
            return None;
        }
        let mut run = 0usize;
        for (i, &t) in slice.iter().enumerate() {
            if !t {
                run += 1;
                if run == n {
                    return Some(i + 1 - n);
                }
            } else {
                run = 0;
            }
        }
        None
    }
    let end = taken.len();
    if n == 0 || n > end {
        return None;
    }
    let cursor = cursor.min(end);
    if let Some(off) = scan(&taken[cursor..end], n) {
        return Some(cursor + off);
    }
    let second_end = cursor.saturating_add(n.saturating_sub(1)).min(end);
    scan(&taken[..second_end], n)
}

#[cfg(test)]
fn assert_slot_bits_match_oracle(bits: &SlotBits, oracle: &[bool]) {
    assert_eq!(bits.len, oracle.len());
    for (idx, &want) in oracle.iter().enumerate() {
        let got = (bits.bits[idx / 64] >> (idx % 64)) & 1 != 0;
        assert_eq!(got, want, "slot {idx} mismatch (len={})", oracle.len());
    }
    for (c, &used) in bits.chunk_used.iter().enumerate() {
        let chunk = &oracle[c * CHUNK as usize..(c + 1) * CHUNK as usize];
        let want_used = chunk.iter().filter(|&&t| t).count() as u16;
        assert_eq!(used, want_used, "chunk {c} used mismatch");
        let is_free = (bits.chunk_free[c / 64] >> (c % 64)) & 1 != 0;
        assert_eq!(is_free, want_used == 0, "chunk {c} free bit mismatch");
    }
}

#[cfg(test)]
#[test]
pub(super) fn slot_bits_matches_vec_bool_oracle_across_random_operations() {
    let mut seed = 0x517c_c1b7_2722_0a95u64;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for &len in &[1usize, 63, 64, 65, 1023, 1024, 1025, 2500, 4096] {
        let mut bits = SlotBits::new(len);
        let mut oracle = vec![false; len];
        assert_slot_bits_match_oracle(&bits, &oracle);

        for step in 0..800 {
            let op = next_u64() % 5;
            match op {
                0 | 1 => {
                    let cursor = (next_u64() as usize) % (len + 4);
                    let max_n = (len / 4).clamp(1, 300);
                    let n = if next_u64() % 8 == 0 {
                        0
                    } else if next_u64() % 10 == 0 {
                        len + 1
                    } else {
                        1 + (next_u64() as usize) % max_n
                    };
                    let got = bits.find_free_run(cursor, n);
                    let want = oracle_find_free_run(&oracle, cursor, n);
                    assert_eq!(got, want, "find_free_run len={len} step={step} cursor={cursor} n={n}");
                    if let Some(first) = got {
                        let got_added = bits.set_range(first, first + n);
                        let mut want_added = 0u32;
                        for slot in &mut oracle[first..first + n] {
                            if !*slot {
                                *slot = true;
                                want_added += 1;
                            }
                        }
                        assert_eq!(got_added, want_added);
                    }
                }
                2 => {
                    // Arbitrary overlapping / double-free / out-of-bounds range clear.
                    let start = (next_u64() as usize) % (len + 2);
                    let count = (next_u64() as usize) % 256;
                    let end = start.saturating_add(count);
                    let got_cleared = bits.clear_range(start, end);
                    let mut want_cleared = 0u32;
                    let clamped_end = end.min(len);
                    if start < clamped_end {
                        for slot in &mut oracle[start..clamped_end] {
                            if *slot {
                                *slot = false;
                                want_cleared += 1;
                            }
                        }
                    }
                    assert_eq!(got_cleared, want_cleared, "clear_range len={len} step={step}");
                }
                3 => {
                    let start_chunk = (next_u64() as usize) % (len / CHUNK as usize).max(1).saturating_add(2);
                    let got_chunk = bits.take_free_chunk(start_chunk);
                    let whole = len / CHUNK as usize;
                    let want_chunk = if whole == 0 {
                        None
                    } else {
                        let s = start_chunk % whole;
                        (0..whole)
                            .map(|d| (s + d) % whole)
                            .find(|&c| !oracle[c * CHUNK as usize..(c + 1) * CHUNK as usize].iter().any(|&t| t))
                    };
                    assert_eq!(got_chunk, want_chunk, "take_free_chunk len={len} step={step}");
                    if let Some(c) = want_chunk {
                        oracle[c * CHUNK as usize..(c + 1) * CHUNK as usize].fill(true);
                    }
                }
                _ => {
                    let whole = len / CHUNK as usize;
                    let c = (next_u64() as usize) % whole.saturating_add(2).max(1);
                    let got_given = bits.clear_chunk(c);
                    let want_given = if c < whole {
                        let slice = &mut oracle[c * CHUNK as usize..(c + 1) * CHUNK as usize];
                        let cnt = slice.iter().filter(|&&t| t).count() as u32;
                        slice.fill(false);
                        cnt
                    } else {
                        0
                    };
                    assert_eq!(got_given, want_given, "clear_chunk len={len} step={step}");
                }
            }
            assert_slot_bits_match_oracle(&bits, &oracle);
        }
    }
}

#[cfg(test)]
#[test]
pub(super) fn slot_bits_edge_cases_across_word_and_chunk_boundaries() {
    // Non-64-aligned length with multi-word & cross-chunk free runs.
    let len = 2100usize;
    let mut bits = SlotBits::new(len);
    assert_eq!(bits.find_free_run(0, 2100), Some(0));
    assert_eq!(bits.find_free_run(0, 2101), None);
    // Tail sentinel bits past `len` must prevent overrun.
    assert_eq!(bits.set_range(0, 2000), 2000);
    assert_eq!(bits.find_free_run(2000, 100), Some(2000));
    assert_eq!(bits.find_free_run(2000, 101), None);

    // Run crossing 64-bit word boundary (bits 60..132 = 72 slots) and chunk boundary (1020..1036).
    bits.set_range(0, len);
    assert_eq!(bits.clear_range(60, 132), 72);
    assert_eq!(bits.find_free_run(0, 72), Some(60));
    assert_eq!(bits.find_free_run(61, 72), Some(60));
    assert_eq!(bits.find_free_run(61, 73), None);
    // Idempotent double-clear of a partially already-free cross-chunk range.
    assert_eq!(bits.clear_range(1020, 1036), 16);
    assert_eq!(bits.clear_range(1016, 1040), 8);
    assert_eq!(bits.find_free_run(900, 24), Some(1016));

    // Chunk free summary across >64 chunks (multi-word `chunk_free` bitmap).
    let big_chunks = 70usize;
    let mut big = SlotBits::new(big_chunks * CHUNK as usize);
    for c in 0..68 {
        assert_eq!(big.take_free_chunk(c), Some(c));
    }
    // Wrap around from chunk 69 -> chunk 68 -> none -> release chunk 3 -> take wraps to 3.
    assert_eq!(big.take_free_chunk(69), Some(69));
    assert_eq!(big.take_free_chunk(69), Some(68));
    assert_eq!(big.take_free_chunk(0), None);
    assert_eq!(big.clear_chunk(3), CHUNK);
    assert_eq!(big.take_free_chunk(50), Some(3));
}
