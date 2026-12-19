// xiaohu-dxc: -Gis
// Optimized SM 6.6 compute shader replacement candidate for 71883e40620a567a
// Specular/reflection temporal reprojection & 5x5 YCoCg variance denoiser ([WaveSize(32)], 64x1x1).
// Exact ABI & bit-exact semantics (-O3 -Gis); compiled for 1M and 2M view heaps.
#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };
ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

// Reduced LDS: 257 dwords (1028 B) vs 385 dwords (1540 B) in baseline (-33.2%).
// [0] = wave counter (reset to 0 by wave 1 before Barrier 2) then tile_flag, [1..64] = packed f16 xy, [65..256] = 3x f32 YCoCg.
groupshared uint g_lds[257];

// Exact GCN v_mul_legacy_f32 (two-sided): 0/denorm * anything = +0.0f.
static float lmul(float a, float b) {
    return select(min(abs(a), abs(b)) < asfloat(0x00800000u), 0.0f, a * b);
}

// Exact one-sided legacy_mul when baseline checks only one operand's exponent.
static float lmul_1(float checked, float other) {
    return select(abs(checked) < asfloat(0x00800000u), 0.0f, checked * other);
}

// Exact GCN v_max_f32 signed-zero tie-break: when both are +/-0, AND sign bits.
static float fmax_gcn(float a, float b) {
    uint ua = asuint(a);
    uint ub = asuint(b);
    uint o = ua | ub;
    return select((o & 0x7fffffffu) == 0u, asfloat(ua & ub), max(a, b));
}

// Exact GCN v_min_f32 signed-zero tie-break: when both are +/-0, OR sign bits.
static float fmin_gcn(float a, float b) {
    uint ua = asuint(a);
    uint ub = asuint(b);
    uint o = ua | ub;
    return select((o & 0x7fffffffu) == 0u, asfloat(o), min(a, b));
}

// Exact GCN v_med3_f32(a, b, c) including NaN fallback to min(min(a, b), c).
static float med3_gcn(float a, float b, float c) {
    float lo = min(a, b);
    float hi = max(a, b);
    float mid = max(lo, min(hi, c));
    bool any_nan = ((asuint(a) & 0x7fffffffu) > 0x7f800000u)
                || ((asuint(b) & 0x7fffffffu) > 0x7f800000u)
                || ((asuint(c) & 0x7fffffffu) > 0x7f800000u);
    return select(any_nan, min(lo, c), mid);
}

// Exact translator Lower::rcp_rounded: moves host 1/a to the correctly rounded reciprocal
// for normal exponents 1..=251 (leaves zero/denorm/Inf/NaN and exp > 251 untouched).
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

// Exact f32 -> f16 RNE matching baseline's pure IEEE/integer sequence bit-for-bit on all 2^32 inputs
// (incl. |x| >= 65520 -> 0x7c00 Inf and NaN payload, independent of host f32tof16 rounding/clamping).
static uint f32_to_f16_rne(float x) {
    uint u = asuint(x);
    uint a = u & 0x7fffffffu;
    uint c = min(a, 1199566848u); // 0x477ff000 = 65520.0f
    uint e = max(c >> 23u, 113u);
    float magic = asfloat((e << 23u) + 109051904u); // + (13u << 23u)
    uint r = asuint(asfloat(c) + magic);
    uint norm = e * 0xff800400u + r; // e * -8387584 + r
    uint nan_v = ((a >> 13u) | 512u) + 108938240u;
    uint body = select(a > 0x7f800000u, nan_v, norm);
    uint sign_bias = ((u >> 16u) & 32768u) + 0xf97e3c00u; // -109167616
    return (body + sign_bias) & 65535u;
}

static float quant_f16_rne(float x) {
    return f16tof32(f32_to_f16_rne(x));
}

// Exact replacement for baseline 43-inst software unsigned division (including d == 0 corner).
static uint udiv_exact(uint n, uint d) {
    if (d == 0u) return (n == 0u) ? 2u : (n + 1u);
    return n / d;
}

static uint shift_add(uint off, uint sh) {
    return max(off + sh, off);
}

static uint table_entry(uint table_base, uint byte_off) {
    return table_lists.Load(((table_base + byte_off) >> 5u) << 2u);
}

static ByteAddressBuffer open_raw(uint e, out uint base_shift) {
    bool in_heap = (e >> 31u) != 0u;
    uint slot = select(in_heap, HEAP_VIEW_SLOT, min(e, NULL_SLOT));
    uint sh_slot = select(in_heap, 0u, min(e, 2097151u));
    uint sh = view_shifts.Load(sh_slot << 2u);
    uint heap_off = (e << 4u) | ((e >> 26u) & 12u);
    base_shift = select(in_heap, heap_off, sh);
    return ResourceDescriptorHeap[slot];
}

static ByteAddressBuffer open_cbv(uint e, out uint base_off) {
    bool in_heap = (e >> 31u) != 0u;
    uint slot = select(in_heap, HEAP_VIEW_SLOT, min(e, NULL_SLOT));
    base_off = select(in_heap, e << 4u, 0u);
    return ResourceDescriptorHeap[slot];
}

// Exact RGB * exp_k -> tonemapped YCoCg (matches baseline Loop 1 & BB 4347).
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

// Exact 24-bit Oct12 normal decode (one-sided lmul_1 normalization as in 3447/3727/4063/4527).
// Returns float3(nx, ny, nz) where nx=channel_y_swiz, ny=channel_x_swiz, nz=z (exact baseline component roles).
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

// Exact reprojection candidate error evaluation (shared by candidates 1, 2, 3 in 3447/3727/4063).
static float eval_reproj_err(
    Texture2D<float4> tex_prev_nm,
    Texture2D<float4> tex_prev_d,
    int2 coord,
    float2 coord_f,
    float2 inv_dim,
    float3 m432, float3 m448, float3 m464,
    float3 refl_origin
) {
    float3 nm_s = tex_prev_nm.Load(int3(coord.x, coord.y, 0)).xyz;
    float  pd_s = tex_prev_d.Load(int3(coord.x, coord.y, 0)).x;

    float ndc_x = mad((coord_f.x + 0.5f) * 2.0f, inv_dim.x, -1.0f);
    float ndc_y = mad(-((coord_f.y + 0.5f) * 2.0f), inv_dim.y, 1.0f);

    // Note exact baseline ray component order:
    // r0 = m448.x*ndc_x + m448.y*ndc_y + m448.z
    // r1 = m432.x*ndc_x + m432.y*ndc_y + m432.z
    // r2 = m464.x*ndc_x + m464.y*ndc_y + m464.z
    float r0 = mad(m448.x, ndc_x, mad(m448.y, ndc_y, m448.z));
    float r1 = mad(m432.x, ndc_x, mad(m432.y, ndc_y, m432.z));
    float r2 = mad(m464.x, ndc_x, mad(m464.y, ndc_y, m464.z));

    float3 pn = decode_oct12_prev(nm_s); // (ay, ax, oz) normalized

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
    // Initialize g_lds[0] once before Barrier 1 (used as wave counter, then self-reset to 0 for tile_flag).
    if (gidx == 0u) {
        g_lds[0] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    // Layout-independent wave/thread numbering (matches baseline): guarantees tid == wave_base + lane
    // with lane == WaveGetLaneIndex() for any D3D wave-to-thread assignment (incl. interleaved/reversed).
    // Because there are exactly 2 waves, wave_base == 32u runs strictly after both +32 atomics complete,
    // so subtracting 64u atomically resets g_lds[0] to 0 before Barrier 2 with zero race and zero extra barrier.
    uint lane = WaveGetLaneIndex();
    uint wave_base = 0u;
    if (lane == 0u) {
        InterlockedAdd(g_lds[0], 32u, wave_base);
        if (wave_base != 0u) {
            uint dummy_prev;
            InterlockedAdd(g_lds[0], 0xffffffc0u, dummy_prev);
        }
    }
    wave_base = WaveReadLaneFirst(wave_base);
    uint tid = wave_base + lane;

    uint g_idx = gid.x + ud[2].z;
    uint t0_base = ud[1].x;
    uint t1_base = ud[1].y;

    // 1. Tile coordinate from typed buffer t1+0 & Morton Z-order decode of tid (0..63)
    Buffer<float4> buf_tiles = ResourceDescriptorHeap[min(table_entry(t1_base, 0u), NULL_SLOT)];
    uint tile_pack = WaveReadLaneFirst(asuint(buf_tiles[min(g_idx >> 2u, 134217727u)].x));
    uint tile_ox = tile_pack & 0xffffu;
    uint tile_oy = tile_pack >> 16u;

    uint local_x = ((g_idx & 1u) << 3u) | (((tid >> 2u) & 3u) << 1u) | (tid & 1u);
    uint local_y = ((g_idx & 2u) << 2u) | ((tid >> 4u) << 1u) | ((tid >> 1u) & 1u);
    int px = (int)(local_x + tile_ox);
    int py = (int)(local_y + tile_oy);

    // 2. Load primary CBV (t0+4128) & exposure/tonemap setup
    uint cb0_off;
    ByteAddressBuffer buf_cb0 = open_cbv(table_entry(t0_base, 4128u), cb0_off);
    float4 c48 = asfloat(buf_cb0.Load4(min(cb0_off + 48u, 0x7fffffc0u))); // width, height, inv_w, inv_h
    float2 c0  = asfloat(buf_cb0.Load2(min(cb0_off +  0u, 0x7fffffc0u))); // half_w, half_h
    float  c144_x = asfloat(buf_cb0.Load(min(cb0_off + 144u, 0x7fffffc0u)));

    float fpx = (float)px;
    float fpy = (float)py;
    float u_norm = lmul_1(fpx + 0.5f, c48.z);
    float v_norm = lmul_1(fpy + 0.5f, c48.w);
    int hx = (int)lmul(c0.x, u_norm);
    int hy = (int)lmul(c0.y, v_norm);

    // Half-res ratio & tonemap scale (uniform; uses exact rcp_rounded on 1/c0.x as in baseline)
    uint scale = WaveReadLaneFirst((uint)round(lmul(c48.x, rcp_rounded(c0.x))));
    Texture2D<float4> tex_tm = ResourceDescriptorHeap[min(table_entry(t0_base, 2752u), NULL_SLOT)];
    float tm_tex0 = tex_tm.Load(int3(0, 0, 0)).x;
    float tm_k = asfloat(WaveReadLaneFirst(asuint(lmul(c144_x, tm_tex0))));

    uint tile_px = (uint)px & ~7u;
    uint tile_py = (uint)py & ~7u;
    uint base_hx = udiv_exact(tile_px, scale) - 2u;
    uint base_hy = udiv_exact(tile_py, scale) - 2u;

    // 3. Populate 8x8 tile into LDS (baseline Loop 1 always runs exactly 1 iteration for tid in 0..63!)
    uint tx = tid & 7u;
    uint ty = tid >> 3u;
    int gx = (int)(tx + base_hx);
    int gy = (int)(ty + base_hy);
    int clx = (int)med3_gcn((float)gx, 0.0f, c0.x - 1.0f);
    int cly = (int)med3_gcn((float)gy, 0.0f, c0.y - 1.0f);

    int sx = clx * (int)scale;
    int sy = cly * (int)scale;

    Texture2D<float4> tex_pack  = ResourceDescriptorHeap[min(table_entry(t1_base, 192u), NULL_SLOT)];
    Texture2D<float4> tex_depth = ResourceDescriptorHeap[min(table_entry(t0_base, 3008u), NULL_SLOT)];
    Texture2D<float4> tex_hit   = ResourceDescriptorHeap[min(table_entry(t1_base, 416u), NULL_SLOT)];

    uint pack_v = asuint(tex_pack.Load(int3(clx, cly, 0)).x);
    float3 hit_rgb;
    uint ox = 0u;
    uint oy = 0u;
    [branch]
    if (pack_v == 0xffffffffu) {
        float d0 = tex_depth.Load(int3(sx, sy, 0)).x;
        if ((0.0f < d0) || (0.0f > d0)) {
            hit_rgb = tex_hit.Load(int3(sx, sy, 0)).xyz;
        } else {
            hit_rgb = float3(0.0f, 0.0f, 0.0f);
        }
    } else {
        ox = (pack_v >> 24u) & 1u;
        oy = (pack_v >> 25u) & 1u;
        hit_rgb = tex_hit.Load(int3(sx + (int)ox, sy + (int)oy, 0)).xyz;
    }

    // Open exposure buffer t0+704 ONCE (reused at output stage for +4!)
    uint sh_exp;
    ByteAddressBuffer buf_exp = open_raw(table_entry(t0_base, 704u), sh_exp);
    float exp0 = asfloat(buf_exp.Load(min(sh_exp, 0x7fffffc0u)));

    float3 ycc = rgb_to_tm_ycocg(hit_rgb, exp0, tm_k);
    uint packed_xy = f32_to_f16_rne((float)((uint)sx + ox))
                   | (f32_to_f16_rne((float)((uint)sy + oy)) << 16u);

    uint lds_idx = (tx << 3u) | ty;
    g_lds[65u + 3u * lds_idx + 0u] = asuint(ycc.x);
    g_lds[65u + 3u * lds_idx + 1u] = asuint(ycc.y);
    g_lds[65u + 3u * lds_idx + 2u] = asuint(ycc.z);
    g_lds[1u + lds_idx] = packed_xy;

    // Barrier 2: synchronizes g_lds[1..256] writes across both Wave32s before 5x5 reads.
    GroupMemoryBarrierWithGroupSync();

    // 4. Pixel active classification & quad neighbor validity (via WaveReadLaneAt(lane ^ 1/2/3))
    Texture2D<uint4> tex_meta = ResourceDescriptorHeap[min(table_entry(t1_base, 224u), NULL_SLOT)];
    uint mat_meta = tex_meta.Load(int3(px, py, 0)).y;

    bool oob_x = (int)c48.x <= px;
    bool oob_y = (int)c48.y <= py;
    bool bit2  = ((mat_meta >> 2u) & 1u) == 1u;
    bool zero_m = (mat_meta == 0u);
    bool active = (!oob_x) && (!oob_y) && (!bit2) && (!zero_m);
    uint act_u = active ? 1u : 0u;

    uint act_x = WaveReadLaneAt(act_u, lane ^ 1u);
    uint act_y = WaveReadLaneAt(act_u, lane ^ 2u);
    uint act_d = WaveReadLaneAt(act_u, lane ^ 3u);

    // Baseline executes BB 648..5392 for `active || (tid == 0)`.
    bool run_lane = active || (tid == 0u);
    bool set_tile_flag = false;

    [branch]
    if (run_lane) {
        // 5. Load current depth, ray-hit metadata (t1+64), camera raw buffer (t1+32), prev-VP CBV (t1+608), G-buffer normal (t1+352)
        float cur_depth = tex_depth.Load(int3(px, py, 0)).x;
        uint2 c512_xy = buf_cb0.Load2(min(cb0_off + 512u, 0x7fffffc0u));

        Texture2D<float4> tex_hitinfo = ResourceDescriptorHeap[min(table_entry(t1_base, 64u), NULL_SLOT)];
        float4 hit_info = tex_hitinfo.Load(int3(hx, hy, 0));

        // Coalesced loads from t1+32 (13 scalar loads -> 5 coalesced loads, wrap-safe at 16B boundary)
        uint sh_t32;
        ByteAddressBuffer buf_t32 = open_raw(table_entry(t1_base, 32u), sh_t32);
        float2 t32_8  = asfloat(buf_t32.Load2(min(shift_add( 8u, sh_t32), 0x7fffffc0u))); // +8, +12
        float4 t32_16 = asfloat(buf_t32.Load4(min(shift_add(16u, sh_t32), 0x7fffffc0u))); // +16, +20, +24, +28
        float4 t32_32 = asfloat(buf_t32.Load4(min(shift_add(32u, sh_t32), 0x7fffffc0u))); // +32, +36, +40, +44
        float  t32_48 = asfloat(buf_t32.Load (min(shift_add(48u, sh_t32), 0x7fffffc0u))); // +48

        uint cb608_off;
        ByteAddressBuffer buf_cb608 = open_cbv(table_entry(t1_base, 608u), cb608_off);
        float3 c608_160 = asfloat(buf_cb608.Load3(min(cb608_off + 160u, 0x7fffffc0u)));

        // Random 2x2 jitter hash to decide if pixel owns half-res center sample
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
            uint c_idx = (lx << 3u) + ly;
            uint c_base = 65u + 3u * c_idx;
            center_ycc = float3(
                asfloat(g_lds[c_base + 0u]),
                asfloat(g_lds[c_base + 1u]),
                asfloat(g_lds[c_base + 2u])
            );
        }
        bool cy_nz  = (0.0f < center_ycc.x) || (0.0f > center_ycc.x);
        bool cco_nz = (0.0f < center_ycc.y) || (0.0f > center_ycc.y);
        bool ccg_nz = (0.0f < center_ycc.z) || (0.0f > center_ycc.z);

        // View ray & current world position
        float ndc_x = mad(u_norm, 2.0f, -1.0f);
        float ndc_y = mad(1.0f - v_norm, 2.0f, -1.0f);

        float ray_y = mad(t32_16.w, ndc_x, mad(ndc_y, t32_32.x, t32_32.y)); // %955
        float ray_z = mad(t32_32.z, ndc_x, mad(ndc_y, t32_32.w, t32_48));   // %993
        float ray_x = mad(t32_16.x, ndc_x, mad(ndc_y, t32_16.y, t32_16.z)); // %2843

        float pos_y = lmul(ray_y, lin_z); // %987
        float pos_z = lmul(ray_z, lin_z); // %2896
        float pos_x = lmul(ray_x, lin_z); // %2903

        // Decode current G-buffer Oct12 normal & roughness (t1+352)
        Texture2D<float4> tex_nm = ResourceDescriptorHeap[min(table_entry(t1_base, 352u), NULL_SLOT)];
        float4 nm_s = tex_nm.Load(int3(px, py, 0));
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
        float3 cur_n = float3(lmul(nax, n_inv), lmul(nay, n_inv), lmul(n_inv, noz)); // (%1081, %2753, %1088)
        float n_sign = (0.0f <= cur_n.z) ? 1.0f : -1.0f;

        // 6. 5x5 Spatial YCoCg mean & variance loop over LDS (hoisted center_xy + compact [loop]!)
        float cx_f16 = quant_f16_rne(fpx);
        float cy_f16 = quant_f16_rne(fpy);
        float3 sum_m1 = float3(0.0f, 0.0f, 0.0f);
        float3 sum_m2 = float3(0.0f, 0.0f, 0.0f);
        float w_sum = 0.0f;

        [loop]
        for (int row = -2; row <= 2; ++row) {
            uint row_base = ((uint)row + lx) << 3u;
            [loop]
            for (int col = -2; col <= 2; ++col) {
                uint n_idx = ((uint)col + ly) + row_base;
                uint n_base = 65u + 3u * n_idx;
                float ny  = asfloat(g_lds[n_base + 0u]);
                float nco = asfloat(g_lds[n_base + 1u]);
                float ncg = asfloat(g_lds[n_base + 2u]);
                bool n_nz = (0.0f < ny) || (0.0f > ny)
                         || (0.0f < nco) || (0.0f > nco)
                         || (0.0f < ncg) || (0.0f > ncg);
                if (n_nz) {
                    uint nxy = g_lds[1u + n_idx];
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

        // Mean, variance, std-dev & ONB tangent frame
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

        // Material ID (bits 0..2 of t0+1792.y)
        Texture2D<uint4> tex_matid = ResourceDescriptorHeap[min(table_entry(t0_base, 1792u), NULL_SLOT)];
        uint mat_id = tex_matid.Load(int3(px, py, 0)).y & 7u;

        // Build Frisvad ONB around cur_n (note: onb_c_u is unsigned k*nx, onb_c_s is signed k*nx*n_sign)
        float inv_ns = 1.0f / mad(n_inv, noz, n_sign);
        float onb_k = lmul(cur_n.y, inv_ns);
        float onb_b = lmul(onb_k, cur_n.y) - n_sign;
        float onb_c_u = lmul(onb_k, cur_n.x);
        float onb_c_s = lmul(onb_c_u, n_sign);
        float onb_a = mad(lmul(cur_n.x, inv_ns), lmul(cur_n.x, n_sign), -1.0f);

        // 7. Surface curvature via 2x2 quad neighbors (only when all 4 quad lanes are active!)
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

        // 8. Virtual reflection point & 3 temporal reprojection candidates
        // Hoist shared prev-frame matrix (cb0+432/448/464) & textures (t1+320, t1+288) ONCE!
        float3 c480 = asfloat(buf_cb0.Load3(min(cb0_off + 480u, 0x7fffffc0u))); // cam delta
        float4 m416 = asfloat(buf_cb608.Load4(min(cb608_off + 416u, 0x7fffffc0u)));
        float4 m432_v = asfloat(buf_cb608.Load4(min(cb608_off + 432u, 0x7fffffc0u)));
        float4 m448_v = asfloat(buf_cb608.Load4(min(cb608_off + 448u, 0x7fffffc0u)));
        float4 m464_v = asfloat(buf_cb608.Load4(min(cb608_off + 464u, 0x7fffffc0u)));

        float3 p432 = asfloat(buf_cb0.Load3(min(cb0_off + 432u, 0x7fffffc0u)));
        float3 p448 = asfloat(buf_cb0.Load3(min(cb0_off + 448u, 0x7fffffc0u)));
        float3 p464 = asfloat(buf_cb0.Load3(min(cb0_off + 464u, 0x7fffffc0u)));

        Texture2D<float4> tex_prev_nm = ResourceDescriptorHeap[min(table_entry(t1_base, 320u), NULL_SLOT)];
        Texture2D<float4> tex_prev_d  = ResourceDescriptorHeap[min(table_entry(t1_base, 288u), NULL_SLOT)];

        float hit_t = abs(hit_info.x);
        float inv_ray_len = rsqrt(mad(ray_z, ray_z, mad(ray_x, ray_x, ray_y * ray_y)));
        float3 v_dir = float3(lmul(inv_ray_len, ray_y), lmul(inv_ray_len, ray_x), lmul(inv_ray_len, ray_z));
        float vn2 = mad(v_dir.z, cur_n.z, mad(v_dir.y, cur_n.x, lmul(v_dir.x, cur_n.y))) * 2.0f;
        float3 r_dir = float3(
            mad(inv_ray_len, ray_x, -lmul(vn2, cur_n.x)),
            mad(inv_ray_len, ray_y, -lmul(vn2, cur_n.y)),
            mad(inv_ray_len, ray_z, -lmul(vn2, cur_n.z))
        );

        // Reflect virtual hit point across tangent plane + apply curvature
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

        // Reflection of hit_info.yzw across cur_n
        float hn2 = mad(hit_info.w, cur_n.z, mad(hit_info.y, cur_n.x, lmul(hit_info.z, cur_n.y))) * 2.0f;
        float3 h_refl = float3(
            mad(cur_n.x, -hn2, hit_info.y),
            mad(cur_n.y, -hn2, hit_info.z),
            mad(cur_n.z, -hn2, hit_info.w)
        );
        float3 d1_p = virt_p - h_refl;

        // Candidate 1: curved virtual reflection point
        float c1_w = m464_v.w + mad(m448_v.w, d1_p.z, mad(m432_v.w, d1_p.y, lmul(m416.w, d1_p.x)));
        float c1_x_h = m464_v.x + mad(m448_v.x, d1_p.z, mad(m432_v.x, d1_p.y, lmul(m416.x, d1_p.x)));
        float c1_y_h = m464_v.y + mad(m448_v.y, d1_p.z, mad(m432_v.y, d1_p.y, lmul(m416.y, d1_p.x)));
        float inv_c1w = 1.0f / c1_w;
        float c1_fx = round(mad(c48.x, mad(lmul(c1_x_h, inv_c1w), 0.5f, 0.5f), -0.5f));
        float c1_fy = round(mad(mad(lmul(c1_y_h, inv_c1w), -0.5f, 0.5f), c48.y, -0.5f));
        int2 c1_i = int2((int)c1_fx, (int)c1_fy);
        bool c1_valid = ((c1_i.x | c1_i.y) >= 0) && (c48.x > (float)c1_i.x) && (c48.y > (float)c1_i.y);

        float best_err = asfloat(0x7f7fffffu);
        int2  best_xy  = int2(-1, -1);

        [branch]
        if (c1_valid) {
            best_err = eval_reproj_err(tex_prev_nm, tex_prev_d, c1_i, float2((float)c1_i.x, (float)c1_i.y), c48.zw, p432, p448, p464, refl_origin);
            best_xy = c1_i;
        }

        // Candidate 2: surface motion vector reprojection (t0+2112 & t1+32 +76/+80)
        float2 mv_scale = asfloat(buf_t32.Load2(min(shift_add(76u, sh_t32), 0x7fffffc0u)));
        Texture2D<float4> tex_mv = ResourceDescriptorHeap[min(table_entry(t0_base, 2112u), NULL_SLOT)];
        float2 mv = tex_mv.Load(int3(px, py, 0)).xy;
        float c2_fx = round(mad(mad(mv_scale.x, mv.x, u_norm), c48.x, -0.5f));
        float c2_fy = round(mad(mad(mv_scale.y, mv.y, v_norm), c48.y, -0.5f));
        int2 c2_i = int2((int)c2_fx, (int)c2_fy);
        bool c2_valid = ((c2_i.x | c2_i.y) >= 0) && (c48.x > (float)c2_i.x) && (c48.y > (float)c2_i.y);

        [branch]
        if (c2_valid) {
            float err2 = eval_reproj_err(tex_prev_nm, tex_prev_d, c2_i, float2((float)c2_i.x, (float)c2_i.y), c48.zw, p432, p448, p464, refl_origin);
            if (err2 < best_err) {
                best_xy = int2(c2_i.x, -c2_i.y);
            }
            best_err = fmin_gcn(err2, best_err);
        }

        // Candidate 3: straight virtual-depth parallax reprojection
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

        [branch]
        if (c3_valid) {
            float err3 = eval_reproj_err(tex_prev_nm, tex_prev_d, c3_i, float2((float)c3_i.x, (float)c3_i.y), c48.zw, p432, p448, p464, refl_origin);
            if (err3 < best_err) {
                best_xy = int2(c3_i.x, -c3_i.y);
            }
            best_err = fmin_gcn(err3, best_err);
        }

        // 9. History fetch & disocclusion validation
        int2 prev_coord = int2(abs(best_xy.x), abs(best_xy.y));
        Texture2D<float4> tex_prev_col = ResourceDescriptorHeap[min(table_entry(t1_base, 256u), NULL_SLOT)];
        float3 prev_col = tex_prev_col.Load(int3(prev_coord.x, prev_coord.y, 0)).xyz;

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
            float pd_v = tex_prev_d.Load(int3(prev_coord.x, prev_coord.y, 0)).x;
            float c768_y = asfloat(buf_cb0.Load(min(cb0_off + 772u, 0x7fffffc0u)));

            uint sh_pexp;
            ByteAddressBuffer buf_pexp = open_raw(table_entry(t0_base, 1088u), sh_pexp);
            float pexp0 = asfloat(buf_pexp.Load(min(sh_pexp, 0x7fffffc0u)));

            Texture2D<uint4> tex_pmeta = ResourceDescriptorHeap[min(table_entry(t1_base, 160u), NULL_SLOT)];
            prev_meta = tex_pmeta.Load(int3(prev_coord.x, prev_coord.y, 0)).x;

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
                float4 pnm_s = tex_prev_nm.Load(int3(prev_coord.x, prev_coord.y, 0));
                float3 pn = decode_oct12_prev(pnm_s.xyz);
                float ndotn = mad(cur_n.z, pn.z, mad(cur_n.x, pn.y, lmul(cur_n.y, pn.x)));
                float dr = abs(rough_cur - pnm_s.w) + asfloat(0xbca3d70au);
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

        // 10. Temporal accumulation & variance clamping
        float4 c640 = asfloat(buf_cb0.Load4(min(cb0_off + 640u, 0x7fffffc0u)));
        float  c400_y = asfloat(buf_cb0.Load(min(cb0_off + 404u, 0x7fffffc0u)));

        float var_out = lmul(tm_k, std_ycc.x);
        uint  hist_len = 1u;
        float3 out_ycc = mean_ycc;

        if (hist_ok == 0u) {
            var_out = fmax_gcn(c400_y, fmax_gcn(fmax_gcn(var_out, asfloat(0x3ecccccd)), c640.y));
        } else {
            uint c624_y = buf_cb0.Load(min(cb0_off + 628u, 0x7fffffc0u));
            [branch]
            if (c624_y == 0u) {
                var_out = fmax_gcn(c400_y, fmax_gcn(fmax_gcn(var_out, asfloat(0x3ecccccd)), c640.y));
            } else {
                uint4 c128 = buf_cb0.Load4(min(cb0_off + 128u, 0x7fffffc0u));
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

                uint c160_x = buf_cb0.Load(min(cb0_off + 160u, 0x7fffffc0u));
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

        // 11. Output color (YCoCg -> inverse tonemap -> RGB or RGB9E5) & history metadata UAV stores
        [branch]
        if (!zero_m && !bit2) {
            float exp1 = asfloat(buf_exp.Load(min(shift_add(4u, sh_exp), 0x7fffffc0u)));
            uint c672_x = buf_cb0.Load(min(cb0_off + 672u, 0x7fffffc0u));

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
                float p_f = asfloat(pe | pb | pg | pr);
                RWTexture2D<float4> out_uav9 = ResourceDescriptorHeap[min(table_entry(t1_base, 576u), NULL_SLOT)];
                out_uav9[int2(px, py)] = float4(p_f, p_f, p_f, p_f);
            } else {
                RWTexture2D<float4> out_uavf = ResourceDescriptorHeap[min(table_entry(t1_base, 512u), NULL_SLOT)];
                out_uavf[int2(px, py)] = float4(out_rgb.x, out_rgb.y, out_rgb.z, 0.0f);
            }

            uint hl_cl = min(hist_len, 7u);
            uint v_q = (uint)(127.0f * saturate(var_out));
            float meta_f = asfloat((mat_id << 13u) | (hl_cl << 10u) | v_q);
            RWTexture2D<float4> out_meta = ResourceDescriptorHeap[min(table_entry(t1_base, 544u), NULL_SLOT)];
            out_meta[int2(px, py)] = float4(meta_f, meta_f, meta_f, meta_f);
        }

        // 12. Flag tile for spatial follow-up pass if roughness-weighted variance exceeds threshold
        if (!bit2) {
            float r_w = saturate(200.0f * (rough_cur + asfloat(0xbc23d70au)));
            if (c640.y < lmul_1(r_w, var_out)) {
                set_tile_flag = true;
            }
        }
    }

    // Barrier 3: ensures all 5x5 LDS reads finish before any thread writes g_lds[0] (0 data races).
    GroupMemoryBarrierWithGroupSync();
    if (set_tile_flag) {
        g_lds[0] = 1u;
    }

    // Barrier 4: synchronizes g_lds[0] writes before tid == 0 reads it.
    GroupMemoryBarrierWithGroupSync();

    // 13. Thread 0 appends tile to indirect dispatch list (replaces 130-inst Wave64 ballot dance!)
    if (tid == 0u) {
        uint tile_flag = g_lds[0];
        uint c640_z = buf_cb0.Load(min(cb0_off + 648u, 0x7fffffc0u));
        if (!(c640_z != 0u && tile_flag == 0u)) {
            uint cnt_e = table_entry(t1_base, 448u);
            uint cnt_sh = view_shifts.Load(min(cnt_e, 2097151u) << 2u);
            RWByteAddressBuffer uav_cnt = ResourceDescriptorHeap[min(cnt_e, NULL_SLOT)];
            uint old_idx;
            uav_cnt.InterlockedAdd(min(cnt_sh, 0x7fffffc0u), 1u, old_idx);

            uint tile_w = (uint)(0.125f * c48.x);
            uint packed = (tile_flag << 24u) | (tile_w * ((uint)py >> 3u) + ((uint)px >> 3u));
            float fp = asfloat(packed);
            RWBuffer<float4> uav_tiles = ResourceDescriptorHeap[min(table_entry(t1_base, 480u), NULL_SLOT)];
            uav_tiles[min(old_idx, 134217727u)] = float4(fp, fp, fp, fp);
        }
    }
}
