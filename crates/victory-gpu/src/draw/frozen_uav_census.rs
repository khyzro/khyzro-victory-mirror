//! Diagnostic census for frozen compute UAV descriptor slots.

use super::State;
use crate::descriptor::host::{FrozenBufferUav, FrozenUavTwin};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use victory_shader::RootType;
use victory_shader::emit::HostShader;
use victory_shader::emit::buffer_uav::{Binding, Inventory, ResourceKind};
use windows::core::Interface;

const MAX_SLOTS: usize = 4096;
const FIELDS: usize = 24;

pub(super) type Slots =
    HashMap<(usize, u32), Slot, std::hash::BuildHasherDefault<crate::host::AddressHash>>;

pub(super) struct Slot {
    table_first: u32,
    copied_template: bool,
    witness: FrozenBufferUav,
}

pub(super) fn on() -> bool {
    crate::descriptor::host::frozen_uav_census_enabled()
}

pub(super) fn remember(
    slots: &mut Slots,
    heap: usize,
    table_first: u32,
    index: u32,
    copied_template: bool,
    witness: FrozenBufferUav,
) {
    if slots.len() < MAX_SLOTS {
        slots.insert(
            (heap, index),
            Slot {
                table_first,
                copied_template,
                witness,
            },
        );
    }
}

#[repr(usize)]
enum ResultKind {
    Empty,
    Opaque,
    Complete,
    Exact,
    Reads,
    Writes,
    Bytes,
    RawTwin,
    UnsupportedBinding,
    NoFrozenTable,
    NoSlotWitness,
    ChangedMapping,
    ResourceNotRetained,
    Binds,
    ExactRawTwin,
    BiasedRawTwin,
    DifferentRawTwinRange,
    MissingRawTwin,
    AuditedDispatch,
    FixedBufferBindings,
    CompleteSrvBinds,
    CompleteShaderBinds,
    BufferSrvBindings,
    ExactSrvs,
}

pub(super) struct Audit {
    counts: [u64; FIELDS],
    accesses: Option<Vec<BoundUse>>,
}

pub(super) struct BoundUse {
    pub(super) witness: FrozenBufferUav,
    pub(super) reads: bool,
    pub(super) writes: bool,
}

impl Audit {
    fn add(&mut self, field: ResultKind, value: u64) {
        self.counts[field as usize] += value;
    }
}

pub(super) fn inspect(
    state: &State,
    inventory: &Inventory,
    shader: &HostShader,
    made: &[(u8, u32)],
    values: &[u32],
) -> Audit {
    let mut audit = Audit {
        counts: [0; FIELDS],
        accesses: (crate::host::rec::bound_uav_epoch()
            && inventory.uses.iter().all(|access| access.kind == ResourceKind::Buffer))
            .then(Vec::new),
    };
    audit.add(ResultKind::Binds, 1);
    if inventory.opaque {
        audit.add(ResultKind::Opaque, 1);
    }
    let mut buffers = 0;
    let mut exact = 0;
    for access in inventory
        .uses
        .iter()
        .filter(|access| access.kind == ResourceKind::Buffer)
    {
        buffers += 1;
        let raw_twin =
            matches!(access.binding, Binding::UserDataHeap(index) if index.twin_bit != 0);
        if raw_twin {
            audit.add(ResultKind::RawTwin, 1);
        }
        match lookup(state, access.binding, true, shader, made, values) {
            Ok(witness) => {
                exact += 1;
                audit.add(ResultKind::Exact, 1);
                audit.add(ResultKind::Reads, u64::from(access.reads));
                audit.add(ResultKind::Writes, u64::from(access.writes));
                audit.add(ResultKind::Bytes, witness.end - witness.start);
                if raw_twin {
                    audit.add(ResultKind::ExactRawTwin, 1);
                }
                if let Some(accesses) = audit.accesses.as_mut() {
                    accesses.push(BoundUse {
                        witness: witness.clone(),
                        reads: access.reads,
                        writes: access.writes,
                    });
                }
            }
            Err(reason) => {
                audit.add(reason, 1);
                audit.accesses = None;
            }
        }
    }
    if buffers == 0 && !inventory.opaque {
        audit.add(ResultKind::Empty, 1);
    }
    if buffers != 0 && exact == buffers && !inventory.opaque {
        audit.add(ResultKind::Complete, 1);
    } else {
        audit.accesses = None;
    }
    if crate::descriptor::host::frozen_buffer_reads_enabled() {
        let reads = &inventory.buffer_srvs;
        let expected = reads.bindings.len();
        let found = reads.bindings.iter()
            .filter(|&&binding| lookup(state, binding, false, shader, made, values).is_ok())
            .count();
        let complete_reads = reads.issue.is_none() && expected == found;
        audit.add(ResultKind::BufferSrvBindings, expected as u64);
        audit.add(ResultKind::ExactSrvs, found as u64);
        audit.add(ResultKind::FixedBufferBindings, u64::from(inventory.fixed_buffer_accesses()));
        audit.add(ResultKind::CompleteSrvBinds, u64::from(complete_reads));
        audit.add(ResultKind::CompleteShaderBinds, u64::from(complete_reads && exact == buffers && !inventory.opaque));
    }
    audit
}

fn lookup<'a>(
    state: &'a State,
    binding: Binding,
    unordered: bool,
    shader: &HostShader,
    made: &[(u8, u32)],
    values: &[u32],
) -> Result<&'a FrozenBufferUav, ResultKind> {
    let Binding::UserDataHeap(index) = binding else {
        return Err(ResultKind::UnsupportedBinding);
    };
    let user = shader
        .user_data
        .iter()
        .find(|u| u.index == index.dword && u.root == RootType::Table)
        .ok_or(ResultKind::NoFrozenTable)?;
    let &(_, offset) = made
        .iter()
        .find(|&&(slot, _)| slot == user.slot)
        .ok_or(ResultKind::NoFrozenTable)?;
    if values.get(index.dword as usize).copied() != Some(offset) || state.heaps[0] == 0 {
        return Err(ResultKind::NoFrozenTable);
    }
    let actual_slot = index.frozen_slot(offset).ok_or(ResultKind::NoFrozenTable)?;
    let slot = actual_slot & !index.twin_bit;
    let heap = crate::descriptor::heap(state.heaps[0] as crate::object::This);
    let heap_ptr = std::ptr::from_ref(heap) as usize;
    let stored = state
        .frozen_uav_slots
        .get(&(heap_ptr, slot))
        .filter(|stored| stored.table_first == offset / 32)
        .ok_or(ResultKind::NoSlotWitness)?;
    let witness = &stored.witness;
    if witness.unordered != unordered {
        return Err(ResultKind::NoSlotWitness);
    }
    if witness.generation != crate::shadow::barrier_mapping_generation() {
        return Err(ResultKind::ChangedMapping);
    }
    let resource = &witness.shadow.buffer;
    if index.twin_bit != 0 {
        match witness.twin {
            FrozenUavTwin::Exact => (),
            FrozenUavTwin::Biased => return Err(ResultKind::BiasedRawTwin),
            FrozenUavTwin::DifferentRange => return Err(ResultKind::DifferentRawTwinRange),
            FrozenUavTwin::Missing => return Err(ResultKind::MissingRawTwin),
        }
        if !heap
            .host()
            .is_some_and(|host| host.frozen_uav_twin_slot(slot, actual_slot))
        {
            return Err(ResultKind::MissingRawTwin);
        }
    }
    // List-view copies may use the list's Held instead of the heap's
    // keep table. The witness captured the resource of that exact copy.
    let retained = (stored.copied_template
        && state.held.contains_key(&(resource.as_raw() as usize)))
        || heap.host().is_some_and(|host| {
            host.snapshot_resource(host.gpu_handle(slot))
                .is_some_and(|actual| actual == *resource)
        });
    if !retained {
        return Err(ResultKind::ResourceNotRetained);
    }
    Ok(witness)
}

pub(super) fn buffer_witness(
    state: &State, binding: Binding, shader: &HostShader, made: &[(u8, u32)], values: &[u32],
) -> Option<FrozenBufferUav> {
    lookup(state, binding, true, shader, made, values).ok().cloned()
}

static COUNTS: [AtomicU64; FIELDS] = [const { AtomicU64::new(0) }; FIELDS];

pub(super) fn record(audit: Audit) -> Option<Vec<BoundUse>> {
    for (dest, value) in COUNTS.iter().zip(audit.counts) {
        if value != 0 {
            dest.fetch_add(value, Relaxed);
        }
    }
    audit.accesses
}

pub(super) fn record_dispatch() {
    COUNTS[ResultKind::AuditedDispatch as usize].fetch_add(1, Relaxed);
}

pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [
        no_buffer_uav,
        opaque_binds,
        complete_binds,
        exact_views,
        reads,
        writes,
        guest_bytes,
        raw_twins,
        unsupported_binding,
        no_frozen_table,
        no_slot_witness,
        changed_mapping,
        resource_not_retained,
        binds,
        exact_raw_twins,
        biased_raw_twins,
        different_raw_twin_ranges,
        missing_raw_twins,
        audited_dispatches,
        fixed_buffer_bindings,
        complete_srv_binds,
        complete_shader_binds,
        buffer_srv_bindings,
        exact_srvs,
    ] = COUNTS.each_ref().map(|count| count.swap(0, Relaxed));
    if binds != 0 {
        tracing::info!(target: "victory::passes", frames, binds, no_buffer_uav, opaque_binds, complete_binds,
            exact_views, reads, writes, guest_bytes, raw_twins, exact_raw_twins, biased_raw_twins,
            different_raw_twin_ranges, missing_raw_twins, unsupported_binding, no_frozen_table,
            no_slot_witness, changed_mapping, resource_not_retained, audited_dispatches,
            "frozen compute UAV binding census");
        if crate::descriptor::host::frozen_buffer_reads_enabled() {
            tracing::info!(target: "victory::passes", frames, binds, fixed_buffer_bindings,
                complete_srv_binds, complete_shader_binds, buffer_srv_bindings, exact_srvs,
                "frozen compute SRV binding census");
        }
    }
}
