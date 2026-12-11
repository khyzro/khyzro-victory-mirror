//! Opt-in settings shared by the facade pixel probe and its readback.

use std::cell::Cell;
use std::sync::OnceLock;

pub const SLOT: u8 = 251;
pub const RECORDS: u32 = 1024;
pub const WORDS: u32 = 28;
pub const HEADER_BYTES: u32 = 16;
pub const VEHICLE_SHADER: &str = "19acd330dacc8f32";
pub const TEXTURED_DEFERRED_SHADER: &str = "11f05e25425baf60";
pub const VEHICLE_RECORDS: u32 = 4096;
pub const VEHICLE_SIDE: u32 = 48;
const VEHICLE_ID: u32 = 6;
const TEXTURED_DEFERRED_ID: u32 = 7;
// (ID, container hash, group-base load, pairs of palette sample and d336 load PCs).
// Each pair follows the row and array layer consumed by that sample.
const PALETTE_SHADERS: &[(u32, &str, usize, &[(usize, usize)])] = &[
    (VEHICLE_ID, VEHICLE_SHADER, 0xebc, &[(0x2358, 0x22e0), (0x247c, 0x2408), (0x262c, 0x25f4)]),
    (TEXTURED_DEFERRED_ID, TEXTURED_DEFERRED_SHADER, 0xef8, &[(0x3008, 0x2f90), (0x312c, 0x30b8), (0x32d8, 0x327c), (0x4004, 0x3fc4)]),
    (8, "2af15279e972b948", 0xf64, &[(0x2740, 0x26c8), (0x2864, 0x27f8), (0x2a20, 0x29e8)]),
    (9, "b3d05023ed08e15e", 0x10b4, &[(0x28a0, 0x2830), (0x29c8, 0x2958), (0x2b74, 0x2b38)]),
    (10, "81f23cdc52f59a69", 0x10b4, &[(0x28a0, 0x2830), (0x29c8, 0x2958), (0x2b74, 0x2b38)]),
    (11, "99bdcd7c5640452d", 0xea4, &[(0x2204, 0x2194), (0x2308, 0x22a0), (0x2444, 0x23fc)]),
    (12, "4b3d2c8f7a15e7a1", 0xea4, &[(0x2c58, 0x2be0), (0x2d7c, 0x2d10), (0x2f34, 0x2ed4), (0x3c54, 0x3c18)]),
    (13, "74d016634e50b80e", 0xf6c, &[(0x32a0, 0x3230), (0x33d4, 0x3368), (0x358c, 0x352c), (0x42b0, 0x4270)]),
    (14, "fb93cb23cbe58dc0", 0xef8, &[(0x3250, 0x31d8), (0x3370, 0x3308), (0x352c, 0x34cc), (0x4254, 0x4214)]),
    (15, "3b8e20bfbc47af72", 0xf64, &[(0x2990, 0x2920), (0x2ac4, 0x2a58), (0x2c80, 0x2c48)]),
    (16, "44aeccea80e1b363", 0xdcc, &[(0x24e4, 0x2478), (0x25dc, 0x2588), (0x2718, 0x26e0)]),
    (17, "3225bca27ebe64b1", 0xef0, &[(0x279c, 0x272c), (0x28a0, 0x2838), (0x2a10, 0x29a0)]),
    (18, "c762a22dcea57436", 0xf64, &[(0x2fac, 0x2f3c), (0x30c0, 0x3040), (0x322c, 0x31d0), (0x3a20, 0x3990)]),
    (19, "12b5b5f4f31edfe6", 0xd98, &[(0x2850, 0x27e8), (0x294c, 0x28f0), (0x2a88, 0x2a58), (0x2e5c, 0x2e14)]),
    (20, "012a82c089afd62f", 0xea4, &[(0x2b20, 0x2ac0), (0x2c24, 0x2bc8), (0x2d98, 0x2d3c), (0x3534, 0x34f0)]),
    (21, "212379c7f4ae453f", 0xdcc, &[(0x22b4, 0x2244), (0x23b8, 0x2350), (0x24e0, 0x24a8)]),
    (22, "34e0f5531559039d", 0xef0, &[(0x256c, 0x24fc), (0x2670, 0x2608), (0x27e0, 0x2770)]),
    (23, "0cd6a505c8415dd0", 0x108c, &[(0x2af8, 0x2a88), (0x2c00, 0x2b98), (0x2d34, 0x2cf8)]),
    (24, "04c0b3793d255541", 0x1074, &[(0x2250, 0x21e0), (0x2358, 0x22f0)]),
];

// Confirmed field-0 RGB in the earlier native same-fragment log. The
// field-0 access at 8e9b3db8a3eeba51:0x294 only reads alpha.
const SAMPLES: [(&str, usize, u8); 3] = [
    ("43e24028d4a1faef", 0x46c, 7),
    ("b0e293b1b8fa5a77", 0x504, 7),
    ("3711fdad456538a1", 0x47c, 15),
];
const DEFAULT_RECT: &str = "252,160,311,281;916,154,1015,247;692,552,709,569";
const FOLIAGE_SHADER: &str = "6539386abadf88c7";
const FOLIAGE_ID: u32 = 5;

pub struct Settings {
    pub rects: Vec<[u32; 4]>,
    pub stride: u32,
    pub mip0: bool,
    pub force0: Option<Vec<u32>>,
    all_material_samples: bool,
    color_terms: bool,
    color_layers: bool,
    foliage_samples: bool,
    pub mesh_lookups: bool,
    pub vehicle: bool,
    cache: String,
}

pub fn settings() -> Option<&'static Settings> {
    static SETTINGS: OnceLock<Option<Settings>> = OnceLock::new();
    SETTINGS
        .get_or_init(|| {
            let vehicle = victory_core::env::var_os("VICTORY_VEHICLE_COLOR_SAMPLES").is_some_and(|v| v == "1");
            if vehicle {
                return Some(Settings {
                    rects: Vec::new(), stride: 16, mip0: false, force0: None,
                    all_material_samples: false, color_terms: false, color_layers: false,
                    foliage_samples: false, mesh_lookups: false, vehicle,
                    cache: "f9-vehicle-palette-v5".into(),
                });
            }
            victory_core::env::var_os("VICTORY_FACADE_LOD").filter(|v| !v.is_empty() && v != "0")?;
            let bounds = victory_core::env::var("VICTORY_FACADE_LOD_RECT")
                .unwrap_or_else(|_| DEFAULT_RECT.to_owned());
            let rects: Vec<[u32; 4]> = bounds
                .split(';')
                .map(|rect| {
                    let parts: Vec<u32> = rect
                        .split(',')
                        .map(|v| v.trim().parse().ok())
                        .collect::<Option<_>>()?;
                    let xy: [u32; 4] = parts.try_into().ok()?;
                    (xy[0] < xy[2] && xy[1] < xy[3] && xy[2] <= 1280 && xy[3] <= 720).then_some(xy)
                })
                .collect::<Option<_>>()?;
            if rects.is_empty() || rects.len() > 3 {
                return None;
            }
            let stride = victory_core::env::var("VICTORY_FACADE_LOD_STRIDE")
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(16);
            if !stride.is_power_of_two() || stride > 64 {
                return None;
            }
            let mip0 = !victory_core::env::var_os("VICTORY_FACADE_LOD_MIP0").is_some_and(|v| v == "0");
            let force0 = if victory_core::env::var_os("VICTORY_FACADE_LOD_FORCE0").is_some_and(|v| v == "1")
            {
                let slots = victory_core::env::var("VICTORY_FACADE_LOD_FORCE0_SLOTS").unwrap_or_default();
                let slots: Vec<u32> = slots
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.parse().ok())
                    .collect::<Option<_>>()?;
                if slots.len() > 16 {
                    return None;
                }
                Some(slots)
            } else {
                None
            };
            let all_material_samples = force0.is_none() && victory_core::env::var_os("VICTORY_MATERIAL_SAMPLES").is_some_and(|v| v == "1");
            let color_terms = force0.is_none() && victory_core::env::var_os("VICTORY_MATERIAL_TERMS").is_some_and(|v| v == "1");
            let color_layers = color_terms && victory_core::env::var_os("VICTORY_MATERIAL_LAYERS").is_some_and(|v| v == "1");
            let foliage_samples = force0.is_none() && victory_core::env::var_os("VICTORY_FOLIAGE_SAMPLES").is_some_and(|v| v == "1");
            let mut cache = format!("facade-lod-v3:{rects:?}:{stride}:{mip0}:{force0:?}");
            if all_material_samples { cache.push_str(":all-material-rgba"); }
            if color_terms { cache.push_str(":export-factors"); }
            if color_layers { cache.push_str(":color-layers-vertex"); }
            if foliage_samples { cache.push_str(":foliage-rgba"); }
            let mesh_lookups = victory_core::env::var_os("VICTORY_MESH_PALETTE_LOOKUPS").is_some_and(|v| v == "1");
            if mesh_lookups { cache.push_str(":mesh-palette-lookups-v1"); }
            Some(Settings {
                rects,
                stride,
                mip0,
                force0,
                all_material_samples,
                color_terms,
                color_layers,
                foliage_samples,
                mesh_lookups,
                vehicle,
                cache,
            })
        })
        .as_ref()
}

fn vehicle_id(hash: &str) -> Option<u32> {
    let hash = hash.get(..16)?;
    PALETTE_SHADERS.iter().find_map(|&(id, shader, _, _)| (shader == hash).then_some(id))
}

pub fn vehicle_probe_enabled(hash: &str) -> bool {
    vehicle_id(hash).is_some() && settings().is_some_and(|config| config.vehicle)
}

pub fn vehicle_palette_shader(hash: &str) -> bool {
    vehicle_id(hash).is_some()
}

pub(super) fn vehicle_palette_site(pc: usize) -> Option<(u32, &'static Settings)> {
    let id = SHADER_ID.get()?;
    let &(_, _, _, pairs) = PALETTE_SHADERS.get(id.checked_sub(VEHICLE_ID)? as usize)?;
    pairs.iter().any(|&(sample, _)| sample == pc).then_some((id, settings()?))
}

pub(super) fn vehicle_palette_word_site(pc: usize) -> Option<(u32, &'static Settings)> {
    let id = SHADER_ID.get()?;
    let &(_, _, _, pairs) = PALETTE_SHADERS.get(id.checked_sub(VEHICLE_ID)? as usize)?;
    pairs.iter().any(|&(_, load)| load == pc).then_some((id, settings()?))
}

pub(super) fn vehicle_palette_base_site(pc: usize) -> Option<(u32, &'static Settings)> {
    let id = SHADER_ID.get()?;
    let &(_, _, base_load, _) = PALETTE_SHADERS.get(id.checked_sub(VEHICLE_ID)? as usize)?;
    (pc == base_load).then_some((id, settings()?))
}

fn shader_id(container: &[u8]) -> Option<u32> {
    let config = settings()?;
    let hash = blake3::hash(container).to_hex();
    if config.vehicle {
        return vehicle_id(hash.as_str());
    }
    if config.foliage_samples {
        return hash.as_str().starts_with(FOLIAGE_SHADER).then_some(FOLIAGE_ID);
    }
    if config.mesh_lookups && hash.as_str().starts_with("ea2eadde55090b27") { return Some(4); }
    SAMPLES
        .iter()
        .position(|(h, _, _)| hash.as_str().starts_with(h))
        .map(|i| i as u32 + 1)
}

pub fn cache_settings(container: &[u8]) -> Option<&'static str> {
    match shader_id(container)? {
        TEXTURED_DEFERRED_ID => Some("f9-textured-deferred-color-v2"),
        _ => Some(&settings()?.cache),
    }
}

thread_local! { static SHADER_ID: Cell<Option<u32>> = const { Cell::new(None) }; }

pub struct Selection(Option<u32>);

pub fn enter(container: &[u8]) -> Selection {
    Selection(SHADER_ID.replace(shader_id(container)))
}

impl Drop for Selection {
    fn drop(&mut self) {
        SHADER_ID.set(self.0);
    }
}

pub(super) fn selected(pc: usize, dmask: u8) -> Option<(u32, &'static Settings)> {
    let id = SHADER_ID.get()?;
    if id == VEHICLE_ID {
        return matches!((pc, dmask), (0x244, 3) | (0x370, 8) | (0x378, 7) | (0x380 | 0x19b8, 15))
            .then_some((id, settings()?));
    }
    if id == TEXTURED_DEFERRED_ID {
        // Offsets are from the container program's entry, including its prologue.
        return matches!((pc, dmask),
            (0x228, 3) | (0x240, 8) | (0x274, 7) |
            (0x284 | 0x1a04 | 0x1d34 | 0x1f00 | 0x2250, 15)
        ).then_some((id, settings()?));
    }
    if id > TEXTURED_DEFERRED_ID {
        return None;
    }
    if id == FOLIAGE_ID {
        return (dmask != 0).then_some((id, settings()?));
    }
    let &(hash, expected_pc, expected_mask) = SAMPLES.get((id - 1) as usize)?;
    let config = settings()?;
    let selected = pc == expected_pc && dmask == expected_mask;
    let other_sample = config.all_material_samples && hash == "3711fdad456538a1" && dmask != 0;
    (selected || other_sample).then_some((id, config))
}

pub fn shader_name(id: u32) -> Option<&'static str> {
    if id >= VEHICLE_ID {
        return PALETTE_SHADERS.get((id - VEHICLE_ID) as usize).map(|row| row.1);
    }
    if id == FOLIAGE_ID { return Some(FOLIAGE_SHADER); }
    if id == 4 { return Some("ea2eadde55090b27"); }
    SAMPLES
        .get(id.checked_sub(1)? as usize)
        .map(|sample| sample.0)
}

pub(super) fn mesh_lookup(pc: usize) -> bool {
    matches!(pc, 0x88c | 0x8a4) && SHADER_ID.get() == Some(4)
}

pub(super) fn color_term(pc: usize) -> Option<(u32, &'static Settings)> {
    if let Some(selected) = vehicle_term(pc) { return Some(selected); }
    let export = matches!(pc, 0x1a7c | 0x1a88 | 0x1a8c);
    let layer = matches!(pc, 0x548 | 0x558 | 0x550 | 0x560 | 0x570 | 0x568 |
        0x600 | 0x608 | 0x610 | 0x10cc | 0x10dc | 0x10e0 | 0x1448 | 0x144c | 0x1450);
    if !(export || layer) { return None; }
    let id = SHADER_ID.get()?;
    let config = settings()?;
    (config.color_terms && (export || config.color_layers) && shader_name(id) == Some("3711fdad456538a1")).then_some((id, config))
}

pub(super) fn vehicle_term(pc: usize) -> Option<(u32, &'static Settings)> {
    // Mixed RGB into hue conversion, hue/saturation/value, final scale, dither add.
    let id = SHADER_ID.get()?;
    let matched = match id {
        VEHICLE_ID => matches!(pc,
            0x3594 | 0x35b0 | 0x37cc | 0x381c | 0x3834 | 0x5c74 | 0x5c78 | 0x5c7c |
            0x76e4 | 0x76f4 | 0x7704),
        TEXTURED_DEFERRED_ID => matches!(pc,
            0x4f10 | 0x4f30 | 0x514c | 0x519c | 0x51b4 | 0x51b8 | 0x51bc |
            0x7960 | 0x7994 | 0x7964 |
            0x98e8 | 0x98f8 | 0x9908),
        _ => false,
    };
    matched.then_some((id, settings()?))
}

pub(super) fn vehicle_scalar(pc: usize) -> Option<(u32, &'static Settings)> {
    // Vehicle selector at s1+16, s0+712 configuration, and s0+640 palette fields.
    let id = SHADER_ID.get()?;
    let matched = match id {
        VEHICLE_ID => matches!(pc, 0xcc | 0x18c | 0x204 | 0x7d0 | 0x7d8),
        TEXTURED_DEFERRED_ID => matches!(pc, 0xc4 | 0x16c | 0x2bc),
        _ => false,
    };
    matched.then_some((id, settings()?))
}
