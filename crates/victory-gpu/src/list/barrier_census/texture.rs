//! Observes which SRV/UAV texture transitions the existing planner can consume.
use crate::list::groups::{Item, TextureBarrier};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
};

#[repr(usize)]
#[derive(Clone, Copy)]
pub(crate) enum Direction {
    UavToSrv,
    SrvToUav,
}

impl Direction {
    pub(crate) fn of(barrier: &TextureBarrier) -> Option<Self> {
        const UAV: u32 = D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS.0 as u32;
        const SRV: u32 = D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32;
        match (barrier.layout_before, barrier.layout_after) {
            (UAV, SRV) => Some(Self::UavToSrv),
            (SRV, UAV) => Some(Self::SrvToUav),
            _ => None,
        }
    }
}

#[repr(usize)]
#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    Transition,
    AlreadyRead,
    Disabled,
    GuestFlags,
    AccessScope,
    SyncScope,
    VertexScope,
    InvalidResource,
    MissingCopy,
    AliasWithoutCopy,
    Twin,
    HostNoUav,
    HostDenySrv,
    CopyAlias,
    NoReadTransition,
    AlreadyUav,
    NoLocalShaderRead,
    PartialWrite,
    NoWriteTransition,
}

const OUTCOMES: usize = Outcome::NoWriteTransition as usize + 1;
const ITEM_FIELDS: usize = 2 * OUTCOMES;

#[repr(usize)]
enum Count {
    All,
    TextureOnly,
    Mixed,
    Explicit,
    Full,
    Partial,
    None,
    Local,
    Enhanced,
    Legacy,
    EnhancedFull,
    EnhancedPartial,
    EnhancedNone,
    EnhancedNamedOnly,
    EnhancedNamedAndOther,
    EnhancedBufferOnly,
    EnhancedOtherOnly,
    EnhancedUnknown,
    EnhancedNamedOnlyOne,
    EnhancedNamedOnlyMulti,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum Plan {
    Local,
    Enhanced,
    #[default]
    Legacy,
}

pub(crate) struct Group {
    items: [[u64; OUTCOMES]; 2],
    kind: Count,
    pub(crate) plan: Plan,
    // The existing scoped planner attempted every member and left these
    // actual residual blockers. A short-circuit produces no proof.
    residual: Option<(u32, u32, u32)>,
}

static COUNTS: [AtomicU64; Count::EnhancedNamedOnlyMulti as usize + 1] =
    [const { AtomicU64::new(0) }; Count::EnhancedNamedOnlyMulti as usize + 1];
static ITEMS: [AtomicU64; ITEM_FIELDS] = [const { AtomicU64::new(0) }; ITEM_FIELDS];
static GLOBAL_ITEMS: [AtomicU64; ITEM_FIELDS] = [const { AtomicU64::new(0) }; ITEM_FIELDS];
static NAMED_ONLY_ITEMS: [AtomicU64; ITEM_FIELDS] = [const { AtomicU64::new(0) }; ITEM_FIELDS];

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TEXTURE_TRANSITION_CENSUS"))
}

impl Group {
    pub(crate) fn examine(items: &[Item]) -> Option<Self> {
        if !on()
            || !items
                .iter()
                .any(|item| matches!(item, Item::Texture(b) if Direction::of(b).is_some()))
        {
            return None;
        }
        let kind = if items.iter().any(|item| matches!(item, Item::Global(_))) {
            Count::Explicit
        } else if items.iter().any(|item| matches!(item, Item::Buffer(_))) {
            Count::Mixed
        } else {
            Count::TextureOnly
        };
        Some(Self {
            items: [[0; OUTCOMES]; 2],
            kind,
            plan: Plan::Legacy,
            residual: None,
        })
    }

    pub(crate) fn note(&mut self, barrier: &TextureBarrier, outcome: Outcome) {
        if let Some(direction) = Direction::of(barrier) {
            self.items[direction as usize][outcome as usize] += 1;
        }
    }

    pub(crate) fn scoped_residual(&mut self, items: &[Item]) {
        let mut residual = (0, 0, 0);
        for item in items {
            match item {
                Item::Texture(b) if Direction::of(b).is_some() => residual.0 += 1,
                Item::Buffer(_) => residual.1 += 1,
                _ => residual.2 += 1,
            }
        }
        self.residual = Some(residual);
    }

    pub(crate) fn finish(self) {
        let available = self
            .items
            .iter()
            .map(|d| d[Outcome::Transition as usize] + d[Outcome::AlreadyRead as usize])
            .sum::<u64>();
        let total = self.items.iter().flatten().sum::<u64>();
        let (coverage, fallback_coverage) = if available == 0 {
            (Count::None, Count::EnhancedNone)
        } else if available == total {
            (Count::Full, Count::EnhancedFull)
        } else {
            (Count::Partial, Count::EnhancedPartial)
        };
        add(Count::All);
        add(self.kind);
        add(coverage);
        let named_only = matches!(self.plan, Plan::Enhanced)
            && matches!(self.residual, Some((named, 0, 0)) if named != 0);
        match self.plan {
            Plan::Local => add(Count::Local),
            Plan::Legacy => add(Count::Legacy),
            Plan::Enhanced => {
                add(Count::Enhanced);
                add(fallback_coverage);
                match self.residual {
                    Some((named, 0, 0)) if named != 0 => {
                        add(Count::EnhancedNamedOnly);
                        add(if named == 1 {
                            Count::EnhancedNamedOnlyOne
                        } else {
                            Count::EnhancedNamedOnlyMulti
                        });
                    }
                    Some((named, buffers, other)) if named != 0 && buffers + other != 0 => {
                        add(Count::EnhancedNamedAndOther);
                    }
                    Some((0, buffers, 0)) if buffers != 0 => add(Count::EnhancedBufferOnly),
                    Some((0, _, other)) if other != 0 => add(Count::EnhancedOtherOnly),
                    _ => add(Count::EnhancedUnknown),
                }
            }
        }
        for (i, count) in self.items.into_iter().flatten().enumerate() {
            if count != 0 {
                ITEMS[i].fetch_add(count, Relaxed);
                if matches!(self.plan, Plan::Enhanced) {
                    GLOBAL_ITEMS[i].fetch_add(count, Relaxed);
                }
                if named_only {
                    NAMED_ONLY_ITEMS[i].fetch_add(count, Relaxed);
                }
            }
        }
    }
}

fn add(counter: Count) {
    COUNTS[counter as usize].fetch_add(1, Relaxed);
}

pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [
        groups,
        texture_only,
        mixed,
        explicit,
        full,
        partial,
        none,
        local,
        enhanced,
        legacy,
        enhanced_full,
        enhanced_partial,
        enhanced_none,
        named_only,
        named_and_other,
        buffer_only,
        other_only,
        unknown,
        named_only_one,
        named_only_multi,
    ] = COUNTS.each_ref().map(|count| count.swap(0, Relaxed));
    tracing::info!(target: "victory::passes", frames, groups, texture_only, mixed, explicit,
        full, partial, none, local, enhanced, legacy, enhanced_full, enhanced_partial,
        enhanced_none, named_only, named_and_other, buffer_only, other_only, unknown,
        named_only_one, named_only_multi, "named texture transition groups");
    for (population, counters) in [
        ("all", &ITEMS),
        ("enhanced", &GLOBAL_ITEMS),
        ("named_only", &NAMED_ONLY_ITEMS),
    ] {
        for (index, direction) in ["uav_to_srv", "srv_to_uav"].into_iter().enumerate() {
            let [
                transition,
                already_read,
                disabled,
                guest_flags,
                access_scope,
                sync_scope,
                vertex_scope,
                invalid_resource,
                missing_copy,
                alias_without_copy,
                twin,
                host_no_uav,
                host_deny_srv,
                copy_alias,
                no_read_transition,
                already_uav,
                no_local_shader_read,
                partial_write,
                no_write_transition,
            ] = std::array::from_fn::<_, OUTCOMES, _>(|i| {
                counters[index * OUTCOMES + i].swap(0, Relaxed)
            });
            tracing::info!(target: "victory::passes", frames, population, direction, transition,
                already_read, disabled, guest_flags, access_scope, sync_scope, vertex_scope,
                invalid_resource, missing_copy, alias_without_copy, twin, host_no_uav,
                host_deny_srv, copy_alias, no_read_transition, already_uav, no_local_shader_read,
                partial_write, no_write_transition, "named texture transition outcomes");
        }
    }
}
