// Copyright (c) 2026 Native-Game-S (algorithm & constant layout from doomsday-native/doomsday,
// commit e96a388f, shaders_src/src/cs_bilateral_grid.hlsl, GNU GPL-3.0-or-later)
// Adapted and redesigned for Xiaohu Native (`fd46520032208bed`, CS_ComputeLuminanceBilateralGrid,
// StandIn compute replacement):
//   - [numthreads(16, 16, 1)] [WaveSize(32)] (256 threads = 8 warps/CTA vs stock 64 threads = 2 warps):
//     4x fewer serial pixels per thread (16 vs 64) and up to 48/48 warps occupancy (vs 9/48 measured).
//   - Per-warp padded 32-bit histograms (`s_w[8][33]`, `s_v[8][33]`, 2,112 B) + SoA precomputed tile
//     gradients (`s_h*[64]`, `s_v*[64]`, 1,536 B): 3,648 B total LDS (vs 8,196 B bank-conflicted),
//     hoists adapt_tex/exposure_buf/log2/gradients out of the 64x64 inner loop, and replaces stock's
//     8,192 seq_cst LDS atomics per tile with warp-uniform `WaveActiveAllEqual` + `WaveActiveSum`.
//   - Unconditionally uses `scene_tex.SampleLevel` and stock's exact float arithmetic so odd sizes,
//     non-1:1 render scales, and Inf/NaN texels match `render.pack`'s `fd46520032208bed`.
//
// SPDX-License-Identifier: GPL-3.0-or-later
//
// Bindings (matching `render.pack` USUAL `fd46520032208bed` root signature):
//   b0, space0   : UserData (8 dwords: ud[1].y = table 1, ud[1].z = RawShifts)
//   b128, space1 : params_cb (table 1, entry 4; 256 bytes = 16 rows)
//   t128, space1 : exposure_buf (table 0, entry 4; raw buffer, shift in ud[1].z bits 0..1)
//   t0, space2   : adapt_tex (table 1, entry 0)
//   t1, space2   : scene_tex (table 1, entry 1)
//   t2, space2   : blend_tex (table 1, entry 2)
//   u0, space2   : out_grid (table 1, entry 3; RWTexture3D<float4>)
//   s0, space0   : linear clamp static sampler

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

cbuffer ParamsCb : register(b128, space1)
{
    uint4 params_rows[16];
};

ByteAddressBuffer exposure_buf : register(t128, space1);
Texture2D<float4> adapt_tex    : register(t0, space2);
Texture2D<float4> scene_tex    : register(t1, space2);
Texture2D<float4> blend_tex    : register(t2, space2);
RWTexture3D<float4> out_grid   : register(u0, space2);
SamplerState g_linear_clamp    : register(s0, space0);

// 8 warps x 33 bins (stride-33 avoids bank conflicts on both NVIDIA and AMD), 32-bit exact integer sums.
groupshared uint  s_w[8][33];
groupshared uint  s_v[8][33];
// Tile-invariant horizontal and vertical 3-stop gradients (SoA: 0-way bank conflicts for consecutive lanes).
groupshared float s_hr[64];
groupshared float s_hg[64];
groupshared float s_hb[64];
groupshared float s_vr[64];
groupshared float s_vg[64];
groupshared float s_vb[64];

inline float lmul(float a, float b)
{
    return (a == 0.0f || b == 0.0f) ? 0.0f : (a * b);
}

[WaveSize(32)]
[numthreads(16, 16, 1)]
void main(
    uint3 gid  : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    uint  gidx : SV_GroupIndex)
{
    const uint warp = gidx >> 5u;
    const uint lane = gidx & 31u;

    // 1. One-store-per-thread zeroing of all 8 x 32 histogram bins.
    s_w[warp][lane] = 0u;
    s_v[warp][lane] = 0u;

    // 2. Load loop-invariant parameters from root CBV (b128, space1), raw SRV (t128, space1), and adapt_tex.
    const uint  exposure_shift = (ud[1].z & 3u) << 2u;
    const float exposure       = asfloat(exposure_buf.Load(exposure_shift));

    const float4 adapt4  = adapt_tex.Load(int3(4, 0, 0));
    const float  min_lum = adapt4.y;
    const float  max_lum = adapt4.z;
    const float3 adapt_v = adapt_tex.Load(int3(2, 0, 0)).xyz;
    const float3 adapt_h = adapt_tex.Load(int3(3, 0, 0)).xyz;

    const uint2  p0_raw      = params_rows[0].xy;
    const float  blend_base  = asfloat(p0_raw.x);
    const float  blend_scale = asfloat(p0_raw.y);
    const bool   blend_en    = (p0_raw.x != 0u);

    const float4 p16        = asfloat(params_rows[1]);
    const uint   p44_u      = params_rows[2].w;
    const float  vig_weight = asfloat(p44_u);
    const bool   vig_en     = (p44_u != 0u);
    const float4 p48        = asfloat(params_rows[3]);
    const float4 p64        = asfloat(params_rows[4]);
    const float4 p80        = asfloat(params_rows[5]);
    const float4 p96        = asfloat(params_rows[6]);
    const float4 p112       = asfloat(params_rows[7]);
    const float4 p128       = asfloat(params_rows[8]);
    const float4 p144       = asfloat(params_rows[9]);
    const float4 p160       = asfloat(params_rows[10]);
    const float4 p176       = asfloat(params_rows[11]);
    const float4 p192       = asfloat(params_rows[12]);
    const float4 p208       = asfloat(params_rows[13]);
    const float  min_w      = asfloat(params_rows[14].x);
    const uint4  p240_u     = params_rows[15];
    const float2 inv_size   = float2(asfloat(p240_u.x), asfloat(p240_u.y));
    const uint2  img_size   = uint2(p240_u.z, p240_u.w);

    const uint tile_x = gid.x << 6u;
    const uint tile_y = gid.y << 6u;

    // 3. Precompute the 64 horizontal and 64 vertical gradient colors for this 64x64 tile once.
    if (gidx < 64u)
    {
        const float3 h0     = max(min_w, mad(p192.w, adapt_h.x, p144.yzw));
        const float3 h1_raw = max(min_w, mad(p208.x, adapt_h.y, p160.yzw));
        const float3 h2     = max(min_w, mad(p208.y, adapt_h.z, p176.yzw));
        const float3 h1     = mad(p208.w, mad(h2 + h0, 0.5f, -h1_raw), h1_raw);

        const float  px_c   = float(tile_x + gidx) + 0.5f;
        const float  uv_x   = px_c * inv_size.x;
        const float  t_h_lo = saturate(saturate(p192.z * uv_x) + p160.x);
        const float  t_h_hi = saturate(saturate(p192.y * saturate(mad(inv_size.x, px_c, -p176.x))) - p192.x);
        const float3 h_lo   = lerp(h0, h1, t_h_lo);
        const float3 h_hi   = lerp(h1, h2, t_h_hi);
        const float3 h_col  = lerp(h_lo, h_hi, uv_x);
        s_hr[gidx] = h_col.r;
        s_hg[gidx] = h_col.g;
        s_hb[gidx] = h_col.b;
    }
    else if (gidx < 128u)
    {
        const uint   oy     = gidx - 64u;
        const float3 v0     = max(min_w, mad(p128.z, adapt_v.x, p80.xyz));
        const float3 v1_raw = max(min_w, mad(p128.w, adapt_v.y, p96.xyz));
        const float3 v2     = max(min_w, mad(p144.x, adapt_v.z, p112.xyz));
        const float3 v1     = mad(p208.z, mad(v2 + v0, 0.5f, -v1_raw), v1_raw);

        const float  py_c   = float(tile_y + oy) + 0.5f;
        const float  uv_y   = py_c * inv_size.y;
        const float  t_v_lo = saturate(saturate(p128.y * uv_y) + p80.w);
        const float  t_v_hi = saturate(saturate(p128.x * saturate(mad(inv_size.y, py_c, -p96.w))) - p112.w);
        const float3 v_lo   = lerp(v0, v1, t_v_lo);
        const float3 v_hi   = lerp(v1, v2, t_v_hi);
        const float3 v_col  = lerp(v_lo, v_hi, uv_y);
        s_vr[oy] = v_col.r;
        s_vg[oy] = v_col.g;
        s_vb[oy] = v_col.b;
    }

    // Barrier 1 of 2: histograms zeroed and tile gradients ready.
    GroupMemoryBarrierWithGroupSync();

    const float eps       = 1e-8f;
    const float log_min   = log2(min_lum + eps);
    const float log_max   = log2(max_lum + eps);
    const float log_range = max(eps, log_max - log_min);
    const float inv_range = 1.0f / log_range;

    // 4. Accumulate 4x4 pixels per thread across the 64x64 tile.
    [loop]
    for (uint j = 0u; j < 4u; ++j)
    {
        const uint   oy    = gtid.y + (j << 4u);
        const uint   py    = tile_y + oy;
        const float3 v_col = float3(s_vr[oy], s_vg[oy], s_vb[oy]);
        const float  py_c  = float(py) + 0.5f;
        const float  uv_y  = py_c * inv_size.y;
        const float  dy_vig = mad(inv_size.y, py_c, -p16.y);

        [loop]
        for (uint k = 0u; k < 4u; ++k)
        {
            const uint ox = gtid.x + (k << 4u);
            const uint px = tile_x + ox;

            if (px < img_size.x && py < img_size.y)
            {
                const float  uv_x      = (float(px) + 0.5f) * inv_size.x;
                const float3 scene_col = scene_tex.SampleLevel(g_linear_clamp, float2(uv_x, uv_y), 0.0f).rgb;

                const float3 h_col = float3(s_hr[ox], s_hg[ox], s_hb[ox]);
                float3 col = (scene_col * v_col) * h_col;

                if (blend_en)
                {
                    float vig = 0.0f;
                    if (vig_en)
                    {
                        const float dx_vig = uv_x - p16.x;
                        const float rx = mad(p48.y, dy_vig, p48.x * dx_vig) * p16.z;
                        const float ry = mad(p48.w, dy_vig, p48.z * dx_vig) * p16.w;
                        const float r2 = max(0.0f, p64.w * mad(rx, rx, mad(ry, ry, -p64.x)));
                        float w_curve;
                        if (r2 < 1.0f)
                        {
                            w_curve = 1.0f - exp2(-10.0f * r2);
                        }
                        else
                        {
                            w_curve = asfloat(0x3F7F8034u) + ((r2 > 1.0f) ? exp2(10.0f * (r2 - 2.0f)) : 0.0f);
                        }
                        vig = vig_weight * w_curve;
                    }
                    const float  alpha = saturate(mad(saturate(vig), blend_scale, blend_base));
                    const float3 bcol  = blend_tex.SampleLevel(g_linear_clamp, float2(uv_x, uv_y), 0.0f).rgb;
                    col = lerp(col, bcol, alpha);
                }

                const float3 col_exp = col * exposure;
                const float  lum     = mad(0.0721f, col_exp.b, mad(0.2125f, col_exp.r, 0.7154f * col_exp.g));
                const float  lum_c   = min(max(lum, min_lum), max_lum);
                const float  t       = (inv_range == 0.0f) ? 0.0f : (log2(lum_c + eps) - log_min) * inv_range;
                const float  tc      = saturate(t);
                const float  fbin    = tc * 31.0f;
                const uint   b0      = min(31u, (uint)fbin);
                const uint   b1      = min(31u, b0 + 1u);
                float        f1      = frac(fbin);
                if (f1 >= 1.0f)
                {
                    f1 = asfloat(0x3F7FFFFFu);
                }
                const float  f0      = 1.0f - f1;
                const float  t512    = tc * 512.0f;

                const uint w0   = ((uint)(f0 * 512.0f)) & 0xFFFFu;
                const uint v0_q = ((uint)(t512 * f0)) & 0xFFFFu;
                const uint w1   = ((uint)(f1 * 512.0f)) & 0xFFFFu;
                const uint v1_q = ((uint)(t512 * f1)) & 0xFFFFu;

                // Fast path for uniform-luminance warps (sky, road, walls): 1 non-atomic update per warp.
                if (WaveActiveAllEqual(b0))
                {
                    const uint sw0 = WaveActiveSum(w0);
                    const uint sv0 = WaveActiveSum(v0_q);
                    const uint sw1 = WaveActiveSum(w1);
                    const uint sv1 = WaveActiveSum(v1_q);
                    if (WaveIsFirstLane())
                    {
                        s_w[warp][b0] += sw0;
                        s_v[warp][b0] += sv0;
                        if (sw1 != 0u)
                        {
                            s_w[warp][b1] += sw1;
                            s_v[warp][b1] += sv1;
                        }
                    }
                }
                else
                {
                    InterlockedAdd(s_w[warp][b0], w0);
                    InterlockedAdd(s_v[warp][b0], v0_q);
                    if (w1 != 0u)
                    {
                        InterlockedAdd(s_w[warp][b1], w1);
                        InterlockedAdd(s_v[warp][b1], v1_q);
                    }
                }
            }
        }
    }

    // Barrier 2 of 2: all 8 warp histograms complete.
    GroupMemoryBarrierWithGroupSync();

    // 5. Reduce the 8 warp histograms into the 32 output slices of out_grid.
    if (gidx < 32u)
    {
        uint total_w_q = 0u;
        uint total_v_q = 0u;
        [unroll]
        for (uint w = 0u; w < 8u; ++w)
        {
            total_w_q += s_w[w][gidx];
            total_v_q += s_v[w][gidx];
        }
        const float sum_w       = float(total_w_q) * (1.0f / 512.0f);
        const float sum_v       = float(total_v_q) * (1.0f / 512.0f);
        const float sum_log_lum = (total_w_q != 0u || total_v_q != 0u)
            ? mad(sum_v, log_range, lmul(sum_w, log_min))
            : 0.0f;
        out_grid[uint3(gid.x, gid.y, gidx)] = float4(sum_log_lum, sum_w, sum_log_lum, sum_log_lum);
    }
}
