// xiaohu-dxc: -Gis
// Hand-written SM 6.6 replacement for FinalGather_1_1_1_0 (940c2635dc1312f4.compute),
// the translucent/subsurface tile pass of the screen-probe final gather.
//
// Preserves the exact root signature, descriptor table bindings (table 0 at ud[1].x,
// table 1 at ud[1].y, dispatch group offset Other(260) at ud[1].z, immediate samplers
// s0 and s1), and output layout (including table 1 dword 96 / 0x180 and dword 112 / 0x1c0
// used by post-gather fill passes).
//
// Optimizations over the direct RDNA->DXIL translation (6,584 DXIL insts, 196 rawLd, 6 wave):
// - Eliminates all 6 wave operations (resolution tile counts, tile coord, inv-res, inv-s74
//   are all uniform per group/dispatch).
// - Replaces the 30-way cascading branch chain for material-ID bitmask decoding with a
//   single branchless 32-entry static constant LUT lookup.
// - Hoists table_lists (t252), view_shifts (t253), and CBV/buffer descriptor lookups once per
//   thread instead of repeating handle creation and shift lookups per access.
// - Unifies the 2x2 neighborhood + X/Y fallback screen-probe searches into one [loop] over up
//   to 6 cells (preserving exact visit order and early exit once weight_sum > 0).
// - Uses native f16tof32() inside a single unified SH evaluation loop (27 f16tof32 ops total
//   instead of software f16 bit-unpacking unrolled 5x).
// - Unifies the 5-way back-lit translucent RGB9E5 probe buffer gather (T1 + 0x080) into a
//   single loop with one buffer load and one RGB9E5 unpack site.
// - Shares probe normal fetch across Spec1 and Spec2 and factors octahedral probe-atlas
//   sampling into a single helper.
// - Uses branchless select-based legacy_mul matching the translator's zero/subnormal flush.
// - Matches the translated original's exact UAV write masks (early-out clears diffuse 0x1e0/0x1c0
//   only; out_meta writes uint4(meta,0,0,0); !has_spec1 clears spec1 0x180; !has_spec2 skips 0x1a0).
//
// Float precision notes:
// - Compiled with -Gis (strict IEEE) so mad() / fmul / fadd match the translated original bit-for-bit.
// - Uses IEEE division (1.0f / x) in place of approximate v_rcp_f32 / v_rcp_iflag_f32,
//   matching the translator's lowering.
// - Preserves bit-exact 24-bit PRNG (v_mad_u32_u24) and RGB9E5 pack/unpack.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

SamplerState samp_linear : register(s0, space0);
SamplerState samp_sky    : register(s1, space0);

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE    = 2147483584u;
static const uint MAX_ELEMENT = 134217727u;

static const uint MAT_FLAG_LUT[32] = {
    0x00000000u, 0x00000001u, 0x00000004u, 0x00000002u,
    0x00000040u, 0x00000010u, 0x00000080u, 0x00000008u,
    0x00001000u, 0x00000200u, 0x00004000u, 0x00008000u,
    0x00018000u, 0x00000005u, 0x00008001u, 0x00018001u,
    0x00000003u, 0x00001001u, 0x0000000cu, 0x0000002cu,
    0x0000000au, 0x00000422u, 0x00000622u, 0x00000240u,
    0x00008040u, 0x00008200u, 0x00021000u, 0x00021010u,
    0x00040000u, 0x00002020u, 0x00000000u, 0x00000000u
};

struct CbvRef {
    ByteAddressBuffer buf;
    uint base_byte;
};

struct RawBufRef {
    ByteAddressBuffer buf;
    uint base_byte;
};

uint table_raw_entry(uint table_base, uint byte_off) {
    return table_lists.Load(min(((table_base + byte_off) >> 5u) << 2u, MAX_BYTE));
}

uint table_slot(uint table_base, uint byte_off) {
    return min(table_raw_entry(table_base, byte_off), NULL_SLOT);
}

CbvRef open_cbv(uint table_base, uint byte_off) {
    uint e = table_raw_entry(table_base, byte_off);
    bool in_heap = (e & 0x80000000u) != 0u;
    uint slot = in_heap ? HEAP_VIEW_SLOT : min(e, NULL_SLOT);
    CbvRef r;
    r.buf = ResourceDescriptorHeap[slot];
    r.base_byte = in_heap ? (e << 4u) : 0u;
    return r;
}

RawBufRef open_raw_buf(uint table_base, uint byte_off) {
    uint e = table_raw_entry(table_base, byte_off);
    bool in_heap = (e & 0x80000000u) != 0u;
    uint slot = in_heap ? HEAP_VIEW_SLOT : min(e, NULL_SLOT);
    RawBufRef r;
    r.buf = ResourceDescriptorHeap[slot];
    if (in_heap) {
        r.base_byte = (e << 4u) | ((e >> 26u) & 12u);
    } else {
        uint sidx = min(e, 2097151u);
        r.base_byte = view_shifts.Load(min(sidx << 2u, MAX_BYTE));
    }
    return r;
}

uint raw_off(uint base_byte, uint off) {
    uint sum = base_byte + off;
    return min(sum < base_byte ? off : sum, MAX_BYTE);
}

uint  cbv_u1(CbvRef c, uint off) { return c.buf.Load(min(c.base_byte + off, MAX_BYTE)); }
uint2 cbv_u2(CbvRef c, uint off) { return c.buf.Load2(min(c.base_byte + off, MAX_BYTE)); }
uint4 cbv_u4(CbvRef c, uint off) { return c.buf.Load4(min(c.base_byte + off, MAX_BYTE)); }
float  cbv_f1(CbvRef c, uint off) { return asfloat(cbv_u1(c, off)); }
float2 cbv_f2(CbvRef c, uint off) { return asfloat(cbv_u2(c, off)); }
float3 cbv_f3(CbvRef c, uint off) { return asfloat(c.buf.Load3(min(c.base_byte + off, MAX_BYTE))); }
float4 cbv_f4(CbvRef c, uint off) { return asfloat(cbv_u4(c, off)); }

uint  raw_u1(RawBufRef b, uint off) { return b.buf.Load(raw_off(b.base_byte, off)); }
uint2 raw_u2(RawBufRef b, uint off) { return b.buf.Load2(raw_off(b.base_byte, off)); }
uint3 raw_u3(RawBufRef b, uint off) { return b.buf.Load3(raw_off(b.base_byte, off)); }
uint4 raw_u4(RawBufRef b, uint off) { return b.buf.Load4(raw_off(b.base_byte, off)); }
float  raw_f1(RawBufRef b, uint off) { return asfloat(raw_u1(b, off)); }
float2 raw_f2(RawBufRef b, uint off) { return asfloat(raw_u2(b, off)); }
float3 raw_f3(RawBufRef b, uint off) { return asfloat(raw_u3(b, off)); }
float4 raw_f4(RawBufRef b, uint off) { return asfloat(raw_u4(b, off)); }

float lmul(float a, float b) {
    return select(((asuint(a) & 0x7f800000u) == 0u) | ((asuint(b) & 0x7f800000u) == 0u), 0.0f, a * b);
}

float3 lmul3(float a, float3 b) {
    bool za = (asuint(a) & 0x7f800000u) == 0u;
    bool3 zb = (asuint(b) & 0x7f800000u) == 0u;
    return select(or(bool3(za, za, za), zb), float3(0.0f, 0.0f, 0.0f), a * b);
}

float3 lmul3v(float3 a, float3 b) {
    bool3 za = (asuint(a) & 0x7f800000u) == 0u;
    bool3 zb = (asuint(b) & 0x7f800000u) == 0u;
    return select(or(za, zb), float3(0.0f, 0.0f, 0.0f), a * b);
}

uint pack_rgb9e5(float3 c) {
    float r = clamp(c.r, 0.0f, asfloat(0x477f8000u));
    float g = clamp(c.g, 0.0f, asfloat(0x477f8000u));
    float b = clamp(c.b, 0.0f, asfloat(0x477f8000u));
    float m = max(max(asfloat(0x37800000u), r), max(g, b));
    uint exp_bits = (asuint(m) + 0x07804000u) & 0x7f800000u;
    float bias = asfloat(exp_bits);
    uint e = (exp_bits << 4u) + 0x10000000u;
    uint rb = asuint(bias + r) & 0x1ffu;
    uint gb = asuint(bias + g) << 9u;
    uint bb = asuint(bias + b) << 18u;
    return e | bb | gb | rb;
}

int med3_i(int x, int lo, int hi) {
    return max(min(x, lo), min(max(x, lo), hi));
}

float frac_exact(float x) {
    float f = frac(x);
    return (f >= 1.0f) ? asfloat(0x3f7fffffu) : f;
}

float len_yxz(float3 v) {
    return sqrt(mad(v.z, v.z, mad(v.x, v.x, v.y * v.y)));
}

float dot_yxz(float3 a, float3 b) {
    return mad(a.z, b.z, mad(a.x, b.x, lmul(a.y, b.y)));
}

float dot_xyz(float3 a, float3 b) {
    return mad(a.z, b.z, mad(a.y, b.y, lmul(a.x, b.x)));
}

float3 decode_oct12_normal(float4 raw_gb) {
    uint r = uint(lmul(255.0f, raw_gb.x));
    uint g = uint(lmul(255.0f, raw_gb.y));
    uint b = uint(lmul(255.0f, raw_gb.z));
    uint p = r | (g << 8u) | (b << 16u);
    float nx = mad(asfloat(0x3a000801u), float(p & 0xfffu), -1.0f);
    float ny = mad(asfloat(0x3a000801u), float((p >> 12u) & 0xfffu), -1.0f);
    float nz = (1.0f - abs(nx)) - abs(ny);
    float t = saturate(-nz);
    nx += (nx >= 0.0f) ? -t : t;
    ny += (ny >= 0.0f) ? -t : t;
    float inv_len = rsqrt(mad(nz, nz, mad(nx, nx, ny * ny)));
    return lmul3(inv_len, float3(nx, ny, nz));
}

void decode_u8_normal_zp(uint packed, out float3 n, out float raw_z, out float inv_len) {
    float x = mad(asfloat(0x3c008081u), float(packed & 0xffu), -1.0f);
    float y = mad(asfloat(0x3c008081u), float((packed >> 8u) & 0xffu), -1.0f);
    float z = mad(asfloat(0x3c008081u), float((packed >> 16u) & 0xffu), -1.0f);
    inv_len = rsqrt(mad(z, z, mad(x, x, y * y)));
    raw_z = z;
    n = lmul3(inv_len, float3(x, y, z));
}

uint mad24(uint a, uint b, uint c) {
    return ((a & 0xffffffu) * (b & 0xffffffu)) + c;
}

float3 eval_probe_sh(
    RawBufRef sh_buf,
    uint probe_idx,
    float y0,
    float3 y1,
    float3 y2a,
    float y2b,
    float y2c
) {
    uint base = probe_idx * 56u;
    uint4 d0 = raw_u4(sh_buf, base + 0u);
    uint4 d1 = raw_u4(sh_buf, base + 16u);
    uint4 d2 = raw_u4(sh_buf, base + 32u);
    uint2 d3 = raw_u2(sh_buf, base + 48u);

    float r = mad(f16tof32(d0.x), y0, 0.0f);
    float g = mad(f16tof32(d0.x >> 16u), y0, 0.0f);
    float b = mad(f16tof32(d0.y), y0, 0.0f);

    r = mad(f16tof32(d0.y >> 16u), y1.x, r);
    r = mad(f16tof32(d0.z),        y1.y, r);
    g = mad(f16tof32(d0.z >> 16u), y1.y, g);
    b = mad(f16tof32(d0.w),        y1.y, b);
    g = mad(f16tof32(d0.w >> 16u), y1.x, g);

    r = mad(f16tof32(d1.x),        y1.z, r);
    g = mad(f16tof32(d1.x >> 16u), y1.z, g);
    b = mad(f16tof32(d1.y),        y1.z, b);
    b = mad(f16tof32(d1.y >> 16u), y1.x, b);

    r = mad(f16tof32(d1.z),        y2a.x, r);
    g = mad(f16tof32(d1.z >> 16u), y2a.x, g);
    b = mad(f16tof32(d1.w),        y2a.x, b);
    r = mad(f16tof32(d1.w >> 16u), y2b,   r);

    r = mad(f16tof32(d2.x),        y2a.y, r);
    g = mad(f16tof32(d2.x >> 16u), y2a.y, g);
    b = mad(f16tof32(d2.y),        y2a.y, b);
    g = mad(f16tof32(d2.y >> 16u), y2b,   g);

    r = mad(f16tof32(d2.z),        y2a.z, r);
    g = mad(f16tof32(d2.z >> 16u), y2a.z, g);
    b = mad(f16tof32(d2.w),        y2a.z, b);
    b = mad(f16tof32(d2.w >> 16u), y2b,   b);

    r = mad(f16tof32(d3.x),        y2c,   r);
    g = mad(f16tof32(d3.x >> 16u), y2c,   g);
    b = mad(f16tof32(d3.y),        y2c,   b);

    return max(float3(0.0f, 0.0f, 0.0f), float3(r, g, b));
}

float3 sample_probe_atlas_spec(
    Texture2D<float4> atlas_tex,
    float2 atlas_inv_size,
    uint probe_idx,
    float3 probe_n,
    float probe_raw_z,
    float probe_inv_len,
    float3 refl_dir,
    float roughness,
    float rough_mip_scale
) {
    float sgn = (probe_n.z >= 0.0f) ? 1.0f : -1.0f;
    float inv_zp = 1.0f / mad(probe_raw_z, probe_inv_len, sgn);
    float ax = lmul(probe_n.x, inv_zp);
    float ay = lmul(probe_n.y, inv_zp);
    float b_xy = lmul(ay, probe_n.x);
    float sx = lmul(sgn, probe_n.x);

    float3 t1 = float3(mad(ax, sx, -1.0f), lmul(sgn, b_xy), sx);
    float3 t2 = float3(b_xy, mad(ay, probe_n.y, -sgn), probe_n.y);

    float lx = dot_xyz(t1, refl_dir);
    float ly = dot_xyz(t2, refl_dir);
    float lz = dot_xyz(probe_n, refl_dir);

    float ax_l = abs(lx);
    float ay_l = abs(ly);
    float mx = max(ax_l, ay_l);
    float mn = min(ax_l, ay_l);
    float t = lmul(mn, 1.0f / (mx + asfloat(0x1f800000u)));
    float poly = mad(t, asfloat(0xbccdf082u), asfloat(0x3d2ba368u));
    poly = mad(poly, t, asfloat(0x3db4962eu));
    poly = mad(poly, t, asfloat(0xbe7d450eu));
    poly = mad(poly, t, asfloat(0x3bc9c25au));
    poly = mad(poly, t, asfloat(0x3f22dfbeu));
    float phi_a = mad(poly, t, asfloat(0x36887c4bu));
    float phi_b = mad(-poly, t, asfloat(0x3f7fffbcu));
    float phi = (ax_l < ay_l) ? phi_b : phi_a;

    float r_hemi = sqrt(1.0f - abs(lz));
    float u_pos = mad(r_hemi, -phi, r_hemi);
    float v_pos = lmul(phi, r_hemi);
    float u_oct = (lz < 0.0f) ? mad(-phi, r_hemi, 1.0f) : u_pos;
    float v_oct = (lz < 0.0f) ? (1.0f - u_pos) : v_pos;

    u_oct = asfloat(asuint(u_oct) ^ (asuint(lx) & 0x80000000u));
    v_oct = asfloat(asuint(v_oct) ^ (asuint(ly) & 0x80000000u));

    float2 oct_uv = float2(mad(u_oct + v_oct, 0.5f, 0.5f), mad(u_oct - v_oct, 0.5f, 0.5f));

    float mip_arg = max(0.0f, mad(rough_mip_scale, roughness, -0.125f));
    float mip_f = min(2.0f, log2(mad(8.0f, mip_arg, 1.0f)));
    float mip0 = min(3.0f, floor(mip_f));
    float mip1 = min(3.0f, mip0 + 1.0f);
    float mip_frac = frac_exact(mip_f);

    float tile_x = float((probe_idx << 3u) & 0x7f8u);
    float tile_y = float((probe_idx >> 5u) & 0x07fffff8u);

    float sz0 = float(8u >> (uint(mip0) & 31u));
    float sz1 = float(8u >> (uint(mip1) & 31u));
    float2 c0 = clamp(float2(lmul(oct_uv.x, sz0), lmul(oct_uv.y, sz0)), 0.5f, sz0 - 0.5f);
    float2 c1 = clamp(float2(lmul(oct_uv.x, sz1), lmul(oct_uv.y, sz1)), 0.5f, sz1 - 0.5f);

    float inv_sz0 = 1.0f / sz0;
    float inv_sz1 = 1.0f / sz1;
    float2 uv0 = float2(lmul(mad(8.0f * c0.x, inv_sz0, tile_x), atlas_inv_size.x),
                        lmul(mad(8.0f * c0.y, inv_sz0, tile_y), atlas_inv_size.y));
    float2 uv1 = float2(lmul(mad(8.0f * c1.x, inv_sz1, tile_x), atlas_inv_size.x),
                        lmul(mad(8.0f * c1.y, inv_sz1, tile_y), atlas_inv_size.y));

    float3 s0 = atlas_tex.SampleLevel(samp_linear, uv0, mip0).xyz;
    float3 s1 = atlas_tex.SampleLevel(samp_linear, uv1, mip1).xyz;
    return mad(s1 - s0, mip_frac, s0);
}

[WaveSize(32)]
[numthreads(8, 4, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint table0 = ud[1].x;
    uint table1 = ud[1].y;
    uint grp = gid.x + ud[1].z;

    CbvRef cb1 = open_cbv(table1, 0x240u);
    RawBufRef cam_buf = open_raw_buf(table1, 0x060u);
    float4 cam_res = raw_f4(cam_buf, 0x044u);

    uint2 layer_and_half = cbv_u2(cb1, 0x1f4u);
    int max_layers = int(layer_and_half.x);
    bool half_res_checker = (layer_and_half.y != 0u);

    uint tiles_x = (uint(cam_res.x) + 15u) >> 4u;
    uint tiles_y = (uint(cam_res.y) + 15u) >> 4u;
    uint tile_idx = tiles_x * tiles_y + (grp >> (half_res_checker ? 2u : 3u));

    Buffer<uint> tile_buf = ResourceDescriptorHeap[table_slot(table1, 0x020u)];
    uint tile_word = tile_buf[min(tile_idx, MAX_ELEMENT)];

    uint tile_x = tile_word & 0xffffu;
    uint tile_y = tile_word >> 16u;
    uint sub_x = ((grp << 3u) & 8u) + gtid.x;
    uint sub_y = (((half_res_checker ? 2u : 6u) & grp) << 1u) + gtid.y;

    uint px_x = tile_x + sub_x;
    uint px_y = half_res_checker ? (tile_y + (sub_y << 1u) + ((tile_word + sub_x) & 1u))
                                 : (tile_y + sub_y);
    uint2 px = uint2(px_x, px_y);

    float4 res_info = cbv_f4(cb1, 0x010u);
    float fpx_x = float(px_x);
    float fpx_y = float(px_y);
    if (fpx_x > (res_info.x - 1.0f) || fpx_y > (res_info.y - 1.0f)) {
        return;
    }

    Texture2D<float> tex_depth = ResourceDescriptorHeap[table_slot(table0, 0xac0u)];
    float raw_depth = tex_depth.Load(int3(px, 0));
    uint2 frame_and_pack = cbv_u2(cb1, 0x028u);
    uint pack_flag = frame_and_pack.y;

    CbvRef cb0 = open_cbv(table0, 0xf60u);
    bool do_clear = (raw_depth == 0.0f);
    if (!do_clear) {
        uint2 skip_flags = cbv_u2(cb0, 0x9d8u);
        if (skip_flags.x != 0u && skip_flags.y != 0u) {
            Texture2D<uint4> tex_tile_skip = ResourceDescriptorHeap[table_slot(table0, 0x700u)];
            do_clear = (tex_tile_skip.Load(int3(px >> 4u, 0)).x != 0u);
        }
    }

    if (do_clear) {
        if (pack_flag != 0u) {
            RWTexture2D<uint> out_diff_p = ResourceDescriptorHeap[table_slot(table1, 0x1e0u)];
            out_diff_p[px] = 0u;
        } else {
            RWTexture2D<float4> out_diff_u = ResourceDescriptorHeap[table_slot(table1, 0x1c0u)];
            out_diff_u[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
        }
        return;
    }

    float2 uv = saturate(float2(lmul(fpx_x + 0.5f, res_info.z), lmul(fpx_y + 0.5f, res_info.w)));
    bool use_main_depth = ((cbv_u1(cb1, 0x144u) & 1u) == 0u);

    float4 cam_r0 = raw_f4(cam_buf, 0x008u);
    float4 cam_r1 = raw_f4(cam_buf, 0x018u);
    float4 cam_r2 = raw_f4(cam_buf, 0x028u);

    float2 depth_xy_f = float2(lmul(uv.x, cam_res.x), lmul(uv.y, cam_res.y));
    uint2 depth_coord = uint2(uint(depth_xy_f.x), uint(depth_xy_f.y));
    float2 two_inv_res = cam_res.zw + cam_res.zw;
    float ndc_x = mad(two_inv_res.x, float(depth_coord.x) + 0.5f, -1.0f);
    float ndc_y = mad(-two_inv_res.y, float(depth_coord.y) + 0.5f, 1.0f);

    float3 cam_x = float3(cam_r0.z, cam_r0.w, cam_r1.x);
    float3 cam_y = float3(cam_r1.y, cam_r1.z, cam_r1.w);
    float3 cam_z = cam_r2.xyz;

    float3 view_ray;
    view_ray.x = mad(cam_x.x, ndc_x, mad(cam_x.y, ndc_y, cam_x.z));
    view_ray.y = mad(cam_y.x, ndc_x, mad(cam_y.y, ndc_y, cam_y.z));
    view_ray.z = mad(cam_z.x, ndc_x, mad(cam_z.y, ndc_y, cam_z.z));

    Texture2D<float> tex_alt_depth = ResourceDescriptorHeap[table_slot(table0, 0xbc0u)];
    float sample_depth = use_main_depth
        ? tex_depth.Load(int3(depth_coord, 0))
        : abs(tex_alt_depth.Load(int3(depth_coord, 0)));

    float lin_depth = lmul(cam_r0.x, 1.0f / ((cam_r0.y + 1.0f) - sample_depth));
    float3 view_pos = lmul3(lin_depth, view_ray);

    // Translucent/subsurface material classification & transmission evaluation
    Texture2D<uint4> tex_gb_flags = ResourceDescriptorHeap[table_slot(table0, 0x740u)];
    Texture2D<float4> tex_mat     = ResourceDescriptorHeap[table_slot(table0, 0x8c0u)];
    Texture2D<float4> tex_sss     = ResourceDescriptorHeap[table_slot(table0, 0x9c0u)];
    Texture2D<float4> tex_opac    = ResourceDescriptorHeap[table_slot(table0, 0xbe0u)];

    uint gb_flags = tex_gb_flags.Load(int3(depth_coord, 0)).y;
    bool is_foliage_flag = (((gb_flags >> 3u) & 1u) == 1u);
    float flag_f = is_foliage_flag ? 1.0f : 0.0f;

    uint mat_id = uint(lmul(255.0f, tex_mat.Load(int3(depth_coord, 0)).w)) & 31u;
    uint mat_mask = MAT_FLAG_LUT[mat_id];
    float sss_param = tex_sss.Load(int3(depth_coord, 0)).w;
    float inv_opacity = 1.0f - tex_opac.Load(int3(depth_coord, 0)).y;

    RawBufRef sky_buf = open_raw_buf(table0, 0x3e0u);
    RawBufRef sss_buf = open_raw_buf(table0, 0x660u);

    float trans_thick = sss_param;
    float3 sss_rgb = float3(0.0f, 0.0f, 0.0f);
    uint profile_idx = 0u;

    if ((mat_mask & 0x80u) == 0u) {
        Texture2D<float4> tex_extra = ResourceDescriptorHeap[table_slot(table0, 0xe20u)];
        float4 extra = tex_extra.Load(int3(depth_coord, 0));

        if ((mat_mask & 0x2400u) == 0u) {
            if ((mat_mask & 5u) == 5u || (mat_mask & 0x8001u) == 0x8001u ||
                (mat_mask & 3u) == 3u || (mat_mask & 0x1001u) == 0x1001u) {
                trans_thick = 0.0f;
            } else if ((mat_mask & 12u) == 12u) {
                if ((mat_mask & 32u) != 0u) {
                    uint h = (uint(lmul(255.0f, extra.w)) << 8u) + uint(lmul(255.0f, extra.z));
                    profile_idx = (h > 0x7fffu) ? raw_u1(sky_buf, 0x5e0u) : raw_u1(sky_buf, 0x5e4u);
                    sss_rgb = asfloat(0x3a83126fu) * raw_f3(sss_buf, profile_idx * 48u + 16u);
                }
                if (sss_param > 0.0f) {
                    mat_mask |= 16u;
                }
            } else if ((mat_mask & 10u) == 10u) {
                if (sss_param > 0.0f) {
                    mat_mask |= 16u;
                }
            } else {
                if ((mat_mask & 0x8040u) == 0x8040u) {
                    trans_thick = 0.0f;
                } else if ((mat_mask & 0x1000u) != 0u) {
                    if ((mat_mask & 0x20000u) != 0u && (mat_mask & 16u) != 0u) {
                        uint nib = (uint(lmul(255.0f, sss_param)) >> 4u) & 0xfu;
                        trans_thick = asfloat(0x3d888889u) * float(nib);
                    } else {
                        trans_thick = 0.0f;
                    }
                } else if ((mat_mask & 16u) != 0u) {
                    if (mat_id == 27u) {
                        uint nib = (uint(lmul(255.0f, sss_param)) >> 4u) & 0xfu;
                        trans_thick = asfloat(0x3d888889u) * float(nib);
                    }
                } else if ((mat_mask & 0x4200u) != 0u || (mat_mask & 1u) != 0u) {
                    trans_thick = 0.0f;
                } else if (mat_mask != 0u && sss_param > 0.0f) {
                    trans_thick = sss_param;
                    mat_mask |= 16u;
                } else {
                    trans_thick = 0.0f;
                }
            }
        } else {
            uint bit_idx = uint(mad(cam_res.x, float(depth_coord.y), float(depth_coord.x)));
            Buffer<uint> bitmask_buf = ResourceDescriptorHeap[table_slot(table0, 0x180u)];
            uint bit_hit = bitmask_buf[min(bit_idx >> 5u, MAX_ELEMENT)] & (1u << (bit_idx & 31u));

            float inv_sss = 1.0f - sss_param;
            if ((mat_mask & 0x2000u) == 0u) {
                if ((mat_mask & 0x400u) != 0u) {
                    profile_idx = raw_u1(sky_buf, 0x5dcu);
                    mat_mask |= 1u;
                    bool bit3 = ((uint(lmul(255.0f, extra.y)) & 8u) != 0u);
                    float scale = asfloat(0x3a83126fu) * (1.0f - (bit3 ? 0.0f : extra.z));
                    uint sb = profile_idx * 48u + 16u;
                    float3 sss_raw = float3(raw_f1(sss_buf, sb), raw_f1(sss_buf, sb + 4u), raw_f1(sss_buf, sb + 8u));
                    sss_rgb = lmul3(scale, sss_raw);
                }
                trans_thick = 0.0f;
            } else {
                trans_thick = extra.w;
                mat_mask |= 16u;
                profile_idx = uint(lmul(255.0f, extra.x)) & 0x7fu;
                sss_rgb = asfloat(0x3a83126fu) * raw_f3(sss_buf, profile_idx * 48u + 16u);
            }

            if (((mat_mask & 0x400u) | bit_hit) != 0u && (((mat_mask >> 10u) & 1u) != 0u)) {
                inv_opacity = inv_sss;
            }
        }
    }

    CbvRef cb_cam_off = open_cbv(table1, 0x220u);
    float3 cam_origin = cbv_f3(cb_cam_off, 0x0c0u);
    float3 world_pos = view_pos - cam_origin;
    float3 view_dir = lmul3(rsqrt(mad(view_ray.z, view_ray.z, mad(view_ray.x, view_ray.x, view_ray.y * view_ray.y))), view_ray);

    float3 trans_rgb = float3(0.0f, 0.0f, 0.0f);
    if ((mat_mask & 32u) == 0u) {
        if ((mat_mask & 0x80u) == 0u) {
            if (((mat_mask >> 4u) & 1u) != 0u) {
                float x = saturate(lmul(inv_opacity, trans_thick));
                trans_thick = x;
                float d = asfloat(0x3e4ccccdu) * x;
                if (d > 0.0f) {
                    float t = saturate(x + x);
                    float inv_d = 1.0f / max(asfloat(0x38d1b717u), d);
                    float e = exp2(lmul(inv_d, mad(t * t, asfloat(0x3dbb208eu), asfloat(0xbdc4f9d9u))));
                    float tr = lmul(0.25f * e, mad(e, e, 3.0f));
                    trans_rgb = float3(tr, tr, tr);
                }
            } else {
                trans_thick = 0.0f;
            }
        }
    } else if (any(sss_rgb > 0.0f)) {
        uint pb = profile_idx * 48u;
        float3 p_params = float3(raw_f1(sss_buf, pb + 36u), raw_f1(sss_buf, pb + 40u), raw_f1(sss_buf, pb + 44u)); // +36=exp, +40=min, +44=max
        float thick = mad(p_params.z - p_params.y, exp2(lmul(p_params.x, log2(1.0f - trans_thick))), p_params.y);
        float k = asfloat(0xbef6384fu) * thick;
        float3 inv_s = float3(
            1.0f / max(asfloat(0x38d1b717u), sss_rgb.x),
            1.0f / max(asfloat(0x38d1b717u), sss_rgb.y),
            1.0f / max(asfloat(0x38d1b717u), sss_rgb.z)
        );
        float3 e = exp2(lmul3(k, inv_s));
        trans_rgb = lmul3v(0.25f * e, mad(e, e, 3.0f));
    }

    uint mat_mask_eff = (inv_opacity < 1.0f && (((mat_mask >> 10u) & 1u) == 1u))
                      ? (mat_mask & 0x0007f7ffu)
                      : mat_mask;
    uint gb_lo3 = gb_flags & 7u;
    uint gb_lo2 = gb_flags & 3u;
    bool skip_trans = (gb_lo3 == 4u) || ((mat_mask_eff & 0x2c00u) != 0u) || ((mat_mask_eff & 0x40018u) == 0u);
    bool has_translucent = (!skip_trans) && (gb_lo2 != 1u);
    float3 trans_weight = has_translucent ? (asfloat(0x3f747643u) * trans_rgb) : float3(0.0f, 0.0f, 0.0f);
    bool spec1_alt_exp = has_translucent && (gb_lo3 == 3u);

    // G-buffer normal, roughness, cloud/height attenuation
    Texture2D<float4> tex_gb_norm = ResourceDescriptorHeap[table_slot(table1, 0x0a0u)];
    float4 gb_norm_raw = tex_gb_norm.Load(int3(px, 0));
    float3 surf_n = decode_oct12_normal(gb_norm_raw);
    uint rough_u = uint(lmul(255.0f, gb_norm_raw.w)) & 0x7fu;
    float rough_lin = lmul(asfloat(0x3c010204u), float(rough_u));
    float roughness = max(asfloat(0x3a83126fu), rough_lin * rough_lin);

    RawBufRef gi_buf = open_raw_buf(table0, 0x380u);

    float sky_h0 = raw_f1(sky_buf, 0x6d0u);
    float3 sky_params = raw_f3(sky_buf, 0x6dcu);
    float2 sky_uv_off = raw_f2(sky_buf, 0x6ecu);
    float2 height_uv = mad(sky_params.yz, world_pos.xy, sky_uv_off);

    Texture2D<float4> tex_h1 = ResourceDescriptorHeap[table_slot(table0, 0x680u)];
    Texture2D<float4> tex_h2 = ResourceDescriptorHeap[table_slot(table0, 0xd60u)];
    float h1_val = tex_h1.SampleLevel(samp_linear, height_uv, 0.0f).x;
    float h2_val = tex_h2.SampleLevel(samp_linear, height_uv, 0.0f).x;

    float4 gi_atten = raw_f4(gi_buf, 0x798u);
    float3 gi_tint0 = raw_f3(gi_buf, 0x7a8u);
    float3 gi_tint1 = raw_f3(gi_buf, 0x7b4u);
    float gi_h_bias = raw_f1(gi_buf, 0x7c4u);

    float h_rel = mad(-gi_atten.z, h2_val, mad(-(sky_params.x - sky_h0), h1_val, world_pos.z - sky_h0) - gi_h_bias);
    float inv_s74 = 1.0f / gi_atten.z;
    float inv_s74_safe = isinf(inv_s74) ? asfloat(0x7f800000u) : inv_s74;
    float h_t = saturate(lmul(inv_s74_safe, h_rel));

    float dist_t = max(0.0f, (1.0f - flag_f) - saturate(mad(lin_depth, gi_atten.x, gi_atten.y)));
    float3 tint = mad(gi_tint1 - gi_tint0, dist_t, gi_tint0);
    float h2_w = saturate(lmul(h2_val, gi_atten.w));
    float3 env_tint = mad(mad(1.0f - tint, h_t, tint - 1.0f), h2_w, 1.0f);

    // Blue noise & jittered probe-space sampling coordinate
    float4 gi_grid = raw_f4(gi_buf, 0x704u);
    uint grid_w = asuint(gi_grid.x);
    uint grid_h = asuint(gi_grid.y);
    float probe_spacing = float(asuint(gi_grid.z));

    uint bn_idx = ((tile_word + sub_x) & 0x7fu) | ((px_y << 7u) & 0x3f80u) | ((frame_and_pack.x << 14u) & 0x1c000u);
    Buffer<uint> tex_bn = ResourceDescriptorHeap[table_slot(table0, 0x600u)];
    uint bn_word = tex_bn[min(bn_idx, MAX_ELEMENT)];
    float bn0 = asfloat(0x3b800000u) * (float(bn_word & 0xffu) + 0.5f);
    float bn1 = asfloat(0x3b800000u) * (float((bn_word >> 8u) & 0xffu) + 0.5f);
    float bn2 = asfloat(0x3b800000u) * (float((bn_word >> 16u) & 0xffu) + 0.5f);

    float jitter_scale = cbv_f1(cb1, 0x068u);
    float2 jit_dir = float2(((bn0 * 2.0f) - 1.0f) * jitter_scale, ((bn1 * 2.0f) - 1.0f) * jitter_scale);
    uint2 jit_coord = uint2(uint((probe_spacing * jit_dir.x) + depth_xy_f.x),
                            uint((probe_spacing * jit_dir.y) + depth_xy_f.y));
    float jit_ndc_x = mad(two_inv_res.x, float(jit_coord.x) + 0.5f, -1.0f);
    float jit_ndc_y = mad(-two_inv_res.y, float(jit_coord.y) + 0.5f, 1.0f);
    float3 jit_ray;
    jit_ray.x = mad(cam_x.x, jit_ndc_x, mad(cam_x.y, jit_ndc_y, cam_x.z));
    jit_ray.y = mad(cam_y.x, jit_ndc_x, mad(cam_y.y, jit_ndc_y, cam_y.z));
    jit_ray.z = mad(cam_z.x, jit_ndc_x, mad(cam_z.y, jit_ndc_y, cam_z.z));

    float jit_raw_d = use_main_depth
        ? tex_depth.Load(int3(jit_coord, 0))
        : abs(tex_alt_depth.Load(int3(jit_coord, 0)));
    float jit_lin_d = lmul(cam_r0.x, 1.0f / ((cam_r0.y + 1.0f) - jit_raw_d));
    float3 jit_pos = lmul3(jit_lin_d, jit_ray);

    float pix_plane_d = -dot_yxz(view_pos, surf_n);
    float jit_plane = mad(jit_pos.x, surf_n.x, mad(jit_pos.y, surf_n.y, mad(jit_pos.z, surf_n.z, pix_plane_d)));
    float inv_lin_depth = 1.0f / lin_depth;
    float jit_pn = lmul(abs(jit_plane), inv_lin_depth);
    float jit_w = mad(exp2(asfloat(0xc61c4000u) * (jit_pn * jit_pn)), 0.75f, 0.25f);

    float inv_spacing = 1.0f / probe_spacing;
    float2 probe_uv = mad(jit_w, jit_dir, float2(lmul(depth_xy_f.x, inv_spacing), lmul(depth_xy_f.y, inv_spacing)));

    // Unified screen-probe search: 4 cells of 2x2 neighborhood + X fallback + Y fallback
    RawBufRef probe_buf = open_raw_buf(table0, 0x460u);
    uint4 res_idx = uint4(0xffffffffu, 0xffffffffu, 0xffffffffu, 0xffffffffu);
    float4 res_w  = float4(0.0f, 0.0f, 0.0f, 0.0f);
    float weight_sum    = 0.0f;
    uint primary_idx    = 0xffffffffu;
    uint fallback_idx   = 0xffffffffu;
    float fallback_best = 0.0f;

    if (max_layers >= 1) {
        int max_x = int(grid_w) - 1;
        int max_y = int(grid_h) - 1;
        int base_x = int(probe_uv.x - 0.5f);
        int base_y = int(probe_uv.y - 0.5f);
        int ix = int(probe_uv.x);
        int iy = int(probe_uv.y);
        float dx_f = (0.5f - probe_uv.x) + floor(probe_uv.x);
        float dy_f = (0.5f - probe_uv.y) + floor(probe_uv.y);
        int step_x = (dx_f < 0.0f) ? -1 : ((dx_f > 0.0f) ? 1 : 0);
        int step_y = (dy_f < 0.0f) ? -1 : ((dy_f > 0.0f) ? 1 : 0);

        uint layer_stride = grid_w * grid_h;
        float f_grid_w = float(grid_w);
        float f_grid_h = float(grid_h);
        float inv_depth_safe = 1.0f / max(asfloat(0x3727c5acu), lin_depth);
        uint noise_seed = asuint(bn2);

        [loop]
        for (int cell_i = 0; cell_i < 6; ++cell_i) {
            if (cell_i >= 4 && weight_sum != 0.0f) {
                break;
            }
            int cx, cy;
            if (cell_i < 4) {
                cx = med3_i(base_x + (cell_i >> 1), 0, max_x);
                cy = med3_i(base_y + (cell_i & 1),  0, max_y);
            } else if (cell_i == 4) {
                cx = med3_i(ix + step_x, 0, max_x);
                cy = med3_i(iy,          0, max_y);
            } else {
                cx = med3_i(ix,          0, max_x);
                cy = med3_i(iy + step_y, 0, max_y);
            }
            uint base_cell = uint(cy) * grid_w + uint(cx);

            [loop]
            for (int layer = 0; layer < max_layers && layer < 4096; ++layer) {
                uint probe_idx = uint(layer) * layer_stride + base_cell;
                uint3 pdata = raw_u3(probe_buf, probe_idx * 12u);
                float p_depth = asfloat(pdata.y);
                if (p_depth < 0.0f) {
                    break;
                }

                uint px_i = pdata.x & 0x1fffu;
                uint py_i = (pdata.x >> 13u) & 0x1fffu;
                float3 pn; float pn_rz, pn_il;
                decode_u8_normal_zp(pdata.z, pn, pn_rz, pn_il);

                float ux = lmul(cam_res.z, float(px_i) + 0.5f);
                float uy = lmul(cam_res.w, float(py_i) + 0.5f);
                float p_ndc_x = mad(ux, 2.0f, -1.0f);
                float p_ndc_y = mad(uy, -2.0f, 1.0f);

                float3 ray;
                ray.x = mad(cam_x.x, p_ndc_x, mad(cam_x.y, p_ndc_y, cam_x.z));
                ray.y = mad(cam_y.x, p_ndc_x, mad(cam_y.y, p_ndc_y, cam_y.z));
                ray.z = mad(cam_z.x, p_ndc_x, mad(cam_z.y, p_ndc_y, cam_z.z));
                float3 p_pos = lmul3(p_depth, ray);

                float plane_dist = mad(p_pos.x, surf_n.x, mad(p_pos.y, surf_n.y, mad(p_pos.z, surf_n.z, pix_plane_d)));
                float plane_norm = lmul(abs(plane_dist), inv_lin_depth);
                float w_plane = exp2(asfloat(0xc8f42400u) * (plane_norm * plane_norm));

                float2 dp = float2(mad(f_grid_w, ux, -probe_uv.x), mad(f_grid_h, uy, -probe_uv.y));
                float w_spatial = exp2(asfloat(0xc038aa3bu) * mad(dp.x, dp.x, dp.y * dp.y));

                float ndot = max(0.0f, dot_yxz(pn, surf_n));
                float dz = p_depth - lin_depth;
                float rel_dz = lmul(abs(dz), inv_depth_safe);
                float w_depth = saturate(asfloat(0x3faaaaabu) * (-rel_dz) + 1.0f);

                float w = lmul(lmul(lmul(ndot * ndot, w_spatial), w_plane), w_depth);

                float fb_score = lmul(max(0.5f, ndot), 1.0f / (abs(dz) + 1.0f));
                if (fb_score > fallback_best) {
                    fallback_best = fb_score;
                    fallback_idx = probe_idx;
                }

                if (w > 0.0f) {
                    weight_sum += w;
                    uint h = probe_idx + noise_seed;
                    h = mad24(h, 0x00c083c5u, 0x3c6ef35fu);
                    h ^= (h >> 12u);
                    h = mad24(h, 0x00c083c5u, 0x4cdf5a75u);
                    h ^= (h >> 12u);
                    h = mad24(h, 0x00c083c5u, 0x61c88639u);
                    h = (h & 0x00ffffffu) ^ (h >> 12u);
                    float u = asfloat(0x33800000u) * float(h);

                    if (u < lmul(w, 1.0f / weight_sum)) {
                        primary_idx = probe_idx;
                    }

                    uint min_slot = 0u;
                    float min_w = res_w.x;
                    if (res_w.y < min_w) { min_slot = 1u; min_w = res_w.y; }
                    if (res_w.z < min_w) { min_slot = 2u; min_w = res_w.z; }
                    if (res_w.w < min_w) { min_slot = 3u; min_w = res_w.w; }

                    float key = exp2(lmul(log2(u), 1.0f / w));
                    if (key > min_w) {
                        if (min_slot == 0u)      { res_idx.x = probe_idx; res_w.x = w; }
                        else if (min_slot == 1u) { res_idx.y = probe_idx; res_w.y = w; }
                        else if (min_slot == 2u) { res_idx.z = probe_idx; res_w.z = w; }
                        else                     { res_idx.w = probe_idx; res_w.w = w; }
                    }
                }

                if (int(pdata.x) >= 0) {
                    break;
                }
            }
        }
    }

    bool no_probe_found = (weight_sum == 0.0f);
    uint chosen_probe = (primary_idx != 0xffffffffu) ? primary_idx : fallback_idx;

    // 5-tap bent normal cross filter (T0 + 0xc80)
    Texture2D<float4> tex_bent = ResourceDescriptorHeap[table_slot(table0, 0xc80u)];
    float3 bn_c = mad(tex_bent.Load(int3(px, 0)).xyz, 2.0f, -1.0f);
    float3 bn_r = mad(tex_bent.Load(int3(int2(px) + int2(1, 0), 0)).xyz, 2.0f, -1.0f);
    float3 bn_l = mad(tex_bent.Load(int3(int2(px) + int2(-1, 0), 0)).xyz, 2.0f, -1.0f);
    float3 bn_d = mad(tex_bent.Load(int3(int2(px) + int2(0, 1), 0)).xyz, 2.0f, -1.0f);
    float3 bn_u = mad(tex_bent.Load(int3(int2(px) + int2(0, -1), 0)).xyz, 2.0f, -1.0f);

    float f_r = (dot_yxz(surf_n, bn_r) > 0.0f) ? 1.0f : 0.0f;
    float f_l = (dot_yxz(surf_n, bn_l) > 0.0f) ? 1.0f : 0.0f;
    float f_d = (dot_yxz(surf_n, bn_d) > 0.0f) ? 1.0f : 0.0f;
    float f_u = (dot_yxz(surf_n, bn_u) > 0.0f) ? 1.0f : 0.0f;
    float w_r = 0.8f * f_r;
    float w_l = 0.8f * f_l;
    float w_d = 0.8f * f_d;
    float w_u = 0.8f * f_u;
    float inv_w_sum = 1.0f / mad(0.8f, f_u, mad(0.8f, f_d, mad(0.8f, f_l, mad(0.8f, f_r, 1.0f))));

    float3 bn_sum = mad(bn_u, w_u, mad(bn_d, w_d, mad(bn_l, w_l, mad(bn_r, w_r, bn_c))));
    float len_sum = mad(len_yxz(bn_u), w_u, mad(len_yxz(bn_d), w_d, mad(len_yxz(bn_l), w_l, mad(len_yxz(bn_r), w_r, len_yxz(bn_c)))));
    float3 bn_avg = lmul3(inv_w_sum, bn_sum);
    float len_avg = lmul(inv_w_sum, len_sum);
    float bn_inv_len = rsqrt(mad(bn_avg.z, bn_avg.z, mad(bn_avg.x, bn_avg.x, bn_avg.y * bn_avg.y)));
    float3 bn_scaled = lmul3(bn_inv_len, lmul3(len_avg, bn_avg));
    float bn_len = len_yxz(bn_scaled);

    float3 sh_n = surf_n;
    float ao_vis = bn_len;
    float cone_cos = -1.0f;
    if (bn_len < 1.0f) {
        float fov_scale = cbv_f1(cb_cam_off, 0x054u);
        float dist_f = saturate(lmul(lmul(cam_res.y, asfloat(0x3d4ccccdu) * fov_scale), inv_lin_depth));
        float exp_hi = is_foliage_flag ? cbv_f1(cb1, 0x0e4u) : cbv_f1(cb1, 0x1fcu);
        float2 bent_p = cbv_f2(cb1, 0x0dcu);
        float power = mad(exp_hi - bent_p.y, dist_f, bent_p.y);
        ao_vis = exp2(lmul(power, log2(bn_len)));
        float bent_scale = bent_p.x;
        if (has_translucent) {
            float bent_p_trans = cbv_f1(cb1, 0x0f8u);
            bent_scale = mad(bent_p_trans - bent_p.x, saturate(trans_thick + trans_thick), bent_p.x);
        }
        float blend = mad(bent_scale, ao_vis - 1.0f, 1.0f);
        if (blend > 0.0f) {
            float inv_ao = 1.0f / ao_vis;
            float3 bn_dir = lmul3(inv_ao, bn_scaled);
            float3 mixed_n = mad(mad(inv_ao, -bn_scaled, surf_n), blend, bn_dir);
            sh_n = lmul3(rsqrt(mad(mixed_n.z, mixed_n.z, mad(mixed_n.x, mixed_n.x, mixed_n.y * mixed_n.y))), mixed_n);
        }
        cone_cos = saturate(1.0f - blend);
    }

    // 2nd-order SH basis with bent-cone cosine lobe
    float c2 = cone_cos * cone_cos;
    float c1m2 = mad(-cone_cos, cone_cos, 1.0f);
    float l0 = asfloat(0x3f62dfc6u) * c1m2;
    float l1_s = asfloat(0x3efa2a1cu) * mad(-c2, cone_cos, 1.0f);
    float l2_s = mad(3.0f, mad(-c2, c2, 1.0f), -(c1m2 + c1m2));

    float3 y1 = lmul3(l1_s, asfloat(0x40060a92u) * sh_n);
    float3 y2a = float3(
        lmul(lmul(asfloat(0x3f5bab7eu) * sh_n.x, sh_n.z), l2_s),
        lmul(lmul(asfloat(0x3f5bab7eu) * sh_n.y, sh_n.z), l2_s),
        lmul(lmul(asfloat(0x3f5bab7eu) * sh_n.x, sh_n.y), l2_s)
    );
    float y2b = lmul(asfloat(0x3edbab7eu) * mad(sh_n.x, sh_n.x, -(sh_n.y * sh_n.y)), l2_s);
    float y2c = lmul(mad(sh_n.z * sh_n.z, asfloat(0x3f3e3d5eu), asfloat(0xbe7da728u)), l2_s);

    // Unified SH evaluation loop: 4 reservoir slots + fallback if sh_wsum == 0
    RawBufRef sh_buf = open_raw_buf(table0, 0x420u);
    RawBufRef exp_buf = open_raw_buf(table0, 0x2e0u);
    float exp_scale = raw_f1(exp_buf, 0x000u);

    float3 sh_accum = float3(0.0f, 0.0f, 0.0f);
    float sh_wsum = 0.0f;
    bool used_fallback = false;

    [loop]
    for (int s = 0; s < 5; ++s) {
        float sw;
        uint sidx;
        if (s < 4) {
            sw   = (s == 0) ? res_w.x   : ((s == 1) ? res_w.y   : ((s == 2) ? res_w.z   : res_w.w));
            sidx = (s == 0) ? res_idx.x : ((s == 1) ? res_idx.y : ((s == 2) ? res_idx.z : res_idx.w));
            if (sw <= 0.0f || sidx == 0xffffffffu) {
                continue;
            }
        } else {
            if (sh_wsum > 0.0f) {
                break;
            }
            sw = 1.0f;
            sidx = chosen_probe;
            used_fallback = true;
        }
        float3 c = eval_probe_sh(sh_buf, sidx, l0, y1, y2a, y2b, y2c);
        if (!used_fallback) {
            c = select(c > 1.0f, sqrt(c), c);
            sh_accum = mad(c, sw, sh_accum);
            sh_wsum += sw;
        } else {
            sh_accum = c;
        }
    }

    float3 diff_irrad;
    if (!used_fallback) {
        float3 avg = lmul3(1.0f / sh_wsum, sh_accum);
        avg = select(avg > 1.0f, avg * avg, avg);
        diff_irrad = lmul3(exp_scale, asfloat(0x3ea2f983u) * avg);
    } else {
        diff_irrad = lmul3(exp_scale, asfloat(0x3ea2f983u) * sh_accum);
    }

    // Translucent back-lit RGB9E5 probe gather (T1 + 0x080)
    if (has_translucent) {
        Buffer<uint> back_buf = ResourceDescriptorHeap[table_slot(table1, 0x080u)];
        float3 back_sum = float3(0.0f, 0.0f, 0.0f);
        float back_wsum = 0.0f;
        bool back_fallback = false;

        [loop]
        for (int s = 0; s < 5; ++s) {
            float sw;
            uint sidx;
            if (s < 4) {
                sw   = (s == 0) ? res_w.x   : ((s == 1) ? res_w.y   : ((s == 2) ? res_w.z   : res_w.w));
                sidx = (s == 0) ? res_idx.x : ((s == 1) ? res_idx.y : ((s == 2) ? res_idx.z : res_idx.w));
                if (sw <= 0.0f) {
                    continue;
                }
            } else {
                if (back_wsum > 0.0f) {
                    break;
                }
                sw = 1.0f;
                sidx = chosen_probe;
                back_fallback = true;
            }
            uint packed = back_buf[min(sidx, MAX_ELEMENT)];
            float scale_e = exp2(float(int(packed >> 27u) - 24));
            float3 rgb_i = float3(float(packed & 0x1ffu), float((packed >> 9u) & 0x1ffu), float((packed >> 18u) & 0x1ffu));
            if (back_fallback) {
                back_sum = lmul3(scale_e, rgb_i);
            } else {
                float ws = lmul(scale_e, sw);
                if (s == 0) {
                    back_sum = lmul3(ws, rgb_i);
                } else {
                    back_sum = mad(ws, rgb_i, back_sum);
                }
                back_wsum += sw;
            }
        }

        float3 back_rgb = back_fallback ? back_sum : lmul3(1.0f / back_wsum, back_sum);
        diff_irrad = mad(exp_scale, lmul3v(back_rgb, trans_weight), diff_irrad);
    }

    // Distance ambient & sky/aerial addition
    float sky_enable = raw_f1(gi_buf, 0x744u);
    float4 dist_fade = cbv_f4(cb1, 0x1a0u);
    float dist_lerp = cbv_f1(cb1, 0x1d8u);
    float f_a = saturate(mad(lin_depth, dist_fade.x, dist_fade.y));
    float f_b = saturate(mad(lin_depth, dist_fade.z, dist_fade.w));
    float dist_f2 = mad(dist_lerp, f_b - f_a, f_a);
    float3 gi_amb = raw_f3(gi_buf, 0x7e0u);
    diff_irrad = mad(gi_amb, lmul(dist_f2, flag_f), diff_irrad);

    if (!(sky_enable <= 0.0f)) {
        float2 sky_z_fade = cbv_f2(cb1, 0x1b0u);
        float sky_pow = raw_f1(gi_buf, 0x74cu);
        float sky_mip_scale = cbv_f1(cb0, 0x8acu);
        float4 sky_uv_xform = cbv_f4(cb0, 0x8b0u);
        float4 sky_radial = cbv_f4(cb0, 0x8d0u);
        float3 sky_base = cbv_f3(cb0, 0xb44u);
        float3 sky_tint = raw_f3(sky_buf, 0x4fcu);

        float z_fade = saturate(mad(world_pos.z, sky_z_fade.x, sky_z_fade.y));
        float z_pow = exp2(lmul(sky_pow, log2(z_fade)));
        float one_m_z = saturate(1.0f - z_pow);
        float sky_mip = select((asuint(one_m_z) & 0x7f800000u) == 0u, 0.0f, sky_mip_scale * one_m_z);
        float2 sky_uv = mad(sky_uv_xform.zw, world_pos.xy, sky_uv_xform.xy);

        Texture2D<float4> tex_sky = ResourceDescriptorHeap[table_slot(table0, 0xb80u)];
        float3 sky_tex = tex_sky.SampleLevel(samp_sky, sky_uv, sky_mip).xyz;

        float sky_w = lmul(sky_enable, lmul(dist_f2, ao_vis));
        float n_up = asfloat(0x3dcccccd) - surf_n.z;
        float up_w = mad(saturate(1.0f - n_up), z_pow, saturate(n_up));

        float3 sky_add = lmul3(up_w, lmul3v(sky_tint, mad(sky_tex, sky_w, sky_base)));
        float radial_w = 1.0f;
        if (sky_radial.z != -1.0f) {
            float2 dr = world_pos.xy - sky_radial.xy;
            float d_rad = sqrt(mad(dr.x, dr.x, dr.y * dr.y));
            float rt = saturate(lmul(mad(sky_radial.z, d_rad, -sky_radial.w), 1.0f / (1.0f - sky_radial.w)));
            radial_w = mad(rt * rt, (-2.0f * rt) + 3.0f, asfloat(0x38d1b717u));
        }
        diff_irrad = mad(sky_add, radial_w, diff_irrad);
    }

    float post_exp = raw_f1(exp_buf, 0x004u);
    float3 out_diff = lmul3(post_exp, lmul3v(diff_irrad, env_tint));

    if (pack_flag != 0u) {
        RWTexture2D<uint> out_diff_p = ResourceDescriptorHeap[table_slot(table1, 0x1e0u)];
        out_diff_p[px] = pack_rgb9e5(out_diff);
    } else {
        RWTexture2D<float4> out_diff_u = ResourceDescriptorHeap[table_slot(table1, 0x1c0u)];
        out_diff_u[px] = float4(out_diff, 0.0f);
    }

    // Metadata pack (T1 + 0x160) & specular dispatch flags (T1 + 0x100)
    Buffer<uint4> meta_buf = ResourceDescriptorHeap[table_slot(table0, 0x5c0u)];
    uint probe_meta_y = meta_buf[min(chosen_probe, MAX_ELEMENT)].y;
    float meta_pow = cbv_f1(cb1, 0x080u);
    float meta_val = exp2(lmul(meta_pow, log2(mad(asfloat(0xbb808081u), float(probe_meta_y), 1.0f))));

    float bent_dot = dot_yxz(lmul3(bn_len, sh_n), surf_n);
    float bent_ao = saturate(asfloat(0x3f969696u) * bent_dot);

    uint meta_packed = (no_probe_found ? 0x80u : 0u)
                     | (uint(7.0f * bent_ao) << 4u)
                     | uint(15.0f * meta_val);
    RWTexture2D<uint4> out_meta = ResourceDescriptorHeap[table_slot(table1, 0x160u)];
    out_meta[px] = uint4(meta_packed, 0u, 0u, 0u);

    Texture2D<uint4> tex_mat_flags = ResourceDescriptorHeap[table_slot(table1, 0x100u)];
    uint mat_flags = tex_mat_flags.Load(int3(px, 0)).y;
    bool has_spec1 = ((mat_flags & 4u) != 0u);
    bool has_spec2 = (((mat_flags >> 3u) & 1u) != 0u);

    float3 probe_n = float3(0.0f, 0.0f, 1.0f);
    float probe_raw_z = 1.0f;
    float probe_inv_len = 1.0f;
    float2 atlas_inv_size = float2(0.0f, 0.0f);
    float rough_mip_scale = 0.0f;
    if (has_spec1 || has_spec2) {
        uint p_norm_word = raw_u1(probe_buf, chosen_probe * 12u + 8u);
        decode_u8_normal_zp(p_norm_word, probe_n, probe_raw_z, probe_inv_len);
        atlas_inv_size = raw_f2(gi_buf, 0x714u);
        rough_mip_scale = cbv_f1(cb1, 0x104u);
    }

    Texture2D<float4> tex_atlas = ResourceDescriptorHeap[table_slot(table0, 0x9e0u)];

    // Specular 1 (T1 + 0x180, R11G11B10_FLOAT — read by gi_fill::LIGHT)
    RWTexture2D<float4> out_spec1 = ResourceDescriptorHeap[table_slot(table1, 0x180u)];
    if (!has_spec1) {
        out_spec1[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    } else {
        Texture2D<float4> tex_spec1_gb = ResourceDescriptorHeap[table_slot(table1, 0x140u)];
        float4 spec1_gb = tex_spec1_gb.Load(int3(px, 0));
        float3 spec1_n = decode_oct12_normal(spec1_gb);
        float spec1_rough = max(asfloat(0x3a83126fu), spec1_gb.w * spec1_gb.w);
        float3 refl1 = mad(spec1_n, -(2.0f * dot_yxz(view_dir, spec1_n)), view_dir);

        float3 spec1_c = sample_probe_atlas_spec(tex_atlas, atlas_inv_size, chosen_probe, probe_n, probe_raw_z, probe_inv_len, refl1, spec1_rough, rough_mip_scale);

        float d_clamped = min(10.0f, asfloat(0x3ca3d70au) * lin_depth);
        float ep = exp2(asfloat(0x3fb8aa3bu) * d_clamped);
        float en = exp2(mad(asfloat(0xbfb8aa3bu), d_clamped, 0.0f));
        float th = saturate((ep - en) * (1.0f / (ep + en)));
        float th2 = th * th;
        float ao_exp;
        if (spec1_alt_exp) {
            float2 s1_exp = cbv_f2(cb1, 0x0f0u);
            ao_exp = max(s1_exp.x, lmul(s1_exp.y, th2));
        } else {
            float2 s1_exp = cbv_f2(cb1, 0x0e8u);
            float prod = select((asuint(th2) & 0x7f800000u) == 0u, 0.0f, s1_exp.y * th2);
            ao_exp = max(s1_exp.x, prod);
        }
        float ao_factor = exp2(lmul(log2(bent_ao), ao_exp));

        out_spec1[px] = float4(lmul3(ao_factor, spec1_c), 0.0f);
    }

    // Specular 2 (T1 + 0x1a0)
    if (has_spec2) {
        RWTexture2D<float4> out_spec2 = ResourceDescriptorHeap[table_slot(table1, 0x1a0u)];
        float3 refl2 = mad(surf_n, -(2.0f * dot_yxz(view_dir, surf_n)), view_dir);
        float3 spec2_c = sample_probe_atlas_spec(tex_atlas, atlas_inv_size, chosen_probe, probe_n, probe_raw_z, probe_inv_len, refl2, roughness, rough_mip_scale);
        out_spec2[px] = float4(spec2_c, 0.0f);
    }

    // Half-res packed 6-5-5 output (T1 + 0x200) on even pixels
    if (((px_x | px_y) & 1u) == 0u) {
        uint2 p_hdr = raw_u2(probe_buf, chosen_probe * 12u);
        float p_depth = asfloat(p_hdr.y);
        float depth_range = cbv_f1(cb0, 0xaccu);

        Buffer<uint> half_in = ResourceDescriptorHeap[table_slot(table1, 0x000u)];
        uint half_word = half_in[min(chosen_probe, MAX_ELEMENT)];

        float hx = float(p_hdr.x & 0x1fffu) + 0.5f;
        float hy = float((p_hdr.x >> 13u) & 0x1fffu) + 0.5f;
        float h_ndc_x = mad(two_inv_res.x, hx, -1.0f);
        float h_ndc_y = mad(-two_inv_res.y, hy, 1.0f);
        float p_ray_z = mad(cam_z.x, h_ndc_x, mad(cam_z.y, h_ndc_y, cam_z.z));

        float f6  = saturate(asfloat(0x3c820821u) * float(half_word & 0x3fu));
        float f5a = saturate(asfloat(0x3d042108u) * float((half_word >> 6u) & 0x1fu));
        float f5b = saturate(asfloat(0x3d042108u) * float((half_word >> 11u) & 0x1fu));

        float z_adj = mad(depth_range, f6, mad(-p_ray_z, p_depth, view_pos.z));
        float f6_out = saturate(lmul(z_adj, 1.0f / depth_range));

        uint packed_half = uint(63.0f * f6_out) | (uint(31.0f * f5a) << 6u) | (uint(31.0f * f5b) << 11u);
        RWTexture2D<uint> out_half = ResourceDescriptorHeap[table_slot(table1, 0x200u)];
        out_half[px >> 1u] = packed_half;
    }
}
