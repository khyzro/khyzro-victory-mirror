//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Gives reflection rays that found nothing the sky probe's light
    /// (`sr_tracing:CS_RayMiss`). Without rays that is every reflection: the
    /// open sky at full strength, or what the probe's memory held, on glossy
    /// surfaces even indoors (eikkapine/victory-amd; 1.12: the bedsheet of
    /// the house-bedroom save stayed dark plum after the probe filter).
    Reflect,
    /// Post-resolve limits for the verified packed reflection outputs.
    TemporalOpaque,
    TemporalAlpha,
}

impl Role {
    pub(crate) fn temporal_image(self) -> Option<(u8, u32)> {
        match self {
            Self::TemporalOpaque => Some((1, 128)),
            Self::TemporalAlpha => Some((1, 136)),
            _ => None,
        }
    }
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has(b"CS_RayMiss_de6b91a6") {
        Some(Role::Reflect)
    } else if temporal_cap() || capture_reflections() {
        if has(b"CS_TemporalResolve2_Opaque_FrameStatistics_357e0818_Wrapped") {
            Some(Role::TemporalOpaque)
        } else if has(b"CS_TemporalResolve1_Alpha_68979fba_Wrapped") {
            Some(Role::TemporalAlpha)
        } else {
            None
        }
    } else {
        None
    }
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the ray-miss program writes the light of missed reflection rays
/// (float RGB; its only image store).
pub(crate) const REFLECT: (u8, u32) = (1, 104);
/// Both temporal resolve variants read the same full-resolution depth SRV.
pub(crate) const TEMPORAL_DEPTH: (u8, u32) = (0, 752);

fn temporal_cap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TEMPORAL_REFLECT_CAP"))
}

pub(crate) fn capture_reflections() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| crate::switch::on("VICTORY_CAPTURE_REFLECTION"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// The most a missed reflection ray brings, as a multiple of the light
/// around its pixel (`VICTORY_AMBIENT_REFLECT=<multiple>`; unset or 0: the
/// sky probe's light as the title has it).
fn reflect() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = victory_core::env::var("VICTORY_AMBIENT_REFLECT").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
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

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = victory_core::env::var("VICTORY_AMBIENT_AIR").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = victory_core::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

/// Use the original per-pixel probe offset unless explicitly disabled.
fn probe_dither() -> bool {
    static SET: OnceLock<bool> = OnceLock::new();
    *SET.get_or_init(|| !victory_core::env::var("VICTORY_PROBE_DITHER").is_ok_and(|s| s.trim() == "0"))
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=12, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; uint no_probe_dither;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are.
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        sum += c / max(1.0, dot(c, LUMA) / 20.0);
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, follow) : now, 1.0);
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
// Stage 64 cells once per group, as in ReVIctory's ambient gather.
groupshared float4 gather_positions[64];
groupshared float4 gather_colors[64];
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void gather(uint3 at : SV_DispatchThreadID, uint lane : SV_GroupIndex) {
    bool valid = at.x < PX && at.y < PY;
    float2 size = float2(width, height);
    float3 p = valid ? seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size) : float3(0, 0, 1);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint base = 0; base < CELLS; base += 64) {
        gather_positions[lane] = cells[CELLS + 1 + base + lane];
        gather_colors[lane] = cells[base + lane];
        GroupMemoryBarrierWithGroupSync();
        if (valid) {
            for (uint i = 0; i < 64; i++) {
                float4 c = gather_positions[i];
                float3 L = gather_colors[i].rgb;
                float3 d = c.xyz - p;
                float dd = dot(d, d);
                float w = c.w / (dd + r2);
                float3 dir = d / sqrt(dd + 0.25 * r2);
                whole += w;
                toward += w * dir;
                light += w * L;
                red += w * L.r * dir;
                green += w * L.g * dir;
                blue += w * L.b * dir;
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (!valid) return;
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef REFLECT
RWTexture2D<float4> mirror : register(u0);
// What a missed reflection ray brought (the sky probe) is no more than a
// multiple of the light around its pixel: the points' means, taken between
// the four around by place only (no depth here). NaN goes to black.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void cap_reflect(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float2 g = (float2(at.xy) + 0.5) / float2(width, height) * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float3 all = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        uint at0 = (q.y * PX + q.x) * 3;
        all += b.x * b.y * float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    }
    all = lerp(all, cells[CELLS].rgb, 0.2) * level;
    float cap = max(dot(all, LUMA) * most, 1e-6);
    float4 c = mirror[at.xy];
    float has = dot(max(c.rgb, 0.0), LUMA);
    if (has > cap || any(isnan(c.rgb))) mirror[at.xy] = float4(any(isnan(c.rgb)) ? 0.0 : c.rgb * (cap / has), c.a);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#if defined(RAISE) || defined(TEMPORAL)
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
#endif

#ifdef TEMPORAL
// Reserve one cell after the radiance/depth samples for the current view.
#define SKY_FRACTION (2 * CELLS + 1)
groupshared uint sky[64];
groupshared uint valid[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void survey_reflection_depth(uint lane : SV_GroupIndex) {
    uint zeros = 0, known = 0;
    for (uint i = lane; i < CELLS; i += 64) {
        uint2 q = uint2(i % CX, i / CX);
        uint2 p = (2 * q + 1) * uint2(width, height) / uint2(2 * CX, 2 * CY);
        float d = depth.Load(int3(p, 0));
        zeros += d == 0.0 ? 1u : 0u;
        known += d > 0.0 && d <= 1.0 ? 1u : 0u;
    }
    sky[lane] = zeros;
    valid[lane] = known;
    GroupMemoryBarrierWithGroupSync();
    if (lane == 0) {
        for (uint i = 1; i < 64; ++i) {
            zeros += sky[i];
            known += valid[i];
        }
        cells[SKY_FRACTION] = float4(float(zeros) / CELLS, float(known) / CELLS, 0, 0);
    }
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void cap_temporal_reflection(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float2 coverage = cells[SKY_FRACTION].xy;
    if (coverage.y < 0.5 || coverage.x >= 0.04 || cells[CELLS].a <= 0.0) return;
    float z = depth.Load(int3(at.xy, 0));
    if (!(z > 0.0 && z <= 1.0)) return;

    uint2 tile = at.xy * uint2(CX, CY) / uint2(width, height);
    float3 around = max(cells[tile.y * CX + tile.x].rgb, cells[CELLS].rgb);
    float cap = max(dot(around, LUMA) * level * 2.5, 0.5);
    float3 c = unpack(light[at.xy]);
    float has = dot(c, LUMA);
    float open = smoothstep(0.01, 0.04, coverage.x);
    cap = lerp(cap, max(cap, has), open);
    if (has > cap) light[at.xy] = pack(c * (cap / has));
}
#endif

#ifdef RAISE
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    if (no_probe_dither == 0) {
        g += (noise - 0.5) * 0.5;
    }
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * open;
    float3 was = unpack(light[p]);
    // What the probes' memory held where no ray reached (uninitialized or
    // other memory) is magenta or violet light: it is dropped, and the
    // estimate stands there (eikkapine/victory-amd's ambient, after
    // VIctory-NVIDIA 826ba150; 1.12: purple curtains and a dark red bedsheet
    // in the house-bedroom save, since the first runs). Sky and sunsets keep
    // their green.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    float top = max(dot(found, LUMA) * most, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    light[p] = pack(max(was, found));
}
#endif
"#;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 2) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    temporal_reflect: Option<[ID3D12PipelineState; 2]>,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(
    device: &ID3D12Device,
    buffer: impl Fn(u64) -> Option<ID3D12Resource>,
    temporal: bool,
) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("cap_reflect"))?;
    let temporal_reflect = if temporal {
        let mut make_temporal = || -> windows::core::Result<_> {
            let survey = pipeline("TEMPORAL", s!("survey_reflection_depth"))?;
            let cap = pipeline("TEMPORAL", s!("cap_temporal_reflection"))?;
            Ok([survey, cap])
        };
        make_temporal().inspect_err(|e| tracing::warn!(error = %e, "temporal reflection cap unavailable")).ok()
    } else {
        None
    };
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        reflect,
        temporal_reflect,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(bytes), temporal_cap())
            .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
            .ok()
    })
    .as_ref()
}

pub(crate) fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    let (level, constant) = match set() {
        Set::Off => return false,
        Set::Estimate(level) => (level, 0.0f32),
        Set::Constant(level) => (0.0, level),
    };
    if role != Role::Radiance && constant == 0.0 && !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    if role == Role::Reflect && (constant > 0.0 || reflect() == 0.0) {
        return false;
    }
    if role.temporal_image().is_some()
        && (constant > 0.0 || pass.temporal_reflect.is_none() || views.depth.is_none())
    {
        return false;
    }
    let probe_dither = probe_dither();
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 4 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, probe_dither, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; 12];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[6] = views.size[0];
    words[7] = views.size[1];
    words[8] = 0.04f32.to_bits();
    words[9] = if role == Role::Reflect { reflect() } else { 4.0f32 }.to_bits();
    words[10] = air().to_bits();
    words[11] = u32::from(!probe_dither);
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 12, words.as_ptr().cast(), 0);
        if let Some(depth) = views.depth {
            l.SetComputeRootDescriptorTable(1, depth);
        }
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air => run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2)),
            Role::Reflect => run(&pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1),
            Role::TemporalOpaque | Role::TemporalAlpha => {
                if let Some([survey, cap]) = &pass.temporal_reflect {
                    run(survey, 1, 1, 1);
                    run(cap, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                }
            }
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 12, 1);
                }
                run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
        }
    }
    true
}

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
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"CS_TemporalResolve"), None);
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device, |bytes| host.uav_buffer(bytes), false).expect("the passes");
    }

    #[test]
    fn temporal_reflection_passes_compile() {
        let code = format!("#define TEMPORAL\n{SOURCE}");
        for entry in [s!("survey_reflection_depth"), s!("cap_temporal_reflection")] {
            crate::host::compile(&code, entry, s!("cs_5_1")).expect("temporal reflection shader");
        }
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn temporal_reflections_cap_bright_indoor_texels_but_keep_sky_and_dim_texels() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
        use crate::host::transition;

        let host = host().expect("D3D12 device");
        let device = &host.device;
        // SAFETY: the query names the live device's own DXGI adapter.
        let adapter = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            factory.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()).unwrap().GetDesc1().unwrap()
        };
        let end = adapter.Description.iter().position(|&c| c == 0).unwrap_or(adapter.Description.len());
        eprintln!("D3D12 adapter: {}", String::from_utf16_lossy(&adapter.Description[..end]));
        let pass = make(device, |bytes| host.uav_buffer(bytes), true).expect("ambient pipelines");
        let [survey, cap] = pass.temporal_reflect.as_ref().expect("reflection pipelines");
        let packed = |e| 256u32 | (256 << 9) | (256 << 18) | (e << 27);
        let (bright, dim, bound) = (packed(19u32), packed(13), packed(15));
        let texture = |format, flags| {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 4, Height: 4, DepthOrArraySize: 1, MipLevels: 1, Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            let mut resource: Option<ID3D12Resource> = None;
            // SAFETY: a valid default-heap 2D texture and result storage.
            unsafe {
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST, None, &mut resource).unwrap();
            }
            resource.unwrap()
        };
        let (cells_upload, cells_data) = host.upload_buffer(CELL_BYTES).unwrap();
        // SAFETY: the mapped upload holds all initialized cells.
        unsafe {
            let cells = std::slice::from_raw_parts_mut(cells_data.cast::<[f32; 4]>(),
                (CELL_BYTES / 16) as usize);
            cells.fill([0.1, 0.1, 0.1, 1.0]);
        }
        let initialize = host.new_list().unwrap();
        // SAFETY: the resources and the two states are valid for this copy list.
        unsafe {
            initialize.list.ResourceBarrier(&[transition(&pass.cells, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST)]);
            initialize.list.CopyBufferRegion(&pass.cells, 0, &cells_upload, 0, CELL_BYTES);
            initialize.list.ResourceBarrier(&[transition(&pass.cells, D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        }
        initialize.close();
        host.execute(&[&initialize]);

        for (depth_bits, expected_bright) in [(0.5f32.to_bits(), bound), (0, bright)] {
            let depth = texture(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
            let reflection = texture(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0,
            };
            let heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&heap_desc).unwrap() };
            let draw = host.new_list().unwrap();
            let l = &draw.list;
            for (target, words) in [(&depth, [depth_bits; 4]), (&reflection, [bright, dim, bright, dim])] {
                let (upload, data) = host.upload_buffer(1024).unwrap();
                // SAFETY: a four-row upload with D3D12-aligned pitch.
                unsafe {
                    for row in 0..4 {
                        std::ptr::copy_nonoverlapping(words.as_ptr(), data.add(256 * row).cast(), 4);
                    }
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(target),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&upload),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: target.GetDesc().Format, Width: 4, Height: 4, Depth: 1, RowPitch: 256,
                                },
                            },
                        },
                    };
                    l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
                draw.keep(&upload);
            }
            let mut constants = [0u32; 12];
            constants[0] = 0.8f32.to_bits();
            constants[6] = 4;
            constants[7] = 4;
            // SAFETY: live copy destinations, matching views and compute bindings.
            unsafe {
                l.ResourceBarrier(&[
                    transition(&depth, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(&reflection, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                ]);
                let cpu = heap.GetCPUDescriptorHandleForHeapStart();
                let gpu = heap.GetGPUDescriptorHandleForHeapStart();
                let step = device.GetDescriptorHandleIncrementSize(heap_desc.Type);
                device.CreateShaderResourceView(&depth, None, cpu);
                device.CreateUnorderedAccessView(&reflection, None::<&ID3D12Resource>, None,
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step as usize });
                l.SetDescriptorHeaps(&[Some(heap.clone())]);
                l.SetComputeRootSignature(&pass.root);
                l.SetComputeRoot32BitConstants(0, 12, constants.as_ptr().cast(), 0);
                l.SetComputeRootDescriptorTable(1, gpu);
                l.SetComputeRootDescriptorTable(2, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + u64::from(step) });
                l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                for pipeline in [survey, cap] {
                    l.SetPipelineState(pipeline);
                    l.Dispatch(1, 1, 1);
                    uav_barrier(l);
                }
                l.ResourceBarrier(&[transition(&reflection, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            let (readback, footprint) = crate::screenshot::read_back(device, l, &reflection).unwrap();
            draw.close();
            host.execute(&[&draw]);
            let mut data = std::ptr::null_mut();
            // SAFETY: the synchronous submission completed the 4x4 readback.
            unsafe {
                readback.Map(0, None, Some(&mut data)).unwrap();
                for row in 0..4 {
                    let row_start = data.cast::<u8>().add(footprint.Offset as usize + row * footprint.Footprint.RowPitch as usize);
                    let words = std::slice::from_raw_parts(row_start.cast::<u32>(), 4);
                    assert_eq!(words, [expected_bright, dim, expected_bright, dim]);
                }
                readback.Unmap(0, None);
                device.GetDeviceRemovedReason().unwrap();
            }
        }
    }
}
