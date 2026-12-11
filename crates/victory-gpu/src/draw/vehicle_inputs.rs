//! CPU-side bindings and bounded samples of the material records.
use super::{HostPipeline, Root, RootType, State, This, View, view_state, window_now};
use crate::descriptor::{self, Heap};
use crate::pipeline::Translated;
use std::fmt::Write;
use victory_shader::emit::facade_lod::{TEXTURED_DEFERRED_SHADER, VEHICLE_SHADER, vehicle_palette_shader};

const VEHICLE_34F92402: &str = "baf4e016f20600cf";
const MAX_TEXT: usize = 8192;

pub(super) fn collect(state: &State, pipeline: &HostPipeline, request: u64) -> String {
    let Some(stage) = pipeline.stages.last() else { return String::new() };
    let translated = stage.translated();
    let mut out = String::new();
    let _ = writeln!(out, "~material_cpu shader={} stage={} snapshot=at_recording", stage.shader.hash, stage.shader.stage);
    if stage.user_data.is_some() {
        let end = state.user.len().min(64);
        let _ = writeln!(out, "~host_user_words_last_bound {:08x?}", &state.user[..end]);
    }
    for word in translated.host.user_data.iter().take(32) {
        let _ = writeln!(out, "~user_map s{} slot={} {:?} dword={}", word.index, word.slot, word.root, word.dword);
    }
    let Some(heap) = (state.heaps[0] != 0).then(|| descriptor::heap(state.heaps[0] as This)) else {
        return out;
    };
    let _ = writeln!(out, "~record_bytes CPU snapshot at draw recording; candidate slots are conditional shader inputs");
    if vehicle_palette_shader(&stage.shader.hash) {
        if crate::host::geometry_probe::producer_span_mode() == "tint"
            && let Some(s8) = bound_table(translated, 8)
            && let Some((_, view)) = table_entry(state, s8, 336)
            && let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(&view)
        {
            let order = crate::host::geometry_probe::tint_order();
            let _ = writeln!(out, "~paint_palette_backing start={address:#x} bytes={len} shadow={} order={order}", shadow.id());
        }
        let palette_slot = bound_table(translated, 8)
            .and_then(|s8| declared_buffer(state, translated, s8, 688))
            .and_then(|range| read_bytes::<4>(range, u64::from(*state.user.get(14)?) + 32))
            .map(u32::from_le_bytes);
        if let Some(slot) = palette_slot
            && let Some(reference) = save_palette(heap, request, slot)
        {
            let _ = writeln!(out, "~paint_palette_cpu {reference}");
        } else {
            let _ = writeln!(out, "~paint_palette_cpu unavailable slot={palette_slot:?}");
        }
        if let Some(reference) = save_palette_material(state, translated, request) {
            let _ = writeln!(out, "~paint_palette_material {reference}");
        } else {
            let _ = writeln!(out, "~paint_palette_material unavailable");
        }
    }
    match stage.shader.hash.as_str() {
        VEHICLE_34F92402 => vehicle_records(&mut out, state, translated, heap),
        VEHICLE_SHADER => vehicle_material_records(&mut out, state, translated, heap, true),
        TEXTURED_DEFERRED_SHADER => vehicle_material_records(&mut out, state, translated, heap, false),
        _ => {}
    }

    for window in translated.read_windows.iter().take(6) {
        if out.len() >= MAX_TEXT { break; }
        if let Some((slot, dword, start, end)) = window_now(window, state.roots_ref(false))
            && let Some((_, view)) = table_entry(state, slot, dword)
            && let Some(range) = buffer(&view)
        {
            let label = format!("read_window:s{slot}+{dword}");
            sample(&mut out, heap, &label, range, start, (end - start).min(32) as usize);
        }
    }
    for used in translated.used.iter().filter(|u| {
        u.root == RootType::Table && u.kind != super::ResourceType::Sampler
    }).take(16) {
        if out.len() >= MAX_TEXT { break; }
        let label = format!("static:s{}+{}:{:?}", used.slot, used.table_offset_dwords, used.kind);
        if let Some((handle, view)) = table_entry(state, used.slot, used.table_offset_dwords) {
            let bound = translated.host.user_data.iter().find(|word| {
                word.slot == used.slot && word.root == RootType::Table && word.dword == 0
            }).and_then(|word| state.user.get(word.index as usize))
              .and_then(|base| base.checked_add(used.table_offset_dwords.checked_mul(4)?))
              .map(|byte_offset| byte_offset / 32);
            let _ = writeln!(out, "\n~table {label} handle={handle:#x} host_bound_index={bound:?}");
            if let Some(index) = heap.index(handle) {
                describe_slot(&mut out, heap, &label, index);
            } else {
                let _ = writeln!(out, "~table_record {label} {}", view_state(Some(&view)));
            }
            if let Some(range) = buffer(&view).filter(|(_, len)| *len <= 2048) {
                sample(&mut out, heap, &label, range, 0, range.1.min(32) as usize);
            }
        } else {
            let _ = writeln!(out, "~table {label} unavailable");
        }
    }
    for field in translated.sampled_surfaces.iter().take(4) {
        if out.len() >= MAX_TEXT { break; }
        if let Some(index) = state.material_texture_index(field) {
            let label = format!("inferred_surface:s{}+{}:byte{}", field.table_slot, field.table_bytes / 4, field.word_bytes);
            describe_slot(&mut out, heap, &label, index);
        }
    }
    if out.len() > MAX_TEXT {
        let mut end = MAX_TEXT - "\n~truncated\n".len();
        while !out.is_char_boundary(end) { end -= 1; }
        out.truncate(end);
        out.push_str("\n~truncated\n");
    }
    out
}

/// A single immutable CPU palette snapshot per request and descriptor. Only
/// small, one-mip RGBA8 arrays are accepted for the byte-for-byte comparison.
fn save_palette(heap: &Heap, request: u64, slot: u32) -> Option<String> {
    let handle = heap.handle(slot)?;
    let key = descriptor::record_at(handle)?;
    let View::Placed(false, resource, view) = descriptor::reported_view(key)? else { return None };
    if resource[0] != 3 || resource[5] != 0 || resource[7] >> 16 != 1
        || !matches!(resource[8], 27..=29) || resource[12] & 0xf != 0
        || !matches!(view[0], 28 | 29) || view[1] != 5 || view[2] != 5768
        || view[4] != 0 || !matches!(view[5], 1 | u32::MAX) || view[8] != 0
    {
        return None;
    }
    let (width, height, first_layer) = (resource[4], resource[6], view[6]);
    let layers = (resource[7] & 0xffff).checked_sub(first_layer)?.min(view[7]);
    if !(1..=256).contains(&width) || !(1..=256).contains(&height) || !(1..=8).contains(&layers) {
        return None;
    }
    let pid = std::process::id();
    let file = format!("p{pid}-r{request}-palette-{slot}-{:08x}-{:08x}.bin", key[1], key[2]);
    save_snapshot(&file, || {
        // SAFETY: ResourceDesc has this fixed 56-byte title layout.
        let desc = unsafe { std::ptr::from_ref(&resource).cast::<crate::resource::ResourceDesc>().read_unaligned() };
        let texture = crate::resource::texture_layout(&desc)?;
        let bytes = usize::try_from(texture.size).ok()?.min(2 << 20);
        if bytes as u64 != texture.size { return None; }
        let plane = texture.planes.first()?;
        if plane.offset != 0 { return None; }
        let mut tiled = vec![0; bytes];
        let address = u64::from(view[10]) | u64::from(view[11]) << 32;
        {
            let _pin = crate::watch::title_memory_reading();
            if !crate::host::read_into(address as *const u8, &mut tiled) { return None; }
        }
        if descriptor::record_at(handle) != Some(key) { return None; }
        let row_bytes = width as usize * 4;
        let slice_bytes = row_bytes * height as usize;
        let mut linear = vec![0; slice_bytes * layers as usize];
        for (layer, output) in linear.chunks_exact_mut(slice_bytes).enumerate() {
            plane.layout.detile(&tiled, 0, first_layer + layer as u32, output, row_bytes, slice_bytes).ok()?;
        }
        Some(linear)
    })?;
    let format = view[0];
    Some(format!("slot={slot} width={width} height={height} first_layer={first_layer} layers={layers} format={format} file={file}"))
}

fn save_palette_material(state: &State, translated: &Translated, request: u64) -> Option<String> {
    let s8 = bound_table(translated, 8)?;
    let (address, len) = declared_buffer(state, translated, s8, 336)?;
    let record = bound_table(translated, 9)
        .and_then(|slot| {
            // The group base is one aligned dword at byte 1024. The resource's
            // descriptor-table offset can vary with the shader layout.
            let window = translated.read_windows.iter().find(|window| {
                window.slot == slot && window.base.is_none()
                    && window.lo == 1021 && window.hi == 1028
            })?;
            declared_buffer(state, translated, slot, window.table_offset_dwords)
        })
        .and_then(|range| read_bytes::<4>(range, 1024))
        .map(u32::from_le_bytes);
    // Each primitive selects one of 256 groups of three 76-byte d336 records.
    let window = record.map(|record| u64::from(record) * 3 * 76)
        .filter(|&start| start + 24 <= len);
    let (start, bytes) = match window {
        Some(start) => (start, (len - start).min(256 * 3 * 76)),
        // When the CPU base cannot be read, retain one bounded table snapshot.
        // The GPU receipt supplies the exact offsets to look up afterwards.
        None if len <= 32 << 20 => (0, len),
        None => return None,
    };
    if bytes < 24 { return None; }
    let pid = std::process::id();
    let file = format!("p{pid}-r{request}-palette-material-{address:x}-{start:x}-{bytes:x}.bin");
    save_snapshot(&file, || {
        let mut data = vec![0; bytes as usize];
        let _pin = crate::watch::title_memory_reading();
        crate::host::read_into(address.checked_add(start)? as *const u8, &mut data).then_some(data)
    })?;
    let base = record.map_or_else(|| "unavailable".into(), |index| index.to_string());
    Some(format!("start={start} bytes={bytes} file={file} cpu_base={base}"))
}

fn save_snapshot(file: &str, capture: impl FnOnce() -> Option<Vec<u8>>) -> Option<()> {
    let folder = crate::screenshot::material_directory()?;
    let path = folder.join(file);
    static SNAPSHOT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = SNAPSHOT.lock().ok()?;
    if !path.is_file() {
        let data = capture()?;
        std::fs::create_dir_all(folder).ok()?;
        let staging = path.with_extension("tmp");
        std::fs::write(&staging, data).ok()?;
        std::fs::rename(staging, path).ok()?;
    }
    Some(())
}

fn vehicle_records(out: &mut String, state: &State, translated: &Translated, heap: &Heap) {
    let Some(s8) = bound_table(translated, 8) else {
        let _ = writeln!(out, "~variant34f92402 s8 table mapping unavailable");
        return;
    };
    let s14 = translated.host.user_data.iter().find(|u| u.index == 14 && u.root == RootType::Constants);
    if let Some(u) = s14
        && let Some(offset) = state.user.get(14)
        && let Some(range) = declared_buffer(state, translated, s8, 688)
    {
        let _ = writeln!(out, "~material_record s14={offset:#x} root={}+{} d688", u.slot, u.dword);
        sample(out, heap, "s14-material-d688", range, u64::from(*offset), 76);
    }
    if let Some(s9) = bound_table(translated, 9)
        && let Some((draw_start, draw_len)) = declared_buffer(state, translated, s9, 8)
        && draw_len >= 0x18
        && let Some(address) = draw_start.checked_add(0x14)
        && let Some(range) = declared_buffer(state, translated, s8, 712)
    {
        let mut bytes = [0u8; 4];
        if crate::host::read_into(address as *const u8, &mut bytes) {
            let s19 = u32::from_le_bytes(bytes);
            let _ = writeln!(out, "~draw_record s19={s19:#x} s9:s{s9}+8 record_offset=48*s19");
            if let Some(offset) = s19.checked_mul(48) {
                sample(out, heap, "s19-vehicle-d712", range, u64::from(offset), 48);
            }
        }
    }
}

fn vehicle_material_records(out: &mut String, state: &State, translated: &Translated, heap: &Heap, livery_off: bool) {
    let label = if livery_off { "livery_off" } else { "textured_deferred" };
    let Some(s8) = bound_table(translated, 8) else {
        let _ = writeln!(out, "~{label} s8 table mapping unavailable");
        return;
    };
    let material = translated.host.user_data.iter()
        .find(|word| word.index == 14 && word.root == RootType::Constants)
        .and_then(|word| {
            let offset = u64::from(*state.user.get(word.index as usize)?);
            let range = declared_buffer(state, translated, s8, 688)?;
            let bytes = read_bytes::<88>(range, offset)?;
            let _ = writeln!(out, "~{label}_material root={}+{} view_base={:#x} s14={offset:#x}", word.slot, word.dword, range.0);
            write_words(out, "s14-material-d688", &bytes);
            Some(bytes)
        });
    if material.is_none() {
        let _ = writeln!(out, "~{label}_material d688 CPU read unavailable");
    }

    palette_record(out, state, translated, s8, livery_off);

    if let Some(bytes) = material {
        // The original shader turns these fields into offsets in the s15 resource heap.
        // Translation uses the view heap directly. Different branches sample different fields.
        let offsets: &[usize] = if livery_off {
            &[0, 12, 16, 20, 32, 36, 40, 48, 52, 60, 68, 72, 76, 84]
        } else {
            &[0, 48, 52, 68]
        };
        for &offset in offsets {
            let Some(index) = dword_at(&bytes, offset) else { continue };
            let label = format!("{label}_candidate_d688+{offset:#x}");
            if heap.handle(index).is_some() {
                describe_slot(out, heap, &label, index);
            } else {
                let _ = writeln!(out, "~candidate {label} slot={index} outside title heap");
            }
        }
    }
}

fn palette_record(out: &mut String, state: &State, translated: &Translated, s8: u8, livery_off: bool) {
    let (label, selector, flags, palette) = if livery_off {
        ("livery_off", "s84", "s72", "s89")
    } else {
        ("textured_deferred", "s78", "draw_flags", "s79")
    };
    let draw_index = bound_table(translated, 9)
        .and_then(|s9| declared_buffer(state, translated, s9, 16))
        .and_then(|range| read_bytes::<4>(range, 0x14))
        .map(u32::from_le_bytes);
    let draw_record = draw_index.and_then(|index| {
        let offset = u64::from(index.checked_mul(48)?);
        let range = declared_buffer(state, translated, s8, 712)?;
        let bytes = read_bytes::<48>(range, offset)?;
        let _ = writeln!(out, "~{label}_draw {selector}={index:#x} s9+d16+0x14 d712_offset={offset:#x}");
        let record = if livery_off { "s84-draw-d712" } else { "s78-draw-d712" };
        write_words(out, record, &bytes);
        Some(bytes)
    });
    let Some(bytes) = draw_record else {
        let _ = writeln!(out, "~{label}_draw d712 CPU read unavailable {selector}={draw_index:#x?}");
        return;
    };
    let (Some(word12), Some(word36)) = (dword_at(&bytes, 12), dword_at(&bytes, 36)) else { return };
    let palette_index = word36 >> 16;
    let palette_offset = u64::from(palette_index) * 0x62c;
    let _ = writeln!(out, "~{label}_palette {palette}={palette_index:#x} {flags}={:#x} d640_offset={palette_offset:#x}", word12 >> 16);
    if !livery_off {
        return;
    }
    let Some(range) = declared_buffer(state, translated, s8, 640) else {
        let _ = writeln!(out, "~livery_off_palette d640 view unavailable");
        return;
    };

    // Each range is a conditional load at a fixed displacement from s89 * 0x62c.
    for (offset, count, role) in [
        (0x1e4, 1, "uv_scale_factor"),
        (0x3bc, 1, "uv_scale_factor"),
        (0x2c, 2, "paint_color_adjustment"),
        (0x4c, 2, "paint_color_adjustment"),
        (0x68, 1, "paint_blend"),
        (0x6c, 4, "paint_blend"),
        (0x84, 1, "paint_blend"),
        (0x88, 4, "paint_blend"),
        (0xa0, 5, "paint_blend"),
    ] {
        let _ = write!(out, "~livery_off_palette d640+{offset:#x} {role} raw=");
        for word in 0..count {
            let address = palette_offset + offset + word * 4;
            let value = read_bytes::<4>(range, address).map(u32::from_le_bytes);
            let _ = write!(out, " {value:08x?}");
        }
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "~livery_off_palette d368 palette selection index comes from a pixel VGPR");
}

fn write_words(out: &mut String, label: &str, bytes: &[u8]) {
    let _ = write!(out, "~record {label} bytes={}: ", bytes.len());
    for word in bytes.chunks_exact(4) {
        if let Ok(word) = <[u8; 4]>::try_from(word) {
            let _ = write!(out, "{:08x} ", u32::from_le_bytes(word));
        }
    }
    let _ = writeln!(out);
}

fn dword_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?))
}

fn read_bytes<const N: usize>((start, length): (u64, u64), offset: u64) -> Option<[u8; N]> {
    if offset.checked_add(N as u64)? > length {
        return None;
    }
    let address = start.checked_add(offset)?;
    let mut bytes = [0; N];
    crate::host::read_into(address as *const u8, &mut bytes).then_some(bytes)
}

fn bound_table(translated: &Translated, index: u32) -> Option<u8> {
    translated.host.user_data.iter().find(|word| {
        word.index == index && word.root == RootType::Table && word.dword == 0
    }).map(|word| word.slot)
}

fn declared_buffer(state: &State, translated: &Translated, slot: u8, dword: u32) -> Option<(u64, u64)> {
    let declared = translated.used.iter().any(|entry| {
        entry.root == RootType::Table && entry.slot == slot && entry.table_offset_dwords == dword
    });
    if !declared {
        return None;
    }
    let (_, view) = table_entry(state, slot, dword)?;
    buffer(&view)
}

fn table_entry(state: &State, slot: u8, dword: u32) -> Option<(u64, View)> {
    let Root::Table(base) = state.roots_ref(false).get(usize::from(slot))? else { return None };
    let handle = base.checked_add(u64::from(dword) * 4)?;
    state.heap_of(handle)?;
    Some((handle, descriptor::view(handle)?))
}

fn buffer(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Constant(address, length) => Some((*address, u64::from(*length))),
        other => descriptor::host::buffer_range(other),
    }
}

fn sample(out: &mut String, heap: &Heap, label: &str, (start, length): (u64, u64), offset: u64, size: usize) {
    if offset.checked_add(size as u64).is_some_and(|end| end <= length)
        && let Some(address) = start.checked_add(offset)
    {
        State::slot_words(out, heap, label, address, size);
    } else {
        let _ = writeln!(out, "~record_bounds {label} offset={offset:#x} size={size} view_len={length}");
    }
}

fn describe_slot(out: &mut String, heap: &Heap, label: &str, index: u32) {
    let Some(handle) = heap.handle(index) else { return };
    let key = descriptor::record_at(handle).map(|[_, view, generation]| [view, generation]);
    let matches = heap.host().map(|host| host.texture_slot_made_from(index, handle));
    let _ = write!(out, "{}", State::slot_line(heap, label, 0, index));
    let _ = writeln!(out, " title_record={key:08x?} current_host_matches_title={matches:?}");
}
