//! Observe existing R32_UINT -> RGB9E5 copies and the binding that needed them.

use super::{HostList, HostPipeline, State, View, packed_alias::{ImageSlots, image_binding, image_slots}};
use crate::object::This;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ID3D12Resource,
};

const MAX_LOGS: usize = 192;
static LOGGED: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

thread_local! {
    static COMMAND: RefCell<Option<Active>> = const { RefCell::new(None) };
    static SLOT: Cell<Option<BoundView>> = const { Cell::new(None) };
    static IMAGE_SLOTS: RefCell<HashMap<usize, ImageSlots>> = RefCell::new(HashMap::new());
}

struct Active {
    compute: bool,
    direct_dispatch: bool,
    shader: String,
    writable_slots: Vec<(u8, u32)>,
    writable: Vec<WritableImage>,
    unresolved: bool,
}

struct WritableImage {
    range: Range<u64>,
    record: Option<(u64, [u32; 3])>,
}

pub(super) struct Command(Option<Active>);

impl Command {
    pub(super) fn begin(state: &State, pipeline: &HostPipeline, compute: bool, direct_dispatch: bool) -> Option<Self> {
        static ON: OnceLock<bool> = OnceLock::new();
        if !*ON.get_or_init(|| crate::switch::on("VICTORY_ALIAS_AUDIT"))
            || LOGGED[usize::from(compute)].load(Relaxed) >= MAX_LOGS
        {
            return None;
        }
        let mut active = Active {
            compute,
            direct_dispatch,
            shader: String::new(),
            writable_slots: Vec::new(),
            writable: Vec::new(),
            unresolved: false,
        };
        for stage in &pipeline.stages {
            let key = std::sync::Arc::as_ptr(&stage.shader) as usize;
            let slots = IMAGE_SLOTS.with_borrow_mut(|cache| {
                if cache.len() >= 4096 && !cache.contains_key(&key) {
                    return None;
                }
                cache.entry(key).or_insert_with(|| image_slots(&stage.shader, false)).clone()
            });
            let Some(slots) = slots else {
                active.unresolved = true;
                continue;
            };
            for (root, dword) in slots {
                active.writable_slots.push((root, dword));
                match image_binding(state, compute, root, dword) {
                    Some(image) => active.writable.push(WritableImage {
                        range: image.range, record: Some((image.handle, image.record)),
                    }),
                    None => active.unresolved = true,
                }
            }
        }
        if !compute {
            for target in state.targets.iter().copied().chain(
                (state.depth_state == super::DEPTH_WRITE).then_some(state.depth),
            ).filter(|&resource| resource != 0) {
                match crate::resource::live_texture_range(target as This, None) {
                    Some(range) => active.writable.push(WritableImage { range, record: None }),
                    None => active.unresolved = true,
                }
            }
        }
        active.writable_slots.sort_unstable();
        active.writable_slots.dedup();
        Some(Self(COMMAND.with(|command| command.replace(Some(active)))))
    }

    pub(super) fn stage(&self, hash: &str) {
        COMMAND.with_borrow_mut(|command| {
            if let Some(active) = command {
                active.shader.clear();
                active.shader.push_str(hash);
            }
        });
    }
}

impl Drop for Command {
    fn drop(&mut self) {
        COMMAND.with(|command| command.replace(self.0.take()));
    }
}

#[derive(Clone, Copy)]
struct BoundView {
    root: u8,
    dword: u32,
    handle: u64,
    snapshot: bool,
    indexed: bool,
    record: Option<[u32; 3]>,
}

#[derive(PartialEq, Eq, Hash)]
struct LoggedCopy {
    compute: bool,
    direct_dispatch: bool,
    shader: String,
    slot: (u8, u32),
    fresh: bool,
    indexed: bool,
    shape: (u64, u32),
    unresolved: bool,
    conflict: bool,
    stable: bool,
    serial_known: bool,
}

pub(super) fn with_slot(
    root: u8, dword: u32, handle: u64, snapshot: bool, indexed: bool, view: &View, read: impl FnOnce(),
) {
    if !COMMAND.with_borrow(|command| command.is_some()) {
        read();
        return;
    }
    let record = crate::descriptor::record_at(handle).filter(|record| {
        crate::descriptor::view_at(record[1], record[2]).as_ref() == Some(view)
    });
    let old = SLOT.replace(Some(BoundView { root, dword, handle, snapshot, indexed, record }));
    struct Restore(Option<BoundView>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SLOT.set(self.0);
        }
    }
    let _restore = Restore(old);
    read();
}

pub(crate) fn recorded(list: &HostList, source: This, from: &ID3D12Resource, to: &ID3D12Resource, single_copy: bool) {
    let Some(slot) = SLOT.get() else { return };
    COMMAND.with_borrow(|command| {
        let Some(command) = command else { return };
        // SAFETY: the live copies are the operands of the existing copy command.
        let (from_desc, to_desc) = unsafe { (from.GetDesc(), to.GetDesc()) };
        let one = |d: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC| {
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.MipLevels == 1
                && d.DepthOrArraySize == 1 && d.SampleDesc.Count == 1
        };
        if from_desc.Format.0 != 42 || to_desc.Format.0 != 67 || !one(&from_desc) || !one(&to_desc)
            || from_desc.Flags != D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            || (from_desc.Width, from_desc.Height) != (to_desc.Width, to_desc.Height)
        {
            return;
        }
        let serial = list.audit_texture_serial(from);
        let title = serial.and_then(|serial| crate::resource::live_texture_range(source, Some(serial)));
        let unresolved = command.unresolved || title.is_none() || command.writable.iter().any(|image| {
            image.record.is_some_and(|(handle, record)| crate::descriptor::record_at(handle) != Some(record))
        });
        let conflict = title.as_ref().is_some_and(|source| command.writable.iter().any(|writer| {
            writer.range.start < source.end && source.start < writer.range.end
        }));
        let stable = slot.record.is_some() && crate::descriptor::record_at(slot.handle) == slot.record;
        let key = LoggedCopy {
            compute: command.compute,
            direct_dispatch: command.direct_dispatch,
            shader: command.shader.clone(),
            slot: (slot.root, slot.dword),
            fresh: slot.snapshot,
            indexed: slot.indexed,
            shape: (from_desc.Width, from_desc.Height),
            unresolved,
            conflict,
            stable,
            serial_known: serial.is_some(),
        };
        static SEEN: OnceLock<Mutex<HashSet<LoggedCopy>>> = OnceLock::new();
        let mut seen = SEEN.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
        let logged = &LOGGED[usize::from(command.compute)];
        if logged.load(Relaxed) >= MAX_LOGS || !seen.insert(key) {
            return;
        }
        logged.fetch_add(1, Relaxed);
        drop(seen);
        tracing::info!(
            target: "victory_gpu::host",
            shader = command.shader.as_str(), compute = command.compute, direct_dispatch = command.direct_dispatch,
            root = slot.root, table_dword = slot.dword, fresh = slot.snapshot, indexed = slot.indexed,
            srv = format_args!("{:#x}", slot.handle), record = ?slot.record, record_stable = stable,
            writer_serial = ?serial, writer_title = ?title, width = from_desc.Width, height = from_desc.Height,
            writable_images = command.writable.len(), writable_slots = ?command.writable_slots,
            unresolved, conflict, single_copy,
            "alias audit recorded 42 to 67 copy"
        );
    });
}
