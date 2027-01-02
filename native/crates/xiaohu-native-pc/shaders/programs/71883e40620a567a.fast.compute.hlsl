// 71883e40620a567a, compute, bit-exact fast traced resolve (`render/mirror_rest.rs`, `XIAOHU_NATIVE_PC_MIRROR_RESOLVE_FAST=1`).
//
// Runs in place of the pack's `CS_TemporalResolve2_Opaque_FrameStatistics` on traced reflection frames (including when `mirror_rest` is off or
// Ray Reconstruction is on), using the exact root signature and direct register bindings of `FAST_FORMS` (`render/stand_in.rs`):
// - Hardware SM 6.6 `float16_t` RNE (`-enable-16bit-types -Gis`) replaces 200+/px 14-instruction software f32->f16 RNE emulation in the 5x5 loop and confidence math.
// - Single `groupshared float4 g_cells[144]` (128-bit `LDS.128` loads, supporting both 8x8 half-res and 12x12 full-res tiles) and dedicated `g_tile_flag`
//   cut 4 barriers + 2 LDS atomics down to 2 barriers + 0 LDS atomics.
// - Candidate deduplication skips redundant `eval_reproj_err` texture loads and `decode_oct12_prev` when reprojection candidates hit the same pixel,
//   and caches the winning `(best_pnm, best_pd, best_pn)` to eliminate 2 texture loads + 1 `rsqrt` in Step 9.
//
// Made with:
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Gis -enable-16bit-types -Qstrip_reflect -Qstrip_debug -Fo 71883e40620a567a.fast.dxil 71883e40620a567a.fast.compute.hlsl
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Gis -enable-16bit-types -Qstrip_reflect -Qstrip_debug -D TABLED=1 -Fo 71883e40620a567a.fast.tabled.dxil 71883e40620a567a.fast.compute.hlsl

#if TABLED
#define CLASS t5
#define PAST_NOTE t10
#define FLAG t11
#else
#define FLAG t5
#define CLASS t10
#define PAST_NOTE t11
#endif

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };
cbuffer PassCb : register(b128, space1) { float4 passCb[49]; };
cbuffer PastCb : register(b129, space1) { float4 pastCb[30]; };

ByteAddressBuffer lightBuf : register(t128, space1);
ByteAddressBuffer eyeBuf : register(t129, space1);
ByteAddressBuffer wasLightBuf : register(t130, space1);

Texture2D<float4> colourTex : register(t0, space2);
Texture2D<float4> depthTex : register(t1, space2);
Texture2D<uint4> cellTex : register(t2, space2);
Texture2D<float4> pastDepthTex : register(t3, space2);
Texture2D<float4> pastNormalTex : register(t4, space2);
Texture2D<uint4> flagTex : register(FLAG, space2);
Texture2D<float4> moveTex : register(t6, space2);
Texture2D<float4> toneTex : register(t7, space2);
Buffer<uint4> tileBuf : register(t8, space2);
Texture2D<float4> hitTex : register(t9, space2);
Texture2D<uint4> classTex : register(CLASS, space2);
Texture2D<uint4> pastNoteTex : register(PAST_NOTE, space2);
Texture2D<float4> pastColourTex : register(t12, space2);
Texture2D<float4> normalTex : register(t13, space2);

RWByteAddressBuffer countBuf : register(u0, space2);
RWBuffer<uint4> laterBuf : register(u1, space2);
RWTexture2D<uint4> noteOut : register(u2, space2);
#if TABLED
ByteAddressBuffer tables : register(t252, space1);
#define PLAIN 512u
#define PACKED 576u
#define NO_VIEW 999999u
uint Listed(uint entry) { return min(tables.Load(((ud[1].y + entry) >> 5u) << 2u) & 0x0fffffffu, NO_VIEW); }
#else
RWTexture2D<uint4> packedOut : register(u3, space2);
RWTexture2D<float4> plainOut : register(u4, space2);
#endif

groupshared float4 g_cells[144];
groupshared uint g_tile_flag;

static uint Nudge(uint i) { return ((ud[2].w >> (i << 1u)) & 3u) << 2u; }

#define PASS(o) (passCb[(o) >> 4][((o) >> 2) & 3])
#define PAST(o) (pastCb[(o) >> 4][((o) >> 2) & 3])
#define PASS_U(o) asuint(PASS(o))
#define EYE(o) (Nudge(1u) + (o))

static float lmul(float a, float b) {
    return select(min(abs(a), abs(b)) < asfloat(0x00800000u), 0.0f, a * b);
}

static float lmul_1(float checked, float other) {
    return select(abs(checked) < asfloat(0x00800000u), 0.0f, checked * other);
}

static float fmax_gcn(float a, float b) {
    uint ua = asuint(a);
    uint ub = asuint(b);
    uint o = ua | ub;
    return select((o & 0x7fffffffu) == 0u, asfloat(ua & ub), max(a, b));
}

static float fmin_gcn(float a, float b) {
    uint ua = asuint(a);
    uint ub = asuint(b);
    uint o = ua | ub;
    return select((o & 0x7fffffffu) == 0u, asfloat(o), min(a, b));
}

static float med3_gcn(float a, float b, float c) {
    float lo = min(a, b);
    float hi = max(a, b);
    float mid = max(lo, min(hi, c));
    bool any_nan = ((asuint(a) & 0x7fffffffu) > 0x7f800000u)
                || ((asuint(b) & 0x7fffffffu) > 0x7f800000u)
                || ((asuint(c) & 0x7fffffffu) > 0x7f800000u);
    return select(any_nan, min(lo, c), mid);
}

static float rcp_rounded(float a) {
    uint ab = asuint(a);
    uint r0 = asuint(1.0f / a);
    uint ma = (ab & 0x7fffffu) | 0x800000u;
    uint e1 = ((ab >> 23u) & 255u) - 1u;
    bool normal = e1 <= 250u;
    uint mr = (r0 & 0x7fffffu) | 0x800000u;
    int  d  = asint(ma * mr);
    float inv = (asfloat(r0 & 0x7fffffffu) * asfloat(ab & 0x7f800000u)) * asfloat(0x34000000u);
    int  off = (int)round((float)d * inv);
    uint rb  = r0 - asuint(off);
    uint mr1 = (rb & 0x7fffffu) | 0x800000u;
    int  d2  = asint((ma * mr1) << 1u);
    int  ima = asint(ma);
    uint down = select(d2 > ima, 1u, 0u);
    uint up   = select(d2 < -ima, 1u, 0u);
    uint rb2  = (rb - down) + up;
    return asfloat(select(normal, rb2, r0));
}

// Hardware SM 6.6 IEEE-754 f32->f16 RNE quantization (`-enable-16bit-types -Gis`), bit-identical to software RNE.
static float quant_f16_rne(float x) {
    precise float16_t h = (float16_t)x;
    return (float)h;
}

static uint f32_to_f16_rne(float x) {
    precise float16_t h = (float16_t)x;
    return f32tof16((float)h);
}

static uint udiv_exact(uint n, uint d) {
    if (d == 0u) return (n == 0u) ? 2u : (n + 1u);
    return n / d;
}

static float3 rgb_to_tm_ycocg(float3 rgb, float exp_k, float tm_k) {
    float r_s = lmul(exp_k, rgb.x);
    float g_s = lmul(exp_k, rgb.y);
    float b_s = lmul(exp_k, rgb.z);
    float rb_sum = lmul(exp_k, rgb.z + rgb.x);
    float rb_hd  = lmul(exp_k, (rgb.x - rgb.z) * 0.5f);

    float lum = mad(asfloat(0x3d93a92au), b_s, mad(asfloat(0x3e59999au), r_s, asfloat(0x3f372474u) * g_s));
    float inv_tm = 1.0f / mad(lum, tm_k, 1.0f);

    float rt = lmul(r_s, inv_tm);
    float gt = lmul(g_s, inv_tm);
    float bt = lmul(b_s, inv_tm);
    float rbt = lmul(inv_tm, rb_sum);
    float co = lmul(rb_hd, inv_tm);

    float r4 = 0.25f * rt;
    float g2 = 0.5f * gt;
    float y  = mad(0.25f, rbt, g2);
    float cg = mad(-0.25f, bt, mad(gt, 0.5f, -r4));
    return float3(y, co, cg);
}

static float3 decode_oct12_prev(float3 raw_rgb) {
    uint r8 = (uint)(255.0f * raw_rgb.x);
    uint g8 = (uint)(255.0f * raw_rgb.y);
    uint b8 = (uint)(255.0f * raw_rgb.z);
    uint p0 = (g8 << 8u) | r8;
    uint p1 = (b8 << 16u) | p0;
    float ox = mad(asfloat(0x3a000801u), (float)(p0 & 4095u), -1.0f);
    float oy = mad(asfloat(0x3a000801u), (float)((p1 >> 12u) & 4095u), -1.0f);
    float oz = (1.0f - abs(ox)) - abs(oy);
    float t = saturate(-oz);
    float ay = select(0.0f <= oy, -t, t) + oy;
    float ax = select(0.0f <= ox, -t, t) + ox;
    float inv_len = rsqrt(mad(oz, oz, mad(ax, ax, ay * ay)));
    return float3(lmul_1(ay, inv_len), lmul_1(ax, inv_len), lmul_1(oz, inv_len));
}

static float eval_reproj_err(
    int2 coord,
    float2 inv_dim,
    float3 m432, float3 m448, float3 m464,
    float3 refl_origin,
    out float4 out_pnm,
    out float out_pd,
    out float3 out_pn
) {
    float4 nm_s = pastNormalTex.Load(int3(coord, 0));
    float  pd_s = pastDepthTex.Load(int3(coord, 0)).x;
    out_pnm = nm_s;
    out_pd = pd_s;

    float ndc_x = mad(((float)coord.x + 0.5f) * 2.0f, inv_dim.x, -1.0f);
    float ndc_y = mad(-(((float)coord.y + 0.5f) * 2.0f), inv_dim.y, 1.0f);

    float r0 = mad(m448.x, ndc_x, mad(m448.y, ndc_y, m448.z));
    float r1 = mad(m432.x, ndc_x, mad(m432.y, ndc_y, m432.z));
    float r2 = mad(m464.x, ndc_x, mad(m464.y, ndc_y, m464.z));

    float3 pn = decode_oct12_prev(nm_s.xyz);
    out_pn = pn;

    float inv_r = rsqrt(mad(r2, r2, mad(r1, r1, r0 * r0)));
    float v0 = lmul(inv_r, r0);
    float v1 = lmul(inv_r, r1);
    float v2 = lmul(inv_r, r2);

    float pd_abs = abs(pd_s);
    float d0 = mad(pd_abs, -r0, refl_origin.x);
    float d1 = mad(pd_abs, -r1, refl_origin.y);
    float d2 = mad(pd_abs, -r2, refl_origin.z);

    float ndotv2 = mad(v2, pn.z, mad(v1, pn.y, lmul(v0, pn.x))) * 2.0f;
    float r_dir0 = mad(inv_r, r0, -lmul(ndotv2, pn.x));
    float r_dir1 = mad(inv_r, r1, -lmul(ndotv2, pn.y));
    float r_dir2 = mad(inv_r, r2, -lmul(ndotv2, pn.z));

    float d_len2 = mad(d2, d2, mad(d1, d1, d0 * d0));
    float d_len  = sqrt(d_len2);
    float d_dot_r = mad(r_dir2, d2, mad(r_dir1, d1, lmul(r_dir0, d0)));
    return abs(mad(-d_len, d_dot_r, d_len2));
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint gidx : SV_GroupIndex) {
    if (gidx == 0u) {
        g_tile_flag = 0u;
    }

    uint tid = gidx;
    uint lane = WaveGetLaneIndex();
    uint g_idx = gid.x + ud[2].z;

    uint tile_pack = WaveReadLaneFirst(tileBuf[min(g_idx >> 2u, 134217727u)].x);
    uint tile_ox = tile_pack & 0xffffu;
    uint tile_oy = tile_pack >> 16u;

    uint local_x = ((g_idx & 1u) << 3u) | (((tid >> 2u) & 3u) << 1u) | (tid & 1u);
    uint local_y = ((g_idx & 2u) << 2u) | ((tid >> 4u) << 1u) | ((tid >> 1u) & 1u);
    int px = (int)(local_x + tile_ox);
    int py = (int)(local_y + tile_oy);

    float4 c48 = passCb[3];
    float2 c0 = passCb[0].xy;
    float c144_x = PASS(0x90);

    float fpx = (float)px;
    float fpy = (float)py;
    float u_norm = lmul_1(fpx + 0.5f, c48.z);
    float v_norm = lmul_1(fpy + 0.5f, c48.w);
    int hx = (int)lmul(c0.x, u_norm);
    int hy = (int)lmul(c0.y, v_norm);

    uint scale = WaveReadLaneFirst((uint)round(lmul(c48.x, rcp_rounded(c0.x))));
    float tm_tex0 = toneTex.Load(int3(0, 0, 0)).x;
    float tm_k = asfloat(WaveReadLaneFirst(asuint(lmul(c144_x, tm_tex0))));

    uint tile_px = (uint)px & ~7u;
    uint tile_py = (uint)py & ~7u;
    uint base_hx = udiv_exact(tile_px, scale) - 2u;
    uint base_hy = udiv_exact(tile_py, scale) - 2u;

    float2 light = asfloat(lightBuf.Load2(Nudge(0u)));
    float exp0 = light.x;

    uint wide = (scale >= 2u && (c48.x == c0.x * (float)scale) && (c48.y == c0.y * (float)scale)) ? 8u : 12u;
    uint cell_count = wide * wide;
    [loop]
    for (uint cell = tid; cell < cell_count; cell += 64u) {
        uint tx = (wide == 8u) ? (cell & 7u) : (cell / 12u);
        uint ty = (wide == 8u) ? (cell >> 3u) : (cell % 12u);
        int gx = (int)(tx + base_hx);
        int gy = (int)(ty + base_hy);
        int clx = (int)med3_gcn((float)gx, 0.0f, c0.x - 1.0f);
        int cly = (int)med3_gcn((float)gy, 0.0f, c0.y - 1.0f);
        int sx = clx * (int)scale;
        int sy = cly * (int)scale;

        uint pack_v = cellTex.Load(int3(clx, cly, 0)).x;
        float3 hit_rgb;
        uint ox = 0u;
        uint oy = 0u;
        [branch]
        if (pack_v == 0xffffffffu) {
            float d0 = depthTex.Load(int3(sx, sy, 0)).x;
            if ((0.0f < d0) || (0.0f > d0)) {
                hit_rgb = colourTex.Load(int3(sx, sy, 0)).xyz;
            } else {
                hit_rgb = float3(0.0f, 0.0f, 0.0f);
            }
        } else {
            ox = (pack_v >> 24u) & 1u;
            oy = (pack_v >> 25u) & 1u;
            hit_rgb = colourTex.Load(int3(sx + (int)ox, sy + (int)oy, 0)).xyz;
        }

        float3 ycc = rgb_to_tm_ycocg(hit_rgb, exp0, tm_k);
        uint packed_xy = f32_to_f16_rne((float)((uint)sx + ox))
                       | (f32_to_f16_rne((float)((uint)sy + oy)) << 16u);
        uint lds_idx = (wide == 8u) ? ((tx << 3u) | ty) : (tx * 12u + ty);
        g_cells[lds_idx] = float4(ycc, asfloat(packed_xy));
    }

    // Barrier 1: synchronizes g_cells writes and g_tile_flag=0 across both Wave32s.
    GroupMemoryBarrierWithGroupSync();

    uint mat_meta = flagTex.Load(int3(px, py, 0)).y;
    bool oob_x = (int)c48.x <= px;
    bool oob_y = (int)c48.y <= py;
    bool bit2  = ((mat_meta >> 2u) & 1u) == 1u;
    bool zero_m = (mat_meta == 0u);
    bool active = (!oob_x) && (!oob_y) && (!bit2) && (!zero_m);
    uint act_u = active ? 1u : 0u;

    uint act_x = WaveReadLaneAt(act_u, lane ^ 1u);
    uint act_y = WaveReadLaneAt(act_u, lane ^ 2u);
    uint act_d = WaveReadLaneAt(act_u, lane ^ 3u);

    bool set_tile_flag = false;

    [branch]
    if (active) {
        float cur_depth = depthTex.Load(int3(px, py, 0)).x;
        uint2 c512_xy = uint2(PASS_U(0x200), PASS_U(0x204));
        float4 hit_info = hitTex.Load(int3(hx, hy, 0));

        float2 t32_8  = asfloat(eyeBuf.Load2(EYE(0x8u)));
        float4 t32_16 = asfloat(eyeBuf.Load4(EYE(0x10u)));
        float4 t32_32 = asfloat(eyeBuf.Load4(EYE(0x20u)));
        float  t32_48 = asfloat(eyeBuf.Load(EYE(0x30u)));
        float3 c608_160 = pastCb[10].xyz;

        uint h0 = (uint)(py & ~1) * 1664525u + 1013904223u;
        uint h1 = (h0 + (uint)(px & ~1)) * 1664525u + 1013904223u;
        uint h2 = (h1 * 1664525u) + h0;
        h2 ^= (h2 >> 16u);
        uint h3 = (h1 ^ (h1 >> 16u)) + (h2 * 1664525u);
        uint hx_r = (h3 ^ (h3 >> 16u)) + c512_xy.x;
        uint h4 = (h3 * 1664525u) + h2;
        uint hy_r = (h4 ^ (h4 >> 16u)) + c512_xy.y;

        bool match_x = (px == (int)((hx_r & 1u) | (uint)(px & ~1)));
        bool match_y = (py == (int)((hy_r & 1u) | (uint)(py & ~1)));
        bool is_full_res = (c48.x == c0.x);
        bool use_center_lds = is_full_res || (match_x && match_y);

        float lin_z = lmul(t32_8.x, 1.0f / ((t32_8.y + 1.0f) - cur_depth));
        float hit_dist = mad(c608_160.z, hit_info.w, mad(c608_160.x, hit_info.y, lmul(c608_160.y, hit_info.z)));

        uint lx = (uint)hx - base_hx;
        uint ly = (uint)hy - base_hy;

        float3 center_ycc = float3(0.0f, 0.0f, 0.0f);
        if (use_center_lds) {
            uint c_idx = lx * wide + ly;
            center_ycc = g_cells[c_idx].xyz;
        }
        bool cy_nz  = (0.0f < center_ycc.x) || (0.0f > center_ycc.x);
        bool cco_nz = (0.0f < center_ycc.y) || (0.0f > center_ycc.y);
        bool ccg_nz = (0.0f < center_ycc.z) || (0.0f > center_ycc.z);

        float ndc_x = mad(u_norm, 2.0f, -1.0f);
        float ndc_y = mad(1.0f - v_norm, 2.0f, -1.0f);

        float ray_y = mad(t32_16.w, ndc_x, mad(ndc_y, t32_32.x, t32_32.y));
        float ray_z = mad(t32_32.z, ndc_x, mad(ndc_y, t32_32.w, t32_48));
        float ray_x = mad(t32_16.x, ndc_x, mad(ndc_y, t32_16.y, t32_16.z));

        float pos_y = lmul(ray_y, lin_z);
        float pos_z = lmul(ray_z, lin_z);
        float pos_x = lmul(ray_x, lin_z);

        float4 nm_s = normalTex.Load(int3(px, py, 0));
        float rough_cur = nm_s.w;

        uint nr8 = (uint)(255.0f * nm_s.x);
        uint ng8 = (uint)(255.0f * nm_s.y);
        uint nb8 = (uint)(255.0f * nm_s.z);
        uint np0 = (ng8 << 8u) | nr8;
        uint np1 = (nb8 << 16u) | np0;
        float nox = mad(asfloat(0x3a000801u), (float)(np0 & 4095u), -1.0f);
        float noy = mad(asfloat(0x3a000801u), (float)((np1 >> 12u) & 4095u), -1.0f);
        float noz = (1.0f - abs(nox)) - abs(noy);
        float nt = saturate(-noz);
        float nax = select(0.0f <= nox, -nt, nt) + nox;
        float nay = select(0.0f <= noy, -nt, nt) + noy;
        float n_inv = rsqrt(mad(noz, noz, mad(nax, nax, nay * nay)));
        float3 cur_n = float3(lmul(nax, n_inv), lmul(nay, n_inv), lmul(n_inv, noz));
        float n_sign = (0.0f <= cur_n.z) ? 1.0f : -1.0f;

        // 5x5 spatial YCoCg mean & variance over g_cells (single 128-bit LDS load + hardware f16 RNE).
        float cx_f16 = quant_f16_rne(fpx);
        float cy_f16 = quant_f16_rne(fpy);
        float3 sum_m1 = float3(0.0f, 0.0f, 0.0f);
        float3 sum_m2 = float3(0.0f, 0.0f, 0.0f);
        float w_sum = 0.0f;

        [loop]
        for (int row = -2; row <= 2; ++row) {
            uint row_base = ((uint)row + lx) * wide;
            [loop]
            for (int col = -2; col <= 2; ++col) {
                float4 c_val = g_cells[((uint)col + ly) + row_base];
                float ny  = c_val.x;
                float nco = c_val.y;
                float ncg = c_val.z;
                bool n_nz = (0.0f < ny) || (0.0f > ny)
                         || (0.0f < nco) || (0.0f > nco)
                         || (0.0f < ncg) || (0.0f > ncg);
                if (n_nz) {
                    uint nxy = asuint(c_val.w);
                    float dx_h = quant_f16_rne(f16tof32(nxy & 0xffffu) - cx_f16);
                    float dy_h = quant_f16_rne(f16tof32(nxy >> 16u) - cy_f16);
                    float d2_h = quant_f16_rne(quant_f16_rne(dx_h * dx_h) + quant_f16_rne(dy_h * dy_h));
                    float den_h = quant_f16_rne(mad(d2_h, 5.0f, 1.0f));
                    float w_h = quant_f16_rne(1.0f / den_h);

                    sum_m1.x = mad(w_h, ny,  sum_m1.x);
                    sum_m1.y = mad(w_h, nco, sum_m1.y);
                    sum_m1.z = mad(w_h, ncg, sum_m1.z);
                    sum_m2.x = mad(ny * ny,   w_h, sum_m2.x);
                    sum_m2.y = mad(nco * nco, w_h, sum_m2.y);
                    sum_m2.z = mad(ncg * ncg, w_h, sum_m2.z);
                    w_sum = quant_f16_rne(w_h + w_sum);
                }
            }
        }

        float inv_wsum = 1.0f / w_sum;
        float3 mean_ycc = float3(lmul(inv_wsum, sum_m1.x), lmul(inv_wsum, sum_m1.y), lmul(inv_wsum, sum_m1.z));
        float3 var_ycc = float3(
            mad(inv_wsum, sum_m2.x, -(mean_ycc.x * mean_ycc.x)),
            mad(inv_wsum, sum_m2.y, -(mean_ycc.y * mean_ycc.y)),
            mad(inv_wsum, sum_m2.z, -(mean_ycc.z * mean_ycc.z))
        );
        float3 std_ycc = sqrt(abs(var_ycc));

        bool center_zero = (!cy_nz) && (!cco_nz) && (!ccg_nz);
        bool use_mean_center = center_zero && (0.0f < w_sum);
        float3 cur_ycc = use_mean_center ? mean_ycc : center_ycc;

        uint mat_id = classTex.Load(int3(px, py, 0)).y & 7u;

        float inv_ns = 1.0f / mad(n_inv, noz, n_sign);
        float onb_k = lmul(cur_n.y, inv_ns);
        float onb_b = lmul(onb_k, cur_n.y) - n_sign;
        float onb_c_u = lmul(onb_k, cur_n.x);
        float onb_c_s = lmul(onb_c_u, n_sign);
        float onb_a = mad(lmul(cur_n.x, inv_ns), lmul(cur_n.x, n_sign), -1.0f);

        float curv = 0.0f;
        [branch]
        if ((act_x != 0u) && (act_y != 0u) && (act_d != 0u)) {
            float3 n_qx = float3(
                asfloat(WaveReadLaneAt(asuint(cur_n.x), lane ^ 1u)),
                asfloat(WaveReadLaneAt(asuint(cur_n.y), lane ^ 1u)),
                asfloat(WaveReadLaneAt(asuint(cur_n.z), lane ^ 1u))
            );
            float3 p_qx = float3(
                asfloat(WaveReadLaneAt(asuint(pos_x), lane ^ 1u)),
                asfloat(WaveReadLaneAt(asuint(pos_y), lane ^ 1u)),
                asfloat(WaveReadLaneAt(asuint(pos_z), lane ^ 1u))
            );
            float3 dn_x = cur_n - n_qx;
            float3 dp_x = float3(pos_x, pos_y, pos_z) - p_qx;
            float ln_x = sqrt(mad(dn_x.z, dn_x.z, mad(dn_x.y, dn_x.y, dn_x.x * dn_x.x)));
            float lp_x = sqrt(mad(dp_x.z, dp_x.z, mad(dp_x.y, dp_x.y, dp_x.x * dp_x.x)));
            float c0_k = lmul(ln_x, 1.0f / max(asfloat(0x3951b717u), lp_x));

            float3 n_qy = float3(
                asfloat(WaveReadLaneAt(asuint(cur_n.x), lane ^ 2u)),
                asfloat(WaveReadLaneAt(asuint(cur_n.y), lane ^ 2u)),
                asfloat(WaveReadLaneAt(asuint(cur_n.z), lane ^ 2u))
            );
            float3 p_qy = float3(
                asfloat(WaveReadLaneAt(asuint(pos_x), lane ^ 2u)),
                asfloat(WaveReadLaneAt(asuint(pos_y), lane ^ 2u)),
                asfloat(WaveReadLaneAt(asuint(pos_z), lane ^ 2u))
            );
            float3 dn_y = cur_n - n_qy;
            float3 dp_y = float3(pos_x, pos_y, pos_z) - p_qy;
            float ln_y = sqrt(mad(dn_y.z, dn_y.z, mad(dn_y.y, dn_y.y, dn_y.x * dn_y.x)));
            float lp_y = sqrt(mad(dp_y.z, dp_y.z, mad(dp_y.y, dp_y.y, dp_y.x * dp_y.x)));
            float c1_k = mad(ln_y, 1.0f / max(asfloat(0x3951b717u), lp_y), c0_k);

            float3 n_qd = float3(
                asfloat(WaveReadLaneAt(asuint(cur_n.x), lane ^ 3u)),
                asfloat(WaveReadLaneAt(asuint(cur_n.y), lane ^ 3u)),
                asfloat(WaveReadLaneAt(asuint(cur_n.z), lane ^ 3u))
            );
            float3 p_qd = float3(
                asfloat(WaveReadLaneAt(asuint(pos_x), lane ^ 3u)),
                asfloat(WaveReadLaneAt(asuint(pos_y), lane ^ 3u)),
                asfloat(WaveReadLaneAt(asuint(pos_z), lane ^ 3u))
            );
            float3 dn_d = cur_n - n_qd;
            float3 dp_d = float3(pos_x, pos_y, pos_z) - p_qd;
            float ln_d = sqrt(mad(dn_d.z, dn_d.z, mad(dn_d.y, dn_d.y, dn_d.x * dn_d.x)));
            float lp_d = sqrt(mad(dp_d.z, dp_d.z, mad(dp_d.y, dp_d.y, dp_d.x * dp_d.x)));
            float c2_k = mad(ln_d, 1.0f / max(asfloat(0x3951b717u), lp_d), c1_k);
            curv = asfloat(0x3eaaaaabu) * c2_k;
        }

        float3 c480 = passCb[30].xyz;
        float4 m416   = pastCb[26];
        float4 m432_v = pastCb[27];
        float4 m448_v = pastCb[28];
        float4 m464_v = pastCb[29];

        float3 p432 = passCb[27].xyz;
        float3 p448 = passCb[28].xyz;
        float3 p464 = passCb[29].xyz;

        float hit_t = abs(hit_info.x);
        float inv_ray_len = rsqrt(mad(ray_z, ray_z, mad(ray_x, ray_x, ray_y * ray_y)));
        float3 v_dir = float3(lmul(inv_ray_len, ray_y), lmul(inv_ray_len, ray_x), lmul(inv_ray_len, ray_z));
        float vn2 = mad(v_dir.z, cur_n.z, mad(v_dir.y, cur_n.x, lmul(v_dir.x, cur_n.y))) * 2.0f;
        float3 r_dir = float3(
            mad(inv_ray_len, ray_x, -lmul(vn2, cur_n.x)),
            mad(inv_ray_len, ray_y, -lmul(vn2, cur_n.y)),
            mad(inv_ray_len, ray_z, -lmul(vn2, cur_n.z))
        );

        float3 refl_origin = float3(
            mad(r_dir.y, hit_t, c480.y + (pos_y - hit_info.z)),
            mad(r_dir.x, hit_t, c480.x + (pos_x - hit_info.y)),
            mad(r_dir.z, hit_t, c480.z + (pos_z - hit_info.w))
        );

        float3 r_hit = float3(lmul(r_dir.x, hit_t), lmul(r_dir.y, hit_t), lmul(r_dir.z, hit_t));
        float rh_n = mad(cur_n.z, r_hit.z, mad(cur_n.y, r_hit.y, lmul(r_hit.x, cur_n.x)));
        float rh_t = mad(lmul(cur_n.x, n_sign), r_hit.z, mad(onb_c_s, r_hit.y, lmul(r_hit.x, onb_a)));
        float rh_b = mad(cur_n.y, r_hit.z, mad(onb_b, r_hit.y, lmul(r_hit.x, onb_c_u)));
        float inv_curv_den = 1.0f / mad(curv + curv, rh_n, 1.0f);
        float lt = lmul(inv_curv_den, rh_t);
        float lb = lmul(inv_curv_den, rh_b);
        float ln = lmul(rh_n, inv_curv_den);

        float3 virt_p;
        virt_p.x = mad(-ln, cur_n.x, mad(lb, onb_c_u, lmul(lt, onb_a))) + pos_x;
        virt_p.y = mad(-ln, cur_n.y, mad(lb, onb_b, lmul(lt, onb_c_s))) + pos_y;
        virt_p.z = mad(-ln, cur_n.z, mad(lb, cur_n.y, lmul(lt, lmul(cur_n.x, n_sign)))) + pos_z;

        float hn2 = mad(hit_info.w, cur_n.z, mad(hit_info.y, cur_n.x, lmul(hit_info.z, cur_n.y))) * 2.0f;
        float3 h_refl = float3(
            mad(cur_n.x, -hn2, hit_info.y),
            mad(cur_n.y, -hn2, hit_info.z),
            mad(cur_n.z, -hn2, hit_info.w)
        );
        float3 d1_p = virt_p - h_refl;

        // Candidate 1: curved virtual reflection point
        float c1_w   = m464_v.w + mad(m448_v.w, d1_p.z, mad(m432_v.w, d1_p.y, lmul(m416.w, d1_p.x)));
        float c1_x_h = m464_v.x + mad(m448_v.x, d1_p.z, mad(m432_v.x, d1_p.y, lmul(m416.x, d1_p.x)));
        float c1_y_h = m464_v.y + mad(m448_v.y, d1_p.z, mad(m432_v.y, d1_p.y, lmul(m416.y, d1_p.x)));
        float inv_c1w = 1.0f / c1_w;
        float c1_fx = round(mad(c48.x, mad(lmul(c1_x_h, inv_c1w), 0.5f, 0.5f), -0.5f));
        float c1_fy = round(mad(mad(lmul(c1_y_h, inv_c1w), -0.5f, 0.5f), c48.y, -0.5f));
        int2 c1_i = int2((int)c1_fx, (int)c1_fy);
        bool c1_valid = ((c1_i.x | c1_i.y) >= 0) && (c48.x > (float)c1_i.x) && (c48.y > (float)c1_i.y);

        float best_err = asfloat(0x7f7fffffu);
        int2  best_xy  = int2(-1, -1);
        float4 best_pnm = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float  best_pd  = 0.0f;
        float3 best_pn  = float3(0.0f, 0.0f, 0.0f);

        [branch]
        if (c1_valid) {
            best_err = eval_reproj_err(c1_i, c48.zw, p432, p448, p464, refl_origin, best_pnm, best_pd, best_pn);
            best_xy = c1_i;
        }

        // Candidate 2: surface motion vector reprojection (skip exact duplicate of Candidate 1)
        float2 mv_scale = asfloat(eyeBuf.Load2(EYE(0x4cu)));
        float2 mv = moveTex.Load(int3(px, py, 0)).xy;
        float c2_fx = round(mad(mad(mv_scale.x, mv.x, u_norm), c48.x, -0.5f));
        float c2_fy = round(mad(mad(mv_scale.y, mv.y, v_norm), c48.y, -0.5f));
        int2 c2_i = int2((int)c2_fx, (int)c2_fy);
        bool c2_valid = ((c2_i.x | c2_i.y) >= 0) && (c48.x > (float)c2_i.x) && (c48.y > (float)c2_i.y);
        bool c2_dup = c1_valid && (c2_i.x == c1_i.x) && (c2_i.y == c1_i.y);

        [branch]
        if (c2_valid && !c2_dup) {
            float4 pnm2;
            float pd2;
            float3 pn2;
            float err2 = eval_reproj_err(c2_i, c48.zw, p432, p448, p464, refl_origin, pnm2, pd2, pn2);
            if (err2 < best_err) {
                best_xy = int2(c2_i.x, -c2_i.y);
                best_pnm = pnm2;
                best_pd = pd2;
                best_pn = pn2;
            }
            best_err = fmin_gcn(err2, best_err);
        }

        // Candidate 3: straight virtual-depth parallax reprojection (skip exact duplicate of Candidate 1 or 2)
        float tot_z = hit_t + lin_z;
        float3 p3 = float3(lmul(ray_x, tot_z), lmul(ray_y, tot_z), lmul(ray_z, tot_z));
        float c3_w   = m464_v.w + mad(m448_v.w, p3.z, mad(m432_v.w, p3.y, lmul(m416.w, p3.x)));
        float c3_x_h = m464_v.x + mad(m448_v.x, p3.z, mad(m432_v.x, p3.y, lmul(m416.x, p3.x)));
        float c3_y_h = m464_v.y + mad(m448_v.y, p3.z, mad(m432_v.y, p3.y, lmul(m416.y, p3.x)));
        float inv_c3w = 1.0f / c3_w;
        float c3_fx = round(mad(c48.x, mad(lmul(c3_x_h, inv_c3w), 0.5f, 0.5f), -0.5f));
        float c3_fy = round(mad(mad(lmul(c3_y_h, inv_c3w), -0.5f, 0.5f), c48.y, -0.5f));
        int2 c3_i = int2((int)c3_fx, (int)c3_fy);
        bool c3_valid = ((c3_i.x | c3_i.y) >= 0) && (c48.x > (float)c3_i.x) && (c48.y > (float)c3_i.y);
        bool c3_dup = (c1_valid && (c3_i.x == c1_i.x) && (c3_i.y == c1_i.y))
                   || (c2_valid && (c3_i.x == c2_i.x) && (c3_i.y == c2_i.y));

        [branch]
        if (c3_valid && !c3_dup) {
            float4 pnm3;
            float pd3;
            float3 pn3;
            float err3 = eval_reproj_err(c3_i, c48.zw, p432, p448, p464, refl_origin, pnm3, pd3, pn3);
            if (err3 < best_err) {
                best_xy = int2(c3_i.x, -c3_i.y);
                best_pnm = pnm3;
                best_pd = pd3;
                best_pn = pn3;
            }
            best_err = fmin_gcn(err3, best_err);
        }

        // History fetch & disocclusion validation (reuses cached best_pd, best_pnm, best_pn!)
        int2 prev_coord = int2(abs(best_xy.x), abs(best_xy.y));
        float3 prev_col = pastColourTex.Load(int3(prev_coord, 0)).xyz;

        float3 prev_ycc = prev_col;
        uint prev_meta = 0u;
        float conf_h = 1.0f;
        uint prev_d_neg = 0u;
        uint hist_ok = 0u;

        bool prev_col_nz = (0.0f < prev_col.x) || (0.0f > prev_col.x)
                        || (0.0f < prev_col.y) || (0.0f > prev_col.y)
                        || (0.0f < prev_col.z) || (0.0f > prev_col.z);

        [branch]
        if ((best_xy.x != -1) && prev_col_nz) {
            float pd_v = best_pd;
            float c768_y = PASS(0x304);
            float pexp0 = asfloat(wasLightBuf.Load(Nudge(2u)));
            prev_meta = pastNoteTex.Load(int3(prev_coord, 0)).x;

            prev_ycc = rgb_to_tm_ycocg(prev_col, pexp0, tm_k);

            float pd_abs = abs(pd_v);
            float d_err0 = abs(pd_abs - lin_z);
            float d_err1 = abs(c768_y + (((-lin_z) - hit_dist) + pd_abs));
            float d_err = fmin_gcn(d_err0, d_err1);
            float d_thr = asfloat(0x3e19999au) * fmax_gcn(asfloat(0x3727c5acu), lin_z);

            prev_d_neg = (0.0f > pd_v) ? 1u : 0u;
            uint mat_ok = (((prev_meta >> 13u) & 7u) == mat_id) ? 1u : 0u;
            hist_ok = (d_err < d_thr) ? mat_ok : 0u;

            [branch]
            if (best_xy.y >= 0) {
                float ndotn = mad(cur_n.z, best_pn.z, mad(cur_n.x, best_pn.y, lmul(cur_n.y, best_pn.x)));
                float dr = abs(rough_cur - best_pnm.w) + asfloat(0xbca3d70au);
                float w_r = saturate(lmul_1(dr, -50.0f));
                float w_n = saturate(asfloat(0x42c8000du) * (ndotn + asfloat(0xbf7d70a4u)));
                conf_h = quant_f16_rne(mad(w_r, w_n, 0.0f));

                if ((10000.0f < hit_t) || (10000.0f > hit_t)) {
                    float w_r2 = saturate(5.0f * rough_cur);
                    float w_e  = saturate(mad((best_err + asfloat(0xbd4ccccdu)) + w_r2, asfloat(0x3f86bca2u), 0.0f));
                    float w_e_h = quant_f16_rne(w_e);
                    float inv_c_h = quant_f16_rne(1.0f - conf_h);
                    conf_h = quant_f16_rne(mad(w_e_h, inv_c_h, conf_h));
                }
            }
        }

        float4 c640 = passCb[40];
        float  c400_y = PASS(0x194);

        float var_out = lmul(tm_k, std_ycc.x);
        uint  hist_len = 1u;
        float3 out_ycc = mean_ycc;

        if (hist_ok == 0u) {
            var_out = fmax_gcn(c400_y, fmax_gcn(fmax_gcn(var_out, asfloat(0x3ecccccd)), c640.y));
        } else {
            uint c624_y = PASS_U(0x274);
            [branch]
            if (c624_y == 0u) {
                var_out = fmax_gcn(c400_y, fmax_gcn(fmax_gcn(var_out, asfloat(0x3ecccccd)), c640.y));
            } else {
                uint4 c128 = asuint(passCb[8]);
                int max_hist = min((int)c128.x, 31);
                int prev_len = (prev_d_neg == 0u) ? (int)((prev_meta >> 10u) & 7u) : max_hist;
                float prev_var = (prev_d_neg == 0u) ? (asfloat(0x3c010204u) * (float)(prev_meta & 127u)) : 0.0f;
                int eff_len = (prev_d_neg == 0u) ? ((prev_len == 0) ? max_hist : prev_len) : max_hist;
                hist_len = (uint)min(max_hist, eff_len + 1);

                float lo_k = quant_f16_rne(mad(conf_h, 1.0f, 1.0f));
                float hi_k = quant_f16_rne(mad(conf_h, 2.0f, 2.0f));
                float span_k = mad(hi_k, 1.0f, -lo_k);

                float dy_hist = abs(prev_ycc.x - mean_ycc.x);
                float d_excess = mad(-lo_k, std_ycc.x, dy_hist);
                float inv_span = 1.0f / lmul(span_k, std_ycc.x);
                float clamp_w = saturate(lmul(-d_excess, inv_span) + 1.0f);

                int pow_len = (int)(1u << (((uint)hist_len - 1u) & 31u));
                float alpha_base = (cy_nz || cco_nz || ccg_nz)
                    ? (1.0f - (1.0f / (float)min(max_hist, pow_len)))
                    : asfloat(0x3f7ae148u);
                float alpha = fmax_gcn(0.25f, lmul_1(clamp_w, alpha_base));

                var_out = mad(asfloat(0x3f666666u), prev_var - var_out, var_out);

                uint c160_x = PASS_U(0xa0);
                float3 cl_prev = prev_ycc;
                [branch]
                if (c160_x != 0u) {
                    float du = mad((float)prev_coord.x + 0.5f, c48.z, -u_norm);
                    float dv = mad((float)prev_coord.y + 0.5f, c48.w, -v_norm);
                    float uv_d = sqrt(mad(du, du, dv * dv));
                    float box_t = saturate(var_out + var_out);
                    float box_k = mad(asfloat(c128.w) - asfloat(c128.z), box_t, asfloat(c128.z));

                    float3 b_hi = float3(
                        mad(box_k, std_ycc.x, mean_ycc.x),
                        mad(box_k, std_ycc.y, mean_ycc.y),
                        mad(box_k, std_ycc.z, mean_ycc.z)
                    );
                    float3 b_lo = float3(
                        mad(-box_k, std_ycc.x, mean_ycc.x),
                        mad(-box_k, std_ycc.y, mean_ycc.y),
                        mad(-box_k, std_ycc.z, mean_ycc.z)
                    );

                    float3 cl_box = float3(
                        med3_gcn(prev_ycc.x, b_lo.x, b_hi.x),
                        med3_gcn(prev_ycc.y, b_lo.y, b_hi.y),
                        med3_gcn(prev_ycc.z, b_lo.z, b_hi.z)
                    );
                    float box_blend = saturate((-uv_d) * 50.0f + 1.0f) * clamp_w;
                    cl_prev = float3(
                        mad(box_blend, prev_ycc.x - cl_box.x, cl_box.x),
                        mad(prev_ycc.y - cl_box.y, box_blend, cl_box.y),
                        mad(prev_ycc.z - cl_box.z, box_blend, cl_box.z)
                    );
                }

                out_ycc = float3(
                    mad(cl_prev.x - cur_ycc.x, alpha, cur_ycc.x),
                    mad(cl_prev.y - cur_ycc.y, alpha, cur_ycc.y),
                    mad(cl_prev.z - cur_ycc.z, alpha, cur_ycc.z)
                );
            }
        }

        float exp1 = light.y;
        uint c672_x = PASS_U(0x2a0);

        float r_tm = (out_ycc.y + out_ycc.x) - out_ycc.z;
        float g_tm = out_ycc.z + out_ycc.x;
        float b_tm = (out_ycc.x - out_ycc.y) - out_ycc.z;

        float lum_out = mad(asfloat(0x3d93a92au), b_tm, mad(asfloat(0x3e59999au), r_tm, asfloat(0x3f372474u) * g_tm));
        float inv_un_tm = 1.0f / mad(-lum_out, tm_k, 1.0f);

        float3 out_rgb = float3(
            lmul(exp1, lmul(inv_un_tm, r_tm)),
            lmul(exp1, lmul(inv_un_tm, g_tm)),
            lmul(exp1, lmul(inv_un_tm, b_tm))
        );

        [branch]
        if (c672_x != 0u) {
            float r_c = med3_gcn(out_rgb.x, 0.0f, 65408.0f);
            float g_c = med3_gcn(out_rgb.y, 0.0f, 65408.0f);
            float b_c = med3_gcn(out_rgb.z, 0.0f, 65408.0f);
            float max_c = fmax_gcn(fmax_gcn(fmax_gcn(asfloat(0x37800000u), r_c), g_c), b_c);
            uint e_bits = (asuint(max_c) + 125845504u) & 0x7f800000u;
            float e_f = asfloat(e_bits);
            uint pr = asuint(e_f + r_c) & 511u;
            uint pg = asuint(e_f + g_c) << 9u;
            uint pb = asuint(e_f + b_c) << 18u;
            uint pe = (e_bits << 4u) + 268435456u;
            uint packed = pe | pb | pg | pr;
#if TABLED
            RWTexture2D<uint4> packedOut = ResourceDescriptorHeap[Listed(PACKED)];
#endif
            packedOut[int2(px, py)] = packed;
        } else {
#if TABLED
            RWTexture2D<float4> plainOut = ResourceDescriptorHeap[Listed(PLAIN)];
#endif
            plainOut[int2(px, py)] = float4(out_rgb.x, out_rgb.y, out_rgb.z, 0.0f);
        }

        uint hl_cl = min(hist_len, 7u);
        uint v_q = (uint)(127.0f * saturate(var_out));
        noteOut[int2(px, py)] = (mat_id << 13u) | (hl_cl << 10u) | v_q;

        float r_w = saturate(200.0f * (rough_cur + asfloat(0xbc23d70au)));
        if (c640.y < lmul_1(r_w, var_out)) {
            set_tile_flag = true;
        }
    }

    if (WaveActiveAnyTrue(set_tile_flag) && WaveIsFirstLane()) {
        g_tile_flag = 1u;
    }

    // Barrier 2: synchronizes g_tile_flag writes before tid == 0 reads it.
    GroupMemoryBarrierWithGroupSync();

    if (tid == 0u) {
        uint tile_flag = g_tile_flag;
        uint c640_z = PASS_U(0x288);
        if (!(c640_z != 0u && tile_flag == 0u)) {
            uint old_idx;
            countBuf.InterlockedAdd(Nudge(15u), 1u, old_idx);

            uint tile_w = (uint)(0.125f * c48.x);
            uint packed = (tile_flag << 24u) | (tile_w * ((uint)py >> 3u) + ((uint)px >> 3u));
            laterBuf[min(old_idx, 134217727u)] = packed;
        }
    }
}
