//! Correlates block-compressed texture uploads with DirectStorage writes.

use std::{collections::HashSet, sync::{Mutex, OnceLock}};

use super::Staging;
use crate::object::This;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TEXTURE_STREAM_TRACE"))
}

/// Width, height, mip count and byte span of the resource under investigation.
fn focus() -> Option<[u64; 4]> {
    static FOCUS: OnceLock<Option<[u64; 4]>> = OnceLock::new();
    *FOCUS.get_or_init(|| {
        if !on() {
            return None;
        }
        let value = victory_core::env::var("VICTORY_TEXTURE_STREAM_FOCUS").ok()?;
        let mut parts = value.split(',').map(str::parse);
        let [width, height, mips, bytes] = std::array::from_fn(|_| parts.next());
        if parts.next().is_some() {
            return None;
        }
        Some([width?.ok()?, height?.ok()?, mips?.ok()?, bytes?.ok()?])
    })
}

pub(crate) fn focused() -> bool {
    focus().is_some()
}

/// Physical slices populated by the archive extent being followed.
static EXTENTS: Mutex<Vec<(usize, u64, usize)>> = Mutex::new(Vec::new());

pub fn watch_stream_extent(section: usize, offset: u64, bytes: usize) {
    if !focused() {
        return;
    }
    let mut extents = EXTENTS.lock().unwrap_or_else(|e| e.into_inner());
    let range = (section, offset, bytes);
    if !extents.contains(&range) {
        extents.push(range);
    }
}

pub(crate) fn watched_views() -> Vec<(u64, u64)> {
    let extents = EXTENTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut ranges = Vec::new();
    for (section, offset, bytes) in extents {
        ranges.extend(crate::inplace::views_of_section(section, offset, bytes).into_iter()
            .map(|(start, bytes)| (start as u64, (start + bytes) as u64)));
    }
    ranges
}

fn candidate(staging: &Staging) -> bool {
    let desc = &staging.layout.desc;
    on() && staging.first == 0 && desc.block == 4
        && (64 << 10..=4 << 20).contains(&staging.read)
        && focus().is_none_or(|shape| shape == [desc.width.into(), desc.height.into(), desc.mips.into(), staging.read as u64])
}

/// Require a complete, non-overlapping cover by the watched file writes.
pub(super) fn watched_texture(staging: &Staging) -> bool {
    if !focused() || !candidate(staging) {
        return false;
    }
    let extents = EXTENTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (at, bytes) = staging.memory();
    let end = at + bytes;
    let mut address = at;
    while address < end {
        let Some((section, offset)) = crate::inplace::geometry_location(address) else { return false; };
        let page_bytes = (0x10000 - (address & 0xffff)).min(end - address);
        let limit = offset + page_bytes as u64;
        let mut covered = offset;
        while covered < limit {
            let mut ending = extents.iter().filter_map(|&(file, start, bytes)| {
                let end = start + bytes as u64;
                (file == section && start <= covered && covered < end).then_some(end)
            });
            let Some(next) = ending.next() else { return false; };
            if ending.next().is_some() {
                return false;
            }
            covered = next.min(limit);
        }
        address += page_bytes;
    }
    true
}

/// Records a fully mapped view at the first detile of this host copy.
pub(super) fn source(staging: &Staging, prepared_us: u64) {
    if !candidate(staging) { return; }
    static LOGGED: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
    let mut logged = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
    let logged = logged.get_or_insert_with(HashSet::new);
    if logged.contains(&staging.serial) { return; }

    let (at, bytes) = staging.memory();
    let mut ranges: Vec<(usize, u64, usize)> = Vec::new();
    let mut done = 0;
    while done < bytes {
        let address = at + done;
        let len = (0x10000 - (address & 0xffff)).min(bytes - done);
        let Some((section, offset)) = crate::inplace::geometry_location(address) else { return; };
        if let Some((file, base, count)) = ranges.last_mut()
            && *file == section && *base + *count as u64 == offset
        {
            *count += len;
        } else {
            ranges.push((section, offset, len));
        }
        done += len;
    }
    logged.insert(staging.serial);
    let spans = ranges.iter().map(|(section, offset, len)| format!("{section:x}:{offset:x}:{len}"))
        .collect::<Vec<_>>().join(",");
    let desc = &staging.layout.desc;
    tracing::info!(target: "victory_gpu::host", frame = crate::frame::current(), serial = staging.serial,
        address = format_args!("{at:x}"), bytes, width = desc.width, height = desc.height, mips = desc.mips,
        prepared_us, %spans, clock_ms = crate::host::now_ms(),
        mapped_ms = crate::inplace::texture_mapped_at(at, bytes).unwrap_or(u64::MAX), "texture stream source");
}

pub(super) fn record(resource: This, staging: &Staging) -> bool {
    if !candidate(staging) { return false; }
    static RECORDED: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
    if !RECORDED.lock().unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashSet::new).insert(staging.serial)
    {
        return false;
    }
    tracing::info!(target: "victory_gpu::host", frame = crate::frame::current(), serial = staging.serial,
        resource = format_args!("{:x}", resource as usize),
        copies = staging.footprints.len(), "texture stream copy recorded");
    true
}
