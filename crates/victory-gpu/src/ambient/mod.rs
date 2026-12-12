//! Complete no-RT stand-in system for every ray-traced indirect-lighting,
//! reflection, volumetric, and ray-query pass when BVH building is off
//! (`!crate::pipeline::builder_runs()`).
//!
//! Architecture:
//! - [`hlsl_core`]: `RS` compute shaders shared with the offline frame
//!   replayer (`ambient_pipelines` / `reflect_pipelines`): radiance cell capture
//!   (`keep`/`mean`), 3D placement (`place`), 160x90 1st-order directional SH
//!   (`gather`), sky-band & sky-probe sampling (`sky_bands`/`sky_local`/
//!   `sample_probe`), and replayer-compatible `raise`/`mirror`/`bound_alpha`/
//!   `clear_air`.
//! - [`hlsl_ext`]: `RS_EXT` live-gameplay stand-ins using reverse-engineered
//!   engine buffers directly:
//!   1. **Exact per-pixel `IS_INTERIOR` mask**: Scene Stencil `(0, 464)` bit 3
//!      (`0x08`, `DEFERRED_MATERIAL_INTERIOR`) cached into the sign bit of the
//!      640x360 linear depth buffer in `extra` (`cache_depth`) so every pass in
//!      the frame distinguishes indoor vs outdoor pixels cleanly, even when
//!      looking straight through large patio doors or storefront windows.
//!   2. **Source-level `CS_ScreenProbe_RayMiss` stand-in** (`Role::ProbeRayMiss`):
//!      replaces missed rays on interior probes with directional room bounce
//!      and clamps sun-disk fireflies BEFORE `Inject`/`Prefilter`/`Upscale`/
//!      `TemporalResolve`.
//!   3. **Full-res Diffuse + Rough-Specular GI** (`Role::Resolve`, `raise_ext`):
//!      uses exact GBuffer world normals `(1, 16)` (12+12-bit octahedral),
//!      exact current-frame stencil `(0, 464)`, 3x3 cross firefly suppression,
//!      2-ring multi-radius contact+corner horizon AO, warm/neutral low-light
//!      multi-bounce fill, and simultaneous rough-specular GI cleanup in
//!      `(1, 160)`/`(1, 168)`.
//!   4. **Reflections** (`Role::RayMiss` + `Role::Reflect` for Opaque, Glass
//!      including `CS_TemporalResolveAlpha`, and Water): preserves SSR hits
//!      while clamping interior missed rays without being bypassed by windows.
//!   5. **Volumetrics & Air** (`Role::Alpha`, `Role::Air`): interior-gated 3D
//!      froxel and air-inscattering clamps (fixing glowing blue fish tanks,
//!      cooler glass, and indoor haze while leaving outdoor sky/godrays intact).
//!   6. **Secondary views, local lights, lasers, particles**: `CS_ApplyProbeIrradiance`,
//!      `CS_ShadowTileBalanceRTCost` (with `LIGHTFLAG_INTERIOR_ONLY` /
//!      `LIGHTFLAG_EXTERIOR_ONLY` filtering), `CS_LaserLightShadowRaytracing`,
//!      and `CS_CollisionRaytraced`.

mod hlsl_core;
mod hlsl_ext;
mod hlsl_half;

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};
use hlsl_core::SOURCE;
use hlsl_ext::SOURCE_EXT;

/// Which kind of reflections a resolve writes: opaque surfaces, glass/alpha,
/// or water. Each has its own live toggle (`VICTORY_REFLECT_STANDIN`,
/// `VICTORY_REFLECT_GLASS`, `VICTORY_REFLECT_WATER`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReflectTarget {
    Opaque,
    Glass,
    Water,
}

/// Which reflection resolve ran: the output slots it may write and the depth
/// SRV it reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ReflectKind {
    pub target: ReflectTarget,
    pub slots: [(u8, u32); 2],
    pub depth: (u8, u32),
}

/// Which part of the indirect lighting a compute program plays.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// Captures the light visible surfaces send out (`CS_CacheScreenSpaceRadiance`).
    Radiance,
    /// Evaluates missed ScreenProbe GI rays (`CS_ScreenProbe_RayMiss`): cleans
    /// interior sky-blue leaks and sun-disk fireflies at the source before
    /// `Inject`/`Prefilter`/`Upscale`/`TemporalResolve`.
    ProbeRayMiss,
    /// Resolves the screen probes' diffuse + rough-specular GI over time
    /// (`CS_ScreenProbes_TemporalResolve*`; `cb`: checkerboard `_CB` variant).
    Resolve { cb: bool },
    /// Accumulates what the air scatters (`CS_AccumulateLocalLightInscatteringVolume`).
    Air,
    /// Spatially filters the alpha light froxels (`CS_SpatialFilterAlpha`,
    /// 32x16x64 R11G11B10F read by glass, fish tanks, smoke, particles, haze).
    Alpha,
    /// Samples the title's sky probe cube (`CS_RayMiss`, `SKY_PROBE` at
    /// `(0, 832)`) and bounds missed reflection rays in-place at half-res
    /// `(1, 104)` before spatial/temporal denoising.
    RayMiss,
    /// Resolves reflections over time (opaque, glass, or water).
    Reflect(ReflectKind),
    /// Secondary views where screen probes do not run (`CS_ApplyProbeIrradiance`:
    /// pause menu, wardrobe, mirrors).
    Secondary,
    /// Captures nearby off-screen local lights from the title's uploaded light
    /// list (`CS_ShadowTileBalanceRTCost`).
    Lights,
    /// Depth-buffer ray march for laser sights (`CS_LaserLightShadowRaytracing`).
    Laser,
    /// Depth-buffer collision stand-in for GPU particles (`CS_CollisionRaytraced`).
    Particle,
}

impl Role {
    pub(crate) const fn is_reflect(self) -> bool {
        matches!(self, Self::Reflect(_))
    }

    /// Where the title's 288-byte view constants SRV sits in the compute table
    /// for roles that reconstruct view-space positions from depth.
    pub(crate) const fn view_slot(self) -> Option<(u8, u32)> {
        match self {
            Self::Resolve { .. } => Some(VIEW_RESOLVE),
            Self::ProbeRayMiss => Some(VIEW_PROBE_RAYMISS),
            Self::Reflect(_) => Some(VIEW_REFLECT),
            Self::RayMiss => Some(VIEW_RAYMISS),
            Self::Secondary => Some(VIEW_SECONDARY),
            Self::Lights => Some(VIEW_LIGHTS),
            Self::Radiance | Self::Air | Self::Alpha | Self::Laser | Self::Particle => None,
        }
    }
}

/// The program's part in this, by its name in the container.
pub fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve_CB") {
        Some(Role::Resolve { cb: true })
    } else if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve { cb: false })
    } else if has(b"CS_ScreenProbe_RayMiss") {
        Some(Role::ProbeRayMiss)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has(b"CS_SpatialFilterAlpha") {
        Some(Role::Alpha)
    } else if has(b"CS_RayMiss") && !has(b"CS_RayMiss_Volumetrics") {
        Some(Role::RayMiss)
    } else if has(b"CS_ApplyProbeIrradiance") {
        Some(Role::Secondary)
    } else if has(b"CS_ShadowTileBalanceRTCost") {
        Some(Role::Lights)
    } else if has(b"CS_LaserLightShadowRaytracing") {
        Some(Role::Laser)
    } else if has(b"CS_CollisionRaytraced") {
        Some(Role::Particle)
    } else if has(b"CS_TemporalResolve2_Opaque") {
        Some(Role::Reflect(ReflectKind { target: ReflectTarget::Opaque, slots: REFLECTED, depth: REFLECT_DEPTH }))
    } else if has(b"CS_TemporalResolve1_Opaque") {
        Some(Role::Reflect(ReflectKind { target: ReflectTarget::Opaque, slots: REFLECTED_1, depth: REFLECT_DEPTH }))
    } else if has(b"CS_TemporalResolveOpaque") {
        Some(Role::Reflect(ReflectKind { target: ReflectTarget::Opaque, slots: REFLECTED_PLAIN, depth: REFLECT_DEPTH }))
    } else if has(b"CS_TemporalResolve1_Alpha") {
        Some(Role::Reflect(ReflectKind { target: ReflectTarget::Glass, slots: REFLECTED_1, depth: REFLECT_DEPTH }))
    } else if has(b"CS_TemporalResolveAlpha") {
        Some(Role::Reflect(ReflectKind {
            target: ReflectTarget::Glass,
            slots: REFLECTED_ALPHA_PLAIN,
            depth: REFLECT_DEPTH,
        }))
    } else if has(b"CS_TemporalResolve2_Water") {
        Some(Role::Reflect(ReflectKind { target: ReflectTarget::Water, slots: REFLECTED, depth: WATER_DEPTH }))
    } else if has(b"CS_TemporalResolve1_Water") {
        Some(Role::Reflect(ReflectKind { target: ReflectTarget::Water, slots: REFLECTED_1, depth: WATER_DEPTH }))
    } else if has(b"CS_TemporalResolveWater") {
        Some(Role::Reflect(ReflectKind { target: ReflectTarget::Water, slots: REFLECTED_WATER_PLAIN, depth: WATER_DEPTH }))
    } else {
        None
    }
}

/// Primary diffuse GI UAV output of `CS_ScreenProbes_TemporalResolve*` (`R32_UINT` R9G9B9E5).
pub(crate) const LIGHT: (u8, u32) = (1, 176);
/// Diffuse GI UAV output of checkerboard `_CB` resolve variants.
pub(crate) const LIGHT_CB: (u8, u32) = (1, 184);
/// Rough-surface specular GI UAV output of `CS_ScreenProbes_TemporalResolve*`
/// (`u35`, `R32_UINT` R9G9B9E5) — written for medium/rough surfaces not
/// overwritten by smooth `sr_tracing` reflections.
pub(crate) const ROUGH_SPEC: (u8, u32) = (1, 160);
pub(crate) const ROUGH_SPEC_CB: (u8, u32) = (1, 168);
/// Current-frame pre-temporal diffuse probe radiance SRV (`R9G9B9E5`, `t365`).
pub(crate) const RAW_LIGHT: (u8, u32) = (1, 120);
pub(crate) const RAW_LIGHT_CB: (u8, u32) = (1, 128);
/// Scene Depth SRV (`R32_FLOAT`, `t59`) in `CS_ScreenProbes_TemporalResolve*`.
pub const DEPTH: (u8, u32) = (0, 688);
/// Scene Stencil SRV (`X32_TYPELESS_G8X24_UINT`, `t213`, bit 3 `0x08` = `IS_INTERIOR`).
pub(crate) const STENCIL: (u8, u32) = (0, 464);
/// GBuffer World Normal SRV (`t397`, 12+12-bit octahedral packed in RGB8 unorm).
pub(crate) const GBUF_NORMAL: (u8, u32) = (1, 16);
/// Visible-surface radiance UAV of `CS_CacheScreenSpaceRadiance`.
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// 3D air inscattering UAV of `CS_AccumulateLocalLightInscatteringVolume`.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// 3D alpha/glass/haze froxel UAV of `CS_SpatialFilterAlpha`.
pub(crate) const ALPHA: (u8, u32) = (1, 24);
/// Reflection resolve UAV output slots (`R32_UINT` R9G9B9E5).
pub(crate) const REFLECTED: [(u8, u32); 2] = [(1, 128), (1, 144)];
pub(crate) const REFLECTED_1: [(u8, u32); 2] = [(1, 136), (1, 152)];
pub(crate) const REFLECTED_PLAIN: [(u8, u32); 2] = [(1, 120), (1, 136)];
pub(crate) const REFLECTED_ALPHA_PLAIN: [(u8, u32); 2] = [(1, 80), (1, 88)];
pub(crate) const REFLECTED_WATER_PLAIN: [(u8, u32); 2] = [(1, 80), (1, 88)];
pub const REFLECT_DEPTH: (u8, u32) = (0, 752);
pub(crate) const WATER_DEPTH: (u8, u32) = (1, 32);
/// Sky probe cube SRV (`R9G9B9E5`, 6 slices) in `CS_RayMiss`.
pub const SKY_PROBE: (u8, u32) = (0, 832);
/// 288-byte view constants SRVs in table 1.
pub(crate) const VIEW_RESOLVE: (u8, u32) = (1, 0);
pub(crate) const VIEW_PROBE_RAYMISS: (u8, u32) = (1, 72);
pub(crate) const VIEW_REFLECT: (u8, u32) = (1, 8);
pub(crate) const VIEW_RAYMISS: (u8, u32) = (1, 64);
pub(crate) const VIEW_SECONDARY: (u8, u32) = (1, 16);
pub(crate) const VIEW_LIGHTS: (u8, u32) = (1, 32);
/// `CS_ScreenProbe_RayMiss` bindings:
/// - `PROBE_HEADERS`: 12 B probe structs (`px | py<<13`, `linear_z`, `normal`) at `(1, 96)`
/// - `PROBE_RAYDIRS`: 13+13-bit octahedral ray directions (`Buffer<uint>`) at `(0, 56)`
/// - `PROBE_RAY_DIST`: ray hit distances (`RWBuffer<float>`) at `(1, 104)`
/// - `PROBE_RAY_RAD`: ray radiance (`RWBuffer<uint>`, R9G9B9E5) at `(1, 112)`
pub(crate) const PROBE_HEADERS: (u8, u32) = (1, 96);
pub(crate) const PROBE_RAYDIRS: (u8, u32) = (0, 56);
pub(crate) const PROBE_RAY_DIST: (u8, u32) = (1, 104);
pub(crate) const PROBE_RAY_RAD: (u8, u32) = (1, 112);
/// `CS_RayMiss` half-resolution reflection buffers (`1280x720`).
pub(crate) const RAYMISS_META: (u8, u32) = (1, 88);
pub(crate) const RAYMISS_DEPTH: (u8, u32) = (1, 96);
pub(crate) const RAYMISS_OUT: (u8, u32) = (1, 104);
/// `CS_ApplyProbeIrradiance` (secondary views) UAV outputs.
pub(crate) const SECONDARY_U32: (u8, u32) = (1, 32);
pub(crate) const SECONDARY_F32: (u8, u32) = (1, 24);
/// `CS_ShadowTileBalanceRTCost` local light buffers.
pub(crate) const LIGHT_LIST: (u8, u32) = (0, 88);
pub(crate) const LIGHT_COLORS: (u8, u32) = (0, 104);
/// `CS_LaserLightShadowRaytracing` bindings.
pub(crate) const LASER_LIST: (u8, u32) = (0, 40);
pub(crate) const LASER_MASK: (u8, u32) = (1, 0);
pub(crate) const LASER_OUT: (u8, u32) = (1, 16);
/// `CS_CollisionRaytraced` bindings.
pub(crate) const PARTICLE_COUNTS: (u8, u32) = (1, 16);
pub(crate) const PARTICLE_EMITTERS: (u8, u32) = (1, 40);
pub(crate) const PARTICLE_STATE: (u8, u32) = (1, 80);
/// Fallback `[near, tan_y]` when camera constants cannot be read.
pub(crate) const FALLBACK_CAMERA: [f32; 2] = [0.1, 0.45];

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct CameraFrame {
    pos: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    forward: [f32; 3],
    tan_x: f32,
    tan_y: f32,
    near: f32,
    far: f32,
}

#[cfg(test)]
fn camera_frame_from_view(bytes: &[u8]) -> Option<CameraFrame> {
    if bytes.len() < 224 {
        return None;
    }
    let _ = camera_from_view(bytes)?;
    let w = |i: usize| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    let tan_x = w(0);
    let tan_y = w(1);
    let near = w(13);
    let far = w(14);
    let norm = |v: [f32; 3]| -> Option<[f32; 3]> {
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        (len.is_finite() && len > 1e-4).then(|| [v[0] / len, v[1] / len, v[2] / len])
    };
    let right = norm([w(4) / tan_x, w(7) / tan_x, w(10) / tan_x])?;
    let up = norm([w(5) / tan_y, w(8) / tan_y, w(11) / tan_y])?;
    let forward = norm([w(6), w(9), w(12)])?;
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let p = |base: usize| ([w(base), w(base + 1), w(base + 2)], w(base + 3));
    let (n0, d0) = p(40);
    let (n1, d1) = p(44);
    let (n2, d2) = p(48);
    let (n3, d3) = p(52);
    let c12 = cross(n1, n2);
    let c20 = cross(n2, n0);
    let c01 = cross(n0, n1);
    let det = dot(n0, c12);
    if !det.is_finite() || det.abs() < 1e-6 {
        return None;
    }
    let pos = [
        (-d0 * c12[0] - d1 * c20[0] - d2 * c01[0]) / det,
        (-d0 * c12[1] - d1 * c20[1] - d2 * c01[1]) / det,
        (-d0 * c12[2] - d1 * c20[2] - d2 * c01[2]) / det,
    ];
    if !pos.into_iter().all(f32::is_finite) || (dot(n3, pos) + d3).abs() > 0.05 {
        return None;
    }
    Some(CameraFrame { pos, right, up, forward, tan_x, tan_y, near, far })
}

/// Extracts `[near, tan_y]` from the title's 288-byte view constants buffer.
pub(crate) fn camera_from_view(bytes: &[u8]) -> Option<[f32; 2]> {
    if bytes.len() < 60 {
        return None;
    }
    let word = |i: usize| -> Option<f32> { Some(f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().ok()?)) };
    let tan_x = word(0)?;
    let tan_y = word(1)?;
    let proj_a = word(2)?;
    let near = word(13)?;
    let far = word(14)?;
    if ![tan_x, tan_y, proj_a, near, far].into_iter().all(f32::is_finite) {
        return None;
    }
    if !(0.01..10.0).contains(&tan_x) || !(0.01..10.0).contains(&tan_y) {
        return None;
    }
    if !(1e-4..100.0).contains(&near) || far <= near * 2.0 || far >= 1e7 {
        return None;
    }
    let expected_a = -near * far / (far - near);
    if (proj_a - expected_a).abs() > 0.01 * near {
        return None;
    }
    Some([near, tan_y])
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| parse(&victory_core::env::var("VICTORY_AMBIENT").unwrap_or_default()))
}

/// Whether the stand-in is on: set, and the title's rays find nothing.
pub(crate) fn on() -> bool {
    set() != Set::Off && !crate::pipeline::builder_runs()
}

/// Native1440p60 quality experiment. It reduces the stand-in's own work and
/// keeps the title's GI dispatches and their texture writes in place.
fn native60_gi_fast() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        crate::switch::on("VICTORY_NATIVE60_GI_FAST")
            && victory_core::env::var("VICTORY_RT_PRESET").is_ok_and(|v| v.trim().eq_ignore_ascii_case("nort-native60"))
    })
}

fn native60_ao_rotate() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        crate::switch::on("VICTORY_NATIVE60_AO_ROTATE")
            && victory_core::env::var("VICTORY_RT_PRESET").is_ok_and(|v| v.trim().eq_ignore_ascii_case("nort-native60"))
    })
}

fn native60_ao_six() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        victory_core::env::var("VICTORY_NATIVE60_AO_TAPS").is_ok_and(|v| v.trim() == "6")
            && victory_core::env::var("VICTORY_RT_PRESET").is_ok_and(|v| v.trim().eq_ignore_ascii_case("nort-native60"))
    })
}

fn native60_gi_tile_cache() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        crate::switch::on("VICTORY_NATIVE60_GI_TILE_CACHE")
            && !crate::memory::rt_enabled()
            && victory_core::env::var("VICTORY_RT_PRESET").is_ok_and(|v| v.trim().eq_ignore_ascii_case("nort-native60"))
    })
}

fn native60_ambient_r9_fast() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        crate::switch::on("VICTORY_NATIVE60_AMBIENT_R9_FAST")
            && !crate::memory::rt_enabled()
            && victory_core::env::var("VICTORY_RT_PRESET").is_ok_and(|v| v.trim().eq_ignore_ascii_case("nort-native60"))
    })
}

fn native60_caustics_lite() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !crate::memory::rt_enabled()
            && victory_core::env::var("VICTORY_RT_PRESET").is_ok_and(|v| v.trim().eq_ignore_ascii_case("nort-native60"))
            && victory_core::env::var_os("VICTORY_NATIVE60_CAUSTICS_LITE").map_or_else(
                || native60_ambient_bypass() == Native60AmbientBypass::ExteriorLite,
                |value| value != "0",
            )
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Native60AmbientBypass {
    Off,
    WholeResolve,
    InteriorOnly,
    ExteriorLite,
}

fn native60_ambient_bypass() -> Native60AmbientBypass {
    static MODE: OnceLock<Native60AmbientBypass> = OnceLock::new();
    *MODE.get_or_init(|| {
        let requested = victory_core::env::var("VICTORY_NATIVE60_AMBIENT_BYPASS");
        let mode = match requested.as_ref().map(|value| value.trim()) {
            Ok("1") => Native60AmbientBypass::WholeResolve,
            Ok("interior") => Native60AmbientBypass::InteriorOnly,
            Ok("exterior-lite") => Native60AmbientBypass::ExteriorLite,
            Err(std::env::VarError::NotPresent) if victory_core::config::native_1440p60_defaults() => {
                // Restore sky and bounce lighting on dark outdoor surfaces using
                // the four-tap exterior AO path and the existing indoor resolve.
                Native60AmbientBypass::ExteriorLite
            }
            _ => return Native60AmbientBypass::Off,
        };
        if crate::memory::rt_enabled()
            || !victory_core::env::var("VICTORY_RT_PRESET").is_ok_and(|v| v.trim().eq_ignore_ascii_case("nort-native60"))
        {
            return Native60AmbientBypass::Off;
        }
        mode
    })
}

// The resolve passes the coefficient in thousandths above the three existing
// G-buffer flags in extra_u. Nonzero strengths share the same PSO.
fn exterior_sky_fill() -> Option<u32> {
    victory_core::env::var("VICTORY_NATIVE60_EXTERIOR_SKY_FILL")
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| (0.0..=0.18).contains(value))
        .map(|value| (value * 1000.0).round() as u32)
}

fn native60_ambient_half() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        crate::switch::on("VICTORY_NATIVE60_AMBIENT_HALF")
            && !crate::memory::rt_enabled()
            && !crate::host::native_q2()
            && victory_core::env::var("VICTORY_RT_PRESET").is_ok_and(|v| v.trim().eq_ignore_ascii_case("nort-native60"))
    })
}

const FAST_RAISE: &str = "RAISE_EXT\n#define NATIVE60_CHEAP_AO";
const AO_SIX_DEFINE: &str = "\n#define NATIVE60_AO_SIX";
const AO_ROTATE_DEFINE: &str = "\n#define NATIVE60_AO_ROTATE";

const REFLECT_DEFAULT: f32 = 1.0;

fn reflect_parse(set: Option<&str>) -> f32 {
    match set.map(str::trim) {
        None | Some("") => REFLECT_DEFAULT,
        Some("on") => 1.0,
        Some(v) => v.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0),
    }
}

pub(crate) fn reflect_at_start() -> f32 {
    reflect_parse(victory_core::env::var("VICTORY_REFLECT_STANDIN").ok().as_deref())
}

fn reflect_level() -> f32 {
    if matches!(set(), Set::Estimate(_)) { crate::live::REFLECT_LEVEL.get().max(0.0) } else { 0.0 }
}

pub(crate) fn glass_reflect_at_start() -> f32 {
    reflect_parse(victory_core::env::var("VICTORY_REFLECT_GLASS").ok().as_deref())
}

pub(crate) fn water_reflect_at_start() -> f32 {
    reflect_parse(victory_core::env::var("VICTORY_REFLECT_WATER").ok().as_deref())
}

fn glass_reflect_level() -> f32 {
    if matches!(set(), Set::Estimate(_)) { crate::live::REFLECT_GLASS.get().max(0.0) } else { 0.0 }
}

fn water_reflect_level() -> f32 {
    if matches!(set(), Set::Estimate(_)) { crate::live::REFLECT_WATER.get().max(0.0) } else { 0.0 }
}

pub(crate) fn raymiss_reflect_at_start() -> f32 {
    reflect_parse(victory_core::env::var("VICTORY_REFLECT_RAYMISS").ok().as_deref())
}

fn raymiss_reflect_level() -> f32 {
    if matches!(set(), Set::Estimate(_)) { crate::live::REFLECT_RAYMISS.get().max(0.0) } else { 0.0 }
}

pub(crate) fn secondary_at_start() -> f32 {
    reflect_parse(victory_core::env::var("VICTORY_AMBIENT_SECONDARY").ok().as_deref())
}

fn secondary_level() -> f32 {
    crate::live::AMBIENT_SECONDARY.get().max(0.0)
}

pub(crate) fn lights_at_start() -> f32 {
    reflect_parse(victory_core::env::var("VICTORY_AMBIENT_LIGHTS").ok().as_deref())
}

fn lights_level() -> f32 {
    if matches!(set(), Set::Estimate(_)) { crate::live::AMBIENT_LIGHTS.get().max(0.0) } else { 0.0 }
}

fn laser_depth_on() -> bool {
    crate::live::LASER_DEPTH.get()
}

fn particle_depth_on() -> bool {
    crate::live::PARTICLE_DEPTH.get()
}

const ALPHA_DEFAULT: f32 = 2.0;

pub(crate) fn alpha_at_start() -> f32 {
    alpha_parse(victory_core::env::var("VICTORY_AMBIENT_ALPHA").ok().as_deref())
}

fn alpha_parse(set: Option<&str>) -> f32 {
    match set.map(str::trim) {
        None | Some("") | Some("on") => ALPHA_DEFAULT,
        Some("0") | Some("off") => 0.0,
        Some(v) => v.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0),
    }
}

fn alpha_limit() -> f32 {
    if matches!(set(), Set::Estimate(_)) { crate::live::AMBIENT_ALPHA.get().max(0.0) } else { 0.0 }
}

/// Default interior-gated upper-bound multiple for air inscattering when
/// `VICTORY_AMBIENT_AIR` is not set (`0` or `off` disables it).
const AIR_DEFAULT: f32 = 2.5;

pub(crate) fn air_at_start() -> f32 {
    air_parse(victory_core::env::var("VICTORY_AMBIENT_AIR").ok().as_deref())
}

fn air_parse(set: Option<&str>) -> f32 {
    match set.map(str::trim) {
        None | Some("") | Some("on") => AIR_DEFAULT,
        Some("0") | Some("off") => 0.0,
        Some(v) => v.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0),
    }
}

pub(crate) fn level_at_start() -> f32 {
    match set() {
        Set::Off => 0.0,
        Set::Estimate(level) | Set::Constant(level) => level,
    }
}

mod live {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F6, VK_F7, VK_F8, VK_F9};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    use crate::live::{AMBIENT_LEVEL, AMBIENT_SHADED, AMBIENT_STRENGTH};

    static LOOKED: AtomicU64 = AtomicU64::new(0);
    static DOWN: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];

    fn keys() -> bool {
        crate::toggled!("VICTORY_AMBIENT_KEYS")
    }

    pub(super) fn level() -> f32 {
        if keys() {
            poll();
        }
        AMBIENT_LEVEL.get()
    }

    pub(super) fn strength() -> f32 {
        if AMBIENT_SHADED.get() { AMBIENT_STRENGTH.get() } else { 0.0 }
    }

    fn poll() {
        let now = crate::host::coarse_ms();
        let last = LOOKED.load(Relaxed);
        if now < last + 50 || LOOKED.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
            return;
        }
        let mut process = 0;
        // SAFETY: plain queries; room for the answer.
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
        let focused = process == std::process::id() && !crate::overlay::captured();
        for (i, key) in [VK_F6, VK_F7, VK_F8, VK_F9].into_iter().enumerate() {
            // SAFETY: a plain query.
            let down = unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
            if DOWN[i].swap(down, Relaxed) || !down || !focused {
                continue;
            }
            let level = AMBIENT_LEVEL.get();
            match i {
                0 | 1 => {
                    let step = if i == 0 { -0.1 } else { 0.1 };
                    let to = ((level + step) * 10.0).round().clamp(0.0, 30.0) / 10.0;
                    AMBIENT_LEVEL.store(to);
                    tracing::info!(level = to, "ambient: the stand-in's level (F6 lower, F7 higher)");
                }
                2 => {
                    let shaded = !AMBIENT_SHADED.get();
                    AMBIENT_SHADED.store(shaded);
                    tracing::info!(creases_shaded = shaded, "ambient: the creases' shade (F8)");
                }
                _ => {
                    reset();
                    tracing::info!(level = AMBIENT_LEVEL.get(), "ambient: back to what the run started with (F9)");
                }
            }
        }
    }

    pub(crate) fn reset() {
        use crate::live::{
            AMBIENT_AIR, AMBIENT_ALPHA, AMBIENT_CAMERA, AMBIENT_JUMP, AMBIENT_LIGHTS, AMBIENT_LOCAL_GATE,
            AMBIENT_RADIUS, AMBIENT_SECONDARY, AMBIENT_SETTLE_MS, AMBIENT_WINDOW_AIR, LASER_DEPTH, PARTICLE_DEPTH,
        };
        use crate::live::{
            REFLECT_GLASS, REFLECT_LEAST, REFLECT_LEVEL, REFLECT_MOST, REFLECT_RAYMISS, REFLECT_SKYLIT, REFLECT_WATER,
        };
        AMBIENT_LEVEL.store(AMBIENT_LEVEL.start());
        AMBIENT_SHADED.store(AMBIENT_SHADED.start());
        AMBIENT_CAMERA.store(AMBIENT_CAMERA.start());
        AMBIENT_LOCAL_GATE.store(AMBIENT_LOCAL_GATE.start());
        AMBIENT_WINDOW_AIR.store(AMBIENT_WINDOW_AIR.start());
        REFLECT_SKYLIT.store(REFLECT_SKYLIT.start());
        LASER_DEPTH.store(LASER_DEPTH.start());
        PARTICLE_DEPTH.store(PARTICLE_DEPTH.start());
        for v in [
            &AMBIENT_STRENGTH,
            &AMBIENT_RADIUS,
            &AMBIENT_AIR,
            &AMBIENT_ALPHA,
            &AMBIENT_LIGHTS,
            &AMBIENT_SECONDARY,
            &AMBIENT_SETTLE_MS,
            &AMBIENT_JUMP,
            &REFLECT_LEVEL,
            &REFLECT_GLASS,
            &REFLECT_WATER,
            &REFLECT_RAYMISS,
            &REFLECT_MOST,
            &REFLECT_LEAST,
        ] {
            v.store(v.start());
        }
    }
}

pub(crate) use live::reset;

fn air() -> f32 {
    crate::live::AMBIENT_AIR.get()
}

#[derive(Clone, Copy)]
struct Settle {
    ms: f32,
    jump: f32,
    fresh: f32,
}

fn settle() -> Option<Settle> {
    static FRESH: OnceLock<f32> = OnceLock::new();
    let fresh = *FRESH.get_or_init(|| {
        let set = victory_core::env::var("VICTORY_AMBIENT_SETTLE").unwrap_or_else(|_| "250,3".to_owned());
        let fresh = set.split(',').nth(2).and_then(|p| p.trim().parse::<f32>().ok());
        let fresh = fresh.filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0);
        tracing::info!(
            ms = crate::live::AMBIENT_SETTLE_MS.get(),
            jump = crate::live::AMBIENT_JUMP.get(),
            fresh,
            "the stand-in's mean of the light around settles by the clock (VICTORY_AMBIENT_SETTLE; 0 ms: by the frame)"
        );
        fresh
    });
    let ms = crate::live::AMBIENT_SETTLE_MS.get();
    let jump = crate::live::AMBIENT_JUMP.get().max(0.0);
    (ms > 0.0).then_some(Settle { ms, jump, fresh })
}

fn follow(role: Role) -> f32 {
    match settle() {
        Some(settle) if role == Role::Radiance => 1.0 - (-frame_ms(role) / settle.ms).exp(),
        _ => 0.04,
    }
}

fn frame_ms(role: Role) -> f32 {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(0);
    static DT: AtomicU32 = AtomicU32::new(0x4204_0000); // 33.0
    if role != Role::Radiance {
        return f32::from_bits(DT.load(Relaxed));
    }
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if ASKED.swap(now, Relaxed) == now {
        return f32::from_bits(DT.load(Relaxed));
    }
    let last = LAST.swap(now, Relaxed);
    let dt = match now.saturating_sub(last) {
        0 => 1.0,
        dt if last == 0 || dt > 1000 => 33.0,
        dt => dt as f32,
    };
    DT.store(dt.to_bits(), Relaxed);
    dt
}

fn shade() -> [f32; 2] {
    [live::strength(), crate::live::AMBIENT_RADIUS.get().max(0.01)]
}

const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;
pub const POINTS_GROUPS: [u32; 3] = [160u32.div_ceil(8), 90u32.div_ceil(8), 1];
pub const SKY_BYTES: u64 = (160 * 90 * 3 + 8) * 16;
const CACHED_W: u32 = 640;
const CACHED_H: u32 = 360;
const EXTRA_BYTES: u64 = 1152 + (CACHED_W as u64) * (CACHED_H as u64) * 4;
const HALF_AMBIENT_SIZE: [u32; 2] = [1280, 720];
const HALF_AMBIENT_STRIDE: u64 = 20;
const HALF_AMBIENT_BYTES: u64 =
    HALF_AMBIENT_SIZE[0] as u64 * HALF_AMBIENT_SIZE[1] as u64 * HALF_AMBIENT_STRIDE;
pub const CELLS_AT: u32 = CELLS as u32;

struct HalfAmbient {
    root: ID3D12RootSignature,
    sample: ID3D12PipelineState,
    apply: ID3D12PipelineState,
    scratch: ID3D12Resource,
    tiled: bool,
}

struct ExteriorResolve {
    pipeline: ID3D12PipelineState,
    sky_fill: u32,
    lite: bool,
}

struct Pass {
    root: ID3D12RootSignature,
    ext_root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    tally: ID3D12PipelineState,
    typical: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    sky_bands: ID3D12PipelineState,
    sky_local: ID3D12PipelineState,
    probe: ID3D12PipelineState,
    // Extended live-gameplay passes (`RS_EXT`)
    place_ext: ID3D12PipelineState,
    gather_ext: ID3D12PipelineState,
    raise_ext: ID3D12PipelineState,
    raise_ext_tile: Option<ID3D12PipelineState>,
    raise_ext_exterior: Option<ExteriorResolve>,
    raise_ext_interior_only: Option<ID3D12PipelineState>,
    half_ambient: Option<HalfAmbient>,
    probe_raymiss: ID3D12PipelineState,
    mirror_ext: ID3D12PipelineState,
    raymiss: ID3D12PipelineState,
    alpha_ext: ID3D12PipelineState,
    air_ext: ID3D12PipelineState,
    tally_raw: ID3D12PipelineState,
    secondary_u32: ID3D12PipelineState,
    secondary_f32: ID3D12PipelineState,
    secondary_f16: ID3D12PipelineState,
    lights: ID3D12PipelineState,
    add_lights: ID3D12PipelineState,
    cache_depth: ID3D12PipelineState,
    laser: ID3D12PipelineState,
    particle: ID3D12PipelineState,
    cells: ID3D12Resource,
    points: ID3D12Resource,
    stats: ID3D12Resource,
    skies: ID3D12Resource,
    extra: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn parse_ambient_filter(value: Option<&str>) -> u32 {
    let Some(s) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return 2;
    };
    if s.eq_ignore_ascii_case("off") {
        return 0;
    }
    match s.parse::<f32>() {
        Ok(v) if v.is_finite() && v >= 0.0 => {
            if v < 0.5 {
                0
            } else if v < 1.5 {
                1
            } else {
                2
            }
        }
        _ => 2,
    }
}

fn ambient_filter() -> u32 {
    static MODE: OnceLock<u32> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_ambient_filter(victory_core::env::var("VICTORY_AMBIENT_FILTER").ok().as_deref());
        tracing::info!(filter = mode, "probe colours taken as garbage (VICTORY_AMBIENT_FILTER)");
        mode
    })
}

fn ambient_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    code: &[u8],
) -> windows::core::Result<ID3D12PipelineState> {
    // SAFETY: the descriptor borrows a live root signature and shader.
    unsafe {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(std::ptr::read(root))),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        device.CreateComputePipelineState(&desc)
    }
}

fn pipelines_from<const N: usize>(
    device: &ID3D12Device,
    source: &str,
    parts: [(&str, windows::core::PCSTR); N],
) -> windows::core::Result<(ID3D12RootSignature, [ID3D12PipelineState; N])> {
    let filter = ambient_filter();
    let mut root: Option<ID3D12RootSignature> = None;
    let mut made = Vec::with_capacity(N);
    for (part, entry) in parts {
        let mut create = |defines| {
            let code = crate::host::compile(
                &format!("#define {defines}\n#define AMBIENT_FILTER {filter}\n{source}"),
                entry,
                s!("cs_5_1"),
            )?;
            if root.is_none() {
                // SAFETY: the root signature is inside the shader.
                root = Some(unsafe { device.CreateRootSignature(0, &code)? });
            }
            ambient_pipeline(device, root.as_ref().unwrap(), &code)
        };
        let pso: windows::core::Result<ID3D12PipelineState> = create(part);
        let without_rotate = part.strip_suffix(AO_ROTATE_DEFINE).unwrap_or(part);
        let ordinary = without_rotate.strip_suffix(AO_SIX_DEFINE).unwrap_or(without_rotate);
        let pso = match (pso, ordinary != part) {
            (Ok(pso), true) if without_rotate != ordinary => {
                tracing::info!(target: "victory::passes", rotated = part != without_rotate,
                    "Native1440p60 GI test: six ambient AO taps");
                pso
            }
            (Ok(pso), true) => {
                tracing::info!(target: "victory::passes", "Native1440p60 GI test: rotated ambient AO taps");
                pso
            }
            (Err(error), true) => {
                tracing::warn!(error = %error, "ambient AO candidate refused; using ordinary taps");
                create(ordinary)?
            }
            (pso, false) => pso?,
        };
        made.push(pso);
    }
    let root = root.ok_or_else(windows::core::Error::empty)?;
    let made: [ID3D12PipelineState; N] = made.try_into().map_err(|_| windows::core::Error::empty())?;
    Ok((root, made))
}

fn pipelines<const N: usize>(
    device: &ID3D12Device,
    parts: [(&str, windows::core::PCSTR); N],
) -> windows::core::Result<(ID3D12RootSignature, [ID3D12PipelineState; N])> {
    pipelines_from(device, SOURCE, parts)
}

/// Offline frame replayer reflection pipelines (`RS`).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub fn reflect_pipelines(
    device: &ID3D12Device,
) -> windows::core::Result<(ID3D12RootSignature, ID3D12PipelineState, ID3D12PipelineState)> {
    let (root, [sky, mirror]) = pipelines(device, [("SKY", s!("sky_share")), ("MIRROR", s!("mirror"))])?;
    Ok((root, sky, mirror))
}

/// Offline frame replayer diffuse pipelines (`RS`).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub fn ambient_pipelines(
    device: &ID3D12Device,
) -> windows::core::Result<(ID3D12RootSignature, [ID3D12PipelineState; 7])> {
    pipelines(device, [
        ("KEEP", s!("keep")),
        ("KEEP", s!("mean")),
        ("PLACE", s!("place")),
        ("GATHER", s!("gather")),
        ("TITLE", s!("tally")),
        ("TITLE", s!("typical")),
        ("RAISE", s!("raise")),
    ])
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub const TITLE_AT: usize = 192;
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub const SCALE_AT: usize = 200;
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub const PROBE_AT: usize = 208;

#[cfg(test)]
pub(crate) fn reflect_words(level: f32, most: f32, least: f32, size: [u32; 2]) -> [u32; 15] {
    reflect_words_gated(level, most, least, size, FALLBACK_CAMERA, 1.0, true, true)
}

#[allow(clippy::too_many_arguments)]
pub fn reflect_words_gated(
    level: f32,
    most: f32,
    least: f32,
    size: [u32; 2],
    camera: [f32; 2],
    outdoors: f32,
    skylit: bool,
    local_gate: bool,
) -> [u32; 15] {
    let mut words = [0u32; 15];
    let gate = if outdoors > 0.0 {
        0.0
    } else if outdoors == 0.0 {
        -1.0
    } else {
        -2.0
    };
    for (to, v) in words.iter_mut().zip([level, gate, 0.0, 1.0, camera[0], camera[1]]) {
        *to = v.to_bits();
    }
    words[6] = size[0];
    words[7] = size[1];
    words[9] = most.to_bits();
    words[10] = least.to_bits();
    words[11] = u32::from(local_gate);
    words[13] = if skylit { 1.0f32 } else { 0.0 }.to_bits();
    words
}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut raise_ext_define = if native60_gi_fast() { FAST_RAISE } else { "RAISE_EXT" }.to_owned();
    if native60_ao_six() {
        raise_ext_define.push_str(AO_SIX_DEFINE);
    }
    if native60_ao_rotate() {
        raise_ext_define.push_str(AO_ROTATE_DEFINE);
    }
    let (root, [keep, mean, place, gather, tally, typical, raise, sky_bands, sky_local, probe]) = pipelines(device, [
        ("KEEP", s!("keep")),
        ("KEEP", s!("mean")),
        ("PLACE", s!("place")),
        ("GATHER", s!("gather")),
        ("TITLE", s!("tally")),
        ("TITLE", s!("typical")),
        ("RAISE", s!("raise")),
        ("SKY", s!("sky_bands")),
        ("SKY", s!("sky_local")),
        ("SKY", s!("sample_probe")),
    ])?;
    let (
        ext_root,
        [
            place_ext,
            gather_ext,
            raise_ext,
            probe_raymiss,
            mirror_ext,
            raymiss,
            alpha_ext,
            air_ext,
            tally_raw,
            secondary_u32,
            secondary_f32,
            secondary_f16,
            lights,
            add_lights,
            cache_depth,
            laser,
            particle,
        ],
    ) = pipelines_from(device, SOURCE_EXT, [
        ("PLACE_EXT", s!("place_ext")),
        ("GATHER_EXT", s!("gather_ext")),
        (&raise_ext_define, s!("raise_ext")),
        ("PROBE_RAYMISS", s!("clean_probe_raymiss")),
        ("MIRROR_EXT", s!("mirror_ext")),
        ("RAYMISS", s!("bound_raymiss")),
        ("ALPHA_EXT", s!("bound_alpha_ext")),
        ("AIR_EXT", s!("clear_air_ext")),
        ("TALLY_RAW", s!("tally_raw")),
        ("SECONDARY_U32", s!("secondary_u32")),
        ("SECONDARY_F32", s!("secondary_f32")),
        ("SECONDARY_F16", s!("secondary_f16")),
        ("LIGHTS", s!("gather_lights")),
        ("ADD_LIGHTS", s!("add_lights")),
        ("CACHE_DEPTH", s!("cache_depth")),
        ("LASER", s!("march_laser")),
        ("PARTICLE", s!("collide_particles")),
    ])?;
    let raise_ext = if native60_ambient_r9_fast() {
        let filter = ambient_filter();
        match crate::host::compile(
            &format!("#define {raise_ext_define}\n#define NATIVE60_AMBIENT_R9_FAST\n#define AMBIENT_FILTER {filter}\n{SOURCE_EXT}"),
            s!("raise_ext"),
            s!("cs_5_1"),
        )
        .and_then(|code| ambient_pipeline(device, &ext_root, &code))
        {
            Ok(pso) => {
                tracing::info!(target: "victory::passes", "Native1440p60 full-resolution ambient R9 PSO ready");
                pso
            }
            Err(error) => {
                tracing::warn!(error = %error, "ambient R9 PSO refused; using ordinary resolve");
                raise_ext
            }
        }
    } else {
        raise_ext
    };
    let raise_ext_tile = if native60_gi_tile_cache() {
        let filter = ambient_filter();
        match crate::host::compile(
            &format!("#define {raise_ext_define}\n#define NATIVE60_GI_TILE_CACHE\n#define AMBIENT_FILTER {filter}\n{SOURCE_EXT}"),
            s!("raise_ext"),
            s!("cs_5_1"),
        )
        .and_then(|code| ambient_pipeline(device, &ext_root, &code))
        {
            Ok(pso) => {
                tracing::info!(target: "victory::passes", "Native1440p60 GI test: ambient probe tile PSO ready");
                Some(pso)
            }
            Err(error) => {
                tracing::warn!(error = %error, "ambient probe tile PSO refused; using ordinary resolve");
                None
            }
        }
    } else {
        None
    };
    let lite = native60_caustics_lite();
    let requested_fill = exterior_sky_fill();
    let native_sky_fill = lite && native60_ambient_bypass() == Native60AmbientBypass::ExteriorLite;
    let sky_fill = if native_sky_fill {
        requested_fill.unwrap_or(55)
    } else if !crate::memory::rt_enabled() && !victory_core::config::native_1440p60_defaults() {
        // Custom is opt-in and retains the regular exterior AO sampling.
        requested_fill.unwrap_or(0)
    } else {
        0
    };
    let raise_ext_exterior = if lite || sky_fill != 0 {
        let filter = ambient_filter();
        let lite_define = if lite { "\n#define NATIVE60_CAUSTICS_LITE" } else { "" };
        let fill_define = if native_sky_fill || sky_fill != 0 { "\n#define EXTERIOR_SKY_FILL" } else { "" };
        match crate::host::compile(
            &format!("#define {raise_ext_define}{lite_define}{fill_define}\n#define AMBIENT_FILTER {filter}\n{SOURCE_EXT}"),
            s!("raise_ext"),
            s!("cs_5_1"),
        )
        .and_then(|code| ambient_pipeline(device, &ext_root, &code))
        {
            Ok(pipeline) => {
                tracing::info!(target: "victory::passes", lite, "exterior ambient PSO ready");
                Some(ExteriorResolve { pipeline, sky_fill, lite })
            }
            Err(error) => {
                tracing::warn!(error = %error, "exterior AO PSO refused; using ordinary resolve");
                None
            }
        }
    } else {
        None
    };
    let raise_ext_interior_only = if native60_ambient_bypass() == Native60AmbientBypass::InteriorOnly {
        let filter = ambient_filter();
        crate::host::compile(
            &format!("#define {raise_ext_define}\n#define NATIVE60_AMBIENT_INTERIOR_ONLY\n#define AMBIENT_FILTER {filter}\n{SOURCE_EXT}"),
            s!("raise_ext"),
            s!("cs_5_1"),
        )
        .and_then(|code| ambient_pipeline(device, &ext_root, &code))
        .inspect_err(|error| {
            tracing::warn!(%error, "interior-only ambient PSO refused; using ordinary resolve");
        })
        .ok()
    } else {
        None
    };
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    let half_ambient = if native60_ambient_half() {
        let tiled = crate::switch::on("VICTORY_NATIVE60_AMBIENT_HALF_LDS");
        let define = if tiled {
            format!("{raise_ext_define}\n#define NATIVE60_AMBIENT_HALF_LDS")
        } else {
            raise_ext_define
        };
        let source = format!("{SOURCE_EXT}\n{}", hlsl_half::SOURCE_HALF_AMBIENT);
        pipelines_from(device, &source, [
            (&define, s!("sample_half_ambient")),
            (&define, s!("apply_half_ambient")),
        ])
        .and_then(|(root, [sample, apply])| {
            let scratch = made(HALF_AMBIENT_BYTES)?;
            Ok(HalfAmbient { root, sample, apply, scratch, tiled })
        })
        .inspect_err(|error| {
            tracing::warn!(%error, "half-resolution ambient refused; using full-resolution resolve");
        })
        .ok()
    } else {
        None
    };
    Ok(Pass {
        root,
        ext_root,
        keep,
        mean,
        place,
        gather,
        tally,
        typical,
        raise,
        sky_bands,
        sky_local,
        probe,
        place_ext,
        gather_ext,
        raise_ext,
        raise_ext_tile,
        raise_ext_exterior,
        raise_ext_interior_only,
        half_ambient,
        probe_raymiss,
        mirror_ext,
        raymiss,
        alpha_ext,
        air_ext,
        tally_raw,
        secondary_u32,
        secondary_f32,
        secondary_f16,
        lights,
        add_lights,
        cache_depth,
        laser,
        particle,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
        stats: made(256)?,
        skies: made(SKY_BYTES)?,
        extra: made(EXTRA_BYTES)?,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(bytes))
            .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
            .inspect(|_| {
                if native60_gi_fast() {
                    tracing::info!(target: "victory::passes", "Native1440p60 GI test: reduced ambient AO taps and native RayMiss output");
                }
            })
            .ok()
    })
    .as_ref()
}

pub(crate) fn probe_buffers() -> Option<(ID3D12Resource, ID3D12Resource)> {
    if !on() {
        return None;
    }
    pass().map(|p| (p.stats.clone(), p.cells.clone()))
}

fn uav_barrier(list: &crate::host::rec::Rec) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.barriers(&[barrier]) };
}

fn uav_barriers(list: &crate::host::rec::Rec, resources: &[&ID3D12Resource]) {
    let mut barriers: [D3D12_RESOURCE_BARRIER; 7] = std::array::from_fn(|_| D3D12_RESOURCE_BARRIER::default());
    if resources.len() > barriers.len() {
        uav_barrier(list);
        return;
    }
    for (barrier, &resource) in barriers.iter_mut().zip(resources) {
        *barrier = crate::host::rec::named_uav(resource);
    }
    // SAFETY: an open list; these resources are held by the list.
    unsafe { list.barriers(&barriers[..resources.len()]) };
}

static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Views passed from `draw.rs` for the bound title compute dispatch.
pub(crate) struct Views {
    /// Primary UAV (`u0`): output image or buffer the title's program wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// Primary SRV (`t0`): scene depth (or probe headers / light list / laser list / particle counts).
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// Auxiliary SRV 1 (`t1`): `RAW_LIGHT` / ray metadata / ray dirs / light colors / laser mask / particle emitters.
    pub(crate) aux0: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// Auxiliary SRV 2 (`t2`): title's 288-byte view constants buffer (`view288`).
    pub(crate) aux1: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// Scene Stencil SRV (`(0, 464)`, `X32_TYPELESS_G8X24_UINT`, bit 3 = `IS_INTERIOR`).
    pub(crate) stencil: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// GBuffer World Normal SRV (`(1, 16)`, 12+12-bit octahedral packed RGB8).
    pub(crate) normal: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// Secondary UAV (`u6`): Rough-Surface Specular GI (`(1, 160)`/`(1, 168)`) for `Resolve`,
    /// or hit-distance buffer (`(1, 104)`) for `ProbeRayMiss`.
    pub(crate) aux_uav: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// Output format (used by `Role::Secondary` to pick `u32` vs `f32` vs `f16` UAV).
    pub(crate) format: u32,
    /// Image dimensions (or `[ray_count, 1]` for `ProbeRayMiss`, `[groups_x, emitter_idx]` for `Particle`).
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// Title's sky probe cube SRV (`Role::RayMiss`).
    pub(crate) probe: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// `[near, tan_y]` read from the title's view constants buffer.
    pub(crate) camera: Option<[f32; 2]>,
}

pub(crate) fn helper_uav_tail() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let requested = victory_core::env::var_os("VICTORY_NATIVE60_HELPER_UAV_TAIL");
        let on = !crate::memory::rt_enabled()
            && requested.as_deref().map_or_else(
                || {
                    victory_core::config::native_1440p60_defaults()
                        && victory_core::env::var("VICTORY_RT_PRESET")
                            .is_ok_and(|preset| preset.trim().eq_ignore_ascii_case("nort-native60"))
                },
                |value| value != "0",
            );
        if on {
            let source = if requested.is_some() { "environment" } else { "profile" };
            let mode = if extended_helper_uav_tail() { 2 } else { 1 };
            tracing::info!(target: "victory::passes", source, mode, "helper UAV tail barrier narrowing enabled");
        }
        on
    })
}

pub(crate) fn extended_helper_uav_tail() -> bool {
    static EXTENDED: OnceLock<bool> = OnceLock::new();
    *EXTENDED.get_or_init(|| {
        victory_core::env::var_os("VICTORY_NATIVE60_HELPER_UAV_TAIL")
            .map_or_else(victory_core::config::native_1440p60_defaults, |value| value == "2")
    })
}

/// Runs the appropriate no-RT stand-in pass(es) immediately after the title's
/// compute dispatch of `role`.
pub fn after(
    list: &HostList,
    heap: Option<&crate::descriptor::host::HostHeap>,
    role: Role,
    views: &Views,
) -> bool {
    after_with_frozen_outputs(list, heap, role, views, [None, None])
}

pub(crate) fn after_with_frozen_outputs(
    list: &HostList,
    heap: Option<&crate::descriptor::host::HostHeap>,
    role: Role,
    views: &Views,
    frozen: [Option<&ID3D12Resource>; 2],
) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    let (level, constant) = match set() {
        Set::Off => return false,
        Set::Estimate(_) => (live::level(), 0.0f32),
        Set::Constant(_) => (0.0, live::level()),
    };
    let reflect = reflect_level();
    let glass = glass_reflect_level();
    let water = water_reflect_level();
    // CS_RayMiss has already initialized the title's output. This only
    // omits its optional in-place correction, leaving sky-cube sampling
    // and consumers of our shared probe state on their normal paths.
    let raymiss = if native60_gi_fast() { 0.0 } else { raymiss_reflect_level() };
    let alpha = alpha_limit();
    let air_lim = air();
    let secondary = secondary_level();
    let lights = lights_level();
    let laser_depth = laser_depth_on();
    let particle_depth = particle_depth_on();
    let any_extra = reflect > 0.0 || glass > 0.0 || water > 0.0 || raymiss > 0.0 || alpha > 0.0 || air_lim > 0.0;
    let lit = level > 0.0 || constant > 0.0;
    let need_depth_cache = laser_depth || particle_depth || lit || any_extra;

    let wanted = match role {
        Role::Reflect(k) => match k.target {
            ReflectTarget::Opaque => any_extra && GATHERED.load(Ordering::Relaxed),
            ReflectTarget::Glass => glass > 0.0 && GATHERED.load(Ordering::Relaxed) && SKY_READY.load(Ordering::Relaxed),
            ReflectTarget::Water => water > 0.0 && GATHERED.load(Ordering::Relaxed) && SKY_READY.load(Ordering::Relaxed),
        },
        Role::Radiance => lit || any_extra,
        Role::ProbeRayMiss => {
            lit && constant == 0.0
                && GATHERED.load(Ordering::Relaxed)
                && DEPTH_CACHED.load(Ordering::Relaxed)
                && views.aux0.is_some()
                && views.aux1.is_some()
                && views.aux_uav.is_some()
                && views.size[0] > 0
        }
        Role::Resolve { .. } => lit || any_extra || need_depth_cache,
        Role::Air => lit && constant == 0.0 && air_lim > 0.0 && GATHERED.load(Ordering::Relaxed),
        Role::Alpha => alpha > 0.0 && GATHERED.load(Ordering::Relaxed),
        Role::RayMiss => {
            (any_extra && views.probe.is_some())
                || (raymiss > 0.0
                    && GATHERED.load(Ordering::Relaxed)
                    && SKY_READY.load(Ordering::Relaxed)
                    && views.aux0.is_some()
                    && views.aux1.is_some()
                    && views.size[0] > 0
                    && views.size[1] > 0)
        }
        Role::Secondary => secondary > 0.0 && matches!(views.format, 42 | 26 | 10),
        Role::Lights => lights > 0.0 && views.aux0.is_some() && views.aux1.is_some(),
        Role::Laser => laser_depth && DEPTH_CACHED.load(Ordering::Relaxed) && views.aux0.is_some(),
        Role::Particle => particle_depth && DEPTH_CACHED.load(Ordering::Relaxed) && views.aux0.is_some(),
    };
    if !wanted {
        return false;
    }
    let kept = KEPT.load(Ordering::Relaxed);
    if !matches!(
        role,
        Role::Radiance
            | Role::ProbeRayMiss
            | Role::RayMiss
            | Role::Secondary
            | Role::Lights
            | Role::Laser
            | Role::Particle
            | Role::Resolve { .. }
    ) && constant == 0.0
        && !kept
    {
        return false;
    }
    if matches!(role, Role::Resolve { .. }) && constant == 0.0 && !kept && !need_depth_cache {
        return false;
    }
    if role.is_reflect() && views.size != GATHERED_SIZE.lock().map_or([0; 2], |s| *s) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(size = ?views.size, "no stand-in for the reflections: another size than the diffuse light's");
        });
        return false;
    }
    let camera = if crate::live::AMBIENT_CAMERA.get() {
        views.camera.unwrap_or(FALLBACK_CAMERA)
    } else {
        FALLBACK_CAMERA
    };
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 16 {
            *said += 1;
            tracing::info!(
                ?role,
                size = ?views.size,
                near = camera[0],
                tan_y = camera[1],
                level,
                constant,
                reflect,
                glass,
                water,
                raymiss,
                alpha,
                air = air_lim,
                secondary,
                lights,
                has_stencil = views.stencil.is_some(),
                has_normal = views.normal.is_some(),
                has_rough_spec = matches!(role, Role::Resolve { .. }) && views.aux_uav.is_some(),
                "a stand-in for the indirect light"
            );
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    list.keep(&pass.stats);
    list.keep(&pass.skies);
    list.keep(&pass.extra);
    let local_gate = crate::live::AMBIENT_LOCAL_GATE.get();
    let l = &list.list;
    let checked = |handle| {
        let resource = heap?.snapshot_resource(handle)?;
        // SAFETY: the snapshot belongs to this recording and holds the resource.
        let desc = unsafe { resource.GetDesc() };
        desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).then_some(resource)
    };
    let scoped_ambient = crate::toggled!("VICTORY_AMBIENT_UAV_SCOPE");
    let helper_uav_tail = scoped_ambient
        && !l.compute()
        && matches!(role, Role::Resolve { .. })
        && helper_uav_tail();
    let mapping = (helper_uav_tail && frozen.iter().any(Option::is_some))
        .then(crate::shadow::barrier_mapping_generation);
    let full_input_wait = mapping.and_then(|_| l.observe_full_uav(extended_helper_uav_tail()));
    let (image, auxiliary) = if scoped_ambient {
        (checked(views.image), views.aux_uav.and_then(checked))
    } else {
        (None, None)
    };
    if let Some(image) = &image {
        list.keep(image);
    }
    if let Some(auxiliary) = &auxiliary {
        list.keep(auxiliary);
    }
    // Internal root bindings belong only to the lighting helpers. A
    // guest output may move between host copies; use the actual snapshot
    // slot bound to this recording. Unowned title slots retain the drain.
    let all_internal = [&pass.cells, &pass.points, &pass.stats, &pass.skies, &pass.extra];
    let scoped_wait = |internal: &[&ID3D12Resource],
                       image: Option<&ID3D12Resource>,
                       auxiliary: Option<&ID3D12Resource>,
                       includes_auxiliary: bool| {
        let Some(image) = image.filter(|_| !includes_auxiliary || auxiliary.is_some()) else {
            return false;
        };
        let mut resources = [image; 7];
        let mut count = 1;
        if includes_auxiliary && let Some(aux) = auxiliary && aux != image {
            resources[count] = aux;
            count += 1;
        }
        for &resource in internal {
            if !resources[..count].contains(&resource) {
                resources[count] = resource;
                count += 1;
            }
        }
        uav_barriers(l, &resources[..count]);
        #[cfg(feature = "diagnostics")]
        crate::timeline::told("Ambient UAV wait: snapshot", count, 0);
        true
    };
    let wait = |internal: &[&ID3D12Resource], includes_auxiliary: bool| {
        if !scoped_ambient || !scoped_wait(internal, image.as_ref(), auxiliary.as_ref(), includes_auxiliary) {
            if let Some(wait) = &full_input_wait {
                wait.arm();
            }
            uav_barrier(l);
        }
    };
    let wait_after_helper = |includes_auxiliary: bool| {
        // Keep the original guest-to-helper wait. Only narrow a full tail
        // after that wait and the fixed host shaders, using exact output slots.
        let needs_full = image.is_none() || (includes_auxiliary && auxiliary.is_none());
        let input = full_input_wait.as_ref().and_then(|wait| wait.emitted());
        let same_mapping = mapping.is_some_and(|before| before == crate::shadow::barrier_mapping_generation());
        let scoped = needs_full && input.is_some() && same_mapping && {
            let checked = |resource: &&ID3D12Resource| {
                // SAFETY: the recording holds the resource from the queued copy.
                unsafe { resource.GetDesc() }.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
            };
            let (frozen_image, frozen_auxiliary) = (frozen[0].filter(checked), frozen[1].filter(checked));
            // The helper's private root UAVs include reads that must finish
            // before a later helper can write them.
            scoped_wait(
                &all_internal, image.as_ref().or(frozen_image), auxiliary.as_ref().or(frozen_auxiliary),
                includes_auxiliary,
            )
        };
        #[cfg(feature = "diagnostics")]
        if helper_uav_tail {
            use crate::host::rec::{FullUavOrder, HelperTail};
            let outcome = if scoped {
                match input {
                    Some(FullUavOrder::Legacy) => HelperTail::LegacyInput,
                    Some(FullUavOrder::MixedLegacy) => HelperTail::MixedLegacyInput,
                    Some(FullUavOrder::Enhanced) => HelperTail::EnhancedInput,
                    None => unreachable!("scoped tail requires an emitted input wait"),
                }
            } else if !needs_full {
                HelperTail::AlreadyScoped
            } else if mapping.is_none() || (image.is_none() && frozen[0].is_none())
                || (includes_auxiliary && auxiliary.is_none() && frozen[1].is_none())
            {
                HelperTail::NoOutputWitness
            } else if !same_mapping {
                HelperTail::MappingChanged
            } else if input.is_none() {
                HelperTail::NoFullInput
            } else {
                HelperTail::InvalidOutput
            };
            crate::host::rec::note_helper_uav_tail(outcome);
        }
        if scoped {
            static USED: std::sync::Once = std::sync::Once::new();
            USED.call_once(|| tracing::info!(target: "victory::passes",
                "Native1440p60 named helper UAV tail active"));
        } else {
            wait(&[], includes_auxiliary);
        }
    };

    // Bind `pass.ext_root` (`b0(16), t0, t1, t2, u0, u6, u1..u5`).
    let bind_ext_root = |root: &ID3D12RootSignature,
                    words: &[u32; 16],
                    t0: D3D12_GPU_DESCRIPTOR_HANDLE,
                    t1: D3D12_GPU_DESCRIPTOR_HANDLE,
                    t2: D3D12_GPU_DESCRIPTOR_HANDLE,
                    u0: D3D12_GPU_DESCRIPTOR_HANDLE,
                    u6: D3D12_GPU_DESCRIPTOR_HANDLE| unsafe {
        let s = l.quiet();
        s.SetComputeRootSignature(root);
        s.SetComputeRoot32BitConstants(0, 16, words.as_ptr().cast(), 0);
        s.SetComputeRootDescriptorTable(1, t0);
        s.SetComputeRootDescriptorTable(2, t1);
        s.SetComputeRootDescriptorTable(3, t2);
        s.SetComputeRootDescriptorTable(4, u0);
        s.SetComputeRootDescriptorTable(5, u6);
        s.SetComputeRootUnorderedAccessView(6, pass.cells.GetGPUVirtualAddress());
        s.SetComputeRootUnorderedAccessView(7, pass.points.GetGPUVirtualAddress());
        s.SetComputeRootUnorderedAccessView(8, pass.stats.GetGPUVirtualAddress());
        s.SetComputeRootUnorderedAccessView(9, pass.skies.GetGPUVirtualAddress());
        s.SetComputeRootUnorderedAccessView(10, pass.extra.GetGPUVirtualAddress());
    };
    let bind_ext = |words: &[u32; 16], t0, t1, t2, u0, u6| {
        bind_ext_root(&pass.ext_root, words, t0, t1, t2, u0, u6);
    };
    let dispatch = |pso: &ID3D12PipelineState, x, y, z| unsafe {
        l.quiet().SetPipelineState(pso);
        l.compute_commands().Dispatch(x, y, z);
    };

    // SAFETY: an open list with the title's view heap set; internal buffers
    // are kept alive via `list.keep`.
    unsafe {
        match role {
            Role::ProbeRayMiss => {
                let screen = GATHERED_SIZE.lock().map_or([2560, 1440], |s| *s);
                if screen[0] == 0 || screen[1] == 0 {
                    return false;
                }
                let ray_count = views.size[0];
                let mut words = [0u32; 16];
                words[0] = level.to_bits();
                words[4] = camera[0].to_bits();
                words[5] = camera[1].to_bits();
                words[6] = screen[0];
                words[7] = screen[1];
                words[15] = ray_count;
                wait(&all_internal, true);
                bind_ext(
                    &words,
                    views.depth,
                    views.aux0.unwrap(),
                    views.aux1.unwrap(),
                    views.image,
                    views.aux_uav.unwrap(),
                );
                dispatch(&pass.probe_raymiss, ray_count.div_ceil(64), 1, 1);
                wait_after_helper(true);
                return true;
            }
            Role::RayMiss => {
                if let Some(probe) = views.probe {
                    let mut pwords = [0u32; 15];
                    pwords[13] = if crate::live::REFLECT_SKYLIT.get() { 1.0f32 } else { 0.0 }.to_bits();
                    let s = l.quiet();
                    s.SetComputeRootSignature(&pass.root);
                    s.SetComputeRoot32BitConstants(0, 15, pwords.as_ptr().cast(), 0);
                    s.SetComputeRootUnorderedAccessView(5, pass.stats.GetGPUVirtualAddress());
                    s.SetComputeRootDescriptorTable(7, probe);
                    dispatch(&pass.probe, 1, 1, 1);
                    PROBE_SAMPLED.store(true, Ordering::Relaxed);
                }
                if raymiss > 0.0
                    && GATHERED.load(Ordering::Relaxed)
                    && SKY_READY.load(Ordering::Relaxed)
                    && let (Some(meta), Some(view_buf)) = (views.aux0, views.aux1)
                    && views.size[0] > 0
                    && views.size[1] > 0
                {
                    use crate::live::{REFLECT_LEAST, REFLECT_MOST, REFLECT_SKYLIT};
                    let base = reflect_words_gated(
                        raymiss,
                        REFLECT_MOST.get().max(0.0),
                        REFLECT_LEAST.get().max(0.0),
                        views.size,
                        camera,
                        1.0,
                        REFLECT_SKYLIT.get(),
                        local_gate,
                    );
                    let mut words = [0u32; 16];
                    words[..15].copy_from_slice(&base);
                    wait(&all_internal, false);
                    bind_ext(&words, views.depth, meta, view_buf, views.image, views.image);
                    dispatch(&pass.raymiss, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                    wait_after_helper(false);
                } else if views.probe.is_some() {
                    uav_barriers(l, &[&pass.stats]);
                }
                return true;
            }
            Role::Secondary => {
                let [strength, radius] = shade();
                let mut words = [0u32; 16];
                for (to, v) in words.iter_mut().zip([secondary, 0.0, strength, radius, camera[0], camera[1]]) {
                    *to = v.to_bits();
                }
                words[6] = views.size[0];
                words[7] = views.size[1];
                wait(&all_internal, false);
                bind_ext(&words, views.depth, views.depth, views.depth, views.image, views.image);
                let pso = match views.format {
                    42 => &pass.secondary_u32,
                    26 => &pass.secondary_f32,
                    _ => &pass.secondary_f16,
                };
                dispatch(pso, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                wait_after_helper(false);
                return true;
            }
            Role::Lights => {
                let words = [0u32; 16];
                bind_ext(&words, views.depth, views.aux0.unwrap(), views.aux1.unwrap(), views.image, views.image);
                dispatch(&pass.lights, 1, 1, 1);
                uav_barriers(l, &[&pass.extra]);
                LIGHTS_READY.store(true, Ordering::Relaxed);
                return true;
            }
            Role::Laser => {
                let words = [0u32; 16];
                wait(&[&pass.extra], false);
                bind_ext(&words, views.depth, views.aux0.unwrap(), views.depth, views.image, views.image);
                dispatch(&pass.laser, 12, 1, 1);
                wait_after_helper(false);
                return true;
            }
            Role::Particle => {
                let mut words = [0u32; 16];
                words[15] = views.size[1];
                let groups_x = if views.size[0] > 0 { views.size[0].min(1024) } else { 256 };
                wait(&[&pass.extra], false);
                bind_ext(&words, views.depth, views.aux0.unwrap(), views.depth, views.image, views.image);
                dispatch(&pass.particle, groups_x, 1, 1);
                wait_after_helper(false);
                return true;
            }
            _ => {}
        }

        let reflect_skylit = crate::live::REFLECT_SKYLIT.get() && views.probe.is_some();
        let words = if let Role::Reflect(k) = role {
            use crate::live::{REFLECT_LEAST, REFLECT_MOST};
            let share = match k.target {
                ReflectTarget::Opaque => reflect,
                ReflectTarget::Glass => glass,
                ReflectTarget::Water => water,
            };
            reflect_words_gated(
                share,
                REFLECT_MOST.get().max(0.0),
                REFLECT_LEAST.get().max(0.0),
                views.size,
                camera,
                1.0,
                reflect_skylit,
                local_gate,
            )
        } else {
            let [strength, radius] = shade();
            let floats = [level, constant, strength, radius, camera[0], camera[1]];
            let mut words = [0u32; 15];
            for (to, v) in words.iter_mut().zip(floats) {
                *to = v.to_bits();
            }
            words[6] = views.size[0];
            words[7] = views.size[1];
            words[8] = follow(role).to_bits();
            words[9] = if role == Role::Alpha { alpha } else { 4.0f32 }.to_bits();
            words[10] = air_lim.to_bits();
            words[11] = u32::from(if role == Role::Alpha { local_gate } else { crate::lightprobe::on() });
            words[12] = settle().map_or(0.0, |s| s.jump).to_bits();
            words[13] = settle().map_or(0.0, |s| s.fresh).to_bits();
            words[14] = (frame_ms(role) / 1000.0).to_bits();
            words
        };
        let bind_main = || {
            let s = l.quiet();
            s.SetComputeRootSignature(&pass.root);
            s.SetComputeRoot32BitConstants(0, 15, words.as_ptr().cast(), 0);
            s.SetComputeRootDescriptorTable(1, views.depth);
            s.SetComputeRootDescriptorTable(2, views.image);
            s.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
            s.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
            s.SetComputeRootUnorderedAccessView(5, pass.stats.GetGPUVirtualAddress());
            s.SetComputeRootUnorderedAccessView(6, pass.skies.GetGPUVirtualAddress());
            if role.is_reflect() {
                s.SetComputeRootDescriptorTable(7, views.probe.unwrap_or(views.depth));
            }
        };
        let [w, h] = [views.size[0].div_ceil(8), views.size[1].div_ceil(8)];
        let [px, py, pz] = POINTS_GROUPS;
        match role {
            Role::ProbeRayMiss | Role::RayMiss | Role::Secondary | Role::Lights | Role::Laser | Role::Particle => {
                unreachable!()
            }
            Role::Radiance => {
                wait(&[&pass.cells], false);
                bind_main();
                dispatch(&pass.keep, 8, 9, 1);
                uav_barriers(l, &[&pass.cells]);
                dispatch(&pass.mean, 1, 1, 1);
                uav_barriers(l, &[&pass.cells, &pass.stats]);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air => {
                let mut ewords = [0u32; 16];
                ewords[..15].copy_from_slice(&words);
                ewords[15] = u32::from(crate::live::AMBIENT_WINDOW_AIR.get());
                wait(&all_internal, false);
                bind_ext(&ewords, views.depth, views.depth, views.depth, views.image, views.image);
                dispatch(&pass.air_ext, w, h, views.slices.div_ceil(2));
                wait_after_helper(false);
            }
            Role::Alpha => {
                let mut ewords = [0u32; 16];
                ewords[..15].copy_from_slice(&words);
                ewords[15] = u32::from(crate::live::AMBIENT_WINDOW_AIR.get());
                wait(&all_internal, false);
                bind_ext(&ewords, views.depth, views.depth, views.depth, views.image, views.image);
                dispatch(
                    &pass.alpha_ext,
                    views.size[0].div_ceil(8),
                    views.size[1].div_ceil(4),
                    views.slices.div_ceil(2),
                );
                wait_after_helper(false);
            }
            Role::Resolve { .. } => {
                let do_estimate = (lit || any_extra) && constant == 0.0 && kept;
                let use_raw_tally = do_estimate && views.aux0.is_some();
                let do_add_lights = do_estimate && lights > 0.0 && LIGHTS_READY.load(Ordering::Relaxed);
                let do_cache_depth = need_depth_cache && views.aux1.is_some();
                let do_raise = lit && (constant > 0.0 || kept);
                let has_stencil = views.stencil.is_some();
                let has_normal = views.normal.is_some();
                let has_rough_spec = views.aux_uav.is_some();

                let mut u0_synced = false;
                if do_estimate && !use_raw_tally {
                    wait(&[&pass.cells, &pass.stats, &pass.skies, &pass.extra], false);
                    u0_synced = true;
                }
                bind_main();
                // Phase 1: `place`/`place_ext` (`cells`), `tally`/`tally_raw` (`skies[LOCAL_RAW..]` + `stats[TALLY..]`),
                // and `cache_depth` (`extra` CamFrame + 640x360 signed depth+stencil).
                let mut on_main = true;
                if do_estimate || do_cache_depth {
                    if do_estimate {
                        if has_stencil {
                            let mut ewords = [0u32; 16];
                            ewords[..15].copy_from_slice(&words);
                            ewords[15] = 1;
                            bind_ext(
                                &ewords,
                                views.depth,
                                views.stencil.unwrap(),
                                views.depth,
                                views.image,
                                views.image,
                            );
                            dispatch(&pass.place_ext, 8, 9, 1);
                            on_main = false;
                        } else {
                            dispatch(&pass.place, 8, 9, 1);
                        }
                        if !use_raw_tally {
                            if !on_main {
                                bind_main();
                                on_main = true;
                            }
                            dispatch(&pass.tally, px, py, pz);
                        }
                    }
                    if use_raw_tally {
                        let mut ewords = [0u32; 16];
                        ewords[..15].copy_from_slice(&words);
                        ewords[15] = u32::from(has_stencil);
                        bind_ext(
                            &ewords,
                            views.depth,
                            views.aux0.unwrap(),
                            views.stencil.unwrap_or(views.depth),
                            views.image,
                            views.image,
                        );
                        dispatch(&pass.tally_raw, px, py, pz);
                        on_main = false;
                    }
                    if do_cache_depth {
                        let mut ewords = [0u32; 16];
                        ewords[..15].copy_from_slice(&words);
                        ewords[15] = u32::from(has_stencil);
                        bind_ext(
                            &ewords,
                            views.depth,
                            views.stencil.unwrap_or(views.depth),
                            views.aux1.unwrap(),
                            views.image,
                            views.image,
                        );
                        dispatch(&pass.cache_depth, CACHED_W.div_ceil(8), CACHED_H.div_ceil(8), 1);
                        DEPTH_CACHED.store(true, Ordering::Relaxed);
                        on_main = false;
                    }
                    match (do_estimate, do_cache_depth) {
                        (true, true) => uav_barriers(l, &[&pass.cells, &pass.stats, &pass.skies, &pass.extra]),
                        (true, false) => uav_barriers(l, &[&pass.cells, &pass.stats, &pass.skies]),
                        (false, true) => uav_barriers(l, &[&pass.extra]),
                        (false, false) => {}
                    }
                }
                // Phase 2: `gather`/`gather_ext` (`points` + `skies[0..PX*PY]`) and `typical` (`stats[TITLE_AT]`).
                if do_estimate {
                    if has_stencil && do_cache_depth {
                        let mut ewords = [0u32; 16];
                        ewords[..15].copy_from_slice(&words);
                        ewords[15] = 1;
                        bind_ext(&ewords, views.depth, views.depth, views.depth, views.image, views.image);
                        dispatch(&pass.gather_ext, px, py, pz);
                        bind_main();
                    } else {
                        if !on_main {
                            bind_main();
                        }
                        dispatch(&pass.gather, px, py, pz);
                    }
                    dispatch(&pass.typical, 1, 1, 1);
                    GATHERED.store(true, Ordering::Relaxed);
                    if let Ok(mut size) = GATHERED_SIZE.lock() {
                        *size = views.size;
                    }
                    if do_add_lights {
                        uav_barriers(l, &[&pass.points, &pass.stats, &pass.skies]);
                        let mut ewords = [0u32; 16];
                        ewords[..15].copy_from_slice(&words);
                        ewords[0] = lights.to_bits();
                        bind_ext(
                            &ewords,
                            views.depth,
                            views.aux0.unwrap_or(views.depth),
                            views.aux1.unwrap_or(views.depth),
                            views.image,
                            views.image,
                        );
                        dispatch(&pass.add_lights, px, py, pz);
                        if do_raise && !u0_synced {
                            wait(&all_internal, has_rough_spec);
                            u0_synced = true;
                        } else {
                            uav_barriers(l, &[&pass.points]);
                        }
                    } else if do_raise && !u0_synced {
                        wait(&all_internal, has_rough_spec);
                        u0_synced = true;
                    } else {
                        uav_barriers(l, &[&pass.points, &pass.stats, &pass.skies]);
                    }
                }
                // Phase 3: Diffuse + Rough-Specular GI, with full-size title outputs.
                if do_raise {
                    if !u0_synced {
                        wait(&all_internal, has_rough_spec);
                    }
                    let half_ambient = pass.half_ambient.as_ref().filter(|_| {
                        views.size == HALF_AMBIENT_SIZE.map(|dimension| dimension * 2)
                            && constant == 0.0
                            && has_stencil
                            && has_normal
                            && views.aux1.is_some()
                    });
                    let bypass = if half_ambient.is_none()
                        && matches!(role, Role::Resolve { cb: false })
                        && constant == 0.0
                        && has_stencil
                        && has_normal
                        && has_rough_spec
                    {
                        native60_ambient_bypass()
                    } else {
                        Native60AmbientBypass::Off
                    };
                    if bypass == Native60AmbientBypass::WholeResolve && views.size == [2560, 1440] {
                        // Upper-bound A/B. Without a GPU stencil test the
                        // recorder cannot tell which pixels are interiors.
                        static USED: std::sync::Once = std::sync::Once::new();
                        USED.call_once(|| tracing::info!(
                            target: "victory::passes", "Native1440p60 whole host ambient raise bypass active"
                        ));
                        wait(&[], has_rough_spec);
                        return true;
                    }
                    if has_stencil || has_normal || has_rough_spec {
                        let exterior_ao = pass.raise_ext_exterior.as_ref().filter(|exterior| {
                            half_ambient.is_none()
                                && matches!(role, Role::Resolve { cb: false })
                                && (!exterior.lite || views.size == [2560, 1440])
                                && constant == 0.0
                                && has_stencil
                                && has_normal
                        });
                        let sky_fill = exterior_ao.map_or(0, |exterior| exterior.sky_fill);
                        let mut ewords = [0u32; 16];
                        ewords[..15].copy_from_slice(&words);
                        ewords[15] = u32::from(has_stencil)
                            | (u32::from(has_normal) << 1)
                            | (u32::from(has_rough_spec) << 2)
                            | (sky_fill << 3);
                        let root = half_ambient.map_or(&pass.ext_root, |half| &half.root);
                        bind_ext_root(
                            root, &ewords, views.depth, views.stencil.unwrap_or(views.depth),
                            views.normal.unwrap_or(views.depth), views.image,
                            views.aux_uav.unwrap_or(views.image),
                        );
                        if let Some(half) = half_ambient {
                            static USED: std::sync::Once = std::sync::Once::new();
                            USED.call_once(|| {
                                tracing::info!(target: "victory::passes",
                                    tiled = half.tiled,
                                    "Native1440p60 half ambient dispatches (1280x720 samples, 2560x1440 resolve)");
                            });
                            // Both dispatches run in this DIRECT list. The
                            // after-resolve UAV barrier also guards the next
                            // pair reusing the private scratch.
                            list.keep(&half.scratch);
                            l.quiet().SetComputeRootUnorderedAccessView(11, half.scratch.GetGPUVirtualAddress());
                            #[cfg(feature = "diagnostics")]
                            let sample_stamp = list.misc_begin("ours: Host ambient half samples");
                            dispatch(&half.sample, HALF_AMBIENT_SIZE[0].div_ceil(8), HALF_AMBIENT_SIZE[1].div_ceil(8), 1);
                            #[cfg(feature = "diagnostics")]
                            list.rt_end(sample_stamp);
                            uav_barriers(l, &[&half.scratch]);
                            #[cfg(feature = "diagnostics")]
                            let apply_stamp = list.misc_begin("ours: Host ambient bilateral apply");
                            dispatch(&half.apply, w, h, 1);
                            #[cfg(feature = "diagnostics")]
                            list.rt_end(apply_stamp);
                            wait(&[&half.scratch], has_rough_spec);
                        } else {
                            let resolve = if bypass == Native60AmbientBypass::InteriorOnly
                                && let Some(pso) = &pass.raise_ext_interior_only
                            {
                                static USED: std::sync::Once = std::sync::Once::new();
                                USED.call_once(|| tracing::info!(
                                    target: "victory::passes", "Native1440p60 interior-only host ambient raise active"
                                ));
                                pso
                            } else if let Some(exterior) = exterior_ao {
                                static USED: std::sync::Once = std::sync::Once::new();
                                USED.call_once(|| tracing::info!(
                                    target: "victory::passes", sky_fill = %format_args!("{:.3}", f64::from(sky_fill) / 1000.0),
                                    lite = exterior.lite, "exterior ambient active"
                                ));
                                &exterior.pipeline
                            } else if views.size == [2560, 1440] && constant == 0.0 {
                                pass.raise_ext_tile.as_ref().unwrap_or(&pass.raise_ext)
                            } else {
                                &pass.raise_ext
                            };
                            dispatch(resolve, w, h, 1);
                            wait_after_helper(has_rough_spec);
                        }
                    } else {
                        bind_main();
                        dispatch(&pass.raise, w, h, 1);
                        wait_after_helper(has_rough_spec);
                    }
                }
            }
            Role::Reflect(k) => {
                if k.target == ReflectTarget::Opaque {
                    bind_main();
                    dispatch(&pass.sky_bands, 1, 1, 1);
                    dispatch(&pass.sky_local, px, py, pz);
                    if reflect_skylit && !PROBE_SAMPLED.swap(false, Ordering::Relaxed) {
                        dispatch(&pass.probe, 1, 1, 1);
                    }
                    SKY_READY.store(true, Ordering::Relaxed);
                    if reflect > 0.0 {
                        let mut ewords = [0u32; 16];
                        ewords[..15].copy_from_slice(&words);
                        wait(&all_internal, false);
                        bind_ext(&ewords, views.depth, views.depth, views.depth, views.image, views.image);
                        dispatch(&pass.mirror_ext, w, h, 1);
                        wait_after_helper(false);
                    } else if reflect_skylit {
                        uav_barriers(l, &[&pass.skies, &pass.stats]);
                    } else {
                        uav_barriers(l, &[&pass.skies]);
                    }
                } else {
                    let mut ewords = [0u32; 16];
                    ewords[..15].copy_from_slice(&words);
                    wait(&all_internal, false);
                    bind_ext(&ewords, views.depth, views.depth, views.depth, views.image, views.image);
                    dispatch(&pass.mirror_ext, w, h, 1);
                    wait_after_helper(false);
                }
            }
        }
    }
    true
}

static GATHERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PROBE_SAMPLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static GATHERED_SIZE: Mutex<[u32; 2]> = Mutex::new([0; 2]);
static SKY_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LIGHTS_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static DEPTH_CACHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve { cb: false }));
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_ReflectiveCaustics.."), Some(Role::Resolve { cb: false }));
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_CB_1234.."), Some(Role::Resolve { cb: true }));
        assert_eq!(
            role(b"..CS_ScreenProbes_TemporalResolve_CB_ReflectiveCaustics.."),
            Some(Role::Resolve { cb: true })
        );
        assert_eq!(role(b"..CS_ScreenProbe_RayMiss_b48d48f8.."), Some(Role::ProbeRayMiss));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"..CS_SpatialFilterAlpha_0b922bb7.."), Some(Role::Alpha));
        assert_eq!(role(b"..CS_RayMiss_06bb6e72.."), Some(Role::RayMiss));
        assert_eq!(role(b"..CS_RayMiss_Volumetrics_47ab71a3.."), None);
        assert_eq!(role(b"..CS_ApplyProbeIrradiance_f433b6fd.."), Some(Role::Secondary));
        assert_eq!(role(b"..CS_ShadowTileBalanceRTCost_7b2c3c1d.."), Some(Role::Lights));
        assert_eq!(role(b"..CS_LaserLightShadowRaytracing_32ed072b.."), Some(Role::Laser));
        assert_eq!(role(b"..CS_CollisionRaytraced_caf96a32.."), Some(Role::Particle));
        assert_eq!(role(b"CS_TemporalResolve"), None);
        assert_eq!(
            role(b"..CS_TemporalResolve2_Opaque_FrameStatistics_357e0818_Wrapped.."),
            Some(Role::Reflect(ReflectKind { target: ReflectTarget::Opaque, slots: REFLECTED, depth: REFLECT_DEPTH }))
        );
        assert_eq!(
            role(b"..CS_TemporalResolve1_Opaque_6547aeeef562cc81.."),
            Some(Role::Reflect(ReflectKind { target: ReflectTarget::Opaque, slots: REFLECTED_1, depth: REFLECT_DEPTH }))
        );
        assert_eq!(
            role(b"..CS_TemporalResolveOpaque_81c535cf.."),
            Some(Role::Reflect(ReflectKind { target: ReflectTarget::Opaque, slots: REFLECTED_PLAIN, depth: REFLECT_DEPTH }))
        );
        assert_eq!(
            role(b"CS_TemporalResolve1_Alpha_34992f2b"),
            Some(Role::Reflect(ReflectKind { target: ReflectTarget::Glass, slots: REFLECTED_1, depth: REFLECT_DEPTH }))
        );
        assert_eq!(
            role(b"CS_TemporalResolveAlpha_894cc1c8"),
            Some(Role::Reflect(ReflectKind {
                target: ReflectTarget::Glass,
                slots: REFLECTED_ALPHA_PLAIN,
                depth: REFLECT_DEPTH,
            }))
        );
        assert_eq!(
            role(b"CS_TemporalResolve2_Water_9a33a94e"),
            Some(Role::Reflect(ReflectKind { target: ReflectTarget::Water, slots: REFLECTED, depth: WATER_DEPTH }))
        );
        assert_eq!(
            role(b"CS_TemporalResolve1_Water_cdaa46da"),
            Some(Role::Reflect(ReflectKind { target: ReflectTarget::Water, slots: REFLECTED_1, depth: WATER_DEPTH }))
        );
        assert_eq!(
            role(b"CS_TemporalResolveWater_441c0b39"),
            Some(Role::Reflect(ReflectKind { target: ReflectTarget::Water, slots: REFLECTED_WATER_PLAIN, depth: WATER_DEPTH }))
        );
    }

    #[test]
    fn camera_constants_validate_and_decode() {
        let pack_view = |tan_x: f32, tan_y: f32, near: f32, far: f32| {
            let mut words = [0.0f32; 15];
            words[0] = tan_x;
            words[1] = tan_y;
            words[2] = -near * far / (far - near);
            words[3] = -far / (far - near);
            words[13] = near;
            words[14] = far;
            let mut bytes = [0u8; 60];
            for (i, w) in words.into_iter().enumerate() {
                bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            bytes
        };
        let play = pack_view(0.820513, 0.461538, 0.05, 10000.0);
        assert_eq!(camera_from_view(&play), Some([0.05, 0.461538]));
        let closeup = pack_view(0.328205, 0.184615, 0.15, 10000.0);
        assert_eq!(camera_from_view(&closeup), Some([0.15, 0.184615]));
        assert_eq!(camera_from_view(&play[..56]), None);
        let mut bad = play;
        bad[8..12].copy_from_slice(&0.0f32.to_le_bytes());
        assert_eq!(camera_from_view(&bad), None);
        assert_eq!(camera_from_view(&[0u8; 60]), None);
        let nan = pack_view(f32::NAN, 0.45, 0.05, 10000.0);
        assert_eq!(camera_from_view(&nan), None);
    }

    #[test]
    fn native60_fast_raise_compiles() {
        for variant in [
            FAST_RAISE.to_owned(),
            format!("RAISE_EXT{AO_ROTATE_DEFINE}"),
            format!("{FAST_RAISE}{AO_ROTATE_DEFINE}"),
            format!("RAISE_EXT{AO_SIX_DEFINE}"),
            format!("RAISE_EXT{AO_SIX_DEFINE}{AO_ROTATE_DEFINE}"),
            "RAISE_EXT\n#define NATIVE60_CAUSTICS_LITE".to_owned(),
            "RAISE_EXT\n#define NATIVE60_CAUSTICS_LITE\n#define EXTERIOR_SKY_FILL".to_owned(),
            "RAISE_EXT\n#define EXTERIOR_SKY_FILL".to_owned(),
        ] {
            crate::host::compile(
                &format!("#define {variant}\n{SOURCE_EXT}"),
                s!("raise_ext"),
                s!("cs_5_1"),
            ).unwrap();
        }
    }

    #[test]
    fn the_passes_compile() {
        for (part, entry) in [
            ("KEEP", s!("keep")),
            ("KEEP", s!("mean")),
            ("PLACE", s!("place")),
            ("GATHER", s!("gather")),
            ("TITLE", s!("tally")),
            ("TITLE", s!("typical")),
            ("RAISE", s!("raise")),
            ("AIR", s!("clear_air")),
            ("ALPHA", s!("bound_alpha")),
            ("SKY", s!("sky_share")),
            ("SKY", s!("sky_bands")),
            ("SKY", s!("sky_local")),
            ("SKY", s!("sample_probe")),
            ("MIRROR", s!("mirror")),
        ] {
            crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("{part}: {e}"));
        }
        for (part, entry) in [
            ("PLACE_EXT", s!("place_ext")),
            ("GATHER_EXT", s!("gather_ext")),
            ("RAISE_EXT", s!("raise_ext")),
            ("PROBE_RAYMISS", s!("clean_probe_raymiss")),
            ("MIRROR_EXT", s!("mirror_ext")),
            ("RAYMISS", s!("bound_raymiss")),
            ("ALPHA_EXT", s!("bound_alpha_ext")),
            ("AIR_EXT", s!("clear_air_ext")),
            ("TALLY_RAW", s!("tally_raw")),
            ("SECONDARY_U32", s!("secondary_u32")),
            ("SECONDARY_F32", s!("secondary_f32")),
            ("SECONDARY_F16", s!("secondary_f16")),
            ("LIGHTS", s!("gather_lights")),
            ("ADD_LIGHTS", s!("add_lights")),
            ("CACHE_DEPTH", s!("cache_depth")),
            ("LASER", s!("march_laser")),
            ("PARTICLE", s!("collide_particles")),
        ] {
            crate::host::compile(&format!("#define {part}\n{SOURCE_EXT}"), entry, s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("EXT/{part}: {e}"));
        }
        assert!(SOURCE.contains(&format!("#define TITLE_AT {TITLE_AT}\n")));
        assert!(SOURCE.contains(&format!("#define SCALE_AT {SCALE_AT}\n")));
        assert!(SOURCE.contains(&format!("#define PROBE_AT {PROBE_AT}\n")));
        const { assert!(TITLE_AT >= 16 && TITLE_AT + 8 <= SCALE_AT && SCALE_AT + 4 <= PROBE_AT && PROBE_AT + 16 <= 256) };
    }

    #[test]
    fn camera_frame_solves_position_from_planes() {
        let pos = [-1292.0f32, 399.6, 2.15];
        let right = [0.8f32, 0.6, 0.0];
        let up = [0.0f32, 0.0, 1.0];
        let forward = [0.6f32, -0.8, 0.0];
        let (tan_x, tan_y, near, far) = (0.820513f32, 0.461538f32, 0.15f32, 10000.0f32);
        let mut words = [0.0f32; 72];
        words[0] = tan_x;
        words[1] = tan_y;
        words[2] = -near * far / (far - near);
        words[3] = -far / (far - near);
        words[4] = right[0] * tan_x;
        words[7] = right[1] * tan_x;
        words[10] = right[2] * tan_x;
        words[5] = up[0] * tan_y;
        words[8] = up[1] * tan_y;
        words[11] = up[2] * tan_y;
        words[6] = forward[0];
        words[9] = forward[1];
        words[12] = forward[2];
        words[13] = near;
        words[14] = far;
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let norm = |v: [f32; 3]| {
            let l = dot(v, v).sqrt();
            [v[0] / l, v[1] / l, v[2] / l]
        };
        let planes = [
            norm([forward[0] * tan_x + right[0], forward[1] * tan_x + right[1], forward[2] * tan_x + right[2]]),
            norm([forward[0] * tan_x - right[0], forward[1] * tan_x - right[1], forward[2] * tan_x - right[2]]),
            norm([forward[0] * tan_y + up[0], forward[1] * tan_y + up[1], forward[2] * tan_y + up[2]]),
            norm([forward[0] * tan_y - up[0], forward[1] * tan_y - up[1], forward[2] * tan_y - up[2]]),
        ];
        for (i, n) in planes.into_iter().enumerate() {
            let base = 40 + i * 4;
            words[base] = n[0];
            words[base + 1] = n[1];
            words[base + 2] = n[2];
            words[base + 3] = -dot(n, pos);
        }
        let mut bytes = [0u8; 288];
        for (i, w) in words.into_iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        let cf = camera_frame_from_view(&bytes).expect("valid camera frame");
        for k in 0..3 {
            assert!((cf.pos[k] - pos[k]).abs() < 1e-3);
            assert!((cf.right[k] - right[k]).abs() < 1e-5);
            assert!((cf.up[k] - up[k]).abs() < 1e-5);
            assert!((cf.forward[k] - forward[k]).abs() < 1e-5);
        }
        assert!((cf.near - near).abs() < 1e-6 && (cf.far - far).abs() < 1e-3);
        assert!((cf.tan_x - tan_x).abs() < 1e-6 && (cf.tan_y - tan_y).abs() < 1e-6);
    }

    #[test]
    fn alpha_and_air_settings() {
        assert_eq!(alpha_parse(None), ALPHA_DEFAULT);
        assert_eq!(alpha_parse(Some("")), ALPHA_DEFAULT);
        assert_eq!(alpha_parse(Some("off")), 0.0);
        assert_eq!(alpha_parse(Some("0")), 0.0);
        assert_eq!(alpha_parse(Some("on")), ALPHA_DEFAULT);
        assert_eq!(alpha_parse(Some("1.5")), 1.5);
        assert_eq!(alpha_parse(Some("-1")), 0.0);
        assert_eq!(air_parse(None), AIR_DEFAULT);
        assert_eq!(air_parse(Some("off")), 0.0);
        assert_eq!(air_parse(Some("0")), 0.0);
        assert_eq!(air_parse(Some("3.0")), 3.0);
    }

    #[test]
    fn reflect_settings() {
        assert_eq!(reflect_parse(None), REFLECT_DEFAULT);
        assert_eq!(reflect_parse(Some("")), REFLECT_DEFAULT);
        assert_eq!(reflect_parse(Some("on")), 1.0);
        assert_eq!(reflect_parse(Some("0.5")), 0.5);
        assert_eq!(reflect_parse(Some("off")), 0.0);
        assert_eq!(reflect_parse(Some("0")), 0.0);
        let words = reflect_words(0.7, 2.0, 0.25, [2560, 1440]);
        assert_eq!(f32::from_bits(words[0]), 0.7);
        assert_eq!((f32::from_bits(words[4]), f32::from_bits(words[5])), (0.1, 0.45));
        assert_eq!((words[6], words[7]), (2560, 1440));
        assert_eq!((f32::from_bits(words[9]), f32::from_bits(words[10])), (2.0, 0.25));
        assert_eq!(words[11], 1);
        assert_eq!(f32::from_bits(words[13]), 1.0);
        let old = reflect_words_gated(0.7, 2.0, 0.25, [2560, 1440], [0.15, 0.1846], 1.0, false, false);
        assert_eq!((f32::from_bits(old[4]), f32::from_bits(old[5])), (0.15, 0.1846));
        assert_eq!(old[11], 0);
        assert_eq!(f32::from_bits(old[13]), 0.0);
    }

    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
    }

    #[test]
    fn ambient_filter_modes_parse_and_compile() {
        assert_eq!(parse_ambient_filter(None), 2);
        assert_eq!(parse_ambient_filter(Some("0")), 0);
        assert_eq!(parse_ambient_filter(Some("off")), 0);
        assert_eq!(parse_ambient_filter(Some("1")), 1);
        assert_eq!(parse_ambient_filter(Some("1.0")), 1);
        assert_eq!(parse_ambient_filter(Some("2")), 2);
        assert_eq!(parse_ambient_filter(Some("bad")), 2);
        for mode in [0, 1, 2] {
            crate::host::compile(&format!("#define RAISE\n#define AMBIENT_FILTER {mode}\n{SOURCE}"), s!("raise"), s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("RAISE mode {mode}: {e}"));
            crate::host::compile(
                &format!("#define RAISE_EXT\n#define AMBIENT_FILTER {mode}\n{SOURCE_EXT}"),
                s!("raise_ext"),
                s!("cs_5_1"),
            )
            .unwrap_or_else(|e| panic!("RAISE_EXT mode {mode}: {e}"));
        }
    }
}
