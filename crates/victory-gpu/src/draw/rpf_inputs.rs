//! Observe fixed graphics inputs and material indices resolved from the
//! current draw's constants, after normal binding has succeeded.
use super::*;

impl State {
    pub(super) fn rpf_command(
        &self, list: &HostList, pipeline: Option<&HostPipeline>, kind: &'static str, nonempty: bool,
        record: impl FnOnce(),
    ) {
        #[cfg(feature = "diagnostics")]
        if nonempty && crate::rpf_trace::in_window()
            && let Some(pipeline) = pipeline
            && let Some(draw) = self.rpf_inputs(pipeline, kind)
        {
            return list.clock_rpf_draw(draw, kind, record);
        }
        let _ = (list, pipeline, kind, nonempty);
        record();
    }

    #[cfg(feature = "diagnostics")]
    fn rpf_inputs(&self, pipeline: &HostPipeline, kind: &'static str) -> Option<u64> {
        if pipeline.compute { return None; }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let draw = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut found = false;
        for stage in &pipeline.stages {
            let shader = &stage.shader.hash;
            let translated = stage.translated();
            let pixel = stage.shader.stage == "pixel";
            for field in &translated.used {
                if field.kind != ResourceType::Srv || field.root != RootType::Table { continue; }
                let Some(Root::Table(base)) = self.graphics.get(usize::from(field.slot)) else { continue; };
                let Some(handle) = base.checked_add(u64::from(field.table_offset_dwords) * 4) else { continue; };
                let Some(view) = crate::descriptor::view(handle) else { continue; };
                if pixel {
                    found |= rpf_texture(&view, draw, shader, "fixed-srv", handle);
                } else if pipeline.mesh
                    && let Some((address, bytes)) = crate::descriptor::host::buffer_range(&view)
                {
                    found |= crate::rpf_trace::first_buffer(address, bytes, draw, shader, "mesh-srv");
                }
            }
            if pixel && self.heaps[0] != 0 {
                for field in &translated.sampled_surfaces {
                    let Some(index) = self.material_texture_index(field) else { continue; };
                    let heap = crate::descriptor::heap(self.heaps[0] as This);
                    if let Some(handle) = heap.handle(index)
                        && let Some(view) = crate::descriptor::view(handle)
                    {
                        found |= rpf_texture(&view, draw, shader, "material-index", handle);
                    }
                }
            }
        }
        if !pipeline.mesh && let Some(stage) = pipeline.stages.first() {
            let shader = &stage.shader.hash;
            for (slot, view) in self.vertex.iter().enumerate() {
                if pipeline.slots & (1 << slot) != 0 {
                    found |= crate::rpf_trace::first_buffer(view.address, u64::from(view.size), draw, shader, "vertex");
                }
            }
            if kind.contains("indexed") {
                found |= crate::rpf_trace::first_buffer(self.index.address, u64::from(self.index.size), draw, shader, "index");
            }
        }
        found.then_some(draw)
    }
}

#[cfg(feature = "diagnostics")]
fn rpf_texture(view: &View, draw: u64, shader: &str, input: &'static str, handle: u64) -> bool {
    let resource = match view {
        View::Shader(resource, _) => *resource as This,
        View::Placed(false, desc, words) if desc[0] != 1 => {
            let address = u64::from(words[10]) | u64::from(words[11]) << 32;
            let Some(resource) = crate::resource::texture_at_made(address, desc) else { return false; };
            resource
        }
        _ => return false,
    };
    crate::resource::made_copy(resource)
        .is_some_and(|copy| crate::rpf_trace::first_texture(copy.serial, draw, shader, input, handle))
}
