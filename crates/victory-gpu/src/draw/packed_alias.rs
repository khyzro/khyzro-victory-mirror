//! The opt-in packed-light read uses an immutable list-local table.
use super::{HostList, Root, State, TableGroup, View};
use crate::{object::This, pipeline::Shader, resource::HostTexture};
use std::ops::Range;
use std::sync::Arc;
use victory_shader::gfx10::{Encoding, decode};
use victory_shader::resource::{Role, Source};
use victory_shader::{ResourceType, RootType};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_SHADER_RESOURCE_VIEW_DESC,
};

pub(super) type ImageSlots = Option<Vec<(u8, u32)>>;

pub(super) const ROOT: u8 = 1;
pub(super) const READ_DWORD: u32 = 16;
pub(super) const SHADER: &str = "577248728544d74b";

#[derive(Clone, Copy, Debug)]
pub(super) enum Gate {
    Direct,
    Indirect,
    RootNotFresh,
    MissingTable,
    MissingHeap,
    TableAlignment,
    MissingHostHeap,
    TableSpan,
    IndexedReader,
    ReaderDeclaration,
    UnknownWrites,
    WriteCount,
    WriterDeclaration,
    WriterBinding,
    WriterObject,
    WriterChanged,
    ReaderAddress,
    ReaderHeap,
    ReaderRecord,
    ReaderView,
    HostView,
    Overlap,
    RecordChanged,
    TableAllocation,
}

impl Gate {
    pub(super) fn report(self, details: std::fmt::Arguments<'_>) {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        static SEEN: AtomicU32 = AtomicU32::new(0);
        let bit = 1 << self as u32;
        if SEEN.load(Relaxed) & bit == 0 && SEEN.fetch_or(bit, Relaxed) & bit == 0 {
            tracing::info!(target: "victory_gpu::host", shader = SHADER, gate = ?self, %details,
                "packed light view candidate gate");
        }
    }
}

pub(super) fn diagnose_dispatch(pipeline: &super::HostPipeline, groups: Option<[u32; 3]>, max: Option<u32>) {
    if crate::resource::packed_alias_enabled() && pipeline.stages.iter().any(|stage| stage.shader.hash == SHADER) {
        let gate = if groups.is_some() { Gate::Direct } else { Gate::Indirect };
        gate.report(format_args!("groups={groups:?} indirect_max={max:?} stages={}", pipeline.stages.len()));
    }
}

fn report_source(failure: crate::resource::PackedAliasSourceFailure) {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static SEEN: AtomicU32 = AtomicU32::new(0);
    let bit = 1 << failure.gate as u32;
    if SEEN.load(Relaxed) & bit == 0 && SEEN.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::info!(target: "victory_gpu::host", shader = SHADER, gate = ?failure.gate,
            guest_reader = ?failure.reader, guest_writer = ?failure.writer, "packed light view candidate source gate");
    }
}

pub(super) struct PackedAlias {
    pub(super) writer_index: u32,
    pub(super) writer: FrozenImage,
    pub(super) reader_record: [u32; 3],
    pub(super) source: Arc<HostTexture>,
    pub(super) desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    _writer_object: Option<crate::resource::HeldImage>,
}

impl PackedAlias {
    pub(super) fn select(
        state: &State,
        shader: Option<&Shader>,
        group: &TableGroup,
        table: u64,
        n: u32,
        selected: &[u32],
    ) -> Option<Self> {
        let shader = shader.filter(|shader| shader.hash == SHADER)?;
        if group.slot != ROOT {
            return None;
        }
        macro_rules! checked {
            ($value:expr, $gate:ident) => {
                $value.or_else(|| {
                    Gate::$gate.report(format_args!("root={ROOT} table_dword={READ_DWORD}"));
                    None
                })?
            };
        }
        if selected.contains(&(READ_DWORD / 8)) {
            Gate::IndexedReader.report(format_args!("root={ROOT} table_dword={READ_DWORD}"));
            return None;
        }
        if !declares(group, READ_DWORD, ResourceType::Srv) {
            Gate::ReaderDeclaration.report(format_args!("root={ROOT} table_dword={READ_DWORD}"));
            return None;
        }
        static WRITES: std::sync::OnceLock<ImageSlots> = std::sync::OnceLock::new();
        let slots = WRITES.get_or_init(|| image_slots(shader, false));
        let [(root, write)] = checked!(slots.as_deref(), UnknownWrites) else {
            Gate::WriteCount.report(format_args!("writable_slots={slots:?}"));
            return None;
        };

        // Freeze the only writable image using the same private table. A
        // live title slot could change after the no-overlap check.
        if *root != ROOT {
            static REPORTED: std::sync::Once = std::sync::Once::new();
            REPORTED.call_once(|| tracing::info!(
                target: "victory_gpu::host",
                shader = SHADER, reader_root = ROOT, writer_root = *root, writer_dword = *write,
                "packed light view stayed on the copy path because the writer is in another table"
            ));
            return None;
        }
        if *write % 8 != 0 || *write / 8 >= n || !declares(group, *write, ResourceType::Uav) {
            Gate::WriterDeclaration.report(format_args!("writer_root={root} writer_dword={write} table_count={n}"));
            return None;
        }
        // A shader-resource state cannot be mixed with an image UAV in one
        // dispatch even when that UAV is only read.
        static IMAGE_UAVS: std::sync::OnceLock<ImageSlots> = std::sync::OnceLock::new();
        let image_uavs = IMAGE_UAVS.get_or_init(|| image_slots(shader, true)).as_deref();
        if image_uavs != Some(&[(*root, *write)][..]) {
            static REPORTED: std::sync::Once = std::sync::Once::new();
            REPORTED.call_once(|| tracing::info!(
                target: "victory_gpu::host", shader = SHADER, image_uavs = ?image_uavs,
                "packed light view stayed on the copy path because image UAV bindings were not isolated"
            ));
            return None;
        }
        let writer = checked!(image_binding(state, true, *root, *write), WriterBinding);
        let writer_object = match &writer.view {
            View::Unordered(resource, ..) => {
                let at = *resource as This;
                let object = checked!(crate::resource::hold_image(at), WriterObject);
                if crate::descriptor::view_at(writer.record[1], writer.record[2]).as_ref() != Some(&writer.view)
                    || crate::resource::live_texture_range(at, None).as_ref() != Some(&writer.range)
                {
                    Gate::WriterChanged.report(format_args!("writer_root={root} writer_dword={write}"));
                    return None;
                }
                Some(object)
            }
            _ => None,
        };
        let at = checked!(table.checked_add(u64::from(READ_DWORD) * 4), ReaderAddress);
        checked!(state.heap_of(at).and_then(|heap| heap.index(at)), ReaderHeap);
        let reader_record = checked!(crate::descriptor::record_at(at), ReaderRecord);
        let Some(View::Placed(false, resource, view)) = crate::descriptor::view_at(reader_record[1], reader_record[2]) else {
            Gate::ReaderView.report(format_args!("record_type={}", reader_record[2] >> 30));
            return None;
        };
        let addr = u64::from(view[10]) | u64::from(view[11]) << 32;
        let (source, read) = match crate::resource::packed_alias_source(addr, &resource) {
            Ok(source) => source,
            Err(failure) => {
                report_source(failure);
                return None;
            }
        };
        let desc = checked!(crate::descriptor::host::packed_alias_srv(&view), HostView);
        if writer.range.start < read.end && read.start < writer.range.end {
            Gate::Overlap.report(format_args!("writer={:?} reader={read:?}", writer.range));
            return None;
        }
        if crate::descriptor::record_at(at) != Some(reader_record)
            || crate::descriptor::record_at(writer.handle) != Some(writer.record)
        {
            Gate::RecordChanged.report(format_args!("root={ROOT} table_dword={READ_DWORD}"));
            return None;
        }
        Some(Self {
            writer_index: *write / 8, writer, reader_record, source, desc,
            _writer_object: writer_object,
        })
    }

    pub(super) fn read(&self, list: &HostList) {
        list.settle(&self.source, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32);
    }

    pub(super) fn bound(&self, host_slot: u32, reused: bool) -> Bound {
        Bound { host_slot, writer_slot: self.writer_index, serial: self.source.serial, reused }
    }
}

/// Proof carried from the exact private descriptor to the direct dispatch.
pub(super) struct Bound {
    host_slot: u32,
    writer_slot: u32,
    serial: u64,
    reused: bool,
}

impl Bound {
    pub(super) fn recorded(self, groups: [u32; 3]) {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Relaxed) {
            tracing::info!(
                target: "victory_gpu::host",
                shader = SHADER, root = ROOT, table_dword = READ_DWORD,
                host_slot = self.host_slot, writer_slot = self.writer_slot, writer_serial = self.serial,
                reused = self.reused, groups = ?groups, dispatch_recorded = true,
                "packed light view created without an alias copy"
            );
        }
    }
}

fn declares(group: &TableGroup, dword: u32, kind: ResourceType) -> bool {
    group.entry(dword / 8).is_some_and(|u| u.kind == kind && u.table_offset_dwords == dword)
}

pub(super) struct FrozenImage {
    pub(super) handle: u64,
    pub(super) record: [u32; 3],
    pub(super) range: Range<u64>,
    pub(super) view: View,
}

pub(super) fn image_binding(state: &State, compute: bool, root: u8, dword: u32) -> Option<FrozenImage> {
    let Root::Table(table) = state.roots_ref(compute).get(usize::from(root))? else { return None };
    let handle = table.checked_add(u64::from(dword) * 4)?;
    state.heap_of(handle)?.index(handle)?;
    let record = crate::descriptor::record_at(handle)?;
    let view = crate::descriptor::view_at(record[1], record[2])?;
    let range = match &view {
        View::Unordered(resource, ..) => crate::resource::live_texture_range(*resource as This, None)?,
        View::Placed(true, resource, desc) => {
            let start = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            start..start.checked_add(crate::resource::placed_bytes(resource)?)?
        }
        _ => return None,
    };
    (crate::descriptor::record_at(handle) == Some(record)).then_some(FrozenImage { handle, record, range, view })
}

/// Return every statically traced image write, or mark the command
/// unresolved. Buffer-store metadata cannot answer this question.
pub(super) fn image_slots(shader: &crate::pipeline::Shader, include_read_uavs: bool) -> ImageSlots {
    let programs = shader.programs()?;
    if programs.is_empty() {
        return None;
    }
    let mut slots = Vec::new();
    for program in programs {
        let code = decode(&program.code).ok()?;
        if code.iter().any(|inst| inst.encoding == Encoding::Sop1
            && inst.name().is_none_or(|name| matches!(name, "s_setpc_b64" | "s_swappc_b64")))
        {
            return None;
        }
        if !code.iter().any(|inst| inst.encoding == Encoding::Mimg
            && (include_read_uavs || inst.name().is_none_or(|name| name.contains("store") || name.contains("atomic"))))
        {
            continue;
        }
        let ir = victory_shader::spill::build(&program).ok()?;
        let structure = victory_shader::structure::structure(&ir);
        let resources = victory_shader::resource::track(
            &ir, &program.layout, program.stage, structure.as_ref().ok(),
        ).ok()?;
        for (block, body) in ir.blocks.iter().enumerate() {
            for (index, inst) in body.insts.iter().enumerate() {
                let name = inst.name();
                let writes = name.is_empty() || name.contains("store") || name.contains("atomic");
                if inst.machine.encoding != Encoding::Mimg || !(include_read_uavs || writes) {
                    continue;
                }
                let descriptor = resources.descriptors.iter()
                    .find(|d| d.site == (block, index) && d.role == Role::Resource)?;
                let leaves = descriptor.source.leaves();
                if leaves.is_empty() {
                    return None;
                }
                for leaf in leaves {
                    let Source::Loaded { load, first } = leaf else { return None };
                    let (_, address) = resources.scalar.iter().find(|(site, _)| site == load)?;
                    let parameter = program.layout.get(address.param)?;
                    if address.dynamic.is_some() || address.offset % 4 != 0 || parameter.root != RootType::Table {
                        return None;
                    }
                    let word = address.offset / 4 + u32::from(*first);
                    let used = program.used.iter().find(|u| u.root == RootType::Table
                        && u.user_data == parameter.user_data
                        && u.table_offset_dwords == word)?;
                    match used.kind {
                        ResourceType::Uav => slots.push((used.slot, word)),
                        ResourceType::Srv if !writes => (),
                        _ => return None,
                    }
                }
            }
        }
    }
    slots.sort_unstable();
    slots.dedup();
    Some(slots)
}
