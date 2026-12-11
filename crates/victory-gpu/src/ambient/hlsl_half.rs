//! Half-resolution ambient estimates and full-resolution application.
//! This shader is appended to the RAISE_EXT source to reuse its scene,
//! probe, colour, occlusion and full-resolution fallback operations.

pub(super) const SOURCE_HALF_AMBIENT: &str = r#"
#define RS_HALF "RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0)), DescriptorTable(SRV(t1)), DescriptorTable(SRV(t2)), DescriptorTable(UAV(u0)), DescriptorTable(UAV(u6)), UAV(u1), UAV(u2), UAV(u3), UAV(u4), UAV(u5), UAV(u7), StaticSampler(s0, filter = FILTER_MIN_MAG_MIP_LINEAR)"
RWByteAddressBuffer half_ambient : register(u7);
static const uint HALF_AMBIENT_STRIDE = 20u;

void init_raise_group(uint gi) {
    if (gi == 0u) {
        gs_rcam = load_cam();
        gs_room_base = room_bounce_base();
        float ramp = fresh > 0.0 ? saturate(cells[CELLS].a / fresh) : 1.0;
        gs_ramp = ramp;
        gs_typical = title_light() * ramp;
        float4 sp = sky_probe_mean();
        gs_ext_firefly_cap = sp.w > 0.0 ? max(8.0 * energy(sp.rgb), 32.0) : 48.0;
    }
    GroupMemoryBarrierWithGroupSync();
}

float3 raise_normal(int2 p, float2 size, inout float3 c, bool has_normal) {
    // Exact GBuffer world normal -> view space; fallback to depth-derivative.
    float3 n;
    CamFrame cf = gs_rcam;
    if (has_normal && cf.valid) {
        float3 n_ws = decode_gbuf_normal_ws(gbuf_normal.Load(int3(p, 0)).rgb);
        n = world_dir_to_view(cf, n_ws);
        // Keep grazing back-facing foliage/two-sided cards facing the eye.
        if (dot(n, c) > 0.35 * length(c)) n = -n;
    } else {
        n = normal_at(p, size, c);
    }
    return n;
}

struct RaiseProbe {
    float4 sr, sg, sb, so;
    float sum;
    float3 all;
    float3 diffuse;
};

RaiseProbe raise_probe(int2 p, float2 size, float z, float3 n, float noise, bool is_interior
) {
    uint q[4];
    float w[4];
    around(p, size, z, noise, q, w);
    float4 sr = 0, sg = 0, sb = 0, so = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
            uint at0 = q[k] * 3u;
        sr += w[k] * points[at0];
        sg += w[k] * points[at0 + 1u];
        sb += w[k] * points[at0 + 2u];
        so += w[k] * sky[q[k]];
            sum += w[k];
    }
    float3 all = max(float3(sr.w, sg.w, sb.w) / sum, 0.0);
    float3 dir_est = all + 1.25 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    dir_est = clamp(dir_est, 0.2 * all, 2.5 * all);

    // Blend directional bounce with stable warm/neutral room base & hemisphere
    // tint so turning the camera away from windows never collapses room light.
    float hemi = 0.65 + 0.35 * saturate(n.y * 0.5 + 0.5);
    float3 found_u = lerp(dir_est, gs_room_base * hemi, is_interior ? 0.42 : 0.15);
    if (is_interior) {
        found_u = max(found_u, gs_room_base * (0.65 * hemi));
    }
    found_u *= level;
    RaiseProbe sample;
    sample.sr = sr;
    sample.sg = sg;
    sample.sb = sb;
    sample.so = so;
    sample.sum = sum;
    sample.all = all;
    sample.diffuse = found_u;
    return sample;
}

float raise_window(RaiseProbe sample, float3 direction) {
    float near_open = saturate(sample.so.w / sample.sum + 2.0 * dot(sample.so.xyz, direction) / sample.sum);
    return saturate((near_open - 0.18) * 2.5);
}

float3 raise_rough_light(RaiseProbe sample, float3 direction) {
    float3 dir = sample.all + 1.5 * float3(dot(sample.sr.xyz, direction), dot(sample.sg.xyz, direction), dot(sample.sb.xyz, direction)) / sample.sum;
    dir = clamp(dir, 0.15 * sample.all, 3.0 * sample.all);
    return lerp(dir, gs_room_base, 0.40) * level;
}

// Only geometry-dependent estimates are interpolated. Apply firefly, colour
// and rough-specular controls to the title's lighting at each output pixel.
struct HalfAmbient {
    float3 diffuse, rough;
    float ao, window, spec_window;
};

uint half_address(int2 p) {
    return (uint(p.y) * (width / 2u) + uint(p.x)) * HALF_AMBIENT_STRIDE;
}

uint half_guide(float3 n, bool is_interior) {
    uint3 bytes = uint3(saturate(n * 0.5 + 0.5) * 255.0 + 0.5);
    return bytes.x | (bytes.y << 8u) | (bytes.z << 16u) | (is_interior ? 1u << 24u : 0u);
}

float3 unpack_half_guide(uint guide) {
    return float3(guide & 255u, (guide >> 8u) & 255u, (guide >> 16u) & 255u) * (2.0 / 255.0) - 1.0;
}

float3 unpack_half_filters(uint packed) {
    return float3(packed & 1023u, (packed >> 10u) & 1023u, (packed >> 20u) & 1023u) * (1.0 / 1023.0);
}

#ifdef NATIVE60_AMBIENT_HALF_LDS
// An 8x8 output group covers 4x4 half-resolution anchors. Bilinear taps
// only look right and down, so a 5x5 tile covers every output in the group.
struct HalfTap {
    float3 guide_normal;
    uint interior;
    float z;
    float3 diffuse;
    float3 rough;
    float3 filters;
};
groupshared HalfTap half_neighborhood[25];

void load_half_neighborhood(uint lane, int2 origin) {
    int2 last = int2(width / 2u, height / 2u) - 1;
    int2 tap = int2(lane % 5u, lane / 5u);
    uint address = half_address(min(origin + tap, last));
    uint2 guide = half_ambient.Load2(address);
    half_neighborhood[lane].z = asfloat(guide.x);
    half_neighborhood[lane].guide_normal = unpack_half_guide(guide.y);
    half_neighborhood[lane].interior = guide.y >> 24u;
    if (guide.x != 0u) {
        uint3 packed = half_ambient.Load3(address + 8u);
        half_neighborhood[lane].diffuse = unpack(packed.x);
        half_neighborhood[lane].rough = unpack(packed.y);
        half_neighborhood[lane].filters = unpack_half_filters(packed.z);
    }
}
#endif

[RootSignature(RS_HALF)]
[numthreads(8, 8, 1)]
void sample_half_ambient(uint3 at : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    init_raise_group(gi);
    if (at.x >= width / 2u || at.y >= height / 2u) return;
    uint address = half_address(int2(at.xy));
    int2 p = int2(at.xy * 2u);
    float2 size = float2(width, height);
    float3 c = seen(p, size);
    if (!ok1(c.z) || c.z > 900.0) {
        // The sky marker is overwritten every invocation, including on
        // camera cuts where this slot used to represent a visible surface.
        half_ambient.Store2(address, uint2(0u, 0u));
        return;
    }
    bool interior = (stencil_tex.Load(int3(p, 0)).g & 8u) != 0u;
    float3 n = raise_normal(p, size, c, true);
    if (!ok3(n)) {
        half_ambient.Store2(address, uint2(0u, 0u));
        return;
    }
    float noise = noise_at(p);
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    RaiseProbe sample = raise_probe(p, size, c.z, n, noise, interior);
    float ao = compute_ao(p, size, c, n, noise, px);
    float window = interior ? raise_window(sample, n) : 0.0;
    float3 rough = 0.0;
    float spec_window = 0.0;
    if (interior && (extra_u & 4u) != 0u) {
        float3 r = reflect(normalize(c), n);
        rough = raise_rough_light(sample, r);
        spec_window = raise_window(sample, r) * saturate(r.z * 2.0);
    }
    uint3 packed = uint3(saturate(float3(ao, window, spec_window)) * 1023.0 + 0.5);
    half_ambient.Store4(address, uint4(asuint(c.z), half_guide(n, interior), pack(sample.diffuse), pack(rough)));
    half_ambient.Store(address + 16u, packed.x | (packed.y << 10u) | (packed.z << 20u));
}

bool upsample_half_ambient(int2 p, float z, float3 n, bool interior, out HalfAmbient result
#ifdef NATIVE60_AMBIENT_HALF_LDS
    , int2 origin
#endif
) {
    result.diffuse = result.rough = 0;
    result.ao = result.window = result.spec_window = 0;
    float weight_sum = 0.0;
    uint interior_bit = interior ? 1u : 0u;
    int2 base = p >> 1;
#ifndef NATIVE60_AMBIENT_HALF_LDS
    int2 last = int2(width / 2u, height / 2u) - 1;
#endif
    float2 fraction = float2(p & 1) * 0.5;
    float depth_limit = max(0.015, 0.018 * z);
    [unroll]
    for (int i = 0; i < 4; ++i) {
        int2 offset = int2(i & 1, i >> 1);
        float2 spatial = float2(offset.x != 0 ? fraction.x : 1.0 - fraction.x,
                                 offset.y != 0 ? fraction.y : 1.0 - fraction.y);
        float w = spatial.x * spatial.y;
        if (w > 0.0) {
#ifdef NATIVE60_AMBIENT_HALF_LDS
            int2 tile = base + offset - origin;
            int slot = tile.y * 5 + tile.x;
            float sample_z = half_neighborhood[slot].z;
            float3 guide_normal = half_neighborhood[slot].guide_normal;
            uint sample_interior = half_neighborhood[slot].interior;
#else
            uint address = half_address(min(base + offset, last));
            uint2 guide = half_ambient.Load2(address);
            float sample_z = asfloat(guide.x);
            float3 guide_normal = unpack_half_guide(guide.y);
            uint sample_interior = guide.y >> 24u;
#endif
            float dz = abs(z - sample_z);
            float normal_match = dot(n, guide_normal);
            // A missing, sky, differently oriented or mixed indoor/outdoor
            // tap triggers original full-rate lighting at this output pixel.
            if (asuint(sample_z) == 0u || dz > depth_limit || normal_match < 0.94 || sample_interior != interior_bit) {
                return false;
            }
            w *= rcp(1.0 + 4.0 * dz / depth_limit + 12.0 * abs(1.0 - normal_match));
#ifdef NATIVE60_AMBIENT_HALF_LDS
            result.diffuse += w * half_neighborhood[slot].diffuse;
            result.rough += w * half_neighborhood[slot].rough;
            float3 filter = half_neighborhood[slot].filters;
#else
            uint3 packed = half_ambient.Load3(address + 8u);
            result.diffuse += w * unpack(packed.x);
            result.rough += w * unpack(packed.y);
            float3 filter = unpack_half_filters(packed.z);
#endif
            result.ao += w * filter.x;
            result.window += w * filter.y;
            result.spec_window += w * filter.z;
            weight_sum += w;
        }
    }
    float inverse = rcp(max(weight_sum, 1e-6));
    result.diffuse *= inverse;
    result.rough *= inverse;
    result.ao *= inverse;
    result.window *= inverse;
    result.spec_window *= inverse;
    return weight_sum > 0.0;
}

[RootSignature(RS_HALF)]
[numthreads(8, 8, 1)]
void apply_half_ambient(uint3 at : SV_DispatchThreadID, uint gi : SV_GroupIndex
#ifdef NATIVE60_AMBIENT_HALF_LDS
    , uint3 group : SV_GroupID
#endif
) {
#ifdef NATIVE60_AMBIENT_HALF_LDS
    int2 origin = int2(group.xy * 4u);
    if (gi < 25u) load_half_neighborhood(gi, origin);
    // init_raise_group also makes the tile visible to all output threads.
#endif
    init_raise_group(gi);
    if (at.x >= width || at.y >= height) return;

    float2 size = float2(width, height);
    int2 lim = int2(width - 1u, height - 1u);
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    if (c.z > 900.0) return;
    bool has_stencil = (extra_u & 1u) != 0u;
    bool has_normal = (extra_u & 2u) != 0u;
    bool has_rough_spec = (extra_u & 4u) != 0u;
    bool is_interior = has_stencil && ((stencil_tex.Load(int3(p, 0)).g & 8u) != 0u);
    float3 n = raise_normal(p, size, c, has_normal);
    float noise = noise_at(p);
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    RaiseProbe sample;
    float3 found_u;
    HalfAmbient half_result;
    bool reused = false;
    if (gs_rcam.valid) {
        reused = upsample_half_ambient(p, c.z, n, is_interior, half_result
#ifdef NATIVE60_AMBIENT_HALF_LDS
            , origin
#endif
        );
    }
    [branch] if (reused) {
        found_u = half_result.diffuse;
    } else {
        sample = raise_probe(p, size, c.z, n, noise, is_interior);
        found_u = sample.diffuse;
    }

    float3 raw_was = unpack(light[p]);
    bool is_bad = garbage(raw_was);
    float3 was = is_bad ? float3(0, 0, 0) : raw_was;
    float left = dot(was, LUMA);

    bool ff_clipped = false;
    was = suppress_firefly(p, lim, was, is_interior, ff_clipped);

    float typical = gs_typical;
    float est_u = max(dot(found_u, LUMA), 1e-6);
    float most_r = lerp(1.0, most, gs_ramp);
    bool is_probe = probe != 0u && (at.x & 15u) == 0u && (at.y & 15u) == 0u;

    float3 written = was;
    bool modified = is_bad || ff_clipped;
    float open = 1.0;

    if (is_interior) {
        // Interior pixel: ALWAYS apply crisp GBuffer-normal contact + corner AO
        // and NEVER let outdoor `typical` suppress dark room / corner bounce!
        [branch] if (reused) {
            open = half_result.ao;
        } else {
            open = compute_ao(p, size, c, n, noise, px);
        }
        float3 found = found_u * open;
        float estimate = max(dot(found, LUMA), 1e-6);
        float has_e = energy(was);

        // Allow genuine screen-space bounce (e.g. sunlit floor patches, ceiling
        // lamps) up to `most_r * estimate`, while stripping residual sky-blue
        // radiance from missed ScreenProbe rays.
        float window_allow;
        if (reused) {
            window_allow = half_result.window;
        } else {
            window_allow = raise_window(sample, n);
        }
        float sky_cap = max(estimate * max(most_r, 2.5), 0.06);
        bool cool_leak = was.b > 1.08 * was.r && has_e > sky_cap * 0.85 && window_allow < 0.45;
        bool sky_leak = (is_sky_tinted(was) && has_e > estimate * 1.25 && window_allow < 0.5) || cool_leak;
        if (sky_leak) {
            float target_l = min(has_e, sky_cap * 0.75);
            float3 warm = found * (target_l / estimate);
            was = lerp(was * (target_l / max(has_e, 1e-6)), warm, 0.85 * (1.0 - window_allow));
            modified = true;
        } else if (has_e > sky_cap * (1.0 + window_allow)) {
            float cap = sky_cap * (1.0 + window_allow);
            was *= cap / max(has_e, 1e-6);
            modified = true;
        }

        // Lift shadowed walls, ceilings, cabinets, shelves, and character backs
        // smoothly to the directional AO-shaded bounce while preserving brighter
        // real screen-space bounces on top.
        float3 lifted = max(was, found);
        if (any(lifted > was + 1e-5)) {
            written = lifted;
            modified = true;
        } else {
            written = was;
        }
    } else {
        // Exterior pixel: preserve the title's natural daylight/sunset/night
        // sky GI, filling only black BVH occlusion holes (porches, under cars,
        // bridges) with AO-shaded bounce.
        float has = dot(was, LUMA);
        float hole = typical > 0.0 ? 1.0 - smoothstep(0.05, 0.25, has / typical) : 1.0;
        if (is_probe || typical < est_u || hole > 0.0 || typical * most < est_u * most_r) {
            [branch] if (reused) {
                open = half_result.ao;
            } else {
                open = compute_ao(p, size, c, n, noise, px);
            }
        }
        float3 found = found_u * open;
        float estimate = max(dot(found, LUMA), 1e-6);
        float top = max(estimate * most_r, typical * most);
        float lack = saturate(1.0 - typical / estimate);
        float lift = max(lack, hole);
        if (has > top) {
            was *= top / max(has, 1e-6);
            modified = true;
        }
        if (lift > 0.0) {
            written = max(was, found * lift);
            modified = true;
        } else {
            written = was;
        }
    }

    if (modified) {
        light[p] = pack(written);
    }

    // Simultaneously clean Rough-Surface Specular GI (`u6`, `(1, 160)`/`(1, 168)`)
    // written by `CS_ScreenProbes_TemporalResolve*`! Eliminates electric sky-
    // blue glow on wooden floors, countertops, tables, and matte/satin indoor
    // materials that smooth `sr_tracing` does not overwrite.
    if (has_rough_spec) {
        float3 raw_sp = unpack(rough_spec[p]);
        bool sp_bad = garbage(raw_sp);
        float3 sp = sp_bad ? float3(0, 0, 0) : raw_sp;
        float sp_e = energy(sp);
        if (is_interior && (sp_bad || sp_e > 1e-4)) {
            float3 sp_u;
            float win_open;
            if (reused) {
                sp_u = half_result.rough;
                win_open = half_result.spec_window;
            } else {
                float3 r = reflect(normalize(c), n);
                sp_u = raise_rough_light(sample, r);
                win_open = raise_window(sample, r) * saturate(r.z * 2.0);
            }
            float3 sp_found = sp_u * (0.35 + 0.65 * open);
            float sp_fl = max(dot(sp_found, LUMA), 1e-5);
            float sp_cap = max(most * 0.85 * sp_fl, 0.025);
            float sp_top = lerp(sp_cap, max(sp_e, sp_cap), win_open * 0.35);
            if (sp_bad || sp_e > sp_top || (is_sky_tinted(sp) && sp_e > sp_fl * 1.15 && win_open < 0.4)) {
                float scale = sp_top / max(sp_e, 1e-6);
                float3 out_sp = sp * min(scale, 1.0);
                float3 room_tint = sp_found * (min(sp_e, sp_top) / sp_fl);
                float tint_w = is_sky_tinted(sp) ? 0.85 : smoothstep(0.5, 0.1, scale);
                out_sp = lerp(out_sp, room_tint, tint_w * (1.0 - win_open * 0.6));
                rough_spec[p] = pack(out_sp);
            }
        } else if (!is_interior && (sp_bad || sp_e > gs_ext_firefly_cap)) {
            rough_spec[p] = sp_bad ? 0u : pack(sp * (gs_ext_firefly_cap / sp_e));
        }
    }

    if (is_probe) {
        uint ignored;
        stats.InterlockedAdd(0u, 1u, ignored);
        stats.InterlockedAdd(4u, uint(min(left, 1000.0) * 256.0), ignored);
        stats.InterlockedAdd(8u, uint(min(dot(found_u * open, LUMA), 1000.0) * 256.0), ignored);
        stats.InterlockedAdd(12u, uint(min(dot(written, LUMA), 1000.0) * 256.0), ignored);
    }
}
"#;
