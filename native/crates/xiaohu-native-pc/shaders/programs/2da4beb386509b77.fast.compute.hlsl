// Fast native HLSL compute stand-in for `2da4beb386509b77` (`CS_AlphTransmissionPrefilterMip`, `render/alpha_blur.rs`).
//
// Copies full-res scene colour (`t_color` -> `u_full`) and builds the 5-level Karis-luminance-weighted,
// foreground-depth-rejected downsample pyramid (`u_mip0..u_mip4`) in one `[16, 16, 1]` group per
// 32x32 full-res block.
//
// The translated pack program (`2da4beb386509b77.3.0.dxil`, 1,132 lines of LLVM IR) emulates Wave64
// on Wave32 with an LDS atomic wave-ID counter at startup, 44 wave shuffle ops, and 13
// `GroupMemoryBarrierWithGroupSync` barriers (including 5 consecutive store-barrier-load-barrier pairs
// to pass 5 scalar floats across two Wave32s). This native rewrite uses `[numthreads(16, 16, 1)]`,
// zero LDS atomics, zero wave ops (wave-size-independent on NVIDIA/AMD/Intel), 64-way parallel
// mip-1 reduction, and 4 ping-pong LDS barriers with exact Karis weighting and depth rejection.
//
// Bindings (matching `render.pack` USUAL `2da4beb386509b77` root signature):
//   b0, space0   : UserData (8 dwords: ud[1].y = table 1, ud[1].z = raw_shifts)
//   b128, space1 : Params   (table 1, entry 9: p[0].xy = half dims, p[1].zw = inv full dims, p[3].z = use_karis)
//   t128, space1 : exp_buf  (table 0, entry 38; ByteAddressBuffer, shift bits 0..1: exp_in at +0, exp_out at +4)
//   t0, space2   : t_depth_mask (table 1, entry 0; dilated foreground alpha depth pyramid, 5 mips)
//   t1, space2   : t_color      (table 1, entry 1; full-res scene colour)
//   t2, space2   : t_karis      (table 0, entry 159; 1x1 Karis exposure weight)
//   t3, space2   : t_depth      (table 1, entry 2; full-res scene depth)
//   u0, space2   : u_full       (table 1, entry 5; full-res copy mip 0)
//   u1, space2   : u_mip3       (table 1, entry 3; 1/16 res)
//   u2, space2   : u_mip1       (table 1, entry 4; 1/4 res)
//   u3, space2   : u_mip0       (table 1, entry 6; 1/2 res)
//   u4, space2   : u_mip4       (table 1, entry 7; 1/32 res)
//   u5, space2   : u_mip2       (table 1, entry 8; 1/8 res)
//   s0, space0   : static sampler 0 (color gather & depth-mask SampleLevel)
//   s1, space0   : static sampler 1 (depth gather)
//
// Made with: dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 2da4beb386509b77.fast.dxil 2da4beb386509b77.fast.compute.hlsl

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

cbuffer Params : register(b128, space1)
{
    uint4 p[4];
};

ByteAddressBuffer   exp_buf      : register(t128, space1);
Texture2D<float4>   t_depth_mask : register(t0, space2);
Texture2D<float4>   t_color      : register(t1, space2);
Texture2D<float4>   t_karis      : register(t2, space2);
Texture2D<float4>   t_depth      : register(t3, space2);

// Non-sequential UAV register order matches `2da4beb386509b77.3.0.dxil` exactly.
RWTexture2D<float4> u_full       : register(u0, space2);
RWTexture2D<float4> u_mip3       : register(u1, space2);
RWTexture2D<float4> u_mip1       : register(u2, space2);
RWTexture2D<float4> u_mip0       : register(u3, space2);
RWTexture2D<float4> u_mip4       : register(u4, space2);
RWTexture2D<float4> u_mip2       : register(u5, space2);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

// Ping-pong LDS (5,120 B total): g_a holds even mips (0: 16x16, 2: 4x4), g_b holds odd mips (1: 8x8, 3: 2x2).
// Depth-mask UVs are computed directly from half-res coordinates to match `2da4beb386509b77` at every mip
// (including Mip 4's lanes (0,0)/(1,0)/(0,1)/(1,1) on non-multiple-of-16 resolutions such as 1704x960).
groupshared float4 g_a[16][16];
groupshared float4 g_b[8][8];

static const float3 LUMA = float3(0.2125f, 0.7154f, 0.0721f);
static const float  EPS  = 1e-4f;

inline float2 half_uv(uint2 hx, uint2 half_dims, float2 inv_full)
{
    return (hx.x < half_dims.x && hx.y < half_dims.y)
        ? (float2(hx * 2u) + 1.0f) * inv_full
        : float2(-1.0f, -1.0f);
}

inline float karis_accept_weight(float3 c, float d, float mask_d, float karis_scale, bool valid)
{
    // Ordered non-zero check (`c > 0 || c < 0`) rejects zero and all-NaN pixels identically to the pack's
    // `fcmp olt || fcmp ogt`; also reject partial-channel NaN (e.g. `(NaN, 1, 0)`) and NaN weights so no
    // NaN can enter or spread through the downsample pyramid.
    const bool nz = any(c > 0.0f) || any(c < 0.0f);
    const bool ok = valid && ((mask_d == 0.0f) || (d < mask_d)) && nz && !any(isnan(c));
    if (!ok)
    {
        return 0.0f;
    }
    const float w = 1.0f / (dot(c, LUMA) * karis_scale + 1.0f);
    return isnan(w) ? 0.0f : w;
}

inline float4 reduce_2x2(
    float4 v00, float2 uv00,
    float4 v10, float2 uv10,
    float4 v01, float2 uv01,
    float4 v11, float2 uv11,
    float lod, float karis_scale)
{
    const bool ok00 = (uv00.x >= 0.0f);
    const bool ok10 = (uv10.x >= 0.0f);
    const bool ok01 = (uv01.x >= 0.0f);
    const bool ok11 = (uv11.x >= 0.0f);

    const float md00 = ok00 ? t_depth_mask.SampleLevel(s0, uv00, lod).x : 0.0f;
    const float md10 = ok10 ? t_depth_mask.SampleLevel(s0, uv10, lod).x : 0.0f;
    const float md01 = ok01 ? t_depth_mask.SampleLevel(s0, uv01, lod).x : 0.0f;
    const float md11 = ok11 ? t_depth_mask.SampleLevel(s0, uv11, lod).x : 0.0f;

    const float w00 = karis_accept_weight(v00.xyz, v00.w, md00, karis_scale, ok00);
    const float w10 = karis_accept_weight(v10.xyz, v10.w, md10, karis_scale, ok10);
    const float w01 = karis_accept_weight(v01.xyz, v01.w, md01, karis_scale, ok01);
    const float w11 = karis_accept_weight(v11.xyz, v11.w, md11, karis_scale, ok11);

    const float  invw  = 1.0f / max(w00 + w10 + w01 + w11, EPS);
    float3 rgb = float3(0.0f, 0.0f, 0.0f);
    float  max_d = 0.0f;
    if (w00 != 0.0f) { rgb += v00.xyz * w00; max_d = max(max_d, v00.w * w00); }
    if (w10 != 0.0f) { rgb += v10.xyz * w10; max_d = max(max_d, v10.w * w10); }
    if (w01 != 0.0f) { rgb += v01.xyz * w01; max_d = max(max_d, v01.w * w01); }
    if (w11 != 0.0f) { rgb += v11.xyz * w11; max_d = max(max_d, v11.w * w11); }
    return float4(rgb * invw, max_d);
}

[numthreads(16, 16, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID)
{
    const uint2 half_dims   = p[0].xy;
    const float2 inv_full   = asfloat(p[1].zw);
    const float karis_scale = (p[3].z != 0u) ? t_karis.Load(int3(0, 0, 0)).x : 0.0f;

    const uint   exp_shift = (ud[1].z & 3u) << 2u;
    const float2 exp_pair  = asfloat(exp_buf.Load2(exp_shift));
    const float  exp_in    = exp_pair.x;
    const float  exp_out   = exp_pair.y;

    const uint2 hx        = gid.xy * 16u + gtid.xy;
    const bool  in_bounds = (hx.x < half_dims.x) && (hx.y < half_dims.y);
    const uint2 fx        = hx * 2u;
    const float2 uv       = in_bounds ? (float2(fx) + 1.0f) * inv_full : float2(-1.0f, -1.0f);

    float4 m0 = float4(0.0f, 0.0f, 0.0f, 0.0f);
    if (in_bounds)
    {
        const float4 r4 = t_color.GatherRed(s0, uv);
        const float4 g4 = t_color.GatherGreen(s0, uv);
        const float4 b4 = t_color.GatherBlue(s0, uv);

        // Full-res copy: .w=(0,0), .z=(1,0), .x=(0,1), .y=(1,1) matching Gather layout.
        u_full[fx + uint2(0u, 0u)] = float4(r4.w, g4.w, b4.w, 1.0f);
        u_full[fx + uint2(1u, 0u)] = float4(r4.z, g4.z, b4.z, 1.0f);
        u_full[fx + uint2(0u, 1u)] = float4(r4.x, g4.x, b4.x, 1.0f);
        u_full[fx + uint2(1u, 1u)] = float4(r4.y, g4.y, b4.y, 1.0f);

        const float  mask0 = t_depth_mask.SampleLevel(s0, uv, 0.0f).x;
        const float4 d4    = t_depth.GatherRed(s1, uv);

        const float3 c0 = float3(r4.w, g4.w, b4.w) * exp_in;
        const float3 c1 = float3(r4.z, g4.z, b4.z) * exp_in;
        const float3 c2 = float3(r4.x, g4.x, b4.x) * exp_in;
        const float3 c3 = float3(r4.y, g4.y, b4.y) * exp_in;

        const float w0 = karis_accept_weight(c0, d4.w, mask0, karis_scale, true);
        const float w1 = karis_accept_weight(c1, d4.z, mask0, karis_scale, true);
        const float w2 = karis_accept_weight(c2, d4.x, mask0, karis_scale, true);
        const float w3 = karis_accept_weight(c3, d4.y, mask0, karis_scale, true);

        const float  invw = 1.0f / max(w0 + w1 + w2 + w3, EPS);
        float3 sum0 = float3(0.0f, 0.0f, 0.0f);
        float  d0   = 0.0f;
        if (w0 != 0.0f) { sum0 += c0 * w0; d0 = max(d0, w0 * d4.w); }
        if (w1 != 0.0f) { sum0 += c1 * w1; d0 = max(d0, w1 * d4.z); }
        if (w2 != 0.0f) { sum0 += c2 * w2; d0 = max(d0, w2 * d4.x); }
        if (w3 != 0.0f) { sum0 += c3 * w3; d0 = max(d0, w3 * d4.y); }
        const float3 rgb0 = sum0 * invw;
        m0 = float4(rgb0, d0);
        u_mip0[hx] = float4(rgb0 * exp_out, 1.0f);
    }

    g_a[gtid.y][gtid.x] = m0;
    GroupMemoryBarrierWithGroupSync();

    const uint2 group_hx = gid.xy * 16u;

    // Mip 1 (8x8 = 64 threads in parallel): matches `2da4beb386509b77` bb9 (child stride 1 in half-res).
    if (gtid.x < 8u && gtid.y < 8u)
    {
        const uint   bx   = gtid.x * 2u;
        const uint   by   = gtid.y * 2u;
        const uint2  base = group_hx + uint2(bx, by);
        const float2 uv00 = half_uv(base,                     half_dims, inv_full);
        const float4 m1   = reduce_2x2(
            g_a[by][bx],           uv00,
            g_a[by][bx + 1u],      half_uv(base + uint2(1u, 0u), half_dims, inv_full),
            g_a[by + 1u][bx],      half_uv(base + uint2(0u, 1u), half_dims, inv_full),
            g_a[by + 1u][bx + 1u], half_uv(base + uint2(1u, 1u), half_dims, inv_full),
            1.0f, karis_scale);
        g_b[gtid.y][gtid.x] = m1;
        if (uv00.x >= 0.0f)
        {
            u_mip1[gid.xy * 8u + gtid.xy] = float4(m1.xyz * exp_out, 1.0f);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Mip 2 (4x4 = 16 threads): matches `2da4beb386509b77` bb12 Morton lanes 0/4/8/12 (child stride 2).
    if (gtid.x < 4u && gtid.y < 4u)
    {
        const uint   bx   = gtid.x * 2u;
        const uint   by   = gtid.y * 2u;
        const uint2  base = group_hx + uint2(gtid.x * 4u, gtid.y * 4u);
        const float2 uv00 = half_uv(base,                     half_dims, inv_full);
        const float4 m2   = reduce_2x2(
            g_b[by][bx],           uv00,
            g_b[by][bx + 1u],      half_uv(base + uint2(2u, 0u), half_dims, inv_full),
            g_b[by + 1u][bx],      half_uv(base + uint2(0u, 2u), half_dims, inv_full),
            g_b[by + 1u][bx + 1u], half_uv(base + uint2(2u, 2u), half_dims, inv_full),
            2.0f, karis_scale);
        g_a[gtid.y][gtid.x] = m2;
        if (uv00.x >= 0.0f)
        {
            u_mip2[gid.xy * 4u + gtid.xy] = float4(m2.xyz * exp_out, 1.0f);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Mip 3 (2x2 = 4 threads): matches `2da4beb386509b77` bb15 Morton lanes 0/16/32/48 (child stride 4).
    if (gtid.x < 2u && gtid.y < 2u)
    {
        const uint   bx   = gtid.x * 2u;
        const uint   by   = gtid.y * 2u;
        const uint2  base = group_hx + uint2(gtid.x * 8u, gtid.y * 8u);
        const float2 uv00 = half_uv(base,                     half_dims, inv_full);
        const float4 m3   = reduce_2x2(
            g_a[by][bx],           uv00,
            g_a[by][bx + 1u],      half_uv(base + uint2(4u, 0u), half_dims, inv_full),
            g_a[by + 1u][bx],      half_uv(base + uint2(0u, 4u), half_dims, inv_full),
            g_a[by + 1u][bx + 1u], half_uv(base + uint2(4u, 4u), half_dims, inv_full),
            3.0f, karis_scale);
        g_b[gtid.y][gtid.x] = m3;
        if (uv00.x >= 0.0f)
        {
            u_mip3[gid.xy * 2u + gtid.xy] = float4(m3.xyz * exp_out, 1.0f);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Mip 4 (1x1 = 1 thread): matches `2da4beb386509b77` bb28 Morton lanes 0/1/2/3 — each lane loads one
    // Mip-3 quadrant from LDS and samples `t_depth_mask` at `group_hx + (dx, dy)` (lod 4.0, point clamp).
    if (gtid.x == 0u && gtid.y == 0u)
    {
        const float2 uv00 = half_uv(group_hx,                     half_dims, inv_full);
        if (uv00.x >= 0.0f)
        {
            const float4 m4 = reduce_2x2(
                g_b[0][0], uv00,
                g_b[0][1], half_uv(group_hx + uint2(1u, 0u), half_dims, inv_full),
                g_b[1][0], half_uv(group_hx + uint2(0u, 1u), half_dims, inv_full),
                g_b[1][1], half_uv(group_hx + uint2(1u, 1u), half_dims, inv_full),
                4.0f, karis_scale);
            u_mip4[gid.xy] = float4(m4.xyz * exp_out, 1.0f);
        }
    }
}
