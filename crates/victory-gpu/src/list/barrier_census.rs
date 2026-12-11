//! Samples fallback ownership proofs without adding commands or trace events.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;
use crate::host::rec::WriterTargets;

pub(crate) mod writers;
pub(super) mod texture;

#[repr(usize)]
#[derive(Clone, Copy)]
pub(crate) enum Miss {
    Unchecked,
    BufferAccess,
    BufferNotUav,
    UniqueOwned,
    UniqueBorrowed,
    MultiOwner,
    NoRange,
    AliasUnknown,
    MappingPending,
    RegistryBusy,
    SearchBound,
    NoCopies,
    IncompleteCoverage,
    MappingChanged,
    TextureProof,
    ExplicitGlobal,
    UnsupportedScope,
}

#[repr(usize)]
#[derive(Clone, Copy)]
pub(crate) enum EpochEnd {
    PrivateClamp,
    Draw,
    Dispatch,
    Indirect,
    Copy,
    Clear,
    OpaqueCommand,
    LegacyAliasing,
    TextureLayout,
    Reset,
    Mapping,
}

const CHANCE: u64 = 32;
static TRIALS: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
static SAMPLES: AtomicU64 = AtomicU64::new(0);
static ONLY_UNIQUE: AtomicU64 = AtomicU64::new(0);
static BUFFER_RAW_GROUPS: AtomicU64 = AtomicU64::new(0);
static BUFFER_RAW_ITEMS: AtomicU64 = AtomicU64::new(0);
static AUDITED_BUFFER_GROUPS: AtomicU64 = AtomicU64::new(0);
static ANCHORED_BUFFER_GROUPS: AtomicU64 = AtomicU64::new(0);
static MAPPED_BUFFER_GROUPS: AtomicU64 = AtomicU64::new(0);
static PROVEN_BUFFER_GROUPS: AtomicU64 = AtomicU64::new(0);
static SMALL_COPY_SETS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static BUFFER_WRITER_TARGETS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static FIRST: [AtomicU64; Miss::UnsupportedScope as usize + 1] = [const { AtomicU64::new(0) }; Miss::UnsupportedScope as usize + 1];
static ENDS: [AtomicU64; EpochEnd::Mapping as usize + 1] = [const { AtomicU64::new(0) }; EpochEnd::Mapping as usize + 1];

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_BARRIER_SHADOW_CENSUS") || writers::on())
}

pub(super) fn bound_uav_writers_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_BOUND_UAV_WRITERS"))
}

pub(super) fn small_copy_set_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SMALL_BUFFER_BARRIER_SET"))
}

pub(super) fn small_copy_set_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        victory_core::env::var("VICTORY_SMALL_BUFFER_BARRIER_LIMIT").ok()
            .and_then(|value| value.parse().ok()).filter(|limit| (2..=4).contains(limit))
            .unwrap_or(2)
    })
}

pub(super) fn small_copy_set_probe(copies: Option<usize>) {
    SMALL_COPY_SETS[copies.unwrap_or_default().min(2)].fetch_add(1, Relaxed);
}

pub(super) fn small_copy_set_recorded(recorded: bool) {
    SMALL_COPY_SETS[3 + usize::from(recorded)].fetch_add(1, Relaxed);
}

pub(super) fn buffer_writer_targets(targets: WriterTargets) {
    let index = match targets {
        WriterTargets::Unavailable => 0,
        WriterTargets::Shared => 1,
        WriterTargets::Committed(targets) => 2 + targets.len().min(3),
    };
    BUFFER_WRITER_TARGETS[index].fetch_add(1, Relaxed);
}

#[derive(Default)]
pub(super) struct Sample {
    first: Option<Miss>,
    only_unique: bool,
    blockers: u32,
}

impl Sample {
    pub(super) fn next() -> Option<Self> {
        if !on() {
            return None;
        }
        let index = TRIALS.fetch_add(1, Relaxed);
        // Scramble the ordinal so a periodic command order cannot select
        // just the same barrier type every time.
        let x = (index ^ (index >> 16)).wrapping_mul(0xd6e8_feb8_6659_fd93);
        ((x >> 59) == 0).then_some(Self { only_unique: true, ..Self::default() })
    }

    pub(super) fn blocked_by(&mut self, reason: Miss) {
        self.first.get_or_insert(reason);
        self.blockers += 1;
        self.only_unique &= matches!(reason, Miss::UniqueOwned | Miss::UniqueBorrowed);
    }

    pub(super) fn fallback(sample: Option<Self>) {
        if !on() {
            return;
        }
        FALLBACKS.fetch_add(1, Relaxed);
        if let Some(sample) = sample {
            SAMPLES.fetch_add(1, Relaxed);
            FIRST[sample.first.unwrap_or(Miss::Unchecked) as usize].fetch_add(1, Relaxed);
            if sample.only_unique && sample.blockers != 0 {
                ONLY_UNIQUE.fetch_add(1, Relaxed);
            }
        }
    }
}

pub(crate) fn epoch_ended(reason: EpochEnd) {
    ENDS[reason as usize].fetch_add(1, Relaxed);
}

pub(super) fn buffer_raw_reused(items: u64) {
    BUFFER_RAW_GROUPS.fetch_add(1, Relaxed);
    BUFFER_RAW_ITEMS.fetch_add(items, Relaxed);
}

pub(super) fn audited_buffer_group(anchor: bool, mapped: bool, proven: bool) {
    AUDITED_BUFFER_GROUPS.fetch_add(1, Relaxed);
    if anchor {
        ANCHORED_BUFFER_GROUPS.fetch_add(1, Relaxed);
    }
    if mapped {
        MAPPED_BUFFER_GROUPS.fetch_add(1, Relaxed);
    }
    if proven {
        PROVEN_BUFFER_GROUPS.fetch_add(1, Relaxed);
    }
}

pub(crate) fn line(frames: f64) {
    texture::line(frames);
    if small_copy_set_on() {
        let [unverified, single, double, group_rejected, group_recorded] =
            SMALL_COPY_SETS.each_ref().map(|count| count.swap(0, Relaxed));
        tracing::info!(target: "victory::passes", frames, unverified, single, double,
            group_rejected, group_recorded, limit = small_copy_set_limit(), "bounded live buffer barrier groups");
    }
    if crate::host::rec::bound_uav_epoch() {
        let examined = AUDITED_BUFFER_GROUPS.swap(0, Relaxed);
        let anchored = ANCHORED_BUFFER_GROUPS.swap(0, Relaxed);
        let mapped = MAPPED_BUFFER_GROUPS.swap(0, Relaxed);
        let proven = PROVEN_BUFFER_GROUPS.swap(0, Relaxed);
        tracing::info!(target: "victory::passes", frames, examined, anchored, mapped, proven, "audited buffer global coverage");
        if bound_uav_writers_on() {
            let [unavailable, unverified_backing, zero_writers, one_writer, two_writers, many_writers] =
                BUFFER_WRITER_TARGETS.each_ref().map(|count| count.swap(0, Relaxed));
            tracing::info!(target: "victory::passes", frames, unavailable, unverified_backing,
                zero_writers, one_writer, two_writers, many_writers, "audited buffer global writer targets");
        }
    }
    if crate::host::rec::buffer_raw_epoch() {
        let groups = BUFFER_RAW_GROUPS.swap(0, Relaxed);
        let items = BUFFER_RAW_ITEMS.swap(0, Relaxed);
        tracing::info!(target: "victory::passes", frames, groups, items, "named buffer RAW coverage reused");
    }
    if !on() {
        return;
    }
    let fallback_plans = FALLBACKS.swap(0, Relaxed);
    let sampled = SAMPLES.swap(0, Relaxed);
    let weighted_unique_plans = ONLY_UNIQUE.swap(0, Relaxed) * CHANCE;
    let [
        unchecked, buffer_access, buffer_not_uav, unique_owned, unique_borrowed, multi_owner,
        no_range, alias_unknown, mapping_pending, registry_busy, search_bound, no_copies,
        incomplete_coverage, mapping_changed, texture_proof, explicit_global, unsupported_scope,
    ] = FIRST.each_ref().map(|n| n.swap(0, Relaxed) * CHANCE);
    tracing::info!(
        target: "victory::passes", frames, fallback_plans, sampled, sample_weight = CHANCE,
        weighted_unique_plans, unchecked, buffer_access, buffer_not_uav, unique_owned, unique_borrowed,
        multi_owner, no_range, alias_unknown, mapping_pending, registry_busy, search_bound,
        no_copies, incomplete_coverage, mapping_changed, texture_proof, explicit_global, unsupported_scope,
        "fallback barrier shadow ownership census"
    );
    let [private_clamp, draw, dispatch, indirect, copy, clear, opaque, legacy_alias, texture_layout, reset, remap] =
        ENDS.each_ref().map(|n| n.swap(0, Relaxed));
    tracing::info!(target: "victory::passes", frames, private_clamp, draw, dispatch,
        indirect, copy, clear, opaque, legacy_alias, texture_layout, reset, remap,
        "populated barrier ordering invalidations");
    writers::line(frames);
}
