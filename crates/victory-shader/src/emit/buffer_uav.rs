//! UAV access inventory for selected DXIL, from DXCompiler disassembly.
//!
//! Descriptor declarations alone cannot distinguish read, write, or
//! direct-heap access. Inspect the handle consumed by each actual operation.
//! Unsupported handle flows and unrecognized resource operations are opaque.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    /// An ordinary shader register or register range. The actual root
    /// signature decides whether this is a root descriptor or a table.
    Register { space: u32, first: u32, last: u32 },
    /// A slot in the bound directly indexed resource heap.
    HeapSlot(u32),
    /// A uniform heap index computed from b0/space0. The caller still needs
    /// to map that user-data word to a frozen descriptor-table binding.
    UserDataHeap(UserDataHeapIndex),
    /// An index only the shader can evaluate.
    HeapDynamic,
    /// A legacy range, transformed handle, or unsupported provenance.
    Unresolved,
}

impl Binding {
    fn has_fixed_binding(self) -> bool {
        match self {
            Self::Register { first, last, .. } => first == last,
            Self::HeapSlot(_) | Self::UserDataHeap(_) => true,
            Self::HeapDynamic | Self::Unresolved => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserDataHeapIndex {
    pub dword: u32,
    pub byte_offset: u32,
    pub limit: Option<u32>,
    /// Raw descriptor twins occupy a separate heap range.
    pub twin_bit: u32,
}

impl UserDataHeapIndex {
    /// Evaluates the exact index for an aligned, already-bound table base.
    /// A clamped index or overflowing offset cannot prove a snapshot slot.
    pub fn frozen_slot(self, table_base_bytes: u32) -> Option<u32> {
        if table_base_bytes % 32 != 0 {
            return None;
        }
        let slot = table_base_bytes.checked_add(self.byte_offset)? / 32;
        (self.limit.is_none_or(|limit| slot < limit)).then_some(slot | self.twin_bit)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    Buffer,
    Texture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub binding: Binding,
    pub kind: ResourceKind,
    pub reads: bool,
    pub writes: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Inventory {
    pub uses: Vec<Access>,
    /// Buffer reads through SRV descriptors in the selected executable.
    /// Constant-buffer, fixed-function and indirect reads are separate.
    pub buffer_srvs: BufferSrvReads,
    /// Some actual access may lie outside `uses`. Even a complete inventory
    /// still needs a frozen runtime binding for each heap or register use.
    pub opaque: bool,
    /// First cause, for the inventory's diagnostic log.
    pub issue: Option<ParseIssue>,
    pub operation: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct BufferSrvReads {
    pub bindings: Vec<Binding>,
    pub issue: Option<BufferSrvIssue>,
    pub operation: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferSrvIssue {
    UnknownModule,
    UnknownClass,
    UnknownShape,
    DynamicBinding,
    UnresolvedBinding,
    UnsupportedOperation,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseIssue {
    FunctionFormat,
    ExternalCall,
    OperationFormat,
    BindingClass,
    UnsupportedResourceCall,
    ResourceShape,
    UnresolvedBinding,
    SeparateCounter,
}

impl Inventory {
    pub fn unknown() -> Self {
        Self {
            opaque: true,
            buffer_srvs: BufferSrvReads {
                issue: Some(BufferSrvIssue::UnknownModule),
                ..BufferSrvReads::default()
            },
            ..Self::default()
        }
    }

    /// An upper bound on candidates for a complete runtime shader buffer
    /// access set. The actual root signature, descriptor lifetime, selected
    /// byte range and any aliased textures still need separate proof.
    pub fn fixed_buffer_accesses(&self) -> bool {
        !self.opaque
            && self.buffer_srvs.issue.is_none()
            && self
                .buffer_srvs
                .bindings
                .iter()
                .all(|binding| binding.has_fixed_binding())
            && self.uses.iter().all(|access| {
                access.kind != ResourceKind::Buffer || access.binding.has_fixed_binding()
            })
    }

    fn note_opaque(&mut self, issue: ParseIssue, operation: Option<&str>) {
        self.opaque = true;
        if self.issue.is_none() {
            self.issue = Some(issue);
            self.operation = operation.map(str::to_owned);
        }
        if matches!(
            issue,
            ParseIssue::FunctionFormat | ParseIssue::OperationFormat | ParseIssue::ExternalCall
        ) {
            self.buffer_srvs
                .note_issue(BufferSrvIssue::UnknownModule, operation);
        } else if issue == ParseIssue::UnsupportedResourceCall {
            self.buffer_srvs
                .note_issue(BufferSrvIssue::UnsupportedOperation, operation);
        }
    }
}

impl BufferSrvReads {
    fn note_issue(&mut self, issue: BufferSrvIssue, operation: Option<&str>) {
        if self.issue.is_none() {
            self.issue = Some(issue);
            self.operation = operation.map(str::to_owned);
        }
    }

    fn read(&mut self, handle: Handle, implicit: Option<ResourceKind>, op: &str) {
        if handle.uav == Some(true) {
            return;
        }
        let kind = handle
            .srv
            .and_then(|srv| srv.kind)
            .or(handle.kind)
            .or(implicit);
        if kind == Some(ResourceKind::Texture) {
            return;
        }
        let Some(srv) = handle.srv else {
            self.note_issue(BufferSrvIssue::UnknownClass, Some(op));
            return;
        };
        if kind != Some(ResourceKind::Buffer) {
            self.note_issue(BufferSrvIssue::UnknownShape, Some(op));
            return;
        }
        if !self.bindings.contains(&srv.binding) {
            self.bindings.push(srv.binding);
        }
        if srv.binding == Binding::Unresolved {
            self.note_issue(BufferSrvIssue::UnresolvedBinding, Some(op));
        } else if !srv.binding.has_fixed_binding() {
            self.note_issue(BufferSrvIssue::DynamicBinding, Some(op));
        }
    }
}

#[derive(Clone, Copy)]
struct SrvHandle {
    binding: Binding,
    kind: Option<ResourceKind>,
}

#[derive(Clone, Copy)]
struct Handle {
    binding: Binding,
    uav: Option<bool>,
    kind: Option<ResourceKind>,
    user_data_cbv: bool,
    srv: Option<SrvHandle>,
}

impl Default for Handle {
    fn default() -> Self {
        Self {
            binding: Binding::Unresolved,
            uav: None,
            kind: None,
            user_data_cbv: false,
            srv: None,
        }
    }
}

/// Inventory an LLVM module printed by DXCompiler. Unknown syntax is never
/// interpreted as proof that a shader has no UAV access.
pub fn from_disassembly(module: &str) -> Inventory {
    let mut inventory = Inventory::default();
    let mut handles = HashMap::new();
    let [legacy_srvs, legacy_uavs] = legacy_resource_ranges(module);
    let mut indices = HashMap::new();
    let mut inside = false;
    let mut functions = 0;
    for line in module.lines() {
        let line = line.split(';').next().unwrap_or_default().trim();
        if line.starts_with("define ") {
            if inside {
                inventory.note_opaque(ParseIssue::FunctionFormat, None);
            }
            functions += 1;
            inside = true;
            handles.clear();
            indices.clear();
            continue;
        }
        if !inside {
            continue;
        }
        if line == "}" {
            inside = false;
            continue;
        }
        let Some((before, call)) = line.split_once("@dx.op.") else {
            if let Some((local, expression)) = line.split_once(" = ")
                && let Some(value) = index_expression(expression, &indices)
            {
                indices.insert(local, value);
            }
            // DXC can print helper functions. A call without known access
            // semantics may pass a handle or access a separate resource.
            if line
                .split_ascii_whitespace()
                .any(|word| word == "call" || word == "invoke")
                && !line.contains("@llvm.dbg.")
                && !line.contains("@llvm.lifetime.")
            {
                inventory.note_opaque(ParseIssue::ExternalCall, None);
            }
            continue;
        };
        let Some((name, tail)) = call.split_once('(') else {
            inventory.note_opaque(ParseIssue::OperationFormat, None);
            continue;
        };
        let Some((args, _)) = tail.rsplit_once(')') else {
            inventory.note_opaque(ParseIssue::OperationFormat, None);
            continue;
        };
        let op = name.split('.').next().unwrap_or_default();
        let mut args = arguments(args);
        let opcode = args.next().and_then(integer);
        match op {
            "createHandleFromBinding"
            | "createHandleFromHeap"
            | "createHandle"
            | "annotateHandle" => {
                let Some((local, _)) = before.split_once(" = ") else {
                    inventory.note_opaque(ParseIssue::OperationFormat, Some(op));
                    continue;
                };
                let a = args.next().unwrap_or_default();
                let b = args.next().unwrap_or_default();
                let handle = match op {
                    "createHandleFromBinding" => {
                        let Some([lo, hi, space, class]) = aggregate(a) else {
                            handles.insert(local, Handle::default());
                            continue;
                        };
                        let register_index = integer(b);
                        let binding = match register_index {
                            Some(index) if (lo..=hi).contains(&index) => Binding::Register {
                                space,
                                first: index,
                                last: index,
                            },
                            None if lo <= hi => Binding::Register {
                                space,
                                first: lo,
                                last: hi,
                            },
                            _ => Binding::Unresolved,
                        };
                        Handle {
                            binding,
                            uav: (class <= 3).then_some(class == 1),
                            kind: None,
                            srv: (class == 0).then_some(SrvHandle {
                                binding: if register_index.is_none() && lo == hi {
                                    Binding::Unresolved
                                } else {
                                    binding
                                },
                                kind: None,
                            }),
                            user_data_cbv: class == 2
                                && space == super::USER_DATA_SPACE
                                && lo == 0
                                && hi == 0
                                && register_index == Some(0),
                        }
                    }
                    "createHandleFromHeap" if b.trim() == "i1 false" => {
                        let nonuniform = args.next() != Some("i1 false");
                        let binding = if let Some(index) = integer(a) {
                            Binding::HeapSlot(index)
                        } else if !nonuniform
                            && let Some(IndexValue::Heap(index)) = indices.get(local_name(a))
                        {
                            Binding::UserDataHeap(*index)
                        } else {
                            Binding::HeapDynamic
                        };
                        Handle {
                            binding,
                            ..Handle::default()
                        }
                    }
                    "createHandle" => {
                        let class = integer(a);
                        let uav = class.filter(|&class| class <= 3).map(|class| class == 1);
                        if uav == Some(true)
                            && let Some(binding) = integer(b).and_then(|id| legacy_uavs.get(&id))
                        {
                            *binding
                        } else {
                            let srv = (class == Some(0)).then(|| {
                                let known = integer(b).and_then(|id| legacy_srvs.get(&id));
                                let index = args.next().and_then(integer);
                                let binding = match known.map(|known| known.binding) {
                                    Some(Binding::Register { space, first, last }) => {
                                        // A singleton range names one register. Leave
                                        // array indexing unresolved until its binding
                                        // index semantics are explicitly verified.
                                        if first == last && index != Some(first) {
                                            Binding::Unresolved
                                        } else {
                                            Binding::Register { space, first, last }
                                        }
                                    }
                                    _ => Binding::Unresolved,
                                };
                                SrvHandle {
                                    binding,
                                    kind: known.and_then(|known| known.kind),
                                }
                            });
                            Handle {
                                uav,
                                srv,
                                ..Handle::default()
                            }
                        }
                    }
                    "annotateHandle" => {
                        let mut handle = handles.get(local_name(a)).copied().unwrap_or_default();
                        if let Some([props, _]) = aggregate(b) {
                            let uav = props & 0x1000 != 0;
                            let kind = annotated_kind(props & 0xff);
                            if !uav {
                                if let Some(srv) = handle.srv.as_mut() {
                                    srv.kind = kind;
                                } else if handle.uav.is_none() && kind.is_some() {
                                    handle.srv = Some(SrvHandle {
                                        binding: handle.binding,
                                        kind,
                                    });
                                }
                            } else if handle.srv.is_some() {
                                inventory
                                    .buffer_srvs
                                    .note_issue(BufferSrvIssue::UnknownClass, Some(op));
                                handle.srv = None;
                            }
                            if handle.uav.is_some_and(|known| known != uav) {
                                inventory.note_opaque(ParseIssue::BindingClass, Some(op));
                            }
                            handle.uav = Some(uav);
                            handle.kind = kind;
                            handle.user_data_cbv &= !uav && props & 0xff == 13;
                        }
                        handle
                    }
                    _ => Handle::default(),
                };
                handles.insert(local, handle);
            }
            // These builtins can only consume constant buffers. A resource
            // handle operand does not make cbuffer reads UAV accesses.
            "cbufferLoad" | "cbufferLoadLegacy" => {
                if let Some((local, _)) = before.split_once(" = ")
                    && let Some(handle) = args.next().and_then(|arg| handles.get(local_name(arg)))
                    && handle.user_data_cbv
                    && let Some(offset) = args.next().and_then(integer)
                {
                    let value = match (name, opcode) {
                        ("cbufferLoadLegacy.i32", Some(59)) => Some(IndexValue::Row(offset)),
                        ("cbufferLoad.i32", Some(58)) if offset % 4 == 0 => {
                            Some(IndexValue::Address {
                                dword: offset / 4,
                                byte_offset: 0,
                            })
                        }
                        _ => None,
                    };
                    if let Some(value) = value {
                        indices.insert(local, value);
                    }
                }
            }
            "binary" if name == "binary.i32" && opcode == Some(40) => {
                if let Some((local, _)) = before.split_once(" = ")
                    && let Some((IndexValue::Heap(mut index), limit)) =
                        value_and_constant(args, &indices)
                    && index.limit.is_none()
                    && index.twin_bit == 0
                {
                    index.limit = Some(limit);
                    indices.insert(local, IndexValue::Heap(index));
                }
            }
            _ => {
                let handle_arg = args.next().unwrap_or_default();
                let Some((reads, writes, implicit_kind)) = memory_operation(op) else {
                    if !op.starts_with("sample")
                        && !op.starts_with("textureGather")
                        && (handle_arg.contains("Handle") || args.any(|arg| arg.contains("Handle")))
                    {
                        inventory.note_opaque(ParseIssue::UnsupportedResourceCall, Some(op));
                    }
                    continue;
                };
                let handle = handles
                    .get(local_name(handle_arg))
                    .copied()
                    .unwrap_or_default();
                if reads && !writes {
                    inventory.buffer_srvs.read(handle, implicit_kind, op);
                }
                if handle.uav == Some(false) && !writes {
                    continue;
                }
                let Some(kind) = handle.kind.or(implicit_kind) else {
                    inventory.note_opaque(ParseIssue::ResourceShape, Some(op));
                    continue;
                };
                // Stores and atomics always require UAV bindings. A load's
                // class can be unknown, so conservatively count it as UAV.
                if handle.uav == Some(false) {
                    inventory.note_opaque(ParseIssue::BindingClass, Some(op));
                } else if handle.binding == Binding::Unresolved {
                    inventory.note_opaque(ParseIssue::UnresolvedBinding, Some(op));
                } else if op == "bufferUpdateCounter" {
                    inventory.note_opaque(ParseIssue::SeparateCounter, Some(op));
                }
                if let Some(existing) = inventory
                    .uses
                    .iter_mut()
                    .find(|access| access.kind == kind && access.binding == handle.binding)
                {
                    existing.reads |= reads;
                    existing.writes |= writes;
                } else {
                    inventory.uses.push(Access {
                        binding: handle.binding,
                        kind,
                        reads,
                        writes,
                    });
                }
            }
        }
    }
    if inside || functions == 0 {
        inventory.note_opaque(ParseIssue::FunctionFormat, None);
    }
    inventory
}

fn local_name(arg: &str) -> &str {
    arg.split_ascii_whitespace().last().unwrap_or_default()
}

#[derive(Clone, Copy)]
enum IndexValue {
    Row(u32),
    Address { dword: u32, byte_offset: u32 },
    Heap(UserDataHeapIndex),
}

fn index_expression(expression: &str, indices: &HashMap<&str, IndexValue>) -> Option<IndexValue> {
    if let Some(operands) = expression.strip_prefix("extractvalue %dx.types.CBufRet.i32 ") {
        let mut operands = arguments(operands);
        let IndexValue::Row(row) = *indices.get(operands.next()?)? else {
            return None;
        };
        let component = integer(operands.next()?).filter(|&component| component < 4)?;
        if operands.next().is_some() {
            return None;
        }
        let dword = row.checked_mul(4)?.checked_add(component)?;
        return Some(IndexValue::Address {
            dword,
            byte_offset: 0,
        });
    }
    let (operation, operands) = expression.split_once(' ')?;
    let operands = operands
        .trim_start_matches("nuw ")
        .trim_start_matches("nsw ")
        .trim_start_matches("exact ");
    let operands = operands.strip_prefix("i32 ")?;
    let (value, constant) = value_and_constant(arguments(operands), indices)?;
    match (operation, value) {
        ("add", IndexValue::Address { dword, byte_offset }) if constant <= i32::MAX as u32 => {
            Some(IndexValue::Address {
                dword,
                byte_offset: byte_offset.checked_add(constant)?,
            })
        }
        ("lshr", IndexValue::Address { dword, byte_offset })
            if constant == 5 && byte_offset % 32 == 0 =>
        {
            // Unlike addition and OR, the shift is not commutative.
            if integer(arguments(operands).next()?).is_some() {
                return None;
            }
            Some(IndexValue::Heap(UserDataHeapIndex {
                dword,
                byte_offset,
                limit: None,
                twin_bit: 0,
            }))
        }
        ("or", IndexValue::Heap(mut index))
            if index.twin_bit == 0
                && constant.is_power_of_two()
                && index.limit == Some(constant - 1) =>
        {
            index.twin_bit = constant;
            Some(IndexValue::Heap(index))
        }
        _ => None,
    }
}

fn value_and_constant<'a>(
    mut operands: impl Iterator<Item = &'a str>,
    indices: &HashMap<&str, IndexValue>,
) -> Option<(IndexValue, u32)> {
    let a = operands.next()?;
    let b = operands.next()?;
    if operands.next().is_some() {
        return None;
    }
    match (integer(a), integer(b)) {
        (Some(constant), None) => Some((*indices.get(local_name(b))?, constant)),
        (None, Some(constant)) => Some((*indices.get(local_name(a))?, constant)),
        _ => None,
    }
}

fn integer(arg: &str) -> Option<u32> {
    let value = local_name(arg).parse::<i64>().ok()?;
    if value < 0 {
        return i32::try_from(value).ok().map(|value| value as u32);
    }
    u32::try_from(value).ok()
}

fn aggregate<const N: usize>(arg: &str) -> Option<[u32; N]> {
    let (_, body) = arg.split_once('{')?;
    let mut fields = body.strip_suffix('}')?.split(',');
    let mut values = [0; N];
    for value in &mut values {
        *value = integer(fields.next()?)?;
    }
    fields.next().is_none().then_some(values)
}

fn legacy_resource_ranges(module: &str) -> [HashMap<u32, Handle>; 2] {
    let mut ranges = [HashMap::new(), HashMap::new()];
    if !module.contains("@dx.op.createHandle(") {
        return ranges;
    }
    let metadata: HashMap<_, _> = module
        .lines()
        .filter_map(|line| {
            let (key, list) = line.strip_prefix('!')?.split_once(" = !{")?;
            Some((key, list.strip_suffix('}')?))
        })
        .collect();
    let node = |id: &str| metadata.get(id.strip_prefix('!')?).copied();
    let Some(resources) = metadata.get("dx.resources").copied() else {
        return ranges;
    };
    let resources = if arguments(resources).count() == 1 {
        node(resources.trim()).unwrap_or_default()
    } else {
        resources
    };
    for (class, list) in arguments(resources).take(ranges.len()).enumerate() {
        let Some(list) = node(list) else {
            continue;
        };
        for record in arguments(list).filter_map(node) {
            let mut fields = arguments(record);
            let range = (|| {
                let id = integer(fields.next()?)?;
                let space = integer(fields.nth(2)?)?;
                let first = integer(fields.next()?)?;
                let count = integer(fields.next()?)?;
                let last = if count == u32::MAX {
                    u32::MAX
                } else {
                    first.checked_add(count.checked_sub(1)?)?
                };
                let kind = annotated_kind(integer(fields.next()?)?);
                Some((
                    id,
                    Handle {
                        binding: Binding::Register { space, first, last },
                        uav: Some(class == 1),
                        kind,
                        ..Handle::default()
                    },
                ))
            })();
            if let Some((id, handle)) = range {
                // A repeated ID is ambiguous even when one record looks valid.
                ranges[class]
                    .entry(id)
                    .and_modify(|known| *known = Handle::default())
                    .or_insert(handle);
            }
        }
    }
    ranges
}

fn arguments(args: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0usize;
    let mut quoted = false;
    args.split(move |char| match char {
        '"' => {
            quoted = !quoted;
            false
        }
        _ if quoted => false,
        '{' | '[' | '<' | '(' => {
            depth += 1;
            false
        }
        '}' | ']' | '>' | ')' => {
            depth = depth.saturating_sub(1);
            false
        }
        ',' => depth == 0,
        _ => false,
    })
    .map(str::trim)
}

fn annotated_kind(kind: u32) -> Option<ResourceKind> {
    match kind {
        10..=12 => Some(ResourceKind::Buffer),
        1..=9 | 17..=18 => Some(ResourceKind::Texture),
        _ => None,
    }
}

fn memory_operation(op: &str) -> Option<(bool, bool, Option<ResourceKind>)> {
    use ResourceKind::{Buffer, Texture};
    Some(match op {
        "bufferLoad" | "rawBufferLoad" => (true, false, Some(Buffer)),
        "bufferStore" | "rawBufferStore" => (false, true, Some(Buffer)),
        "bufferUpdateCounter" => (true, true, Some(Buffer)),
        "textureLoad" => (true, false, Some(Texture)),
        "textureStore" | "textureStoreSample" => (false, true, Some(Texture)),
        "getDimensions" => (true, false, None),
        "atomicBinOp" | "atomicCompareExchange" => (true, true, None),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumed_uav_handles_distinguish_static_dynamic_and_texture() {
        let inventory = from_disassembly(
            r#"
define void @main() {
  %1 = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind { i32 1, i32 7, i32 3, i8 1 }, i32 5, i1 false)
  %2 = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %1, %dx.types.ResourceProperties { i32 4107, i32 0 })
  %3 = call %dx.types.ResRet.i32 @dx.op.rawBufferLoad.i32(i32 139, %dx.types.Handle %2, i32 0)
  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle %2, i32 4)
  %4 = call %dx.types.Handle @dx.op.createHandleFromHeap(i32 218, i32 %3, i1 false, i1 true)
  %5 = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %4, %dx.types.ResourceProperties { i32 4106, i32 0 })
  %6 = call i32 @dx.op.atomicBinOp.i32(i32 78, %dx.types.Handle %5, i32 0)
  %7 = call %dx.types.Handle @dx.op.createHandleFromHeap(i32 218, i32 21, i1 false, i1 false)
  %8 = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %7, %dx.types.ResourceProperties { i32 4098, i32 0 })
  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %8, i32 0)
  ret void
}
"#,
        );
        assert!(!inventory.opaque);
        assert_eq!(
            inventory.uses,
            [
                Access {
                    binding: Binding::Register {
                        space: 3,
                        first: 5,
                        last: 5
                    },
                    kind: ResourceKind::Buffer,
                    reads: true,
                    writes: true
                },
                Access {
                    binding: Binding::HeapDynamic,
                    kind: ResourceKind::Buffer,
                    reads: true,
                    writes: true
                },
                Access {
                    binding: Binding::HeapSlot(21),
                    kind: ResourceKind::Texture,
                    reads: false,
                    writes: true
                },
            ]
        );
        assert_eq!(inventory.buffer_srvs, BufferSrvReads::default());
    }

    #[test]
    fn consumed_buffer_srvs_keep_fixed_register_and_table_bindings() {
        let source = r#"
define void @main() {
  %register = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind { i32 4, i32 6, i32 3, i8 0 }, i32 5, i1 false)
  %load = call %dx.types.ResRet.i32 @dx.op.rawBufferLoad.i32(i32 139, %dx.types.Handle %register, i32 0)
  %cbv = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind { i32 0, i32 0, i32 0, i8 2 }, i32 0, i1 false)
  %words = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %cbv, i32 1)
  %word = extractvalue %dx.types.CBufRet.i32 %words, 1
  %base = add i32 %word, 224
  %slot = lshr i32 %base, 5
  %heap = call %dx.types.Handle @dx.op.createHandleFromHeap(i32 218, i32 %slot, i1 false, i1 false)
  %srv = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %heap, %dx.types.ResourceProperties { i32 11, i32 0 })
  %read = call %dx.types.ResRet.i32 @dx.op.rawBufferLoad.i32(i32 139, %dx.types.Handle %srv, i32 0)
  %repeat = call %dx.types.ResRet.i32 @dx.op.rawBufferLoad.i32(i32 139, %dx.types.Handle %srv, i32 4)
  %image = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind { i32 9, i32 9, i32 0, i8 0 }, i32 9, i1 false)
  %pixel = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %image, i32 0)
  ret void
}
"#;
        let inventory = from_disassembly(source);
        assert!(inventory.uses.is_empty() && !inventory.opaque);
        assert!(inventory.fixed_buffer_accesses());
        assert_eq!(
            inventory.buffer_srvs.bindings,
            [
                Binding::Register {
                    space: 3,
                    first: 5,
                    last: 5
                },
                Binding::UserDataHeap(UserDataHeapIndex {
                    dword: 5,
                    byte_offset: 224,
                    limit: None,
                    twin_bit: 0,
                }),
            ]
        );

        let dynamic = source.replace(
            "i32 %slot, i1 false, i1 false",
            "i32 %slot, i1 false, i1 true",
        );
        let inventory = from_disassembly(&dynamic);
        assert!(inventory.uses.is_empty() && !inventory.opaque);
        assert!(!inventory.fixed_buffer_accesses());
        assert_eq!(inventory.buffer_srvs.bindings[1], Binding::HeapDynamic);
        assert_eq!(
            inventory.buffer_srvs.issue,
            Some(BufferSrvIssue::DynamicBinding)
        );

        let singleton = source.replace(
            "i32 4, i32 6, i32 3, i8 0 }, i32 5",
            "i32 4, i32 4, i32 3, i8 0 }, i32 %dynamic",
        );
        let inventory = from_disassembly(&singleton);
        assert!(inventory.uses.is_empty() && !inventory.opaque);
        assert!(!inventory.fixed_buffer_accesses());
        assert_eq!(
            inventory.buffer_srvs.issue,
            Some(BufferSrvIssue::UnresolvedBinding)
        );
    }

    #[test]
    fn legacy_srv_metadata_does_not_change_the_uav_inventory() {
        let inventory = from_disassembly(
            r#"
define void @main() {
  %srv = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 0, i32 7, i1 false)
  %read = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle %srv, i32 0)
  ret void
}
!dx.resources = !{!1}
!1 = !{!2, null, null, null}
!2 = !{!3}
!3 = !{i32 0, %"class.StructuredBuffer<float>"* undef, !"input", i32 2, i32 7, i32 1, i32 12, i32 0, null}
"#,
        );
        assert!(inventory.uses.is_empty() && !inventory.opaque);
        assert!(inventory.fixed_buffer_accesses());
        assert_eq!(
            inventory.buffer_srvs.bindings,
            [Binding::Register {
                space: 2,
                first: 7,
                last: 7
            }]
        );
    }

    #[test]
    fn uniform_heap_indices_can_name_a_fixed_word_and_table_byte_offset() {
        let source = r#"
define void @main() {
  %1 = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind { i32 0, i32 0, i32 0, i8 2 }, i32 0, i1 false)
  %2 = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %1, %dx.types.ResourceProperties { i32 13, i32 32 })
  %3 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %2, i32 1)
  %4 = extractvalue %dx.types.CBufRet.i32 %3, 1
  %5 = add i32 %4, 224
  %6 = lshr i32 %5, 5
  %7 = call i32 @dx.op.binary.i32(i32 40, i32 %6, i32 2097151)
  %8 = or i32 %7, 2097152
  %9 = call %dx.types.Handle @dx.op.createHandleFromHeap(i32 218, i32 %8, i1 false, i1 false)
  %10 = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %9, %dx.types.ResourceProperties { i32 4107, i32 0 })
  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle %10, i32 0)
  ret void
}
"#;
        let binding = UserDataHeapIndex {
            dword: 5,
            byte_offset: 224,
            limit: Some(2_097_151),
            twin_bit: 2_097_152,
        };
        let inventory = from_disassembly(source);
        assert!(!inventory.opaque);
        assert_eq!(
            inventory.uses,
            [Access {
                binding: Binding::UserDataHeap(binding),
                kind: ResourceKind::Buffer,
                reads: false,
                writes: true
            },]
        );
        assert_eq!(binding.frozen_slot(1024), Some(2_097_152 + 39));
        assert_eq!(binding.frozen_slot(1025), None);
        assert_eq!(binding.frozen_slot(2_097_151 * 32), None);
        for modified in [
            source.replace("i32 %8, i1 false, i1 false", "i32 %8, i1 false, i1 true"),
            source.replace("i32 0, i32 0, i32 0, i8 2", "i32 0, i32 0, i32 1, i8 2"),
            source.replace("i32 %4, 224", "i32 %4, %per_lane"),
            source.replace("or i32 %7, 2097152", "or i32 %7, 2097153"),
        ] {
            let dynamic = from_disassembly(&modified);
            assert!(!dynamic.opaque);
            assert_eq!(dynamic.uses[0].binding, Binding::HeapDynamic);
        }
    }

    #[test]
    fn constant_buffer_loads_leave_the_uav_inventory_complete() {
        let inventory = from_disassembly(
            r#"
define void @main() {
  %1 = call %dx.types.Handle @dx.op.createHandleFromBinding(i32 217, %dx.types.ResBind { i32 0, i32 0, i32 0, i8 2 }, i32 0, i1 false)
  %2 = call %dx.types.Handle @dx.op.annotateHandle(i32 216, %dx.types.Handle %1, %dx.types.ResourceProperties { i32 13, i32 32 })
  %3 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %2, i32 0)
  %4 = call i32 @dx.op.cbufferLoad.i32(i32 58, %dx.types.Handle %2, i32 0, i32 4)
  ret void
}
"#,
        );
        assert_eq!(inventory, Inventory::default());
    }

    #[test]
    fn unresolved_consumption_and_missing_module_are_opaque() {
        assert!(from_disassembly("").opaque);
        let unresolved = from_disassembly(
            r#"
define void @main() {
  %1 = phi %dx.types.Handle [ %2, %a ], [ %3, %b ]
  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle %1, i32 4)
  ret void
}
"#,
        );
        assert!(unresolved.opaque);
        assert_eq!(unresolved.issue, Some(ParseIssue::UnresolvedBinding));
        assert_eq!(unresolved.uses[0].binding, Binding::Unresolved);
        let empty = from_disassembly("define void @main() {\n  ret void\n}\n");
        assert_eq!(empty, Inventory::default());
    }

    #[test]
    fn legacy_uav_range_uses_the_selected_programs_metadata() {
        let inventory = from_disassembly(
            r#"
define void @main() {
  %1 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 9, i32 %index, i1 false)
  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle %1, i32 4)
  ret void
}
!dx.resources = !{!1}
!1 = !{null, !2, null, null}
!2 = !{!3}
!3 = !{i32 9, %"class.RWStructuredBuffer<float, 4>"* undef, !"out", i32 5, i32 4, i32 3, i32 12, i1 false, i1 false, i1 false, null}
"#,
        );
        assert!(!inventory.opaque);
        assert_eq!(
            inventory.uses,
            [Access {
                binding: Binding::Register {
                    space: 5,
                    first: 4,
                    last: 6
                },
                kind: ResourceKind::Buffer,
                reads: false,
                writes: true
            },]
        );
    }
}
