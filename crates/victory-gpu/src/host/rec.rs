//! A host list's D3D12 list, with barrier calls joined
//! (`VICTORY_JOIN_BARRIERS=1`; off by default; A/B-able with
//! `VICTORY_AB=<s>,VICTORY_JOIN_BARRIERS`).
//!
//! The state changes the host asks for (`crate::list::ensure_state`, the
//! aliasing before a texture's first upload) and the title's own barriers
//! wait here instead of going to the list at once; they go, in the order
//! they were asked for, in one call, at the next use of the list for
//! anything else. Every use goes through [`Rec`]'s `Deref`, so nothing is
//! recorded before a barrier asked for earlier. In a replay of capture
//! replay5 joining the calls that had no work between them saved 2.4 ms of
//! 79.5 (2,490 calls joined, 1,619 of them a texture's state change after
//! its upload followed by the next texture's aliasing).
//!
//! With [`more`] (`VICTORY_JOIN_BARRIERS_MORE=1`) more of them are joined:
//! see there.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

#[cfg(feature = "diagnostics")]
use crate::list::barrier_census;
#[cfg(feature = "diagnostics")]
mod legacy_uav_census;
mod uav_epoch;
pub(crate) use uav_epoch::BoundBufferUavAccess;
#[cfg(feature = "diagnostics")]
pub(crate) use uav_epoch::{ClampSourceStatus, WriterTargets};

/// Whether barriers are held now (`VICTORY_JOIN_BARRIERS=1`, or its phase
/// of `VICTORY_AB`).
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_JOIN_BARRIERS") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_JOIN_BARRIERS").is_some_and(|v| v == "1"))
}

/// Whether, with [`on`], more barrier calls are joined
/// (`VICTORY_JOIN_BARRIERS_MORE=1`, or its phase of `VICTORY_AB`; off by
/// default):
/// - a state change of a resource whose change before it is held is folded
///   into that one ([`fold`]) instead of sending what is held first: `A -> B`
///   then `B -> C` is `A -> C`, and a way there and back again with nothing
///   between is nothing (or a wait for unordered writes, from and to that
///   state);
/// - the state the draws set (root signature, pipeline, view heaps, root
///   constants: [`Rec::quiet`]) leaves held barriers held.
///
/// What it was (replay of capture-3, 2026-11-28, `--merge-barriers`, which
/// joins every legacy barrier call to the one before it when no work lies
/// between): 624 calls fewer, the frame 1.20 ms shorter on the card (57.45
/// to 56.24, median of 9, `--awake`), the picture the same (83.1 dB against
/// 82.8 between unchanged runs). Of those 624: 144 were a depth target taken
/// from depth writes to shader reads and back with only root constants
/// between (a draw's table showing its own depth target), 39 a buffer from
/// unordered access to shader reads and back, 64 calls of other resources
/// with a pipeline and root signature between and 23 with root constants:
/// what this switch joins (~280 calls). Not joined: 301 calls one after the
/// other of different resources, most of them the host's own passes calling
/// `ResourceBarrier` on the list directly (uploads' and clamps' barriers):
/// holding those would need each such pass checked for work it records
/// through another interface of the list (`cast`) after the call.
pub fn more() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_JOIN_BARRIERS_MORE") {
        return on && self::on();
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    on() && *ON.get_or_init(|| victory_core::env::var_os("VICTORY_JOIN_BARRIERS_MORE").is_some_and(|v| v == "1"))
}

/// Barriers held. Their resources are borrowed: the list's states hold the
/// textures (`HostList::transition`), and the title's barriers name what
/// the title keeps alive until the list has run. `1` holds a deferred enhanced
/// global barrier (coalesced across `Rec::quiet` and across legacy transitions
/// with no work between, so `VICTORY_JOIN_BARRIERS_MORE` still folds depth and
/// buffer round-trips).
struct Held(
    Vec<D3D12_RESOURCE_BARRIER>,
    Option<PendingGlobal>,
    Vec<D3D12_BUFFER_BARRIER>,
);

#[derive(Clone, Copy)]
pub(crate) enum GlobalOrigin {
    Other = 0,
    Clamp,
    BufferGroup,
    TextureGroup,
    MixedGroup,
    ExplicitGroup,
}

#[derive(Clone, Copy)]
struct PendingGlobal {
    scopes: crate::list::groups::Scopes,
    origins: u8,
}

fn coalesce_uav() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| crate::switch::on("VICTORY_COALESCE_UAV"))
}

fn same_buffer(a: &D3D12_BUFFER_BARRIER, b: &D3D12_BUFFER_BARRIER) -> bool {
    use windows::core::Interface;
    a.pResource.as_ref().map(Interface::as_raw) == b.pResource.as_ref().map(Interface::as_raw)
}

// SAFETY: borrowed interface pointers of free-threaded objects.
unsafe impl Send for Held {}

/// Combines two validated enhanced global barriers into one valid barrier
/// covering both, or `None` if the merged scopes cannot be sanitized.
fn merge_scopes(
    a: crate::list::groups::Scopes,
    b: crate::list::groups::Scopes,
) -> Option<crate::list::groups::Scopes> {
    if a == b {
        return Some(a);
    }
    use crate::list::groups::{access, sync};
    let join_side = |s1: u32, a1: u32, s2: u32, a2: u32| {
        if a1 == access::COMMON || a2 == access::COMMON {
            (sync::ALL, access::COMMON)
        } else {
            (s1 | s2, a1 | a2)
        }
    };
    let (sync_before, access_before) = join_side(a.sync_before, a.access_before, b.sync_before, b.access_before);
    let (sync_after, access_after) = join_side(a.sync_after, a.access_after, b.sync_after, b.access_after);
    crate::list::groups::valid(crate::list::groups::Scopes {
        sync_before,
        sync_after,
        access_before,
        access_after,
    })
}

/// Whether an enhanced global barrier `s` already synchronizes all GPU stages
/// (including shading, indirect argument fetch, and copy) with explicit UAV
/// cache flush/invalidate, making any adjacent legacy `UAV` barrier redundant.
fn global_covers_uav(s: crate::list::groups::Scopes) -> bool {
    use crate::list::groups::{access, sync};
    let uav_before = (s.access_before & access::UNORDERED_ACCESS) != 0;
    let uav_after = (s.access_after & access::UNORDERED_ACCESS) != 0;
    uav_before && uav_after && s.sync_before == sync::ALL && s.sync_after == sync::ALL
}

/// Removes legacy UAV barriers from `held` that are already covered by an
/// enhanced global barrier, returning how many were dropped.
fn strip_uavs(held: &mut Vec<D3D12_RESOURCE_BARRIER>) -> u64 {
    let before = held.len();
    held.retain(|b| b.Type != D3D12_RESOURCE_BARRIER_TYPE_UAV);
    (before - held.len()) as u64
}

/// Whether `b` is a UAV barrier already covered by an existing UAV barrier in
/// `held` (either a null full UAV barrier or one naming the same resource).
fn uav_covered(held: &[D3D12_RESOURCE_BARRIER], b: &D3D12_RESOURCE_BARRIER) -> bool {
    if b.Type != D3D12_RESOURCE_BARRIER_TYPE_UAV {
        return false;
    }
    // SAFETY: `Type` checked above.
    let res = unsafe { b.Anonymous.UAV.pResource.as_ref() }.map(|r| windows::core::Interface::as_raw(r) as usize);
    held.iter().any(|h| {
        if h.Type != D3D12_RESOURCE_BARRIER_TYPE_UAV {
            return false;
        }
        // SAFETY: `Type` checked above.
        let h_res = unsafe { h.Anonymous.UAV.pResource.as_ref() }.map(|r| windows::core::Interface::as_raw(r) as usize);
        h_res.is_none() || (res.is_some() && h_res == res)
    })
}

fn to_d3d12_global(s: crate::list::groups::Scopes) -> D3D12_GLOBAL_BARRIER {
    D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC(s.sync_before as i32),
        SyncAfter: D3D12_BARRIER_SYNC(s.sync_after as i32),
        AccessBefore: D3D12_BARRIER_ACCESS(s.access_before as i32),
        AccessAfter: D3D12_BARRIER_ACCESS(s.access_after as i32),
    }
}

/// Since the last frame-rate line: barrier calls asked for while held, calls
/// made of them, and state changes folded into a held one ([`more`]).
pub(crate) static STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
static HOST_BARRIERS: [std::sync::atomic::AtomicU64; 7] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 7];
#[cfg(feature = "diagnostics")]
static GLOBAL_ORIGINS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
#[cfg(feature = "diagnostics")]
static GLOBAL_ACCESSES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn track_uav_access() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_UAV_DIRTY"))
}

pub(crate) fn track_named_uavs() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    track_uav_access() && *ON.get_or_init(|| crate::toggled!("VICTORY_DIRTY_UAV_RESOURCES"))
}

fn null_uav(barrier: &D3D12_RESOURCE_BARRIER) -> bool {
    barrier.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV
        && barrier.Flags == D3D12_RESOURCE_BARRIER_FLAG_NONE
        // SAFETY: Type selects the UAV descriptor.
        && unsafe { barrier.Anonymous.UAV.pResource.as_ref() }.is_none()
}

/// A borrowed UAV barrier. The recording holds the resource until its last use.
pub(crate) fn named_uav(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    use std::mem::ManuallyDrop;
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: the returned ABI descriptor only borrows the pointer.
                pResource: ManuallyDrop::new(Some(unsafe { std::ptr::read(resource) })),
            }),
        },
    }
}

#[cfg(feature = "diagnostics")]
static CLEAN_UAV_SKIPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
static NULL_UAV_BARRIERS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static UAV_RESOURCE_SCOPES: AtomicU64 = AtomicU64::new(0);

const COMPUTE_WORK: u8 = 1;
const OTHER_WORK: u8 = 2;
const GRAPHICS_WORK: u8 = 4;

#[derive(Clone, Copy)]
pub(crate) enum GpuWork {
    None = 0,
    Draw = 1,
    Dispatch = 2,
    Indirect = 4,
    Copy = 8,
    Clear = 16,
    Other = 32,
}

#[cfg(feature = "diagnostics")]
impl GpuWork {
    fn barrier_epoch_end(self) -> barrier_census::EpochEnd {
        use barrier_census::EpochEnd;
        match self {
            Self::Draw => EpochEnd::Draw,
            Self::Dispatch => EpochEnd::Dispatch,
            Self::Indirect => EpochEnd::Indirect,
            Self::Copy => EpochEnd::Copy,
            Self::Clear => EpochEnd::Clear,
            Self::None | Self::Other => EpochEnd::OpaqueCommand,
        }
    }
}

#[cfg(feature = "diagnostics")]
fn uav_intervals() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_NULL_UAV_TRACE"))
}

fn narrow_globals() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::toggled!("VICTORY_NARROW_GLOBALS"))
}

pub(crate) fn coalesce_global_epoch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_COALESCE_GLOBAL_EPOCH"))
}

pub(crate) fn guest_barrier_epoch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_GUEST_BARRIER_EPOCH"))
}

pub(crate) fn buffer_raw_epoch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_BUFFER_RAW_EPOCH"))
}

pub(crate) fn bound_uav_epoch() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| crate::switch::on("VICTORY_BOUND_UAV_EPOCH"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// Retain the destination stages: later graphics may consume a compute
/// result even when the command immediately after the barrier is compute.
fn narrow_shader_scope(mut scope: crate::list::groups::Scopes, work: u8, same_mapping: bool) -> Option<crate::list::groups::Scopes> {
    use crate::list::groups::{access, sync};
    if same_mapping && scope.sync_before == sync::ALL_SHADING
        && scope.access_before == access::UNORDERED_ACCESS
    {
        if work == 0 && scope.sync_after == sync::ALL_SHADING && scope.access_after == access::UNORDERED_ACCESS {
            return None;
        }
        scope.sync_before = match work {
            COMPUTE_WORK => sync::COMPUTE_SHADING,
            GRAPHICS_WORK => sync::VERTEX_SHADING | sync::PIXEL_SHADING,
            _ => scope.sync_before,
        };
    }
    Some(scope)
}

fn orders_clamp_sources(barrier: crate::list::groups::Scopes) -> bool {
    use crate::list::groups::{access, sync};
    let all_shaders = sync::ALL | sync::ALL_SHADING;
    let compute = all_shaders | sync::COMPUTE_SHADING | sync::NON_PIXEL_SHADING;
    barrier.sync_before & all_shaders != 0 && barrier.sync_after & compute != 0
        && (barrier.access_before == access::COMMON
            || barrier.access_before & access::UNORDERED_ACCESS != 0)
        && (barrier.access_after == access::COMMON
            || barrier.access_after & access::SHADER_RESOURCE != 0)
}

fn uav_order_key(scope: crate::list::groups::Scopes, coalesce_epoch: bool) -> Option<u64> {
    use crate::list::groups::access;
    const READS: u32 = access::SHADER_RESOURCE | access::INDIRECT_ARGUMENT | access::COPY_SOURCE
        | access::VERTEX_BUFFER | access::CONSTANT_BUFFER | access::INDEX_BUFFER;
    let compatible = READS | if coalesce_epoch { access::UNORDERED_ACCESS } else { 0 };
    if scope.access_before != access::UNORDERED_ACCESS || scope.access_after == 0
        || scope.access_after & !compatible != 0
    {
        return None;
    }
    let before = u16::try_from(scope.sync_before).ok()?;
    let after = u16::try_from(scope.sync_after).ok()?;
    let (before, after) = if coalesce_epoch {
        (expand_shader_sync(before), expand_shader_sync(after))
    } else {
        (before, after)
    };
    Some(u64::from(before) << 48 | u64::from(after) << 32 | u64::from(scope.access_after))
}

const BUFFER_READS: u32 = {
    use crate::list::groups::access::*;
    SHADER_RESOURCE | INDIRECT_ARGUMENT | COPY_SOURCE | VERTEX_BUFFER | CONSTANT_BUFFER | INDEX_BUFFER
};

/// A real global barrier can provide visibility for a later named buffer RAW
/// dependency. Its other accesses do not contribute to this proof.
fn buffer_raw_key(mut scope: crate::list::groups::Scopes, preceding: bool) -> Option<u64> {
    use crate::list::groups::access::UNORDERED_ACCESS;
    if scope.access_before & UNORDERED_ACCESS == 0
        || (!preceding && (scope.access_before & !(UNORDERED_ACCESS | BUFFER_READS) != 0
            || scope.access_after & !BUFFER_READS != 0))
    {
        return None;
    }
    scope.access_before = UNORDERED_ACCESS;
    scope.access_after &= BUFFER_READS;
    // Preserve aggregate stage bits. A mask spelling out vertex, pixel and
    // compute does not establish visibility for all shader stages.
    uav_order_key(scope, false)
}

fn expand_shader_sync(scope: u16) -> u16 {
    use crate::list::groups::sync;
    let mut expanded = u32::from(scope);
    if expanded & sync::ALL != 0 {
        return u16::MAX;
    }
    if expanded & sync::ALL_SHADING != 0 {
        expanded = (expanded & !sync::ALL_SHADING)
            | sync::VERTEX_SHADING | sync::PIXEL_SHADING | sync::COMPUTE_SHADING;
    }
    if expanded & sync::NON_PIXEL_SHADING != 0 {
        expanded = (expanded & !sync::NON_PIXEL_SHADING) | sync::VERTEX_SHADING | sync::COMPUTE_SHADING;
    }
    expanded as u16
}

/// Visibility already established for UAV accesses in this open list.
/// A new UAV access, opaque GPU command, alias, or remapping ends the interval.
#[derive(Default)]
struct UavOrders {
    keys: [AtomicU64; 4],
    live: AtomicU8,
    mapping: AtomicU64,
}

impl UavOrders {
    fn clear(&self) {
        self.live.store(0, Relaxed);
    }

    /// Reuse access types only from barriers that each cover both requested
    /// stage scopes. Combining unrelated synchronization scopes can imply a
    /// dependency that none of the recorded barriers actually established.
    fn reuse(&self, key: u64, mapping: u64, coalesce_epoch: bool) -> bool {
        let live = if self.mapping.load(Relaxed) == mapping {
            self.live.load(Relaxed)
        } else {
            #[cfg(feature = "diagnostics")]
            if barrier_census::on() && self.live.load(Relaxed) != 0 {
                barrier_census::epoch_ended(barrier_census::EpochEnd::Mapping);
            }
            0
        };
        if !coalesce_epoch {
            if live != 0 && self.keys[0].load(Relaxed) == key {
                return true;
            }
            self.keys[0].store(key, Relaxed);
            self.mapping.store(mapping, Relaxed);
            self.live.store(1, Relaxed);
            return false;
        }
        if self.covers(key, live) {
            return true;
        }
        let vacant = live.trailing_ones() as usize;
        let slot = if vacant < self.keys.len() {
            vacant
        } else {
            (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 62) as usize
        };
        self.keys[slot].store(key, Relaxed);
        self.mapping.store(mapping, Relaxed);
        self.live.store(live | (1 << slot), Relaxed);
        false
    }

    fn covers(&self, key: u64, live: u8) -> bool {
        let stages = key >> 32;
        let accesses = key as u32;
        let mut covered = 0;
        for slot in 0..self.keys.len() {
            if live & (1 << slot) != 0 {
                let old = self.keys[slot].load(Relaxed);
                if (old >> 32) & stages == stages {
                    covered |= old as u32;
                    if covered & accesses == accesses {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn established(&self, key: u64, mapping: u64) -> bool {
        self.mapping.load(Relaxed) == mapping && self.covers(key, self.live.load(Relaxed))
    }
}

fn covers_shader_uav(scope: crate::list::groups::Scopes) -> bool {
    use crate::list::groups::{access, sync};
    scope.sync_before == sync::ALL_SHADING && scope.sync_after == sync::ALL_SHADING
        && scope.access_before == access::UNORDERED_ACCESS && scope.access_after == access::UNORDERED_ACCESS
}

#[cfg(feature = "diagnostics")]
static SHADER_GLOBALS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

#[derive(Default)]
struct IndirectOrder {
    mapping: u64,
    buffers: [usize; 4],
    next: usize,
}

pub(crate) struct Rec {
    list: ID3D12GraphicsCommandList,
    /// Possible UAV shader accesses since all shading was ordered.
    /// At reset or after aliasing this starts unknown.
    shader_work: AtomicU8,
    barrier_mapping: AtomicU64,
    /// Mapping generation at the most recent barrier that ordered all
    /// guest UAV producers for compute SRV reads. Private clamp writes
    /// cannot invalidate that ordering.
    clamp_ordered: AtomicU64,
    private_clamp_ordered: AtomicU64,
    clamp_budget_used: AtomicBool,
    uav_orders: UavOrders,
    guest_uav_orders: UavOrders,
    buffer_raw_orders: UavOrders,
    bound_buffer_uavs: Mutex<uav_epoch::Epoch>,
    indirect_dirty: AtomicBool,
    indirect_order: Mutex<IndirectOrder>,
    /// Starts unknown so the first barrier can still order preceding lists.
    uav_dirty: AtomicBool,
    uav_scope_known: AtomicBool,
    dirty_uav_resources: Mutex<Vec<ID3D12Resource>>,
    full_uav_observation: AtomicU8,
    #[cfg(feature = "diagnostics")]
    pub(crate) writer_provenance: barrier_census::writers::Recorder,
    compute: bool,
    list1: Option<ID3D12GraphicsCommandList1>,
    list6: Option<ID3D12GraphicsCommandList6>,
    list7: Option<ID3D12GraphicsCommandList7>,
    any: AtomicBool,
    held: Mutex<Held>,
    /// Something but state was recorded since the last [`Rec::reset`]: any
    /// use through `Deref` (draws, dispatches, copies, clears, queries,
    /// barriers going out), [`Rec::list6`], [`Rec::global`],
    /// [`Rec::barriers`]. State through [`Rec::quiet`] / [`Rec::list1_quiet`]
    /// does not count (`VICTORY_SKIP_EMPTY_LISTS`).
    used: AtomicBool,
    /// Diagnostics: where the first use since the reset was made.
    #[cfg(feature = "diagnostics")]
    first: Mutex<Option<&'static std::panic::Location<'static>>>,
    #[cfg(feature = "diagnostics")]
    pending_null_origin: Mutex<Option<&'static std::panic::Location<'static>>>,
    #[cfg(feature = "diagnostics")]
    null_interval: AtomicU64,
    #[cfg(feature = "diagnostics")]
    legacy_uav_interval: legacy_uav_census::Interval,
}

const OBSERVATION_IDLE: u8 = 0;
const OBSERVATION_RESERVED: u8 = 1;
const OBSERVATION_ARMED_LEGACY: u8 = 2;
const OBSERVATION_ARMED_ENHANCED: u8 = 3;

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum FullUavOrder {
    Legacy = 4,
    MixedLegacy = 5,
    Enhanced = 6,
}

/// Observes an emitted full UAV wait in this recording without flushing it.
pub(crate) struct FullUavObservation<'a> {
    rec: &'a Rec,
    allow_enhanced: bool,
}

impl FullUavObservation<'_> {
    /// Called immediately before the original input wait is recorded.
    pub(crate) fn arm(&self) {
        let armed = if self.allow_enhanced { OBSERVATION_ARMED_ENHANCED } else { OBSERVATION_ARMED_LEGACY };
        let _ = self.rec.full_uav_observation.compare_exchange(
            OBSERVATION_RESERVED, armed, Relaxed, Relaxed,
        );
    }

    pub(crate) fn emitted(&self) -> Option<FullUavOrder> {
        match self.rec.full_uav_observation.load(Relaxed) {
            value if value == FullUavOrder::Legacy as u8 => Some(FullUavOrder::Legacy),
            value if value == FullUavOrder::MixedLegacy as u8 => Some(FullUavOrder::MixedLegacy),
            value if value == FullUavOrder::Enhanced as u8 => Some(FullUavOrder::Enhanced),
            _ => None,
        }
    }
}

impl Drop for FullUavObservation<'_> {
    fn drop(&mut self) {
        self.rec.full_uav_observation.store(OBSERVATION_IDLE, Relaxed);
    }
}

impl Rec {
    pub(crate) fn observe_full_uav(&self, allow_enhanced: bool) -> Option<FullUavObservation<'_>> {
        self.full_uav_observation.compare_exchange(
            OBSERVATION_IDLE, OBSERVATION_RESERVED, Relaxed, Relaxed,
        ).ok()?;
        Some(FullUavObservation { rec: self, allow_enhanced })
    }

    pub(crate) fn new(list: ID3D12GraphicsCommandList) -> Self {
        let list1 = windows::core::Interface::cast::<ID3D12GraphicsCommandList1>(&list).ok();
        let list6 = windows::core::Interface::cast::<ID3D12GraphicsCommandList6>(&list).ok();
        let list7 = windows::core::Interface::cast::<ID3D12GraphicsCommandList7>(&list).ok();
        // SAFETY: a query on the list we just created.
        let compute = unsafe { list.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE;
        Self { list, shader_work: AtomicU8::new(OTHER_WORK), barrier_mapping: AtomicU64::new(0),
            clamp_ordered: AtomicU64::new(0), private_clamp_ordered: AtomicU64::new(0), clamp_budget_used: AtomicBool::new(false),
            uav_orders: UavOrders::default(),
            guest_uav_orders: UavOrders::default(),
            buffer_raw_orders: UavOrders::default(),
            bound_buffer_uavs: Mutex::new(uav_epoch::Epoch::default()),
            #[cfg(feature = "diagnostics")]
            writer_provenance: barrier_census::writers::Recorder::default(),
            indirect_dirty: AtomicBool::new(true), indirect_order: Mutex::default(),
            full_uav_observation: AtomicU8::new(OBSERVATION_IDLE),
            uav_dirty: AtomicBool::new(true), uav_scope_known: AtomicBool::new(false), dirty_uav_resources: Mutex::new(Vec::new()), compute, list1, list6, list7, any: AtomicBool::new(false), held: Mutex::new(Held(Vec::new(), None, Vec::new())), used: AtomicBool::new(false), #[cfg(feature = "diagnostics")] first: Mutex::new(None), #[cfg(feature = "diagnostics")] pending_null_origin: Mutex::new(None), #[cfg(feature = "diagnostics")] null_interval: AtomicU64::new(0), #[cfg(feature = "diagnostics")] legacy_uav_interval: legacy_uav_census::Interval::default() }
    }

    /// Used only by callers that have proved the barrier orders UAV access
    /// alone. UAV reads count as dirty because they can precede a writer.
    /// Stage narrowing separately tracks all graphics work, including draws
    /// with no UAV access, for the barriers with a wider scope.
    pub(crate) fn skip_clean_uav(&self) -> bool {
        if !track_uav_access() || self.uav_dirty.load(Relaxed)
            || (narrow_globals() && self.barrier_mapping.load(Relaxed) != crate::shadow::barrier_mapping_generation())
        {
            return false;
        }
        #[cfg(feature = "diagnostics")]
        CLEAN_UAV_SKIPS.fetch_add(1, Relaxed);
        true
    }

    /// The complete set of UAV accesses after an ordering point, if no
    /// opaque command or mapping change has invalidated it.
    pub(crate) fn with_uav_scope<T>(&self, read: impl FnOnce(&[ID3D12Resource]) -> T) -> Option<T> {
        if !track_named_uavs()
            || !self.uav_scope_known.load(Relaxed)
            || self.barrier_mapping.load(Relaxed) != crate::shadow::barrier_mapping_generation()
        {
            return None;
        }
        let resources = self.dirty_uav_resources.lock().unwrap_or_else(|e| e.into_inner());
        Some(read(&resources))
    }

    /// The list for GPU commands. Unknown commands use the conservative
    /// path through Deref. A binding or timestamp can never access a UAV.
    #[track_caller]
    pub(crate) fn commands(&self, may_access_uav: bool) -> &ID3D12GraphicsCommandList {
        self.typed_commands(may_access_uav, GpuWork::Other)
    }

    #[track_caller]
    pub(crate) fn typed_commands(&self, may_access_uav: bool, kind: GpuWork) -> &ID3D12GraphicsCommandList {
        let work = if may_access_uav && matches!(kind, GpuWork::Draw) && coalesce_global_epoch() {
            GRAPHICS_WORK
        } else {
            OTHER_WORK
        };
        self.record_commands(may_access_uav, work, kind, false)
    }

    #[track_caller]
    pub(crate) fn compute_commands(&self) -> &ID3D12GraphicsCommandList {
        self.record_commands(true, COMPUTE_WORK, GpuWork::Dispatch, false)
    }

    #[track_caller]
    pub(crate) fn indirect_commands(&self, compute: bool, may_access_uav: bool) -> &ID3D12GraphicsCommandList {
        let work = if compute {
            COMPUTE_WORK
        } else if may_access_uav && coalesce_global_epoch() {
            GRAPHICS_WORK
        } else {
            OTHER_WORK
        };
        self.record_commands(may_access_uav, work, GpuWork::Indirect, false)
    }

    /// A translated compute shader that may write images but cannot write
    /// buffers does not invalidate established visibility for private
    /// argument buffers. General UAV tracking still handles it as opaque.
    #[track_caller]
    pub(crate) fn compute_without_buffer_stores(&self, indirect: bool) -> &ID3D12GraphicsCommandList {
        let kind = if indirect { GpuWork::Indirect } else { GpuWork::Dispatch };
        self.record_commands(true, COMPUTE_WORK, kind, true)
    }

    pub(crate) fn forget_buffer_raw_order(&self) {
        if buffer_raw_epoch() {
            self.buffer_raw_orders.clear();
        }
    }

    pub(crate) fn orders_buffer_raw(&self, scope: crate::list::groups::Scopes, mapping: u64) -> bool {
        !self.compute && buffer_raw_epoch() && buffer_raw_key(scope, false)
            .is_some_and(|key| self.buffer_raw_orders.established(key, mapping))
    }

    /// This path requires complete actual buffer UAV bindings for the next
    /// draw/dispatch. Unknown, unbounded or mutable bindings must use the
    /// ordinary command path, which expires the proof.
    #[track_caller]
    pub(crate) fn audited_buffer_uav_commands(
        &self,
        kind: GpuWork,
        compute: bool,
        may_access_uav: bool,
        preserve_private_clamp_order: bool,
        accesses: &[BoundBufferUavAccess<'_>],
    ) -> &ID3D12GraphicsCommandList {
        debug_assert!(matches!(kind, GpuWork::Draw | GpuWork::Dispatch | GpuWork::Indirect));
        let work = if compute {
            COMPUTE_WORK
        } else if may_access_uav && coalesce_global_epoch() {
            GRAPHICS_WORK
        } else {
            OTHER_WORK
        };
        self.record_commands_with_uav_audit(
            may_access_uav, work, kind, preserve_private_clamp_order, Some(accesses),
            #[cfg(feature = "diagnostics")]
            None,
        )
    }

    /// Preserve the buffer audit across a title shader only with complete
    /// proof that its executable has no UAV accesses. An untracked texture
    /// UAV can share the guest's memory with a buffer.
    #[track_caller]
    pub(crate) fn title_commands(
        &self, pipeline: &crate::pipeline::host::HostPipeline, kind: GpuWork, compute: bool,
        preserve_private_clamp_order: bool,
    ) -> &ID3D12GraphicsCommandList {
        let may_access_uav = compute || pipeline.accesses_uav;
        let audited_empty = bound_uav_epoch()
            && pipeline.buffer_uav_inventory.as_ref().is_some_and(|stages| {
                !stages.is_empty() && stages.iter().all(|stage| !stage.opaque && stage.uses.is_empty())
            });
        #[cfg(feature = "diagnostics")]
        if compute && matches!(kind, GpuWork::Dispatch) && legacy_uav_census::on() {
            return self.record_commands_with_uav_audit(
                may_access_uav, COMPUTE_WORK, kind, preserve_private_clamp_order,
                audited_empty.then_some(&[][..]), Some(pipeline),
            );
        }
        if audited_empty {
            return self.audited_buffer_uav_commands(kind, compute, may_access_uav, preserve_private_clamp_order, &[]);
        }
        match kind {
            GpuWork::Dispatch if preserve_private_clamp_order => self.compute_without_buffer_stores(false),
            GpuWork::Dispatch => self.compute_commands(),
            GpuWork::Indirect if preserve_private_clamp_order => self.compute_without_buffer_stores(true),
            GpuWork::Indirect => self.indirect_commands(compute, may_access_uav),
            _ => self.typed_commands(may_access_uav, kind),
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn bound_uav_has_anchor(&self, scope: crate::list::groups::Scopes, mapping: u64) -> bool {
        !self.compute && bound_uav_epoch() && self.bound_buffer_uavs.lock().unwrap_or_else(|e| e.into_inner())
            .has_anchor(scope, mapping)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn bound_uav_orders(
        &self, scope: crate::list::groups::Scopes, aliases: &[(usize, usize)], mapping: u64,
    ) -> bool {
        !self.compute && bound_uav_epoch() && self.bound_buffer_uavs.lock().unwrap_or_else(|e| e.into_inner())
            .covers_ranges(scope, aliases, mapping)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn bound_uav_writer_targets(
        &self, scope: crate::list::groups::Scopes, aliases: &[(usize, usize)], mapping: u64,
    ) -> WriterTargets {
        if self.compute || !bound_uav_epoch() {
            return WriterTargets::Unavailable;
        }
        self.bound_buffer_uavs.lock().unwrap_or_else(|e| e.into_inner())
            .writer_targets(scope, aliases, mapping)
    }

    /// Only already retained private Shadows are accepted here. The epoch
    /// proves no writes to these actual host resources since a source wait.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn bound_clamp_source_status(
        &self, sources: &[&ID3D12Resource], mapping: u64,
    ) -> ClampSourceStatus {
        if self.compute {
            return ClampSourceStatus::UnsupportedQueue;
        }
        if mapping != crate::shadow::barrier_mapping_generation() {
            return ClampSourceStatus::MappingChanged;
        }
        let status = self.bound_buffer_uavs.lock().unwrap_or_else(|e| e.into_inner())
            .clamp_source_status(sources, mapping);
        if mapping != crate::shadow::barrier_mapping_generation() {
            return ClampSourceStatus::MappingChanged;
        }
        status
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn bound_clamp_placed_source_status(
        &self, sources: &[&std::sync::Arc<crate::shadow::Shadow>], mapping: u64,
    ) -> ClampSourceStatus {
        if self.compute {
            return ClampSourceStatus::UnsupportedQueue;
        }
        if mapping != crate::shadow::barrier_mapping_generation() {
            return ClampSourceStatus::MappingChanged;
        }
        let status = self.bound_buffer_uavs.lock().unwrap_or_else(|e| e.into_inner())
            .clamp_placed_source_status(sources, mapping);
        if mapping != crate::shadow::barrier_mapping_generation() {
            return ClampSourceStatus::MappingChanged;
        }
        status
    }

    fn invalidate_bound_uavs(&self) {
        if bound_uav_epoch() {
            self.bound_buffer_uavs.lock().unwrap_or_else(|e| e.into_inner()).invalidate();
        }
    }

    /// Records a dispatch whose complete UAV access set is known. The caller
    /// retains these resources independently until the recording completes.
    #[track_caller]
    pub(crate) fn clamp_commands(&self, resources: &[&ID3D12Resource], kind: GpuWork) -> &ID3D12GraphicsCommandList {
        if !resources.is_empty() {
            // The clamp only writes its private destination and budget. A
            // guest barrier can still reuse prior guest source visibility.
            // Generic barriers continue to account for both private writes.
            #[cfg(feature = "diagnostics")]
            if barrier_census::on() && self.uav_orders.live.load(Relaxed) != 0 {
                barrier_census::epoch_ended(barrier_census::EpochEnd::PrivateClamp);
            }
            self.uav_orders.clear();
            if narrow_globals() {
                self.shader_work.fetch_or(COMPUTE_WORK, Relaxed);
            }
            self.uav_dirty.store(true, Relaxed);
            if track_named_uavs() && self.uav_scope_known.load(Relaxed) {
                let mut dirty = self.dirty_uav_resources.lock().unwrap_or_else(|e| e.into_inner());
                for &resource in resources {
                    if !dirty.contains(resource) {
                        if dirty.len() == 16 {
                            self.uav_scope_known.store(false, Relaxed);
                            break;
                        }
                        dirty.push(resource.clone());
                    }
                }
            }
        }
        let audited = (!resources.is_empty() && crate::indirect::bound_clamp_source_epoch())
            .then_some(&[][..]);
        self.record_commands_with_uav_audit(
            false, COMPUTE_WORK, kind, false, audited,
            #[cfg(feature = "diagnostics")]
            None,
        )
    }

    fn invalidate_uav_orders(
        &self,
        preserve_buffer_raw: bool,
        #[cfg(feature = "diagnostics")] reason: barrier_census::EpochEnd,
    ) {
        #[cfg(feature = "diagnostics")]
        if barrier_census::on()
            && (self.uav_orders.live.load(Relaxed) != 0 || self.guest_uav_orders.live.load(Relaxed) != 0)
        {
            barrier_census::epoch_ended(reason);
        }
        self.uav_orders.clear();
        if guest_barrier_epoch() {
            self.guest_uav_orders.clear();
        }
        if !preserve_buffer_raw {
            self.forget_buffer_raw_order();
        }
    }

    fn mark_uavs_ordered(&self) {
        self.uav_dirty.store(false, Relaxed);
        if track_named_uavs() {
            self.dirty_uav_resources.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.uav_scope_known.store(true, Relaxed);
            self.barrier_mapping.store(crate::shadow::barrier_mapping_generation(), Relaxed);
        }
    }

    #[track_caller]
    pub(crate) fn timestamp_commands(&self) -> &ID3D12GraphicsCommandList {
        self.record_commands(false, 0, GpuWork::None, false)
    }

    #[track_caller]
    fn record_commands(
        &self, may_access_uav: bool, work: u8, kind: GpuWork, preserve_private_clamp_order: bool,
    ) -> &ID3D12GraphicsCommandList {
        self.record_commands_with_uav_audit(
            may_access_uav, work, kind, preserve_private_clamp_order, None,
            #[cfg(feature = "diagnostics")]
            None,
        )
    }

    #[track_caller]
    fn record_commands_with_uav_audit(
        &self, may_access_uav: bool, work: u8, kind: GpuWork, preserve_private_clamp_order: bool,
        accesses: Option<&[BoundBufferUavAccess<'_>]>,
        #[cfg(feature = "diagnostics")] compute_pipeline: Option<&crate::pipeline::host::HostPipeline>,
    ) -> &ID3D12GraphicsCommandList {
        self.use_here(std::panic::Location::caller());
        if bound_uav_epoch() && !matches!(kind, GpuWork::None) {
            self.bound_buffer_uavs.lock().unwrap_or_else(|e| e.into_inner())
                .recorded(accesses, crate::shadow::barrier_mapping_generation(), work == COMPUTE_WORK);
        }
        #[cfg(feature = "diagnostics")]
        if (may_access_uav || matches!(kind, GpuWork::Other)) && barrier_census::writers::on() {
            // Binder declarations do not cover every bindless, raw, or
            // dynamically indexed write. Keep the positive evidence only.
            self.writer_provenance.opaque();
        }
        if may_access_uav || matches!(kind, GpuWork::Copy | GpuWork::Clear | GpuWork::Other) {
            self.clamp_ordered.store(0, Relaxed);
            if !preserve_private_clamp_order {
                self.private_clamp_ordered.store(0, Relaxed);
            }
            self.invalidate_uav_orders(
                preserve_private_clamp_order && matches!(kind, GpuWork::Dispatch),
                #[cfg(feature = "diagnostics")]
                kind.barrier_epoch_end(),
            );
            self.indirect_dirty.store(true, Relaxed);
        }
        if work != 0 && (may_access_uav || matches!(kind, GpuWork::Other)) && narrow_globals() {
            self.shader_work.fetch_or(work, Relaxed);
        }
        if may_access_uav && track_uav_access() {
            self.uav_dirty.store(true, Relaxed);
            self.uav_scope_known.store(false, Relaxed);
        }
        if self.any.load(Relaxed) {
            self.flush();
        }
        #[cfg(feature = "diagnostics")]
        if legacy_uav_census::on() {
            self.legacy_uav_interval.command(kind, compute_pipeline, std::panic::Location::caller());
        }
        // The held barriers have now gone out, so this work belongs to the
        // next interval. State-only calls and timestamps add no work bits.
        #[cfg(feature = "diagnostics")]
        if kind as u8 != 0 && uav_intervals() {
            self.null_interval.fetch_or(kind as u64 | (u64::from(may_access_uav) << 6), Relaxed);
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = kind;
        &self.list
    }

    pub(crate) fn compute(&self) -> bool {
        self.compute
    }

    pub(crate) fn texture_state(&self, wanted: u32) -> u32 {
        let pixel = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 as u32;
        if self.compute && wanted & pixel != 0 {
            // The DIRECT consumer's prelude supplies PIXEL_SHADER_RESOURCE
            // once the compute fence has passed.
            (wanted & !pixel) | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32
        } else {
            wanted
        }
    }

    /// Records `barriers` now, or holds them for the next use of the list.
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list, live resources.
    #[track_caller]
    pub(crate) unsafe fn barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        // SAFETY: the caller retains the resources for the recording.
        unsafe { self.barriers_inner(barriers, false) };
    }

    /// The only transitions here are to the clamp's private scratch.
    /// Keep guest buffer history through those transitions.
    ///
    /// # Safety
    /// A live list with its private scratch and budget retained. Transition
    /// records must name only private clamp storage.
    #[track_caller]
    pub(crate) unsafe fn clamp_barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        // SAFETY: the caller proved the transitions cannot change guest data.
        unsafe { self.barriers_inner(barriers, crate::indirect::bound_clamp_source_epoch()) };
    }

    #[track_caller]
    unsafe fn barriers_inner(&self, barriers: &[D3D12_RESOURCE_BARRIER], private_clamp: bool) {
        if barriers.is_empty() {
            return;
        }
        if !private_clamp && bound_uav_epoch()
            && barriers.iter().any(|b| b.Type == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION)
        {
            self.invalidate_bound_uavs();
        }
        if barriers.iter().any(|b| b.Type == D3D12_RESOURCE_BARRIER_TYPE_ALIASING) {
            self.clear_clamp_dependency();
            self.invalidate_bound_uavs();
            self.invalidate_uav_orders(
                false,
                #[cfg(feature = "diagnostics")]
                barrier_census::EpochEnd::LegacyAliasing,
            );
            self.indirect_dirty.store(true, Relaxed);
        }
        if track_named_uavs()
            && self.uav_scope_known.load(Relaxed)
            && self.barrier_mapping.load(Relaxed) == crate::shadow::barrier_mapping_generation()
            && barriers.iter().any(null_uav)
            && barriers.iter().all(|b| b.Type != D3D12_RESOURCE_BARRIER_TYPE_ALIASING)
        {
            let dirty = {
                let mut dirty = self.dirty_uav_resources.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *dirty)
            };
            let mut scoped = Vec::with_capacity(barriers.len() + dirty.len());
            let mut ordered = false;
            for b in barriers {
                if null_uav(b) {
                    if !ordered {
                        scoped.extend(dirty.iter().map(named_uav));
                        ordered = true;
                        #[cfg(feature = "diagnostics")]
                        if dirty.is_empty() {
                            CLEAN_UAV_SKIPS.fetch_add(1, Relaxed);
                        } else {
                            UAV_RESOURCE_SCOPES.fetch_add(1, Relaxed);
                        }
                    }
                } else {
                    // SAFETY: the new descriptor borrows the original list's resource.
                    scoped.push(unsafe { std::ptr::read(b) });
                }
            }
            self.uav_dirty.store(false, Relaxed);
            // SAFETY: named resources are live in the recording.
            unsafe { self.record_barriers(&scoped) };
            return;
        }
        // SAFETY: the caller's.
        unsafe { self.record_barriers(barriers) };
    }

    #[track_caller]
    unsafe fn record_barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        if barriers.is_empty() {
            return;
        }
        let track_uav = track_uav_access();
        let narrow = narrow_globals();
        if track_uav || narrow {
            for barrier in barriers {
                match barrier.Type {
                    D3D12_RESOURCE_BARRIER_TYPE_UAV if barrier.Flags == D3D12_RESOURCE_BARRIER_FLAG_NONE => {
                        // SAFETY: Type selects the UAV descriptor.
                        if unsafe { barrier.Anonymous.UAV.pResource.as_ref() }.is_none() {
                            self.mark_uavs_ordered();
                            if narrow {
                                self.barrier_mapping.store(crate::shadow::barrier_mapping_generation(), Relaxed);
                            }
                        }
                    }
                    D3D12_RESOURCE_BARRIER_TYPE_ALIASING => {
                        self.uav_dirty.store(true, Relaxed);
                        self.uav_scope_known.store(false, Relaxed);
                        if narrow {
                            self.shader_work.store(OTHER_WORK, Relaxed);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.use_here(std::panic::Location::caller());
        if !on() {
            // (What was held while it was on goes first.)
            if self.any.load(Relaxed) {
                self.flush();
            }
            // SAFETY: the caller's.
            unsafe { self.emit_legacy(barriers, Some(std::panic::Location::caller())) };
            return;
        }
        let more = more();
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if !held.2.is_empty() {
            self.flush_held(&mut held);
        }
        let mut folded = 0;
        for barrier in barriers {
            let aliasing = barrier.Type == D3D12_RESOURCE_BARRIER_TYPE_ALIASING;
            // Consecutive aliasing barriers may share one call. No folding
            // or duplicate elimination crosses an aliasing boundary.
            let aliases_held = held.0.last().is_some_and(|b| b.Type == D3D12_RESOURCE_BARRIER_TYPE_ALIASING);
            if aliasing != aliases_held && (aliases_held || !held.0.is_empty() || held.1.is_some()) {
                self.flush_held(&mut held);
            }
            if (held.1.is_some_and(|p| global_covers_uav(p.scopes)) && barrier.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV)
                || uav_covered(&held.0, barrier)
                || (more && fold(&mut held.0, barrier))
            {
                folded += 1;
                continue;
            }
            // A global UAV wait subsumes preceding concrete UAV waits in
            // this pending batch. No GPU work was recorded between them.
            if barrier.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV
                && unsafe { barrier.Anonymous.UAV.pResource.as_ref() }.is_none()
            {
                folded += strip_uavs(&mut held.0);
            }
            if !aliasing && held.0.iter().any(|previous| overlaps(previous, barrier)) {
                self.flush_held(&mut held);
            }
            #[cfg(feature = "diagnostics")]
            if uav_intervals() && null_uav(barrier) {
                *self.pending_null_origin.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(std::panic::Location::caller());
            }
            // SAFETY: the description borrows its resource while the list lives.
            held.0.push(unsafe { std::ptr::read(barrier) });
        }
        if folded > 0 {
            STATS[2].fetch_add(folded, Relaxed);
        }
        STATS[0].fetch_add(1, Relaxed);
        self.any.store(!held.0.is_empty() || held.1.is_some(), Relaxed);
    }

    /// The list for state that no barrier has to go before: the root
    /// signature, the pipeline, view heaps, root constants, root views,
    /// vertex/index buffers, targets, topology, viewports, scissors, blend
    /// factor, stencil reference and depth bounds (none of them reads or
    /// writes a resource until a draw, clear or dispatch, which goes through
    /// `Deref`). With [`more`] what is held stays held; else as `Deref`.
    pub(crate) fn quiet(&self) -> &ID3D12GraphicsCommandList {
        if more() {
            return &self.list;
        }
        self.record_commands(false, 0, GpuWork::None, false)
    }

    /// Cached `ID3D12GraphicsCommandList1`, leaving held barriers held when
    /// [`more`] is on (for `OMSetDepthBounds`).
    pub(crate) fn list1_quiet(&self) -> Option<&ID3D12GraphicsCommandList1> {
        if !more() && self.any.load(Relaxed) {
            self.flush();
        }
        self.list1.as_ref()
    }

    /// Cached `ID3D12GraphicsCommandList6`, with held barriers recorded first
    /// (for `DispatchMesh`).
    #[track_caller]
    pub(crate) fn list6(&self, pipeline: &crate::pipeline::host::HostPipeline) -> Option<&ID3D12GraphicsCommandList6> {
        let list = self.list6.as_ref()?;
        self.title_commands(pipeline, GpuWork::Draw, false, false);
        Some(list)
    }

    /// Guest UAV producers are already ordered for clamp source reads.
    /// The per-list budget has a separate named dependency.
    pub(crate) fn has_clamp_dependency(&self) -> bool {
        let ordered = self.clamp_ordered.load(Relaxed);
        if ordered != 0 && ordered == crate::shadow::barrier_mapping_generation() {
            return true;
        }
        if !self.any.load(Relaxed) {
            return false;
        }
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.1.is_some_and(|pending| orders_clamp_sources(pending.scopes))
    }

    /// The caller has verified that every argument source owns private
    /// buffer storage. Image-only GPU work cannot change those sources.
    pub(crate) fn has_private_clamp_dependency(&self) -> bool {
        let ordered = self.private_clamp_ordered.load(Relaxed);
        ordered != 0 && ordered == crate::shadow::barrier_mapping_generation()
    }

    fn clear_clamp_dependency(&self) {
        self.clamp_ordered.store(0, Relaxed);
        self.private_clamp_ordered.store(0, Relaxed);
    }

    pub(crate) fn reuse_clamp_budget(&self) -> bool {
        self.clamp_budget_used.swap(true, Relaxed)
    }

    pub(crate) fn can_order_direct_indirect(&self) -> bool {
        !self.compute && self.list7.is_some()
    }

    pub(crate) fn invalidate_direct_indirect(&self) {
        self.indirect_dirty.store(true, Relaxed);
    }

    /// Orders a known host argument buffer for PFP consumption. The caller
    /// has retained the resources and selected a path without in-place aliases.
    pub(crate) unsafe fn order_direct_indirect(&self, args: &ID3D12Resource, count: Option<&ID3D12Resource>) {
        use std::mem::ManuallyDrop;
        use windows::core::Interface;
        let mut order = self.indirect_order.lock().unwrap_or_else(|e| e.into_inner());
        let mapping = crate::shadow::barrier_mapping_generation();
        if self.indirect_dirty.swap(false, Relaxed) || order.mapping != mapping {
            *order = IndirectOrder { mapping, ..Default::default() };
        }
        let mut barriers = [D3D12_BUFFER_BARRIER::default(), D3D12_BUFFER_BARRIER::default()];
        let mut pending = 0;
        for buffer in [Some(args), count].into_iter().flatten() {
            let id = buffer.as_raw() as usize;
            if order.buffers.contains(&id) {
                continue;
            }
            // SAFETY: the caller retains the argument source for the list.
            let writes_uav = unsafe { buffer.GetDesc() }.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let mut before = D3D12_BARRIER_SYNC_COPY;
            let mut access = D3D12_BARRIER_ACCESS_COPY_DEST;
            if writes_uav {
                before |= D3D12_BARRIER_SYNC_ALL_SHADING;
                access |= D3D12_BARRIER_ACCESS_UNORDERED_ACCESS;
            }
            barriers[pending] = D3D12_BUFFER_BARRIER {
                SyncBefore: before, SyncAfter: D3D12_BARRIER_SYNC_EXECUTE_INDIRECT,
                AccessBefore: access, AccessAfter: D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT,
                Offset: 0, Size: u64::MAX,
                pResource: ManuallyDrop::new(Some(unsafe { std::ptr::read(buffer) })),
            };
            pending += 1;
            let slot = order.next;
            order.buffers[slot] = id;
            order.next = (slot + 1) % order.buffers.len();
        }
        if pending != 0 {
            // SAFETY: the DIRECT list is open and keeps both buffer objects.
            let took = unsafe { self.scoped(&barriers[..pending], &[], None) };
            debug_assert!(took);
        }
    }

    /// Records one enhanced global barrier (held and coalesced with adjacent
    /// global barriers when `on()` is enabled, without flushing legacy
    /// transitions so `more()` still folds round-trips across it); `false` if
    /// the list does not take enhanced barriers (nothing recorded).
    ///
    /// # Safety
    /// An open list.
    #[track_caller]
    pub(crate) unsafe fn global(&self, barrier: &D3D12_GLOBAL_BARRIER) -> bool {
        // SAFETY: the caller holds the open list.
        unsafe { self.global_from(barrier, GlobalOrigin::Other) }
    }

    /// Records a global barrier and identifies the caller in diagnostic counts.
    #[track_caller]
    pub(crate) unsafe fn global_from(&self, barrier: &D3D12_GLOBAL_BARRIER, origin: GlobalOrigin) -> bool {
        let compute_barrier = self.compute.then(|| D3D12_GLOBAL_BARRIER {
            SyncBefore: compute_sync(barrier.SyncBefore),
            SyncAfter: compute_sync(barrier.SyncAfter),
            AccessBefore: compute_access(barrier.AccessBefore),
            AccessAfter: compute_access(barrier.AccessAfter),
        });
        let barrier = compute_barrier.as_ref().unwrap_or(barrier);
        let Some(list7) = self.list7.as_ref() else {
            return false;
        };
        self.use_here(std::panic::Location::caller());
        let original = crate::list::groups::Scopes {
            sync_before: barrier.SyncBefore.0 as u32,
            sync_after: barrier.SyncAfter.0 as u32,
            access_before: barrier.AccessBefore.0 as u32,
            access_after: barrier.AccessAfter.0 as u32,
        };
        let uav = crate::list::groups::access::UNORDERED_ACCESS;
        if original.access_before == uav && original.access_after == uav && self.skip_clean_uav() {
            return true;
        }
        let scopes = if narrow_globals() && !self.compute {
            let mapping = crate::shadow::barrier_mapping_generation();
            let same_mapping = self.barrier_mapping.load(Relaxed) == mapping;
            let Some(scope) = narrow_shader_scope(original, self.shader_work.load(Relaxed), same_mapping) else {
                #[cfg(feature = "diagnostics")]
                SHADER_GLOBALS[1].fetch_add(1, Relaxed);
                return true;
            };
            #[cfg(feature = "diagnostics")]
            if scope.sync_before != original.sync_before {
                SHADER_GLOBALS[if scope.sync_before == crate::list::groups::sync::COMPUTE_SHADING { 2 } else { 3 }]
                    .fetch_add(1, Relaxed);
            }
            scope
        } else {
            original
        };
        let coalesce_epoch = !self.compute && coalesce_global_epoch();
        if let Some(key) = uav_order_key(scopes, coalesce_epoch) {
            let mapping = crate::shadow::barrier_mapping_generation();
            let orders = if coalesce_epoch && guest_barrier_epoch() && !matches!(origin, GlobalOrigin::Other) {
                &self.guest_uav_orders
            } else {
                &self.uav_orders
            };
            if orders.reuse(key, mapping, coalesce_epoch) {
                #[cfg(feature = "diagnostics")]
                if coalesce_epoch {
                    SHADER_GLOBALS[4].fetch_add(1, Relaxed);
                }
                #[cfg(feature = "diagnostics")]
                if crate::timeline::on() {
                    crate::timeline::told("Global UAV ordering reused", scopes.sync_before as usize,
                        u64::from(scopes.access_after));
                }
                return true;
            }
        }
        // Only an actual global barrier can also cover private work that a
        // guest-only proof did not include.
        if narrow_globals() && !self.compute && (covers_shader_uav(original) || global_covers_uav(original)) {
            let mapping = crate::shadow::barrier_mapping_generation();
            if self.barrier_mapping.load(Relaxed) != mapping {
                // A new mapping makes the previous dirty set incomplete. A
                // shader-only wait cannot certify a clean all-stage epoch.
                self.uav_scope_known.store(false, Relaxed);
                self.uav_dirty.store(true, Relaxed);
            }
            self.shader_work.store(0, Relaxed);
            self.barrier_mapping.store(mapping, Relaxed);
        }
        if track_uav_access() && global_covers_uav(scopes) {
            self.mark_uavs_ordered();
        }
        if orders_clamp_sources(scopes) {
            let generation = crate::shadow::barrier_mapping_generation();
            self.clamp_ordered.store(generation, Relaxed);
            if crate::indirect::private_clamp_epoch() {
                self.private_clamp_ordered.store(generation, Relaxed);
            }
        }
        let origins = 1 << origin as u8;
        if !self.compute && bound_uav_epoch() {
            // This real global goes out below or is held until the next use.
            let mapping = crate::shadow::barrier_mapping_generation();
            let mut epoch = self.bound_buffer_uavs.lock().unwrap_or_else(|e| e.into_inner());
            epoch.ordered(scopes, mapping);
            #[cfg(feature = "diagnostics")]
            if crate::indirect::bound_clamp_source_epoch() {
                epoch.clamp_ordered(scopes, mapping);
            }
        }
        if !self.compute && buffer_raw_epoch() && let Some(key) = buffer_raw_key(scopes, true) {
            // The command is emitted below or added to `held`, which every
            // subsequent GPU use emits before recording any new work.
            self.buffer_raw_orders.reuse(key, crate::shadow::barrier_mapping_generation(), true);
        }
        if on() {
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            // Keep the global barrier after any preceding alias changes or
            // held buffer barriers.
            if !held.2.is_empty()
                || held.0.last().is_some_and(|b| b.Type == D3D12_RESOURCE_BARRIER_TYPE_ALIASING)
            {
                self.flush_held(&mut held);
            }
            match held.1 {
                Some(prev) => {
                    if let Some(merged) = merge_scopes(prev.scopes, scopes) {
                        held.1 = Some(PendingGlobal { scopes: merged, origins: prev.origins | origins });
                    } else {
                        if !held.0.is_empty() {
                            // SAFETY: the pending descriptions retain their resources.
                            unsafe { self.emit_legacy(&held.0, None) };
                            held.0.clear();
                        }
                        let prev_b = to_d3d12_global(prev.scopes);
                        let group = D3D12_BARRIER_GROUP {
                            Type: D3D12_BARRIER_TYPE_GLOBAL,
                            NumBarriers: 1,
                            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &prev_b },
                        };
                        // SAFETY: open list; `prev_b` outlives the call.
                        unsafe { list7.Barrier(&[group]) };
                        self.note_enhanced(&prev_b, prev.origins);
                        held.1 = Some(PendingGlobal { scopes, origins });
                    }
                }
                None => held.1 = Some(PendingGlobal { scopes, origins }),
            }
            if held.1.is_some_and(|p| global_covers_uav(p.scopes)) && !held.0.is_empty() {
                let dropped = strip_uavs(&mut held.0);
                if dropped > 0 {
                    STATS[2].fetch_add(dropped, Relaxed);
                }
            }
            self.any.store(true, Relaxed);
            return true;
        }
        if self.any.load(Relaxed) {
            self.flush();
        }
        let barrier = to_d3d12_global(scopes);
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier },
        };
        // SAFETY: the caller's; the barrier outlives the call.
        unsafe { list7.Barrier(&[group]) };
        self.note_enhanced(&barrier, origins);
        true
    }

    /// Records scoped barriers and the remaining global barrier together.
    ///
    /// # Safety
    /// The list is open and owns the resources through its last submission.
    pub(crate) unsafe fn scoped(
        &self,
        buffers: &[D3D12_BUFFER_BARRIER],
        textures: &[D3D12_TEXTURE_BARRIER],
        global: Option<&D3D12_GLOBAL_BARRIER>,
    ) -> bool {
        // The caller's scoped layout planner is for DIRECT. Let its global
        // path lower guest scopes for the compute queue.
        if self.compute {
            return false;
        }
        let Some(list7) = self.list7.as_ref() else { return false };
        self.use_here(std::panic::Location::caller());
        if !textures.is_empty() {
            self.invalidate_bound_uavs();
            self.clear_clamp_dependency();
            self.indirect_dirty.store(true, Relaxed);
            // A named UAV wait with an unchanged layout only orders work.
            // Other texture barriers can expose an alias or initialize data.
            if !coalesce_global_epoch() || textures.iter().any(|b| {
                b.Flags != D3D12_TEXTURE_BARRIER_FLAG_NONE
                    || (b.SyncBefore.0 | b.SyncAfter.0) & D3D12_BARRIER_SYNC_SPLIT.0 != 0
                    || b.LayoutBefore != D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS
                    || b.LayoutAfter != D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS
                    || b.AccessBefore != D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                    || b.AccessAfter != D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            }) {
                self.invalidate_uav_orders(
                    false,
                    #[cfg(feature = "diagnostics")]
                    barrier_census::EpochEnd::TextureLayout,
                );
            }
        }
        if narrow_globals() && !textures.is_empty() {
            // Scoped barriers may change resource layouts or expose another
            // mapping. Make a new all-shader boundary prove narrowing again.
            self.shader_work.store(OTHER_WORK, Relaxed);
        }
        if coalesce_uav() && !buffers.is_empty() && textures.is_empty() && global.is_none()
            && buffers.iter().all(|b| b.AccessBefore == D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                && b.AccessAfter == D3D12_BARRIER_ACCESS_UNORDERED_ACCESS)
        {
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            if !held.0.is_empty() || held.1.is_some() {
                self.flush_held(&mut held);
            }
            for b in buffers {
                if let Some(old) = held.2.iter().find(|old| same_buffer(old, b)) {
                    if old.SyncBefore == b.SyncBefore && old.SyncAfter == b.SyncAfter
                        && old.Offset == b.Offset && old.Size == b.Size
                    {
                        STATS[2].fetch_add(1, Relaxed);
                        continue;
                    }
                    // Preserve a different ordering scope on the same resource.
                    self.flush_held(&mut held);
                }
                // SAFETY: descriptors borrow list-owned resources.
                held.2.push(unsafe { std::ptr::read(b) });
            }
            self.any.store(true, Relaxed);
            return true;
        }
        if self.any.load(Relaxed) {
            self.flush();
        }
        // SAFETY: open list and retained resources.
        unsafe { self.emit_scoped(list7, buffers, textures, global) };
        true
    }

    unsafe fn emit_scoped(
        &self,
        list7: &ID3D12GraphicsCommandList7,
        buffers: &[D3D12_BUFFER_BARRIER],
        textures: &[D3D12_TEXTURE_BARRIER],
        global: Option<&D3D12_GLOBAL_BARRIER>,
    ) {
        let groups = [
            D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: buffers.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: buffers.as_ptr() },
            },
            D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: textures.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr() },
            },
            D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: u32::from(global.is_some()),
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pGlobalBarriers: global.map_or(std::ptr::null(), std::ptr::from_ref),
                },
            },
        ];
        let mut active = [D3D12_BARRIER_GROUP::default(); 3];
        let mut count = 0;
        for group in groups {
            if group.NumBarriers != 0 {
                active[count] = group;
                count += 1;
            }
        }
        if count > 0 {
            // SAFETY: descriptions and resources outlive this API call.
            unsafe { list7.Barrier(&active[..count]) };
            #[cfg(feature = "diagnostics")]
            if legacy_uav_census::on() {
                self.legacy_uav_interval.invalidate();
            }
        }
        if let Some(global) = global {
            self.note_enhanced(global, 1 << GlobalOrigin::Other as u8);
        }
        #[cfg(feature = "diagnostics")]
        if crate::switch::on("VICTORY_GPU_PASS_TRACE") {
            HOST_BARRIERS[5].fetch_add(buffers.len() as u64, Relaxed);
            HOST_BARRIERS[6].fetch_add(textures.len() as u64, Relaxed);
        }
    }

    /// Notes a use made at `at`.
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    fn use_here(&self, at: &'static std::panic::Location<'static>) {
        #[cfg(feature = "diagnostics")]
        if !self.used.load(Relaxed) {
            *self.first.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
        }
        self.used.store(true, Relaxed);
    }

    /// Diagnostics: where the first use since the reset was made.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn first_use(&self) -> Option<&'static std::panic::Location<'static>> {
        *self.first.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The list's interface pointer, for its identity (no use of it).
    pub(crate) fn raw(&self) -> *mut std::ffi::c_void {
        windows::core::Interface::as_raw(&self.list)
    }

    /// Whether anything but state was recorded since the last reset.
    pub(crate) fn used(&self) -> bool {
        self.used.load(Relaxed)
    }

    /// Closes the list (what is held going first) without counting the
    /// close as a use.
    ///
    /// # Safety
    /// An open list.
    pub(crate) unsafe fn close(&self) -> windows::core::Result<()> {
        if self.any.load(Relaxed) {
            self.flush();
        }
        // SAFETY: the caller's.
        let closed = unsafe { self.list.Close() };
        #[cfg(feature = "diagnostics")]
        if closed.is_ok() && barrier_census::writers::on() {
            self.writer_provenance.close(&self.list);
        }
        closed
    }

    /// Resets the list on `allocator`; nothing is used in it yet.
    ///
    /// # Safety
    /// As `Reset`'s: the list is not executing.
    pub(crate) unsafe fn reset(&self, allocator: &ID3D12CommandAllocator) -> windows::core::Result<()> {
        // SAFETY: the caller's.
        let reset = unsafe { self.list.Reset(allocator, None) };
        self.used.store(false, Relaxed);
        self.uav_dirty.store(true, Relaxed);
        if track_named_uavs() {
            self.uav_scope_known.store(false, Relaxed);
            self.dirty_uav_resources.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        self.shader_work.store(OTHER_WORK, Relaxed);
        self.barrier_mapping.store(0, Relaxed);
        self.clear_clamp_dependency();
        self.invalidate_bound_uavs();
        self.clamp_budget_used.store(false, Relaxed);
        self.invalidate_uav_orders(
            false,
            #[cfg(feature = "diagnostics")]
            barrier_census::EpochEnd::Reset,
        );
        self.indirect_dirty.store(true, Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            *self.first.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.null_interval.store(0, Relaxed);
            self.legacy_uav_interval.invalidate();
            *self.pending_null_origin.lock().unwrap_or_else(|e| e.into_inner()) = None;
            if barrier_census::writers::on() {
                self.writer_provenance.reset(&self.list);
            }
        }
        reset
    }

    /// What is held goes to the list, in one call.
    fn flush(&self) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        self.any.store(false, Relaxed);
        self.flush_held(&mut held);
    }

    fn flush_held(&self, held: &mut Held) {
        if !held.2.is_empty() {
            if let Some(list7) = self.list7.as_ref() {
                // SAFETY: open list and retained resources.
                unsafe { self.emit_scoped(list7, &held.2, &[], None) };
            }
            held.2.clear();
        }
        if !held.0.is_empty() {
            // SAFETY: the barriers were asked for on this open list, in order;
            // their resources are alive (`Held`).
            unsafe { self.emit_legacy(&held.0, None) };
            held.0.clear();
        }
        if let Some(pending) = held.1.take()
            && let Some(list7) = self.list7.as_ref()
        {
            let barrier = to_d3d12_global(pending.scopes);
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier },
            };
            // SAFETY: open list; `barrier` outlives the call.
            unsafe { list7.Barrier(&[group]) };
            self.note_enhanced(&barrier, pending.origins);
        }
    }

    unsafe fn emit_legacy(&self, barriers: &[D3D12_RESOURCE_BARRIER], origin: Option<&'static std::panic::Location<'static>>) {
        // SAFETY: the caller holds the open list and its used resources.
        unsafe { self.list.ResourceBarrier(barriers) };
        if matches!(self.full_uav_observation.load(Relaxed), OBSERVATION_ARMED_LEGACY | OBSERVATION_ARMED_ENHANCED)
            && barriers.iter().any(null_uav)
        {
            let order = if barriers.iter().all(null_uav) { FullUavOrder::Legacy } else { FullUavOrder::MixedLegacy };
            self.full_uav_observation.store(order as u8, Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        if legacy_uav_census::on() {
            self.legacy_uav_interval.barriers(barriers);
        }
        STATS[1].fetch_add(1, Relaxed);
        #[cfg(feature = "diagnostics")]
        if crate::switch::on("VICTORY_GPU_PASS_TRACE") {
            let (mut transition, mut uav, mut alias, mut null_uav) = (0, 0, 0, 0);
            for barrier in barriers {
                match barrier.Type {
                    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => transition += 1,
                    D3D12_RESOURCE_BARRIER_TYPE_UAV => {
                        uav += 1;
                        // SAFETY: Type selects the UAV union member.
                        null_uav += u64::from(unsafe { barrier.Anonymous.UAV.pResource.as_ref() }.is_none());
                    }
                    D3D12_RESOURCE_BARRIER_TYPE_ALIASING => alias += 1,
                    _ => {}
                }
            }
            for (slot, count) in HOST_BARRIERS.iter().zip([1, transition, uav, alias]) {
                slot.fetch_add(count, Relaxed);
            }
            if null_uav != 0 {
                NULL_UAV_BARRIERS.fetch_add(null_uav, Relaxed);
                if crate::timeline::on() {
                    crate::timeline::told("Host emitted NULL UAV", null_uav as usize, barriers.len() as u64);
                    if uav_intervals() {
                        let interval = self.null_interval.swap(1 << 7, Relaxed);
                        let origin = origin.or_else(|| self.pending_null_origin.lock().unwrap_or_else(|e| e.into_inner()).take());
                        if let Some(at) = origin {
                            crate::timeline::told(at.file(), at.line() as usize, interval);
                        }
                    }
                }
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = origin;
    }

    fn note_enhanced(&self, barrier: &D3D12_GLOBAL_BARRIER, origins: u8) {
        if self.full_uav_observation.load(Relaxed) == OBSERVATION_ARMED_ENHANCED
            && global_covers_uav(crate::list::groups::Scopes {
                sync_before: barrier.SyncBefore.0 as u32,
                sync_after: barrier.SyncAfter.0 as u32,
                access_before: barrier.AccessBefore.0 as u32,
                access_after: barrier.AccessAfter.0 as u32,
            })
        {
            self.full_uav_observation.store(FullUavOrder::Enhanced as u8, Relaxed);
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = origins;
        #[cfg(feature = "diagnostics")]
        if legacy_uav_census::on() {
            self.legacy_uav_interval.invalidate();
        }
        #[cfg(feature = "diagnostics")]
        if crate::switch::on("VICTORY_GPU_PASS_TRACE") {
            HOST_BARRIERS[4].fetch_add(1, Relaxed);
            let origin = if origins.is_power_of_two() { origins.trailing_zeros() as usize } else { 6 };
            GLOBAL_ORIGINS[origin].fetch_add(1, Relaxed);
            use crate::list::groups::access;
            let kind = match (barrier.AccessBefore.0 as u32, barrier.AccessAfter.0 as u32) {
                (access::UNORDERED_ACCESS, access::UNORDERED_ACCESS) => 0,
                (access::UNORDERED_ACCESS, access::SHADER_RESOURCE) => 1,
                (access::SHADER_RESOURCE, access::UNORDERED_ACCESS) => 2,
                (access::COMMON, _) | (_, access::COMMON) => 3,
                _ => 4,
            };
            GLOBAL_ACCESSES[kind].fetch_add(1, Relaxed);
            if barrier.SyncBefore == D3D12_BARRIER_SYNC_ALL_SHADING && barrier.SyncAfter == D3D12_BARRIER_SYNC_ALL_SHADING {
                SHADER_GLOBALS[0].fetch_add(1, Relaxed);
            }
        }
    }
}

fn compute_sync(sync: D3D12_BARRIER_SYNC) -> D3D12_BARRIER_SYNC {
    if sync == D3D12_BARRIER_SYNC_NONE {
        sync
    } else {
        D3D12_BARRIER_SYNC_ALL
    }
}

fn compute_access(access: D3D12_BARRIER_ACCESS) -> D3D12_BARRIER_ACCESS {
    // Accesses possible in a compute recording. A graphics-only cache
    // scope does not describe accesses on this queue.
    const MASK: i32 = D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0
        | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0
        | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0
        | D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0
        | D3D12_BARRIER_ACCESS_COPY_SOURCE.0
        | D3D12_BARRIER_ACCESS_COPY_DEST.0
        | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0
        | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0
        | D3D12_BARRIER_ACCESS_NO_ACCESS.0;
    D3D12_BARRIER_ACCESS(access.0 & MASK)
}

/// The resource a state change or aliasing names (its interface pointer).
fn named(b: &D3D12_RESOURCE_BARRIER) -> Option<usize> {
    // SAFETY: the union's member is the one `Type` says; a pointer read.
    unsafe {
        let p: Option<&ID3D12Resource> = match b.Type {
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => b.Anonymous.Transition.pResource.as_ref(),
            D3D12_RESOURCE_BARRIER_TYPE_ALIASING => b.Anonymous.Aliasing.pResourceAfter.as_ref(),
            _ => None,
        };
        p.map(|r| windows::core::Interface::as_raw(r) as usize)
    }
}

/// Distinct concrete subresources can transition in the same API call.
fn overlaps(a: &D3D12_RESOURCE_BARRIER, b: &D3D12_RESOURCE_BARRIER) -> bool {
    if named(a).is_none_or(|resource| named(b) != Some(resource)) {
        return false;
    }
    if a.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION || b.Type != a.Type {
        return true;
    }
    // SAFETY: both descriptors contain transitions.
    let (a, b) = unsafe { (a.Anonymous.Transition.Subresource, b.Anonymous.Transition.Subresource) };
    a == b || a == u32::MAX || b == u32::MAX
}

/// States no command writes a resource in: a way into another state and back
/// with nothing between changes nothing.
const READ_ONLY: i32 = D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER.0
    | D3D12_RESOURCE_STATE_INDEX_BUFFER.0
    | D3D12_RESOURCE_STATE_DEPTH_READ.0
    | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0
    | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0
    | D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT.0
    | D3D12_RESOURCE_STATE_COPY_SOURCE.0
    | D3D12_RESOURCE_STATE_RESOLVE_SOURCE.0;

/// What a way from `state` and back to it (nothing recorded between) leaves:
/// `Some(false)` nothing, `Some(true)` a wait for the unordered writes
/// before, `None` not known to be either (the two changes stay).
///
/// Render targets and depth writes need no barrier between two draws in the
/// same state (the rasterizer keeps their order); unordered access does, a
/// wait for the writes before. Copies, resolves and the common state (copies
/// promote to it) are left alone.
fn round_trip(state: D3D12_RESOURCE_STATES) -> Option<bool> {
    let s = state.0;
    if state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
        return Some(true);
    }
    if state == D3D12_RESOURCE_STATE_RENDER_TARGET || state == D3D12_RESOURCE_STATE_DEPTH_WRITE || (s != 0 && s & !READ_ONLY == 0) {
        return Some(false);
    }
    None
}

/// Folds a state change `b` into the change of the same resource held in
/// `held`, whether it did. Only a whole change (no split, flags none) of the
/// same subresources whose state after is `b`'s before, the only one held of
/// that resource: `A -> B` and `B -> C` become `A -> C`; `A -> B` and
/// `B -> A` go ([`round_trip`]), leaving a wait for unordered writes of the
/// resource where `A` is unordered access.
fn fold(held: &mut Vec<D3D12_RESOURCE_BARRIER>, b: &D3D12_RESOURCE_BARRIER) -> bool {
    if b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION || b.Flags != D3D12_RESOURCE_BARRIER_FLAG_NONE {
        return false;
    }
    let Some(resource) = named(b) else {
        return false;
    };
    let mut found = None;
    for (i, h) in held.iter().enumerate() {
        if named(h) == Some(resource) && overlaps(h, b) {
            if found.is_some() {
                return false;
            }
            found = Some(i);
        }
    }
    let Some(i) = found else {
        return false;
    };
    let h = &held[i];
    if h.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION || h.Flags != D3D12_RESOURCE_BARRIER_FLAG_NONE {
        return false;
    }
    // SAFETY: both are transitions (checked above).
    let (was, now) = unsafe { (&h.Anonymous.Transition, &b.Anonymous.Transition) };
    if was.Subresource != now.Subresource {
        return false;
    }
    if was.StateBefore == now.StateBefore && was.StateAfter == now.StateAfter {
        return true;
    }
    if was.StateAfter != now.StateBefore {
        return false;
    }
    if was.StateBefore != now.StateAfter {
        let (subresource, from, to) = (was.Subresource, was.StateBefore, now.StateAfter);
        // SAFETY: a transition; only plain fields change.
        unsafe {
            let t = &mut *held[i].Anonymous.Transition;
            t.Subresource = subresource;
            t.StateBefore = from;
            t.StateAfter = to;
        }
        return true;
    }
    let Some(wait) = round_trip(was.StateBefore) else {
        return false;
    };
    // (The description is a copy whose pointer is borrowed: nothing to let go.)
    let gone = held.remove(i);
    if wait {
        // SAFETY: a transition (checked above); the pointer is copied, as
        // borrowed as it was.
        let pointer: std::mem::ManuallyDrop<Option<ID3D12Resource>> = unsafe { std::ptr::read(&gone.Anonymous.Transition.pResource) };
        let covered = held.iter().any(|h| {
            // SAFETY: the union's member is the one `Type` says.
            h.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV
                && unsafe { h.Anonymous.UAV.pResource.as_ref() }.is_none_or(|r| windows::core::Interface::as_raw(r) as usize == resource)
        });
        if !covered {
            held.push(D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: pointer }) },
            });
        }
    }
    true
}

impl std::ops::Deref for Rec {
    type Target = ID3D12GraphicsCommandList;

    /// The list, with what is held recorded first.
    #[track_caller]
    fn deref(&self) -> &ID3D12GraphicsCommandList {
        self.commands(true)
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) use legacy_uav_census::HelperTail;

#[cfg(feature = "diagnostics")]
pub(crate) fn note_helper_uav_tail(outcome: HelperTail) {
    legacy_uav_census::note_helper_tail(outcome);
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    let [asked, made, folded] = [0, 1, 2].map(|i| STATS[i].swap(0, Relaxed) as f64 / frames);
    if asked > 0.0 {
        tracing::info!(
            "barrier calls per frame (VICTORY_JOIN_BARRIERS): {asked:.0} asked for, {made:.0} made of them; {folded:.0} state changes \
             folded into a held one (VICTORY_JOIN_BARRIERS_MORE={})",
            u8::from(more())
        );
    }
    #[cfg(feature = "diagnostics")]
    {
        let [legacy, transitions, uavs, aliasing, enhanced, scoped_buffers, scoped_textures] = HOST_BARRIERS.each_ref().map(|v| v.swap(0, Relaxed));
        let null_uavs = NULL_UAV_BARRIERS.swap(0, Relaxed);
        let uav_resource_scopes = UAV_RESOURCE_SCOPES.swap(0, Relaxed);
        let uav_clean_skips = CLEAN_UAV_SKIPS.swap(0, Relaxed);
        if legacy + enhanced + scoped_buffers + scoped_textures > 0 {
            tracing::info!(target: "victory::passes", frames, legacy, transitions, uavs, null_uavs, uav_resource_scopes, aliasing, enhanced,
                scoped_buffers, scoped_textures, uav_clean_skips, "host barrier command counts");
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::list::log_recording_skips(frames);
    #[cfg(feature = "diagnostics")]
    barrier_census::line(frames);
    #[cfg(feature = "diagnostics")]
    legacy_uav_census::line(frames);
    #[cfg(feature = "diagnostics")]
    crate::indirect::batch::log_ends(frames);
    #[cfg(feature = "diagnostics")]
    crate::descriptor::host::reserve_log(frames);
    #[cfg(feature = "diagnostics")]
    if crate::switch::on("VICTORY_GPU_PASS_TRACE") {
        let [all_shading, repeated, compute, graphics, epoch_reused] =
            SHADER_GLOBALS.each_ref().map(|count| count.swap(0, Relaxed));
        tracing::info!(target: "victory::passes", frames, all_shading, repeated, compute, graphics, epoch_reused,
            "enhanced shader scope counts");
        let [other, clamp, buffer, texture, mixed, explicit, merged] =
            GLOBAL_ORIGINS.each_ref().map(|n| n.swap(0, Relaxed));
        let [uav_to_uav, uav_to_srv, srv_to_uav, common, other_access] =
            GLOBAL_ACCESSES.each_ref().map(|n| n.swap(0, Relaxed));
        tracing::info!(target: "victory::passes", frames, other, clamp, buffer, texture, mixed, explicit, merged,
            uav_to_uav, uav_to_srv, srv_to_uav, common, other_access, "emitted enhanced global origins");
    }
    crate::list::groups::line(frames);
    crate::list::syncs::line(frames);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer of the host device, or `None` without one.
    fn buffer() -> Option<ID3D12Resource> {
        Some(crate::host::host()?.shared_buffer(65536)?.0)
    }

    fn change(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        crate::host::transition(r, from, to)
    }

    /// (type, resource, before, after) of each.
    fn seen(held: &[D3D12_RESOURCE_BARRIER]) -> Vec<(i32, Option<usize>, i32, i32)> {
        held.iter()
            .map(|h| {
                // SAFETY: the union's member is the one `Type` says.
                unsafe {
                    match h.Type {
                        D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {
                            let t = &h.Anonymous.Transition;
                            (h.Type.0, named(h), t.StateBefore.0, t.StateAfter.0)
                        }
                        D3D12_RESOURCE_BARRIER_TYPE_UAV => {
                            (h.Type.0, h.Anonymous.UAV.pResource.as_ref().map(|r| windows::core::Interface::as_raw(r) as usize), 0, 0)
                        }
                        _ => (h.Type.0, None, 0, 0),
                    }
                }
            })
            .collect()
    }

    #[test]
    fn a_change_then_the_next_is_one_change() {
        let Some(a) = buffer() else { return };
        let (srv, uav, copy) = (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
        let mut held = vec![change(&a, uav, srv)];
        assert!(fold(&mut held, &change(&a, srv, copy)));
        let id = windows::core::Interface::as_raw(&a) as usize;
        assert_eq!(seen(&held), vec![(D3D12_RESOURCE_BARRIER_TYPE_TRANSITION.0, Some(id), uav.0, copy.0)]);
    }

    #[test]
    fn there_and_back_is_nothing_or_a_wait_for_unordered_writes() {
        let (Some(a), Some(b)) = (buffer(), buffer()) else { return };
        let (srv, uav, depth) =
            (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        // Depth writes to shader reads and back: nothing.
        let mut held = vec![change(&b, srv, D3D12_RESOURCE_STATE_COPY_DEST), change(&a, depth, srv)];
        assert!(fold(&mut held, &change(&a, srv, depth)));
        assert_eq!(seen(&held).len(), 1);
        // Unordered access and back: a wait for that resource's writes.
        let mut held = vec![change(&a, uav, srv)];
        assert!(fold(&mut held, &change(&a, srv, uav)));
        let id = windows::core::Interface::as_raw(&a) as usize;
        assert_eq!(seen(&held), vec![(D3D12_RESOURCE_BARRIER_TYPE_UAV.0, Some(id), 0, 0)]);
    }

    #[test]
    fn what_is_not_known_to_be_alike_is_not_folded() {
        let (Some(a), Some(b)) = (buffer(), buffer()) else { return };
        let (srv, dest, common) = (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
        // Copies' state and back: left alone.
        let mut held = vec![change(&a, dest, srv)];
        assert!(!fold(&mut held, &change(&a, srv, dest)));
        // The common state and back: left alone.
        let mut held = vec![change(&a, common, srv)];
        assert!(!fold(&mut held, &change(&a, srv, common)));
        // Not from the state the held one ends in.
        let mut held = vec![change(&a, common, srv)];
        assert!(!fold(&mut held, &change(&a, dest, common)));
        // Another resource: nothing to fold into.
        let mut held = vec![change(&a, common, srv)];
        assert!(!fold(&mut held, &change(&b, srv, dest)));
        // Two held changes of the resource: not one to fold into.
        let mut half = change(&a, common, srv);
        // SAFETY: a transition.
        unsafe { (*half.Anonymous.Transition).Subresource = 0 };
        let mut held = vec![half, change(&a, srv, dest)];
        assert!(!fold(&mut held, &change(&a, dest, srv)));
        // Of one subresource after a change of all of them.
        let mut held = vec![change(&a, common, srv)];
        let mut one = change(&a, srv, dest);
        // SAFETY: a transition.
        unsafe { (*one.Anonymous.Transition).Subresource = 0 };
        assert!(!fold(&mut held, &one));
    }

    /// Held barriers are recorded in one call; a list with them closes and
    /// runs on the card (the debug layer, if on, finds nothing wrong).
    #[test]
    fn narrow_shader_barrier_preserves_graphics_and_remapping() {
        use crate::list::groups::{Scopes, access, sync};
        let broad = Scopes {
            sync_before: sync::ALL_SHADING,
            sync_after: sync::ALL_SHADING,
            access_before: access::UNORDERED_ACCESS,
            access_after: access::UNORDERED_ACCESS,
        };
        let compute = Scopes { sync_before: sync::COMPUTE_SHADING, ..broad };
        assert_eq!(narrow_shader_scope(broad, COMPUTE_WORK, true), Some(compute));
        assert_eq!(narrow_shader_scope(broad, GRAPHICS_WORK, true),
            Some(Scopes { sync_before: sync::VERTEX_SHADING | sync::PIXEL_SHADING, ..broad }));
        assert_eq!(narrow_shader_scope(broad, COMPUTE_WORK | OTHER_WORK, true), Some(broad));
        assert_eq!(narrow_shader_scope(broad, COMPUTE_WORK | GRAPHICS_WORK, true), Some(broad));
        assert_eq!(narrow_shader_scope(broad, 0, false), Some(broad));
        assert_eq!(narrow_shader_scope(broad, 0, true), None);
        let shader_read = Scopes { access_after: access::SHADER_RESOURCE, ..broad };
        assert_eq!(narrow_shader_scope(shader_read, 0, true), Some(shader_read));
        let indirect_read = Scopes { sync_after: sync::EXECUTE_INDIRECT, access_after: access::INDIRECT_ARGUMENT, ..broad };
        assert_eq!(narrow_shader_scope(indirect_read, COMPUTE_WORK, true),
            Some(Scopes { sync_before: sync::COMPUTE_SHADING, ..indirect_read }));
        let target = Scopes { access_before: access::RENDER_TARGET, ..broad };
        assert_eq!(narrow_shader_scope(target, COMPUTE_WORK, true), Some(target));
    }

    #[test]
    fn clamp_and_read_reuse_require_the_actual_consumer_scope() {
        use crate::list::groups::{Scopes, access, sync};
        let shader_read = Scopes {
            sync_before: sync::ALL_SHADING,
            sync_after: sync::COMPUTE_SHADING,
            access_before: access::UNORDERED_ACCESS,
            access_after: access::SHADER_RESOURCE,
        };
        assert!(orders_clamp_sources(shader_read));
        assert!(!orders_clamp_sources(Scopes { sync_before: sync::PIXEL_SHADING, ..shader_read }));
        assert!(!orders_clamp_sources(Scopes { sync_after: sync::PIXEL_SHADING, ..shader_read }));
        assert_ne!(uav_order_key(shader_read, false), uav_order_key(Scopes { sync_before: sync::ALL, ..shader_read }, false));
        assert!(uav_order_key(Scopes { access_after: access::UNORDERED_ACCESS, ..shader_read }, false).is_none());
    }

    #[test]
    fn isolated_buffer_raw_reuse_preserves_producer_consumer_and_mapping() {
        use crate::list::groups::{Scopes, access, sync};
        let prior = Scopes {
            sync_before: sync::COMPUTE_SHADING,
            sync_after: sync::COMPUTE_SHADING | sync::PIXEL_SHADING,
            access_before: access::UNORDERED_ACCESS | access::COPY_DEST,
            access_after: access::SHADER_RESOURCE | access::UNORDERED_ACCESS,
        };
        let raw = Scopes {
            sync_after: sync::PIXEL_SHADING,
            access_before: access::UNORDERED_ACCESS | access::SHADER_RESOURCE,
            access_after: access::SHADER_RESOURCE,
            ..prior
        };
        let orders = UavOrders::default();
        assert!(!orders.reuse(buffer_raw_key(prior, true).unwrap(), 41, true));
        let request = buffer_raw_key(raw, false).unwrap();
        assert!(orders.established(request, 41));
        assert!(!orders.established(request, 42));
        let broad = buffer_raw_key(Scopes { sync_after: sync::ALL_SHADING, ..raw }, false).unwrap();
        assert!(!orders.established(broad, 41));
        assert!(buffer_raw_key(Scopes { access_after: access::UNORDERED_ACCESS, ..raw }, false).is_none());
        assert!(buffer_raw_key(Scopes { access_before: access::COPY_DEST, ..raw }, false).is_none());
        orders.clear();
        assert!(!orders.established(request, 41));
    }

    #[test]
    fn uav_order_reuse_preserves_each_stage_and_access_until_an_invalidation() {
        use crate::list::groups::{Scopes, access, sync};
        let orders = UavOrders::default();
        let shader = Scopes {
            sync_before: sync::ALL_SHADING,
            sync_after: sync::ALL_SHADING,
            access_before: access::UNORDERED_ACCESS,
            access_after: access::SHADER_RESOURCE,
        };
        let indirect = Scopes {
            sync_after: sync::EXECUTE_INDIRECT,
            access_after: access::INDIRECT_ARGUMENT,
            ..shader
        };
        let compute = Scopes {
            sync_before: sync::COMPUTE_SHADING,
            sync_after: sync::COMPUTE_SHADING,
            ..shader
        };
        let vertex_write = Scopes {
            sync_after: sync::VERTEX_SHADING,
            access_after: access::UNORDERED_ACCESS,
            ..shader
        };
        let key = |scope| uav_order_key(scope, true).unwrap();
        assert!(!orders.reuse(key(shader), 1, true));
        assert!(!orders.reuse(key(indirect), 1, true));
        assert!(orders.reuse(key(compute), 1, true));
        assert!(!orders.reuse(key(vertex_write), 1, true));
        assert!(orders.reuse(key(indirect), 1, true));
        orders.clear();
        assert!(!orders.reuse(key(compute), 1, true));
        assert!(!orders.reuse(key(compute), 2, true));
    }

    #[test]
    fn reusable_access_types_must_each_cover_both_stage_scopes() {
        use crate::list::groups::{Scopes, access, sync};
        let read = Scopes {
            sync_before: sync::ALL_SHADING,
            sync_after: sync::ALL_SHADING,
            access_before: access::UNORDERED_ACCESS,
            access_after: access::SHADER_RESOURCE,
        };
        let write = Scopes { access_after: access::UNORDERED_ACCESS, ..read };
        let mixed = Scopes {
            sync_before: sync::NON_PIXEL_SHADING,
            sync_after: sync::NON_PIXEL_SHADING,
            access_after: read.access_after | write.access_after,
            ..read
        };
        let key = |scope| uav_order_key(scope, true).unwrap();
        let orders = UavOrders::default();
        assert!(!orders.reuse(key(read), 1, true));
        assert!(!orders.reuse(key(write), 1, true));
        assert!(orders.reuse(key(mixed), 1, true));

        orders.clear();
        let vertex_write = Scopes { sync_after: sync::VERTEX_SHADING, ..write };
        let compute_write = Scopes { sync_before: sync::COMPUTE_SHADING, ..write };
        assert!(!orders.reuse(key(read), 1, true));
        assert!(!orders.reuse(key(vertex_write), 1, true));
        assert!(!orders.reuse(key(compute_write), 1, true));
        assert!(!orders.reuse(key(mixed), 1, true));
    }

    #[test]
    fn folded_barriers_record_and_run() {
        let Some(host) = crate::host::host() else { return };
        let (Some(a), Some(b)) = (buffer(), buffer()) else { return };
        let Ok(list) = host.new_list() else { return };
        let (common, srv, dest) = (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
        let mut held = vec![change(&a, common, dest), change(&b, common, srv)];
        assert!(fold(&mut held, &change(&a, dest, srv)));
        assert!(fold(&mut held, &change(&b, srv, dest)));
        // Back to the common state: not folded away (copies promote to it).
        assert!(!fold(&mut held, &change(&a, srv, common)));
        assert_eq!(held.len(), 2);
        // SAFETY: an open list, live buffers.
        unsafe {
            list.list.barriers(&held);
            list.list.barriers(&[change(&a, srv, common), change(&b, dest, common)]);
        }
        list.close();
    }

    #[test]
    fn uav_barrier_is_covered_by_held_global_barrier() {
        use crate::list::groups::{Scopes, access, sync};
        let uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        let full = Scopes {
            sync_before: sync::ALL,
            sync_after: sync::ALL,
            access_before: access::UNORDERED_ACCESS,
            access_after: access::UNORDERED_ACCESS,
        };
        assert!(global_covers_uav(full));
        let shading_only = Scopes {
            sync_before: sync::ALL_SHADING,
            sync_after: sync::ALL_SHADING,
            access_before: access::UNORDERED_ACCESS,
            access_after: access::UNORDERED_ACCESS,
        };
        assert!(!global_covers_uav(shading_only));
        let partial = Scopes {
            sync_before: sync::COPY,
            sync_after: sync::ALL_SHADING,
            access_before: access::COPY_DEST,
            access_after: access::SHADER_RESOURCE,
        };
        assert!(!global_covers_uav(partial));
        let mut held = vec![uav];
        assert_eq!(strip_uavs(&mut held), 1);
        assert!(held.is_empty());
    }
}
