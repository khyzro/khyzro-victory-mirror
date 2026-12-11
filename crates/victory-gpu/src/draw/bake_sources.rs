//! Reuse the visible textures for a known decoration bake when they are
//! already current. Other bakes still use the existing upload and publication path.

use super::{
    BAKE_GEOMETRY_SHADERS, BAKE_PIXEL_SHADERS, HostPipeline, ResourceType, Root, RootType, State,
    This, UsedResource, View,
};
use crate::descriptor::{self, Heap, host::HostHeap};
use std::collections::HashSet;
use std::ops::Range;

const RECORD_BYTES: u64 = 304;
const MAX_READ: u64 = 64 << 10;
const MAX_SOURCES: usize = 1024;

fn record_span(constants: &[u32], buffer_len: u64) -> Option<Range<u64>> {
    let first = u64::from(*constants.get(0x78 / 4)?);
    let end = u64::from(*constants.get(0x7c / 4)?);
    let bytes = end.checked_sub(first)? * RECORD_BYTES;
    let end = end * RECORD_BYTES;
    (bytes != 0 && bytes <= MAX_READ && end <= buffer_len).then(|| end - bytes..end)
}

fn read_words(address: u64, len: u64) -> Option<Vec<u32>> {
    if len == 0 || len > MAX_READ || !len.is_multiple_of(4) {
        return None;
    }
    address.checked_add(len)?;
    let mut data = vec![0; len as usize];
    if !crate::host::read_into(address as *const u8, &mut data) {
        return None;
    }
    Some(
        data.chunks_exact(4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect(),
    )
}

/// Match the two-stage bake and its table-1 inputs. The pixel shader reads
/// descriptor indices from a record range selected by its constants.
fn source_words(state: &State, pipeline: &HostPipeline) -> Option<Vec<u32>> {
    let [geometry, pixel] = pipeline.stages.as_slice() else {
        return None;
    };
    if !BAKE_GEOMETRY_SHADERS.contains(&geometry.shader.hash.as_str())
        || !BAKE_PIXEL_SHADERS.contains(&pixel.shader.hash.as_str())
    {
        return None;
    }
    let roots = state.roots_ref(false);
    let entry = |u: &UsedResource| {
        let Root::Table(base) = roots.get(usize::from(u.slot))? else {
            return None;
        };
        descriptor::view(base.checked_add(u64::from(u.table_offset_dwords) * 4)?)
    };
    let mut words = Vec::new();
    let mut pixel_constants = None;
    let mut records = None;
    for (is_pixel, stage) in [(false, geometry), (true, pixel)] {
        for u in &stage.translated().used {
            match (u.root, u.kind) {
                (RootType::Constants, _) => {
                    let Root::Constants(values) = roots.get(usize::from(u.slot))? else {
                        return None;
                    };
                    words.extend_from_slice(values);
                }
                (RootType::Table, ResourceType::Cbv) => {
                    let View::Constant(address, len) = entry(u)? else {
                        return None;
                    };
                    let values = read_words(address, u64::from(len))?;
                    let span = words.len()..words.len() + values.len();
                    if is_pixel && (u.slot != 1 || pixel_constants.replace(span).is_some()) {
                        return None;
                    }
                    words.extend(values);
                }
                (RootType::Table, ResourceType::Srv) if !is_pixel => {}
                (RootType::Table, ResourceType::Srv)
                    if u.slot == 1 && u.stride == RECORD_BYTES as u32 =>
                {
                    let range = descriptor::host::buffer_range(&entry(u)?)?;
                    if records.replace(range).is_some() {
                        return None;
                    }
                }
                (RootType::ResourceHeap, ResourceType::Srv) if is_pixel => {}
                (RootType::ImmediateSampler | RootType::SamplerHeap, _)
                | (RootType::Table, ResourceType::Sampler) => {}
                _ => return None,
            }
        }
    }
    let (base, len) = records?;
    let span = record_span(&words[pixel_constants?], len)?;
    words.extend(read_words(
        base.checked_add(span.start)?,
        span.end - span.start,
    )?);
    Some(words)
}

fn current_source(host: &HostHeap, index: u32, handle: u64, view: &View) -> Option<()> {
    if !host.texture_slot_made_from(index, handle) {
        return None;
    }
    let (resource, first) = match view {
        View::Shader(resource, desc) => (
            *resource,
            desc.as_ref().map_or(0, |d| crate::resource::first_mip(d)),
        ),
        View::Placed(false, desc, words) => {
            let first = crate::resource::first_mip(words);
            let bytes = crate::resource::placed_bytes_from(desc, first)?;
            let address = u64::from(words[10]) | u64::from(words[11]) << 32;
            if crate::texture::mapped_bytes(address as *const u8, bytes as usize) < bytes {
                return None;
            }
            let View::Shader(resource, _) = descriptor::host::placed_texture(view)? else {
                return None;
            };
            (resource, first)
        }
        _ => return None,
    };
    let object = resource as This;
    let texture = crate::resource::host_resource(object)?;
    let current = if crate::texture::title_written(texture) {
        !crate::texture::is_staged(object) && crate::texture::unchanged(object, first)
    } else {
        true
    };
    (current
        && descriptor::view(handle).as_ref() == Some(view)
        && host.texture_slot_made_from(index, handle))
    .then_some(())
}

pub(super) fn already_current(
    state: &State,
    pipeline: &HostPipeline,
    heap: &Heap,
    host: &HostHeap,
) -> Option<usize> {
    let words = source_words(state, pipeline)?;
    let mut seen = HashSet::new();
    let mut sources = 0;
    for index in words {
        let Some(handle) = heap.handle(index).filter(|_| seen.insert(index)) else {
            continue;
        };
        let Some(view) = descriptor::view(handle).filter(descriptor::host::is_texture_view) else {
            continue;
        };
        sources += 1;
        if sources > MAX_SOURCES {
            return None;
        }
        current_source(host, index, handle, &view)?;
    }
    (sources != 0).then_some(sources)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoration_record_span_requires_a_complete_bounded_range() {
        let mut constants = [0; 32];
        constants[30] = 2;
        constants[31] = 7;
        assert_eq!(
            record_span(&constants, 7 * RECORD_BYTES),
            Some(2 * RECORD_BYTES..7 * RECORD_BYTES)
        );
        assert_eq!(record_span(&constants, 7 * RECORD_BYTES - 1), None);
        assert_eq!(record_span(&constants[..31], u64::MAX), None);
        constants[31] = 1;
        assert_eq!(record_span(&constants, u64::MAX), None);
        constants[31] = 300;
        assert_eq!(record_span(&constants, u64::MAX), None);
    }
}
