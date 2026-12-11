use crate::list::groups::{Scopes, access, sync};
use std::sync::Arc;

const MAX_ANCHORS: usize = 8;
const MAX_VIEWS: usize = 64;

/// A bounded, frozen view the selected shader can actually use as a UAV.
/// A direct or dynamic binding with unknown bounds cannot supply this proof.
pub(crate) struct BoundBufferUavAccess<'a> {
    pub(crate) shadow: &'a Arc<crate::shadow::Shadow>,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) reads: bool,
    pub(crate) writes: bool,
}

#[derive(Clone, Copy)]
struct Anchor {
    scope: Scopes,
    position: u32,
}

struct SeenView {
    shadow: Arc<crate::shadow::Shadow>,
    span: ViewAccess,
}

struct ViewAccess {
    start: u64,
    end: u64,
    last_read: u32,
    last_write: u32,
}

impl ViewAccess {
    fn overlaps(&self, aliases: &[(usize, usize)]) -> bool {
        aliases.iter().any(|&(lo, hi)| self.start < hi as u64 && (lo as u64) < self.end)
    }

    fn conflicts_after(
        &self,
        anchor: u32,
        consumer_is_uav: bool,
        aliases: &[(usize, usize)],
    ) -> bool {
        let pending = self.last_write > anchor || consumer_is_uav && self.last_read > anchor;
        pending && self.overlaps(aliases)
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) enum WriterTargets {
    Unavailable,
    Shared,
    Committed(Vec<Arc<crate::shadow::Shadow>>),
}

#[cfg(any(feature = "diagnostics", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum ClampSourceStatus {
    Reused,
    NoAnchor,
    Written,
    MappingChanged,
    Window,
    InPlace,
    SharedView,
    UnsupportedQueue,
    PlacedReused,
    UnprovenPlacedSource,
    UnprovenPlacedWriter,
    PlacedNoAnchor,
    PlacedWritten,
}

#[derive(Default)]
pub(super) struct Epoch {
    mapping: u64,
    position: u32,
    anchors: Vec<Anchor>,
    #[cfg(any(feature = "diagnostics", test))]
    clamp_anchor: Option<u32>,
    views: Vec<SeenView>,
}

impl Epoch {
    pub(super) fn invalidate(&mut self) {
        self.anchors.clear();
        #[cfg(any(feature = "diagnostics", test))]
        { self.clamp_anchor = None; }
        self.views.clear();
        self.position = 0;
    }

    /// Only a global recorded on the actual list can seed an epoch. It
    /// covers any earlier producer in the same queue without a history of
    /// worker order, which need not match queue order.
    pub(super) fn ordered(&mut self, scope: Scopes, mapping: u64) {
        if scope.access_before & access::UNORDERED_ACCESS == 0
            || scope.access_after == access::COMMON
            || scope.access_after == access::NO_ACCESS
        {
            return;
        }
        if self.mapping != mapping {
            self.invalidate();
            self.mapping = mapping;
        }
        self.anchors.retain(|old| !covers(scope, old.scope));
        if self.anchors.len() == MAX_ANCHORS {
            self.anchors.remove(0);
        }
        self.anchors.push(Anchor {
            scope,
            position: self.position,
        });
        self.prune();
    }

    #[cfg(any(feature = "diagnostics", test))]
    pub(super) fn clamp_ordered(&mut self, scope: Scopes, mapping: u64) {
        // COMMON covers all write accesses before the barrier and any
        // compatible buffer access afterward. Only this exact SRV query uses
        // that interpretation. Generic group anchors keep their own scopes.
        if !super::orders_clamp_sources(scope) {
            return;
        }
        if self.mapping != mapping {
            self.invalidate();
            self.mapping = mapping;
        }
        self.clamp_anchor = Some(self.position);
        self.prune();
    }

    fn prune(&mut self) {
        let oldest = self.anchors.first().map(|anchor| anchor.position);
        #[cfg(any(feature = "diagnostics", test))]
        let oldest = oldest.into_iter().chain(self.clamp_anchor).min();
        if let Some(oldest) = oldest {
            self.views
                .retain(|view| view.span.last_read > oldest || view.span.last_write > oldest);
        }
    }

    pub(super) fn recorded(
        &mut self, accesses: Option<&[BoundBufferUavAccess<'_>]>, mapping: u64, compute: bool,
    ) {
        let Some(accesses) = accesses else {
            self.invalidate();
            return;
        };
        if self.mapping != mapping {
            self.invalidate();
            return;
        }
        #[cfg(any(feature = "diagnostics", test))]
        let tracking_clamp = self.clamp_anchor.is_some();
        #[cfg(not(any(feature = "diagnostics", test)))]
        let tracking_clamp = false;
        if accesses.is_empty() || (self.anchors.is_empty() && !tracking_clamp) {
            return;
        }
        // All named writes currently come from directly bound compute.
        // Another command type needs explicit producer stage provenance.
        if !compute && accesses.iter().any(|access| access.writes) {
            self.invalidate();
            return;
        }
        let Some(position) = self.position.checked_add(1) else {
            self.invalidate();
            return;
        };
        self.position = position;
        for access in accesses {
            let (first, size) = access.shadow.span();
            if (!access.reads && !access.writes)
                || access.start < first
                || access.start >= access.end
                || first.checked_add(size).is_none_or(|end| access.end > end)
            {
                self.invalidate();
                return;
            }
            let update = |view: &mut ViewAccess| {
                if access.reads {
                    view.last_read = position;
                }
                if access.writes {
                    view.last_write = position;
                }
            };
            if let Some(view) = self.views.iter_mut().find(|view| {
                view.span.start == access.start
                    && view.span.end == access.end
                    && Arc::ptr_eq(&view.shadow, access.shadow)
            }) {
                update(&mut view.span);
            } else if self.views.len() < MAX_VIEWS {
                let mut span = ViewAccess {
                    start: access.start,
                    end: access.end,
                    last_read: 0,
                    last_write: 0,
                };
                update(&mut span);
                self.views.push(SeenView {
                    shadow: access.shadow.clone(),
                    span,
                });
            } else {
                // A dropped view is unknown history, even if recent entries
                // still cover the most frequently used addresses.
                self.invalidate();
                return;
            }
        }
    }

    /// Find an earlier global with the required source and consumer scopes.
    fn covering_anchor(&self, scope: Scopes, mapping: u64) -> Option<Anchor> {
        let reads = access::SHADER_RESOURCE
            | access::CONSTANT_BUFFER
            | access::INDIRECT_ARGUMENT
            | access::COPY_SOURCE
            | access::INDEX_BUFFER
            | access::VERTEX_BUFFER;
        if self.mapping != mapping
            || scope.access_before != access::UNORDERED_ACCESS
            || scope.access_after == 0
            || scope.access_after & !(reads | access::UNORDERED_ACCESS) != 0
            || scope.sync_before == 0
            || scope.sync_after == 0
        {
            return None;
        }
        self.anchors
            .iter()
            .rev()
            .find(|anchor| covers(anchor.scope, scope))
            .copied()
    }

    pub(super) fn has_anchor(&self, scope: Scopes, mapping: u64) -> bool {
        self.covering_anchor(scope, mapping).is_some()
    }

    /// This query is for ordinary, independently retained argument buffers.
    /// Their complete host resource set is fixed by the clamp root signature.
    #[cfg(feature = "diagnostics")]
    pub(super) fn clamp_source_status(
        &self, sources: &[&windows::Win32::Graphics::Direct3D12::ID3D12Resource], mapping: u64,
    ) -> ClampSourceStatus {
        if sources.is_empty() {
            return ClampSourceStatus::SharedView;
        }
        self.clamp_order_status(mapping, |anchor| self.views.iter().any(|view| {
            view.span.last_write > anchor && sources.contains(&&view.shadow.buffer)
        }))
    }

    /// A genuine global already orders earlier resources, including aliases
    /// of a different COM buffer. Compare the actual later writers against
    /// the whole backing of every bound source, including its native padding.
    #[cfg(feature = "diagnostics")]
    pub(super) fn clamp_placed_source_status(
        &self, sources: &[&Arc<crate::shadow::Shadow>], mapping: u64,
    ) -> ClampSourceStatus {
        let Some(anchor) = self.clamp_anchor else { return ClampSourceStatus::PlacedNoAnchor };
        if self.mapping != mapping {
            return ClampSourceStatus::MappingChanged;
        }
        for view in self.views.iter().filter(|view| view.span.last_write > anchor) {
            let written = &view.shadow;
            if sources.iter().any(|source| source.buffer == written.buffer) {
                return ClampSourceStatus::PlacedWritten;
            }
            if written.in_place() {
                let Some(backing) = written.placed_backing() else { return ClampSourceStatus::UnprovenPlacedWriter };
                for range in sources.iter().filter_map(|source| source.placed_backing()) {
                    match range.overlaps_pinned(backing) {
                        Some(true) => return ClampSourceStatus::PlacedWritten,
                        None => return ClampSourceStatus::UnprovenPlacedWriter,
                        Some(false) => (),
                    }
                }
            }
        }
        ClampSourceStatus::PlacedReused
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn clamp_order_status(&self, mapping: u64, conflicts: impl FnOnce(u32) -> bool) -> ClampSourceStatus {
        let Some(anchor) = self.clamp_anchor else { return ClampSourceStatus::NoAnchor };
        if self.mapping != mapping {
            return ClampSourceStatus::MappingChanged;
        }
        if conflicts(anchor) {
            ClampSourceStatus::Written
        } else {
            ClampSourceStatus::Reused
        }
    }

    /// Test the complete stable guest range set against work after the anchor.
    pub(super) fn covers_ranges(&self, scope: Scopes, ranges: &[(usize, usize)], mapping: u64) -> bool {
        if ranges.is_empty() || ranges.iter().any(|&(lo, hi)| lo >= hi) {
            return false;
        }
        let Some(anchor) = self.covering_anchor(scope, mapping) else {
            return false;
        };
        let uav_consumer = scope.access_after & access::UNORDERED_ACCESS != 0;
        !self.views.iter().any(|view| {
            view.span
                .conflicts_after(anchor.position, uav_consumer, ranges)
        })
    }

    /// Enumerates the actual D3D12 buffer resources that may have written
    /// any part of an entire named group's alias set after a real anchor.
    /// A successful census does not establish a new global anchor.
    #[cfg(feature = "diagnostics")]
    pub(super) fn writer_targets(
        &self, scope: Scopes, ranges: &[(usize, usize)], mapping: u64,
    ) -> WriterTargets {
        let compute = sync::ALL | sync::ALL_SHADING | sync::NON_PIXEL_SHADING | sync::COMPUTE_SHADING;
        if scope.access_after & access::UNORDERED_ACCESS != 0
            || scope.sync_before & compute == 0
            || ranges.is_empty()
            || ranges.iter().any(|&(lo, hi)| lo >= hi)
        {
            return WriterTargets::Unavailable;
        }
        let Some(anchor) = self.covering_anchor(scope, mapping) else {
            return WriterTargets::Unavailable;
        };
        let mut targets: Vec<Arc<crate::shadow::Shadow>> = Vec::new();
        for view in self.views.iter().filter(|view| {
            view.span.last_write > anchor.position && view.span.overlaps(ranges)
        }) {
            if !view.shadow.audit_committed_writer() {
                return WriterTargets::Shared;
            }
            if !targets.iter().any(|target| target.buffer == view.shadow.buffer) {
                targets.push(view.shadow.clone());
            }
        }
        WriterTargets::Committed(targets)
    }
}

fn covers(old: Scopes, new: Scopes) -> bool {
    let sync_covers = |old: u32, new: u32| old & sync::ALL != 0 || old & new == new;
    sync_covers(old.sync_before, new.sync_before)
        && sync_covers(old.sync_after, new.sync_after)
        && old.access_before & new.access_before == new.access_before
        && old.access_after & new.access_after == new.access_after
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ordered_scope() -> Scopes {
        Scopes {
            sync_before: sync::COMPUTE_SHADING,
            sync_after: sync::COMPUTE_SHADING | sync::PIXEL_SHADING,
            access_before: access::UNORDERED_ACCESS,
            access_after: access::UNORDERED_ACCESS | access::SHADER_RESOURCE,
        }
    }

    #[test]
    fn only_a_uav_consumer_requires_ordering_an_intervening_uav_read() {
        let range = [(0x1000, 0x2000), (0x8000, 0x9000)];
        let mut view = ViewAccess {
            start: 0x8100,
            end: 0x8800,
            last_read: 3,
            last_write: 1,
        };
        assert!(!view.conflicts_after(2, false, &range));
        assert!(view.conflicts_after(2, true, &range));
        view.last_write = 3;
        assert!(view.conflicts_after(2, false, &range));
        assert!(!view.conflicts_after(3, true, &range));
        assert!(!view.conflicts_after(2, true, &[(0x8800, 0xa000)]));
    }

    #[test]
    fn clamp_source_wait_requires_an_anchor_without_unordered_writes() {
        let mut epoch = Epoch::default();
        let full = Scopes {
            sync_before: sync::ALL_SHADING,
            sync_after: sync::COMPUTE_SHADING,
            access_before: access::UNORDERED_ACCESS,
            access_after: access::SHADER_RESOURCE,
        };
        assert_eq!(epoch.clamp_order_status(9, |_| false), ClampSourceStatus::NoAnchor);
        epoch.clamp_ordered(Scopes { sync_before: sync::COMPUTE_SHADING, ..full }, 9);
        epoch.clamp_ordered(Scopes { sync_after: sync::PIXEL_SHADING, ..full }, 9);
        assert_eq!(epoch.clamp_order_status(9, |_| false), ClampSourceStatus::NoAnchor);
        // The list is already using this mapping when its fifth write is
        // recorded. Starting a different mapping would reset positions.
        epoch.ordered(Scopes { sync_before: sync::COMPUTE_SHADING, ..full }, 9);
        epoch.position = 5;
        epoch.clamp_ordered(full, 9);
        epoch.recorded(Some(&[]), 9, true);
        assert_eq!(epoch.clamp_order_status(9, |at| at < 5), ClampSourceStatus::Reused);
        assert_eq!(epoch.clamp_order_status(9, |at| at < 6), ClampSourceStatus::Written);
        assert_eq!(epoch.clamp_order_status(10, |_| false), ClampSourceStatus::MappingChanged);
        epoch.recorded(None, 9, true);
        assert_eq!(epoch.clamp_order_status(9, |_| false), ClampSourceStatus::NoAnchor);
    }

    #[test]
    fn common_is_a_clamp_anchor_only_with_covering_sync() {
        let mut epoch = Epoch::default();
        let common = Scopes {
            sync_before: sync::ALL_SHADING,
            sync_after: sync::COMPUTE_SHADING,
            access_before: access::COMMON,
            access_after: access::COMMON,
        };
        epoch.clamp_ordered(Scopes { sync_after: sync::EXECUTE_INDIRECT, ..common }, 9);
        assert_eq!(epoch.clamp_order_status(9, |_| false), ClampSourceStatus::NoAnchor);
        epoch.ordered(common, 9);
        epoch.clamp_ordered(common, 9);
        assert_eq!(epoch.clamp_order_status(9, |_| false), ClampSourceStatus::Reused);
        assert!(!epoch.has_anchor(ordered_scope(), 9));
    }

    #[test]
    fn needs_a_real_anchor_covering_both_sides_and_the_same_mapping() {
        let mut epoch = Epoch::default();
        let request = Scopes {
            sync_after: sync::PIXEL_SHADING,
            ..ordered_scope()
        };
        let range = [(0x1000, 0x2000)];
        assert!(!epoch.covers_ranges(request, &range, 9));
        epoch.ordered(ordered_scope(), 9);
        assert!(epoch.covers_ranges(request, &range, 9));
        assert!(!epoch.covers_ranges(request, &range, 10));
        assert!(!epoch.covers_ranges(
            Scopes {
                sync_before: sync::PIXEL_SHADING,
                ..request
            },
            &range,
            9
        ));
        assert!(!epoch.covers_ranges(
            Scopes {
                access_after: access::COPY_SOURCE,
                ..request
            },
            &range,
            9
        ));
        assert!(!epoch.covers_ranges(request, &[], 9));
        epoch.recorded(None, 9, true);
        assert!(!epoch.covers_ranges(request, &range, 9));
    }
}
