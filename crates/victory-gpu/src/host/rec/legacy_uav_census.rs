//! Classifies the work recorded between actual full legacy UAV barriers.
//!
//! Only a pure batch of NULL UAV barriers seeds an interval. The interval
//! cannot cross a list reset, another barrier kind, or a guest mapping change.

use super::{GpuWork, null_uav};
use crate::pipeline::host::HostPipeline;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_TYPE_ALIASING, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_BARRIER_TYPE_UAV,
};

const NO_UAV_DISPATCH: u8 = 1;
const UAV_READ: u8 = 2;
const UAV_WRITE: u8 = 4;
const OPAQUE_DISPATCH: u8 = 8;
const OTHER_WORK: u8 = 16;
const AMBIENT_DISPATCH: u8 = 32;
const CLAMP_DISPATCH: u8 = 64;
const UNCLASSIFIED_DISPATCH: u8 = 128;

#[repr(usize)]
enum Outcome {
    Boundary,
    MappingChanged,
    NoWork,
    NoUavDispatch,
    ReadOnlyUav,
    KnownWrite,
    OpaqueDispatch,
    OtherWork,
    MixedBatch,
    DuplicateInBatch,
    OpaqueAmbientOnly,
    OpaqueClampOnly,
    OpaqueOtherOrMixed,
    MixedTransition,
    MixedNamedUav,
    MixedAliasOrOther,
    MixedFirstAfterAmbient,
}

#[repr(usize)]
pub(crate) enum HelperTail {
    LegacyInput,
    MixedLegacyInput,
    EnhancedInput,
    AlreadyScoped,
    NoOutputWitness,
    MappingChanged,
    NoFullInput,
    InvalidOutput,
}

static COUNTS: [AtomicU64; 17] = [const { AtomicU64::new(0) }; 17];
static HELPER_TAIL: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

pub(super) fn note_helper_tail(outcome: HelperTail) {
    HELPER_TAIL[outcome as usize].fetch_add(1, Relaxed);
}

pub(super) fn on() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::switch::on("VICTORY_NATIVE60_COMPUTE_UAV_CENSUS"))
}

#[derive(Default)]
pub(super) struct Interval {
    mapping: AtomicU64,
    work: AtomicU8,
}

impl Interval {
    pub(super) fn invalidate(&self) {
        self.mapping.store(0, Relaxed);
    }

    pub(super) fn command(&self, kind: GpuWork, pipeline: Option<&HostPipeline>, origin: &std::panic::Location<'_>) {
        if matches!(kind, GpuWork::None) || self.mapping.load(Relaxed) == 0 {
            return;
        }
        let work = if matches!(kind, GpuWork::Dispatch) {
            match pipeline.and_then(|pipeline| pipeline.buffer_uav_inventory.as_deref()) {
                Some([stage]) if !stage.opaque => {
                    if stage.uses.is_empty() {
                        NO_UAV_DISPATCH
                    } else if stage.uses.iter().any(|access| access.writes) {
                        UAV_WRITE
                    } else {
                        UAV_READ
                    }
                }
                _ => {
                    let source = origin.file();
                    let site = if pipeline.is_some() {
                        UNCLASSIFIED_DISPATCH
                    } else if source.ends_with("ambient/mod.rs") || source.ends_with("ambient\\mod.rs") {
                        AMBIENT_DISPATCH
                    } else if source.ends_with("indirect/batch.rs") || source.ends_with("indirect\\batch.rs") {
                        CLAMP_DISPATCH
                    } else {
                        UNCLASSIFIED_DISPATCH
                    };
                    OPAQUE_DISPATCH | site
                }
            }
        } else {
            OTHER_WORK
        };
        self.work.fetch_or(work, Relaxed);
    }

    pub(super) fn barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        let nulls = barriers.iter().filter(|barrier| null_uav(barrier)).count();
        if nulls != barriers.len() {
            if nulls != 0 {
                self.mixed_batch(barriers, nulls as u64);
            }
            self.invalidate();
            return;
        }
        if nulls == 0 {
            return;
        }
        let mapping = crate::shadow::barrier_mapping_generation();
        let old_mapping = self.mapping.swap(mapping, Relaxed);
        let work = self.work.swap(0, Relaxed);
        let outcome = if old_mapping == 0 {
            Outcome::Boundary
        } else if old_mapping != mapping {
            Outcome::MappingChanged
        } else if work & OTHER_WORK != 0 {
            Outcome::OtherWork
        } else if work & OPAQUE_DISPATCH != 0 {
            let origin = match work & (AMBIENT_DISPATCH | CLAMP_DISPATCH | UNCLASSIFIED_DISPATCH) {
                AMBIENT_DISPATCH => Outcome::OpaqueAmbientOnly,
                CLAMP_DISPATCH => Outcome::OpaqueClampOnly,
                _ => Outcome::OpaqueOtherOrMixed,
            };
            COUNTS[origin as usize].fetch_add(1, Relaxed);
            Outcome::OpaqueDispatch
        } else if work & UAV_WRITE != 0 {
            Outcome::KnownWrite
        } else if work & UAV_READ != 0 {
            Outcome::ReadOnlyUav
        } else if work & NO_UAV_DISPATCH != 0 {
            Outcome::NoUavDispatch
        } else {
            Outcome::NoWork
        };
        COUNTS[outcome as usize].fetch_add(1, Relaxed);
        COUNTS[Outcome::DuplicateInBatch as usize].fetch_add((nulls - 1) as u64, Relaxed);
    }

    fn mixed_batch(&self, barriers: &[D3D12_RESOURCE_BARRIER], nulls: u64) {
        COUNTS[Outcome::MixedBatch as usize].fetch_add(nulls, Relaxed);
        // A batch can contain both transitions and named UAV barriers. These
        // counts describe the accompanying commands, not proof of ownership.
        if barriers.iter().any(|b| b.Type == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION) {
            COUNTS[Outcome::MixedTransition as usize].fetch_add(nulls, Relaxed);
        }
        if barriers.iter().any(|b| b.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV && !null_uav(b)) {
            COUNTS[Outcome::MixedNamedUav as usize].fetch_add(nulls, Relaxed);
        }
        if barriers.iter().any(|b| matches!(b.Type, D3D12_RESOURCE_BARRIER_TYPE_ALIASING)
            || (b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION && b.Type != D3D12_RESOURCE_BARRIER_TYPE_UAV))
        {
            COUNTS[Outcome::MixedAliasOrOther as usize].fetch_add(nulls, Relaxed);
        }
        if barriers.first().is_some_and(null_uav)
            && self.mapping.load(Relaxed) == crate::shadow::barrier_mapping_generation()
            && self.work.load(Relaxed) == (OPAQUE_DISPATCH | AMBIENT_DISPATCH)
        {
            // Only the first barrier can close the preceding proven interval.
            COUNTS[Outcome::MixedFirstAfterAmbient as usize].fetch_add(1, Relaxed);
        }
    }
}

pub(super) fn line(frames: f64) {
    let [legacy_input, mixed_legacy_input, enhanced_input, already_scoped, no_output_witness,
        helper_mapping_changed, no_full_input, invalid_output] =
        HELPER_TAIL.each_ref().map(|counter| counter.swap(0, Relaxed));
    let scoped = legacy_input + mixed_legacy_input + enhanced_input;
    let fallback = already_scoped + no_output_witness + helper_mapping_changed + no_full_input + invalid_output;
    if fallback + scoped > 0 {
        tracing::info!(target: "victory::passes", frames, fallback, scoped, legacy_input, mixed_legacy_input,
            enhanced_input, already_scoped, no_output_witness, helper_mapping_changed, no_full_input,
            invalid_output, "named helper UAV tail counts");
    }
    if !on() {
        return;
    }
    let [boundary, mapping_changed, no_work, no_uav_dispatch, read_only_uav,
        known_write, opaque_dispatch, other_work, mixed_batch, duplicate_in_batch,
        opaque_ambient_only, opaque_clamp_only, opaque_other_or_mixed,
        mixed_transition, mixed_named_uav, mixed_alias_or_other, mixed_first_after_ambient] =
        COUNTS.each_ref().map(|counter| counter.swap(0, Relaxed));
    tracing::info!(target: "victory::passes", frames, boundary, mapping_changed, no_work,
        no_uav_dispatch, read_only_uav, known_write, opaque_dispatch, other_work, mixed_batch,
        duplicate_in_batch, opaque_ambient_only, opaque_clamp_only, opaque_other_or_mixed,
        mixed_transition, mixed_named_uav, mixed_alias_or_other, mixed_first_after_ambient,
        "legacy NULL UAV interval census");
}
