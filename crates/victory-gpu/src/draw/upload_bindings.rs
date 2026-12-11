//! Observe the direct and draw-evaluable buffer views of issued commands.
use super::*;

impl State {
    pub(super) fn upload_command(
        &self,
        list: &HostList,
        p: &HostPipeline,
        kind: &'static str,
        mut views: Vec<crate::host::upload_use::View>,
    ) {
        use crate::host::upload_use::View as Access;
        let roots = self.roots_ref(p.compute);
        let mut add = |view: View, via| {
            if let Some((s, a, b)) = crate::descriptor::host::buffer_copy(&view) {
                views.push(Access::new(&s, a, b, via));
            }
        };
        let mut dynamic = false;
        let (mut picks, mut memory) = (false, false);
        for stage in &p.stages {
            let t = stage.translated();
            dynamic |= t.host.root_srvs.iter().any(|&slot| {
                matches!(
                    slot,
                    victory_shader::emit::SLOT_STRIDES | victory_shader::emit::SLOT_MEMORY
                )
            });
            picks |= t.host.root_srvs.contains(&victory_shader::emit::SLOT_STRIDES);
            memory |= t.host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY);
            for field in &t.used {
                let via = if field.kind == ResourceType::Uav {
                    "table-uav"
                } else {
                    "table-srv"
                };
                if field.root == RootType::Table
                    && let Some(Root::Table(base)) = roots.get(usize::from(field.slot))
                    && let Some(view) = base
                        .checked_add(u64::from(field.table_offset_dwords) * 4)
                        .and_then(crate::descriptor::view)
                {
                    add(view, via);
                }
            }
            for field in &t.host.root_indexed_views {
                let index = self.user_value(
                    p.compute,
                    field.constant_slot,
                    RootType::Constants,
                    field.constant_dword,
                );
                let slot = field
                    .byte_offset
                    .wrapping_add(index.wrapping_shl(u32::from(field.shift)))
                    / 32;
                if let Some(Root::Table(base)) = roots.get(usize::from(field.table_slot))
                    && let Some(view) = base
                        .checked_add(u64::from(slot) * 32)
                        .and_then(crate::descriptor::view)
                {
                    add(view, "root-index");
                }
            }
            if stage.shader.hash == crate::host::skin_submit::SKIN
                && self.heaps[0] != 0
                && let Some(Root::Table(table)) = roots.get(1)
                && let Some(View::Constant(cb, len)) = crate::descriptor::view(table + 64 * 4)
                && len >= 72
            {
                let mut words = [0u8; 8];
                if crate::host::read_into((cb + 64) as *const u8, &mut words) {
                    let heap = crate::descriptor::heap(self.heaps[0] as This);
                    for word in words.chunks_exact(4) {
                        let index = u32::from_le_bytes(word.try_into().unwrap());
                        if let Some(view) = heap.handle(index).and_then(crate::descriptor::view) {
                            add(view, "skin-cb-index");
                        }
                    }
                }
            }
        }
        for stage in &p.stages {
            for field in &stage.translated().used {
                if field.root == RootType::Descriptor
                    && let Some(Root::View(a)) = roots.get(usize::from(field.slot))
                    && let Some(s) = crate::shadow::find(*a, 1)
                {
                    let len = if field.kind == ResourceType::Cbv {
                        s.left(*a).min(65536)
                    } else {
                        s.left(*a)
                    };
                    views.push(Access::new(&s, *a, len, "root-view"));
                }
            }
        }
        if !p.compute && !p.mesh {
            for (i, v) in self.vertex.iter().enumerate() {
                if p.slots & (1 << i) != 0
                    && v.size > 0
                    && let Some(s) = crate::shadow::find(v.address, u64::from(v.size))
                {
                    views.push(Access::new(&s, v.address, u64::from(v.size), "vertex"));
                }
            }
            if kind.contains("indexed")
                && self.index.size > 0
                && let Some(s) = crate::shadow::find(self.index.address, u64::from(self.index.size))
            {
                views.push(Access::new(
                    &s,
                    self.index.address,
                    u64::from(self.index.size),
                    "index",
                ));
            }
        }
        let heap = if picks { self.heaps[0] } else { 0 };
        list.upload_command(&p.name, kind, dynamic, views, heap, memory);
    }
}
