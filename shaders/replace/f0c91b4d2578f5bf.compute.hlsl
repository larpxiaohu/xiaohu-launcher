// xiaohu-dxc: -Gis
// Hand-written SM 6.6 Wave32 replacement for f0c91b4d2578f5bf.compute
// (Screen-probe GI G-buffer material unpack / normal & specular classification pass).
//
// Interface (unchanged from original console shader):
// - UserData b0 space0: uint4 ud[2]
//     ud[1].x (dword 4): table 0 descriptor list byte offset * 8
//     ud[1].y (dword 5): table 1 descriptor list byte offset * 8
//     ud[1].z (dword 6): root constant (compared != 1 for outMatFlags sub-classification)
// - Immediate sampler s0 space0
// - Layer tables: t252 (table_lists), t253 (view_shifts) in space1
// - Threadgroup: [WaveSize(32)] [numthreads(64, 1, 1)], Morton-decoded 8x8 tile
//
// Key optimizations vs translated DXIL:
// 1. Eliminates Wave64 LDS emulation (no groupshared array, no atomicrmw, no
//    GroupMemoryBarrierWithGroupSync): the sole cross-lane operation is a 2x2
//    Morton quad OR, lowered directly to 4 native Wave32 QuadReadAcrossX/Y ops.
//    Empty sky/skip waves early-out via WaveActiveAllTrue.
// 2. Replaces both 30-branch material-flag cascades with a single branchless
//    32-entry LUT lookup.
// 3. Collapses 3 duplicate 4-plane frustum tests and 8 duplicate stochastic
//    dither/classification blocks into single helpers; factors Frisvad basis,
//    octahedral normal decode/encode, tangent-space normal decode, 5-bit
//    sRGB->linear, and water-IOR F0 adjustment.
// 4. Uses branchless select-based lmul matching the translator's v_mul_legacy_f32
//    zero/subnormal flush semantics and eliminates recomputation of the
//    secondary-lobe predicate at outMatFlags packing.
// 5. Matches the translated original's exact UAV write masks on inactive pixels
//    (outClass, outE0, out80, outMatFlags only; outSpecNR/outDiffNR untouched).
//
// Precision note: compiled with -Gis (strict IEEE) so mad() / fmul / fadd and
// 1/x division match host DXIL translation semantics bit-for-bit.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
SamplerState samp0 : register(s0, space0);
ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE = 2147483584u;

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

uint table_entry(uint table_base, uint byte_off) {
    return table_lists.Load(min(((table_base + byte_off) >> 5u) << 2u, MAX_BYTE));
}

uint table_slot(uint table_base, uint byte_off) {
    return min(table_entry(table_base, byte_off), NULL_SLOT);
}

struct CbvRef {
    ByteAddressBuffer buf;
    uint base_byte;
    uint load1(uint off) { return buf.Load(min(base_byte + off, MAX_BYTE)); }
    uint2 load2(uint off) { return buf.Load2(min(base_byte + off, MAX_BYTE)); }
    uint4 load4(uint off) { return buf.Load4(min(base_byte + off, MAX_BYTE)); }
};

CbvRef open_cbv(uint table_base, uint byte_off) {
    uint e = table_entry(table_base, byte_off);
    bool in_heap = (e >> 31u) != 0u;
    uint slot = min(in_heap ? HEAP_VIEW_SLOT : e, NULL_SLOT);
    CbvRef r;
    r.buf = ResourceDescriptorHeap[slot];
    r.base_byte = in_heap ? (e << 4u) : 0u;
    return r;
}

uint raw_off(uint base, uint off) {
    uint s = off + base;
    return min((s < base) ? off : s, MAX_BYTE);
}

struct RawBufRef {
    ByteAddressBuffer buf;
    uint shift;
    uint load1(uint off) { return buf.Load(raw_off(shift, off)); }
    uint2 load2(uint off) { return buf.Load2(raw_off(shift, off)); }
    uint3 load3(uint off) { return buf.Load3(raw_off(shift, off)); }
    uint4 load4(uint off) { return buf.Load4(raw_off(shift, off)); }
};

RawBufRef open_raw(uint table_base, uint byte_off) {
    uint e = table_entry(table_base, byte_off);
    bool in_heap = (e >> 31u) != 0u;
    uint slot = min(in_heap ? HEAP_VIEW_SLOT : e, NULL_SLOT);
    RawBufRef r;
    r.buf = ResourceDescriptorHeap[slot];
    uint heap_off = (e << 4u) | ((e >> 26u) & 12u);
    r.shift = in_heap ? heap_off : view_shifts.Load(min(min(in_heap ? 0u : e, 2097151u) << 2u, MAX_BYTE));
    return r;
}

float lmul(float a, float b) {
    bool za = (asuint(a) & 0x7f800000u) == 0u;
    bool zb = (asuint(b) & 0x7f800000u) == 0u;
    return (za || zb) ? 0.0f : (a * b);
}

float3 lmul3(float a, float3 b) {
    bool za = (asuint(a) & 0x7f800000u) == 0u;
    bool3 zb = (asuint(b) & 0x7f800000u) == 0u;
    return select(or(bool3(za, za, za), zb), 0.0f, a * b);
}

float3 lmul3v(float3 a, float3 b) {
    bool3 za = (asuint(a) & 0x7f800000u) == 0u;
    bool3 zb = (asuint(b) & 0x7f800000u) == 0u;
    return select(or(za, zb), 0.0f, a * b);
}

float safe_rcp_posinf(float x) {
    float r = 1.0f / x;
    return isinf(r) ? abs(r) : r;
}

// Decode 24-bit octahedral normal packed in 3 UNORM8 channels:
// low 12 bits = oct.x, high 12 bits = oct.y.
float3 decode_oct12(float3 rgb) {
    uint b0 = uint(255.0f * rgb.x);
    uint b1 = uint(255.0f * rgb.y);
    uint b2 = uint(255.0f * rgb.z);
    uint p = b0 | (b1 << 8u) | (b2 << 16u);
    float ox = mad(asfloat(0x3a000801u), float(p & 0xfffu), -1.0f);
    float oy = mad(asfloat(0x3a000801u), float((p >> 12u) & 0xfffu), -1.0f);
    float oz = (1.0f - abs(ox)) - abs(oy);
    float t = saturate(-oz);
    ox += (ox >= 0.0f) ? -t : t;
    oy += (oy >= 0.0f) ? -t : t;
    float rsq = rsqrt(mad(oz, oz, mad(ox, ox, oy * oy)));
    return float3(lmul(ox, rsq), lmul(oy, rsq), lmul(oz, rsq));
}

// Encode unit normal to 24-bit octahedral normal in 3 UNORM8 channels:
// low 12 bits = oct.x, high 12 bits = oct.y.
float3 encode_oct12(float3 n) {
    float inv_l1 = 1.0f / ((abs(n.x) + abs(n.y)) + abs(n.z));
    float ox_s = lmul(n.x, inv_l1);
    float oy_s = lmul(n.y, inv_l1);
    float t = saturate(lmul(n.z, -inv_l1));
    float ox = mad(n.x, inv_l1, (ox_s >= 0.0f) ? t : -t);
    float oy = mad(n.y, inv_l1, (oy_s >= 0.0f) ? t : -t);
    uint qx = uint(mad(2047.5f, ox, 2047.5f));
    uint qy = uint(mad(2047.5f, oy, 2047.5f));
    uint p = (qy << 12u) | qx;
    float inv255 = asfloat(0x3b808081u);
    return float3(
        float(p & 0xffu) * inv255,
        float((p >> 8u) & 0xffu) * inv255,
        float((p >> 16u) & 0xffu) * inv255
    );
}

// Frisvad orthonormal basis matching the console's exact sign convention:
void frisvad_basis(float3 n, out float3 b1, out float3 b2) {
    float s = (n.z >= 0.0f) ? 1.0f : -1.0f;
    float inv = 1.0f / (s + n.z);
    float snx = lmul(s, n.x);
    float b = lmul(lmul(inv, n.y), n.x);
    b1 = float3(mad(lmul(snx, n.x), inv, -1.0f), lmul(s, b), snx);
    b2 = float3(b, mad(lmul(inv, n.y), n.y, -s), n.y);
}

// Tangent-space octahedral normal decode (diamond -> hemisphere) in (b1, b2, n).
float3 decode_ts_normal_world(float u_raw, float v_raw, float3 b1, float3 b2, float3 n) {
    float a = mad(u_raw, 2.0f, -1.0f);
    float b = mad(v_raw, 2.0f, -1.0f);
    float tx = (a + b) * 0.5f;
    float ty = (a - b) * 0.5f;
    float tz = (1.0f - abs(tx)) - abs(ty);
    float rsq = rsqrt(mad(tz, tz, mad(tx, tx, ty * ty)));
    float3 nt = float3(lmul(tx, rsq), lmul(ty, rsq), lmul(tz, rsq));
    return float3(
        mad(b1.x, nt.x, mad(b2.x, nt.y, lmul(nt.z, n.x))),
        mad(b1.y, nt.x, mad(b2.y, nt.y, lmul(nt.z, n.y))),
        mad(nt.z, n.z, mad(nt.x, b1.z, lmul(nt.y, b2.z)))
    );
}

float3 norm_exact(float3 v) {
    float rsq = rsqrt(mad(v.z, v.z, mad(v.x, v.x, v.y * v.y)));
    return lmul3(rsq, v);
}

float3 cross_exact(float3 a, float3 b) {
    return float3(
        mad(a.y, b.z, -lmul(a.z, b.y)),
        mad(a.z, b.x, -lmul(a.x, b.z)),
        mad(a.x, b.y, -lmul(a.y, b.x))
    );
}

float dot_exact(float3 a, float3 b) {
    return mad(a.z, b.z, mad(a.x, b.x, lmul(a.y, b.y)));
}

// Decode 2D rotation vector (c, s) from encoded octant angle.
float3 decode_tangent_1bit(float ang_val, uint flip, float3 b1, float3 b2) {
    float s_v = asfloat(0x3f3504f3u) * ang_val; // sqrt(0.5) * ang_val
    float c_v = sqrt(mad(-s_v, s_v, 1.0f));
    float w1 = (flip == 1u) ? c_v : s_v;
    float w2 = (flip == 1u) ? s_v : c_v;
    return mad(b2, w2, lmul3(w1, b1));
}

float3 decode_tangent_3bit(float ang_val, uint bits3, float3 b1, float3 b2) {
    float s_v = asfloat(0x3f3504f3u) * ang_val;
    float c_v = sqrt(mad(-s_v, s_v, 1.0f));
    bool swap_cs = (bits3 & 1u) != 0u;
    bool neg_w2 = ((bits3 >> 1u) & 1u) != 0u;
    bool neg_w1 = ((bits3 >> 2u) & 1u) != 0u;
    float w2 = swap_cs ? s_v : c_v;
    float w1 = swap_cs ? c_v : s_v;
    w2 = neg_w2 ? -w2 : w2;
    w1 = neg_w1 ? -w1 : w1;
    return mad(b2, w2, lmul3(w1, b1));
}

float srgb5_to_linear(uint c5) {
    float f = float(c5);
    float norm = asfloat(0x3d042108u) * f; // 1/31
    if (norm > asfloat(0x3d25aee6u)) {
        float x = mad(f, asfloat(0x3cfa7b49u), asfloat(0x3d55891au));
        return exp2(asfloat(0x4019999au) * log2(x));
    }
    return asfloat(0x3b23a095u) * f;
}

// Water / dielectric-interface F0 adjustment (IOR ratio ~1.333: c_a=2.33, c_b=-0.33).
float3 f0_ior_water(float3 f0) {
    float3 sf = sqrt(f0);
    float c_a = asfloat(0x40151eb8u);
    float c_b = asfloat(0xbea8f5c4u);
    float3 num = mad(c_a, sf, c_b);
    float3 den = mad(c_b, sf, c_a);
    float3 r = saturate(num / den);
    return r * r;
}

bool test_spec_frustum_and_dither(
    uint surf_type,
    float2 px_center,
    float3 view_dir_unnorm,
    float depth,
    float2 depth_ab,
    RawBufRef raw_300,
    CbvRef cb_1580,
    uint frame_seed,
    float3 V,
    float3 n_spec,
    float v10,
    float v17,
    float4 p4,
    bool gbuf_flag_bit3
) {
    if (surf_type == 6u) {
        float lin_d = (depth_ab.y * depth_ab.x) / mad(depth_ab.y - depth_ab.x, depth, depth_ab.x);
        float3 P = view_dir_unnorm * lin_d;
        float4 pl0 = asfloat(raw_300.load4(0x20cu));
        float pl0_w = asfloat(raw_300.load1(0x21cu));
        float d0 = mad(P.x, pl0.x, mad(P.y, pl0.y, mad(P.z, pl0.z, pl0_w)));
        bool ok = (abs(d0) <= asfloat(0x3dcccccd));
        if (ok) {
            float4 pl1 = asfloat(raw_300.load4(0x2f4u));
            ok = (mad(P.x, pl1.x, mad(P.y, pl1.y, mad(P.z, pl1.z, pl1.w))) > 0.0f);
        }
        if (ok) {
            float4 pl2 = asfloat(raw_300.load4(0x304u));
            ok = (mad(P.x, pl2.x, mad(P.y, pl2.y, mad(P.z, pl2.z, pl2.w))) > 0.0f);
        }
        if (ok) {
            float4 pl3 = asfloat(raw_300.load4(0x314u));
            ok = (mad(P.x, pl3.x, mad(P.y, pl3.y, mad(P.z, pl3.z, pl3.w))) > 0.0f);
        }
        if (ok) {
            float4 pl4 = asfloat(raw_300.load4(0x324u));
            ok = (mad(P.x, pl4.x, mad(P.y, pl4.y, mad(P.z, pl4.z, pl4.w))) > 0.0f);
        }
        if (ok && (asfloat(raw_300.load1(0x160u)) == 1.0f)) {
            return true;
        }
    }

    float4 cb_100 = asfloat(cb_1580.load4(0x100u));
    float seed_f = float((frame_seed & 7u) + 4u);
    float2 dp = mad(asfloat(0x40b2d2d8u), seed_f, px_center);
    float rng = frac(asfloat(0x4253ee82u) * frac(mad(asfloat(0x3d897143u), dp.x, asfloat(0x3bbf4590u) * dp.y)));
    float v8 = gbuf_flag_bit3 ? 1.0f : 0.0f;
    float slope = mad(p4.x - p4.z, v8, p4.z);
    float bias = mad(p4.y - p4.w, v8, p4.w);
    float ndotv = dot_exact(V, n_spec) + v10;
    float prob_a = saturate(mad(ndotv, slope, bias)) * v17;
    float prob_b = gbuf_flag_bit3
        ? saturate(mad(cb_100.x, v10, cb_100.y))
        : saturate(mad(cb_100.z, v10, cb_100.w));
    return max(prob_b, prob_a) > rng;
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint gidx : SV_GroupIndex) {
    uint table0 = ud[1].x;
    uint table1 = ud[1].y;
    uint root_s6 = ud[1].z;

    // 8x8 Morton tile decode
    uint lx = (gidx & 1u) | ((gidx >> 1u) & 2u) | ((gidx >> 2u) & 4u);
    uint ly = ((gidx >> 1u) & 1u) | ((gidx >> 2u) & 2u) | ((gidx >> 3u) & 4u);
    uint2 px = uint2((gid.x << 3u) + lx, (gid.y << 3u) + ly);

    RawBufRef raw_t1_000 = open_raw(table1, 0x000u);
    CbvRef cb_1620 = open_cbv(table0, 0x1620u);

    Texture2D<float4> tex_dc0 = ResourceDescriptorHeap[table_slot(table0, 0xdc0u)];
    float depth = tex_dc0.Load(int3(px, 0)).x;

    bool tile_skip = false;
    if (cb_1620.load1(0x9d8u) != 0u) {
        Texture2D<uint4> tex_680 = ResourceDescriptorHeap[table_slot(table0, 0x680u)];
        tile_skip = (tex_680.Load(int3(px >> 4u, 0)).x != 0u);
    }

    bool is_inactive = (depth == 0.0f) || tile_skip;

    RWTexture2D<float4> out_class = ResourceDescriptorHeap[table_slot(table1, 0x040u)];
    RWTexture2D<float4> out_spec_nr = ResourceDescriptorHeap[table_slot(table1, 0x060u)];
    RWTexture2D<float4> out_diff_nr = ResourceDescriptorHeap[table_slot(table1, 0x0a0u)];
    RWTexture2D<uint4> out_mat_flags = ResourceDescriptorHeap[table_slot(table1, 0x0c0u)];

    if (is_inactive) {
        out_class[px] = float4(1.0f, 1.0f, 1.0f, 1.0f);
        float2 res = asfloat(raw_t1_000.load2(0x44u));
        uint2 cpx = uint2(uint(min(float(px.x), res.x - 1.0f)), uint(min(float(px.y), res.y - 1.0f)));
        RWTexture2D<float4> out_e0 = ResourceDescriptorHeap[table_slot(table1, 0x0e0u)];
        RWTexture2D<float4> out_80 = ResourceDescriptorHeap[table_slot(table1, 0x080u)];
        out_e0[cpx] = float4(0.0f, 0.0f, 0.0f, 0.0f);
        out_80[cpx] = float4(0.0f, 0.0f, 0.0f, 0.0f);
        out_mat_flags[px] = uint4(0u, 0u, 0u, 0u);
    }

    // Whole 32-lane wave (8 complete 2x2 quads) is inactive -> safe early out
    if (WaveActiveAllTrue(is_inactive)) {
        return;
    }

    // Active-pixel variables needed across the 2x2 quad OR barrier
    uint q_shift = ((px.y & 1u) << 2u) | ((px.x & 1u) << 1u);
    uint q_flag = 0u;
    uint q_bits = 0u;

    // Variables carried past the quad OR for active lanes
    uint mat_id = 0u;
    uint flags = 0u;
    uint surf_type = 0u;
    uint frame_seed = 0u;
    uint row_bit = 1u << (px.y & 15u);
    uint2 bmask_dim = uint2(0u, 0u);
    bool bm_hit = false;
    bool gbuf_flag_bit3 = false;
    bool has_second_lobe = false;
    uint lobe_sel = 0u;
    float2 px_center = float2(px) + 0.5f;
    float2 depth_ab = float2(0.0f, 0.0f);
    float3 view_dir_unnorm = float3(0.0f, 0.0f, 0.0f);
    float3 V = float3(0.0f, 0.0f, 0.0f);
    float3 n_geom = float3(0.0f, 0.0f, 1.0f);
    float3 n_base = float3(0.0f, 0.0f, 1.0f);
    float3 n_coat = float3(0.0f, 0.0f, 1.0f);
    float3 n_diff_a = float3(0.0f, 0.0f, 1.0f);
    float3 n_diff_b = float3(0.0f, 0.0f, 1.0f);
    float3 tangent = float3(0.0f, 0.0f, 0.0f);
    float3 bitangent = float3(0.0f, 0.0f, 0.0f);
    float3 f0 = float3(0.0f, 0.0f, 0.0f);
    float aniso_val = 0.0f;
    float rough_0 = 0.0f;
    float rough_1 = 0.0f;
    float rough_2 = 0.0f;
    float rough_3 = 0.0f;
    float rough_add = 0.0f;
    float coat_rough_base = 0.0f;

    RawBufRef raw_300 = open_raw(table0, 0x300u);
    CbvRef cb_1580 = open_cbv(table0, 0x1580u);

    if (!is_inactive) {
        RawBufRef raw_2c0 = open_raw(table0, 0x2c0u);
        Texture2D<float4> tex_920 = ResourceDescriptorHeap[table_slot(table0, 0x920u)];
        Texture2D<float4> tex_da0 = ResourceDescriptorHeap[table_slot(table0, 0xda0u)];
        float4 gbuf_920 = tex_920.Load(int3(px, 0));
        float4 gbuf_da0 = tex_da0.Load(int3(px, 0));

        uint s0_1f8 = raw_2c0.load1(0x1f8u);
        float wet_scale = safe_rcp_posinf(asfloat(0x3f010101u) - f16tof32(s0_1f8 >> 16u));

        float v10_wet = 1.0f - gbuf_da0.w;
        mat_id = uint(255.0f * gbuf_920.w) & 31u;
        float wet_clamped = saturate(lmul(wet_scale, v10_wet));
        uint mat_flags = MAT_FLAG_LUT[mat_id];

        bmask_dim = raw_300.load2(0x384u);
        float s2_648 = asfloat(raw_300.load1(0x648u));
        uint2 bm_coord = uint2(min(bmask_dim.x - 1u, px.x), min(bmask_dim.y - 1u, px.y >> 4u));
        Texture2D<uint4> tex_7a0 = ResourceDescriptorHeap[table_slot(table0, 0x7a0u)];
        bm_hit = (tex_7a0.Load(int3(bm_coord, 0)).x & row_bit) != 0u;

        bool use_90 = (s2_648 < asfloat(0x3f7fbe77u));
        if (!use_90) {
            use_90 = (asfloat(raw_300.load1(0x64cu)) > asfloat(0x3a83126fu));
        }

        CbvRef cb_1640 = open_cbv(table0, 0x1640u);
        uint class_id = mat_id;
        if ((cb_1640.load1(0x3cu) & 2u) != 0u) {
            if (bm_hit) {
                class_id = mat_id + 60u;
            } else if ((wet_clamped > 0.0f) || (((mat_flags >> 10u) & 1u) != 0u)) {
                class_id = mat_id + 30u;
            } else if (use_90) {
                class_id = mat_id + 90u;
            }
        }
        float class_norm = asfloat(0x37800080u) * float(class_id & 0xffu);
        out_class[px] = float4(class_norm, class_norm, class_norm, class_norm);

        // View ray from T1+0x000
        float4 r10 = asfloat(raw_t1_000.load4(0x10u));
        float4 r1c = asfloat(raw_t1_000.load4(0x1cu));
        float4 r28 = asfloat(raw_t1_000.load4(0x28u));
        float2 inv_res = asfloat(raw_t1_000.load2(0x4cu));
        float ndc_x = mad(px_center.x * 2.0f, inv_res.x, -1.0f);
        float ndc_y = mad(-(px_center.y * 2.0f), inv_res.y, 1.0f);
        view_dir_unnorm = float3(
            mad(ndc_x, r10.x, mad(ndc_y, r10.y, r10.z)),
            mad(ndc_x, r1c.x, mad(ndc_y, r1c.y, r1c.z)),
            mad(ndc_x, r28.x, mad(ndc_y, r28.y, r28.z))
        );

        uint4 cb_180 = cb_1580.load4(0x180u);
        frame_seed = cb_180.x;
        float alt_depth = depth;
        if (cb_180.z != 0u) {
            Texture2D<float4> tex_f80 = ResourceDescriptorHeap[table_slot(table0, 0xf80u)];
            alt_depth = abs(tex_f80.Load(int3(px, 0)).x);
        }

        // Load G-buffer channels
        Texture2D<float4> tex_1240 = ResourceDescriptorHeap[table_slot(table0, 0x1240u)];
        Texture2D<float4> tex_bc0 = ResourceDescriptorHeap[table_slot(table0, 0xbc0u)];
        Texture2D<uint4> tex_6c0 = ResourceDescriptorHeap[table_slot(table0, 0x6c0u)];
        Texture2D<float4> tex_fa0 = ResourceDescriptorHeap[table_slot(table0, 0xfa0u)];
        Texture2D<float4> tex_13c0 = ResourceDescriptorHeap[table_slot(table0, 0x13c0u)];

        float4 gbuf_1240 = tex_1240.Load(int3(px, 0));
        float4 gbuf_bc0 = tex_bc0.Load(int3(px, 0));
        uint gbuf_6c0_y = tex_6c0.Load(int3(px, 0)).y;
        float4 gbuf_fa0 = tex_fa0.Load(int3(px, 0));
        float4 gbuf_13c0 = tex_13c0.Load(int3(px, 0));

        gbuf_flag_bit3 = ((gbuf_6c0_y >> 3u) & 1u) != 0u;
        surf_type = gbuf_6c0_y & 7u;

        float3 bc2 = gbuf_bc0.xyz * gbuf_bc0.xyz;
        f0 = bc2 * (2.0f - bc2);

        uint obj_id_16 = (uint(255.0f * gbuf_fa0.w) << 8u) | uint(255.0f * gbuf_fa0.z);

        float3 n_prim = decode_oct12(gbuf_1240.yzw);
        n_coat = decode_oct12(gbuf_da0.xyz);

        float rough_base = 1.0f - gbuf_1240.x;
        float rough_sec = gbuf_13c0.w;
        float coat_inv = 1.0f - gbuf_fa0.y;

        depth_ab = asfloat(raw_t1_000.load2(0x34u));

        // Water / subsurface depth delta (v24)
        float water_d = 0.0f;
        if (bm_hit) {
            float lin_d = lmul(lmul(depth_ab.y, depth_ab.x), rcp(mad(depth_ab.y - depth_ab.x, alt_depth, depth_ab.x)));
            CbvRef cb_t1_100 = open_cbv(table1, 0x100u);
            float s18 = asfloat(cb_t1_100.load1(0xc8u));
            float s8 = asfloat(cb_1620.load1(0x930u));
            float h_ref = (s8 != -1.0f) ? s8 : asfloat(cb_1620.load1(0x74cu));
            float z_view = lmul(lin_d, view_dir_unnorm.z);

            Texture2D<float4> tex_1480 = ResourceDescriptorHeap[table_slot(table0, 0x1480u)];
            Texture2D<float4> tex_a60 = ResourceDescriptorHeap[table_slot(table0, 0xa60u)];
            float d_1480 = tex_1480.Load(int3(px, 0)).x;
            float d_a60 = tex_a60.Load(int3(px, 0)).x;
            float w_h = -1000.0f;
            if ((d_1480 > 0.0f) || (d_a60 > 0.0f)) {
                if (d_a60 > d_1480) {
                    w_h = asfloat(raw_300.load1(0x370u));
                } else {
                    float lin_d2 = lmul(lmul(depth_ab.y, depth_ab.x), rcp(mad(depth_ab.y - depth_ab.x, d_1480, depth_ab.x)));
                    w_h = mad(lin_d2, view_dir_unnorm.z, -s18);
                }
            }
            float h_use = (w_h != -1000.0f) ? w_h : h_ref;
            water_d = max(max((s18 - z_view) + h_use, 0.0f), asfloat(0x38d1b717u));
        }

        // Material-flag specific unpack (0x0c60..0x2474)
        CbvRef cb_15c0 = open_cbv(table0, 0x15c0u);

        flags = mat_flags;
        n_geom = n_prim;
        n_base = n_prim;
        n_diff_a = n_prim;
        n_diff_b = float3(0.0f, 0.0f, 1.0f);
        tangent = float3(0.0f, 0.0f, 1.0f);
        float aniso_raw = 0.0f;
        uint aniso_neg = 0u;
        float coat_w_raw = 0.0f;
        float coat_f0 = asfloat(0x3d23d70au); // 0.04
        float3 sss_raw = float3(0.0f, 0.0f, 0.0f);
        float sss_rough_a = 0.0f;
        uint sss_flag_56 = 0u;
        float extra_54 = 0.0f;
        float eye_wet_59 = 0.0f;

        if ((mat_flags & 0x80u) == 0u) {
            if ((mat_flags & 0x2400u) == 0u) {
                if ((mat_flags & 5u) == 5u) {
                    float3 b1, b2;
                    frisvad_basis(n_prim, b1, b2);
                    uint q35 = uint(mad(asfloat(0x407effffu), gbuf_13c0.x, asfloat(0x3b808081u)));
                    float ang = saturate(asfloat(0x40818618u) * mad(asfloat(0xbe808081u), float(q35), gbuf_13c0.x));
                    aniso_neg = (q35 >> 1u) & 1u;
                    tangent = decode_tangent_1bit(ang, q35 & 1u, b1, b2);
                    n_base = decode_ts_normal_world(gbuf_13c0.z, gbuf_13c0.w, b1, b2, n_prim);
                    uint q42 = uint(mad(asfloat(0x3ffeffffu), gbuf_bc0.w, asfloat(0x3b808081u)));
                    coat_w_raw = saturate(asfloat(0x40008102u) * mad(asfloat(0xbf008081u), float(q42), gbuf_bc0.w));
                    coat_f0 = (q42 != 0u) ? asfloat(0x3da3d70au) : asfloat(0x3d23d70au);
                    aniso_raw = asfloat(0x3f4ccccdu); // 0.8
                    rough_sec = gbuf_13c0.y;
                } else if ((mat_flags & 0x8001u) == 0x8001u) {
                    float3 b1, b2;
                    frisvad_basis(n_prim, b1, b2);
                    uint q36 = uint(255.0f * gbuf_13c0.y);
                    if ((mat_flags & 0x10000u) == 0u) {
                        tangent = decode_tangent_3bit(gbuf_13c0.z, q36, b1, b2);
                        uint q42 = uint(mad(asfloat(0x3ffeffffu), gbuf_bc0.w, asfloat(0x3b808081u)));
                        coat_w_raw = saturate(asfloat(0x40008102u) * mad(asfloat(0xbf008081u), float(q42), gbuf_bc0.w));
                        coat_f0 = (q42 != 0u) ? asfloat(0x3da3d70au) : asfloat(0x3d23d70au);
                    } else {
                        uint q42 = uint(255.0f * gbuf_bc0.w);
                        coat_w_raw = asfloat(0x3d888889u) * float(q42 & 15u);
                        rough_sec = asfloat(0x3d888889u) * float((q42 >> 4u) & 15u);
                        n_base = decode_ts_normal_world(gbuf_13c0.z, gbuf_13c0.w, b1, b2, n_prim);
                        tangent = float3(0.0f, 0.0f, 0.0f);
                        coat_f0 = (q36 != 0u) ? asfloat(0x3da3d70au) : asfloat(0x3d23d70au);
                    }
                } else if ((mat_flags & 3u) == 3u) {
                    float3 b1, b2;
                    frisvad_basis(n_prim, b1, b2);
                    n_base = decode_ts_normal_world(gbuf_13c0.z, gbuf_13c0.w, b1, b2, n_prim);
                    uint q42 = uint(255.0f * gbuf_bc0.w);
                    coat_w_raw = asfloat(0x3d888889u) * float(q42 & 15u);
                    rough_sec = asfloat(0x3d888889u) * float((q42 >> 4u) & 15u);
                    uint q36 = uint(mad(asfloat(0x3ffeffffu), gbuf_13c0.y, asfloat(0x3b808081u)));
                    coat_f0 = (q36 != 0u) ? asfloat(0x3da3d70au) : asfloat(0x3d23d70au);
                    tangent = float3(0.0f, 0.0f, 1.0f);
                } else if ((mat_flags & 0x1001u) == 0x1001u) {
                    float3 b1, b2;
                    frisvad_basis(n_prim, b1, b2);
                    n_base = decode_ts_normal_world(gbuf_13c0.z, gbuf_13c0.w, b1, b2, n_prim);
                    uint q42 = uint(mad(asfloat(0x3ffeffffu), gbuf_bc0.w, asfloat(0x3b808081u)));
                    coat_w_raw = saturate(asfloat(0x40008102u) * mad(asfloat(0xbf008081u), float(q42), gbuf_bc0.w));
                    coat_f0 = (q42 != 0u) ? asfloat(0x3da3d70au) : asfloat(0x3d23d70au);
                    tangent = float3(0.0f, 0.0f, 1.0f);
                    rough_sec = gbuf_13c0.y;
                } else if ((mat_flags & 12u) == 12u) {
                    float3 b1, b2;
                    frisvad_basis(n_prim, b1, b2);
                    uint q36 = uint(mad(asfloat(0x3ffeffffu), gbuf_13c0.y, asfloat(0x3b808081u)));
                    float a36 = saturate(asfloat(0x40008102u) * mad(asfloat(0xbf008081u), float(q36), gbuf_13c0.y));
                    aniso_raw = mad(a36, 2.0f, -1.0f);
                    tangent = decode_tangent_1bit(gbuf_13c0.x, q36 & 1u, b1, b2);
                    uint p16 = (uint(255.0f * gbuf_13c0.w) << 8u) + uint(255.0f * gbuf_13c0.z);
                    sss_raw = float3(
                        srgb5_to_linear(p16 & 31u),
                        srgb5_to_linear((p16 >> 5u) & 31u),
                        srgb5_to_linear((p16 >> 10u) & 31u)
                    );
                    sss_flag_56 = (p16 > 0x7fffu) ? 1u : 0u;
                    if ((mat_flags & 32u) == 0u) {
                        sss_rough_a = asfloat(raw_2c0.load1(0x13cu));
                    } else {
                        sss_rough_a = gbuf_bc0.y;
                        f0 = float3(f0.x, f0.x, f0.x);
                    }
                    if (gbuf_bc0.w > 0.0f) {
                        flags = mat_flags | 16u;
                    }
                    rough_sec = 0.0f;
                } else if ((mat_flags & 10u) == 10u) {
                    sss_raw = lmul3(gbuf_13c0.w, sqrt(gbuf_920.xyz));
                    if (gbuf_bc0.w > 0.0f) {
                        flags = mat_flags | 16u;
                    }
                    rough_sec = 0.0f;
                } else if ((mat_flags & 0x8040u) == 0x8040u) {
                    float3 b1, b2;
                    frisvad_basis(n_prim, b1, b2);
                    uint q42 = uint(mad(asfloat(0x40feffffu), gbuf_bc0.w, asfloat(0x3b808081u)));
                    float ang = saturate(asfloat(0x41039ce7u) * mad(asfloat(0xbe008081u), float(q42), gbuf_bc0.w));
                    tangent = decode_tangent_3bit(ang, q42, b1, b2);
                    rough_sec = 0.0f;
                } else {
                    if ((mat_flags & 0x1000u) == 0u) {
                        if ((mat_flags & 0x4210u) == 0u) {
                            if ((mat_flags & 1u) == 0u) {
                                if ((mat_flags != 0u) && (gbuf_bc0.w > 0.0f)) {
                                    flags = mat_flags | 16u;
                                }
                                rough_sec = 0.0f;
                            } else {
                                n_base = decode_oct12(gbuf_13c0.yzw);
                                uint q42 = uint(mad(asfloat(0x3ffeffffu), gbuf_bc0.w, asfloat(0x3b808081u)));
                                coat_w_raw = saturate(asfloat(0x40008102u) * mad(asfloat(0xbf008081u), float(q42), gbuf_bc0.w));
                                coat_f0 = (q42 != 0u) ? asfloat(0x3da3d70au) : asfloat(0x3d23d70au);
                                rough_sec = gbuf_13c0.x;
                            }
                        } else {
                            rough_sec = 0.0f;
                        }
                    } else {
                        rough_sec = 0.0f;
                    }
                    // Post-subbranch tangent & sss extraction (0x187c..0x1a5c)
                    tangent = float3(0.0f, 0.0f, 1.0f);
                    if (((flags >> 2u) & 1u) != 0u) {
                        float3 b1, b2;
                        frisvad_basis(n_prim, b1, b2);
                        uint q36 = uint(mad(asfloat(0x3ffeffffu), gbuf_13c0.y, asfloat(0x3b808081u)));
                        float a36 = saturate(asfloat(0x40008102u) * mad(asfloat(0xbf008081u), float(q36), gbuf_13c0.y));
                        aniso_raw = mad(a36, 2.0f, -1.0f);
                        tangent = decode_tangent_1bit(gbuf_13c0.x, q36 & 1u, b1, b2);
                    }
                    if ((flags & 0x8200u) == 0x8000u) {
                        if ((flags & 0x10000u) == 0u) {
                            float3 b1, b2;
                            frisvad_basis(n_prim, b1, b2);
                            uint q36 = uint(255.0f * gbuf_13c0.y);
                            tangent = decode_tangent_3bit(gbuf_13c0.z, q36, b1, b2);
                        } else {
                            tangent = float3(0.0f, 0.0f, 0.0f);
                        }
                    }
                    if (((flags >> 3u) & 1u) != 0u) {
                        sss_raw = gbuf_13c0.xyz;
                        sss_rough_a = gbuf_13c0.w;
                    }
                }
                n_diff_a = n_prim;
            } else {
                // (mat_flags & 0x2400u) != 0u (foliage/decal/wet-surface branch, 0x1aac..0x22b4)
                float res_w = asfloat(raw_t1_000.load1(0x44u));
                uint bit_idx = uint(mad(res_w, float(px.y), float(px.x)));
                Buffer<uint> mask_1a0 = ResourceDescriptorHeap[table_slot(table0, 0x1a0u)];
                uint v38_mask = mask_1a0[bit_idx >> 5u] & (1u << (bit_idx & 31u));

                uint v51_blend_flag = 0u;
                float v53_blend = 0.0f;
                float v52_hair = 0.0f;
                float3 n_hair_g = n_prim;
                float3 n_hair_d = n_prim;

                if ((mat_flags & 0x2000u) == 0u) {
                    if (((mat_flags >> 10u) & 1u) != 0u) {
                        uint q36 = uint(255.0f * gbuf_13c0.y);
                        uint q35 = uint(255.0f * gbuf_13c0.x);
                        uint q48 = uint(255.0f * gbuf_fa0.x);
                        coat_inv = 1.0f - gbuf_bc0.w;
                        v51_blend_flag = (q48 >> 6u) & 1u;
                        uint idx_11 = ((q36 << 8u) & 0x700u) | q35;
                        v52_hair = ((q36 & 8u) == 0u) ? gbuf_13c0.z : 0.0f;

                        float3 n_pert = n_prim;
                        float3 t_vec = float3(1.0f, 0.0f, 0.0f);
                        float3 b_vec = float3(0.0f, 1.0f, 0.0f);
                        float3 p1_vec = float3(0.0f, 0.0f, 1.0f);
                        if (idx_11 != 0x7ffu) {
                            RawBufRef raw_3e0 = open_raw(table0, 0x3e0u);
                            float3 p0 = asfloat(raw_3e0.load3(idx_11 * 32u));
                            p1_vec = asfloat(raw_3e0.load3(idx_11 * 32u + 12u));
                            float d01 = dot_exact(p0, p1_vec);
                            float3 tv = mad(-d01, p1_vec, p0);
                            t_vec = norm_exact(tv);
                            float3 bv = cross_exact(p0, p1_vec);
                            b_vec = norm_exact(bv);
                            if (gbuf_13c0.z < 1.0f) {
                                float2 s38_39 = asfloat(cb_15c0.load2(0x38u));
                                Texture2D<float4> tex_5c0 = ResourceDescriptorHeap[table_slot(table0, 0x5c0u)];
                                float2 s_uv = float2(lmul(s38_39.y, gbuf_bc0.y), lmul(s38_39.y, gbuf_bc0.z));
                                float2 sn_raw = mad(tex_5c0.SampleLevel(samp0, s_uv, 0.0f).xy, 2.0f, -1.0f);
                                float2 sn = float2(lmul(s38_39.x, sn_raw.x), lmul(s38_39.x, sn_raw.y));
                                float3 np = mad(mad(sn.x, t_vec, lmul3(sn.y, b_vec)), 1.0f - gbuf_13c0.z, n_prim);
                                n_pert = norm_exact(np);
                            }
                        }
                        n_base = n_pert;
                        float3 nc = mad(n_coat - n_pert, v10_wet, n_pert);
                        n_coat = norm_exact(nc);
                        flags = mat_flags | 1u;
                        float2 s8_9 = asfloat(cb_15c0.load2(0x30u));
                        v53_blend = v10_wet;
                        v10_wet = mad(s8_9.y - s8_9.x, v10_wet, s8_9.x);
                        n_hair_g = n_pert;
                        n_hair_d = n_prim;
                        tangent = float3(0.0f, 0.0f, 1.0f);

                        if ((v52_hair > asfloat(0x3ca0a0a1u)) && (idx_11 != 0x7ffu)) {
                            float2 u_uv = mad(gbuf_bc0.yz, 2.0f, -1.0f);
                            float r_len = sqrt(mad(u_uv.y, u_uv.y, u_uv.x * u_uv.x));
                            float3 dir_raw = mad(u_uv.y, b_vec, lmul3(u_uv.x, t_vec));
                            float rsq_dir = rsqrt(mad(dir_raw.z, dir_raw.z, mad(dir_raw.x, dir_raw.x, dir_raw.y * dir_raw.y)));
                            float3 dir = lmul3(rsq_dir, dir_raw);
                            flags = mat_flags | 0x805u;
                            float2 s12_13 = asfloat(cb_15c0.load2(0x40u));
                            float4 s8_11 = asfloat(cb_15c0.load4(0x50u));
                            rough_base = s12_13.x;
                            aniso_raw = s12_13.y;
                            float t_pow = exp2(lmul(s8_11.z, log2(saturate(lmul(s8_11.x, r_len)))));
                            float3 delta = mad(-dir_raw, rsq_dir, -p1_vec);
                            float3 nb_raw = mad(-t_pow, lmul3(s8_11.y, delta), mad(s8_11.y, delta, p1_vec));
                            float rsq_nb = rsqrt(mad(nb_raw.z, nb_raw.z, mad(nb_raw.x, nb_raw.x, nb_raw.y * nb_raw.y)));
                            float3 nb = lmul3(rsq_nb, nb_raw);
                            float3 nn = mad(mad(nb_raw, rsq_nb, -n_prim), v52_hair, n_prim);
                            nn = norm_exact(nn);
                            n_hair_g = nn;
                            n_hair_d = nn;
                            float ndir = mad(-dir.z, nb.z, mad(-dir.x, nb.x, -lmul(dir.y, nb.y)));
                            float3 tt = mad(-nb, ndir, -dir);
                            tangent = norm_exact(tt);
                        }
                        f0 = float3(f0.x, f0.x, f0.x);
                        rough_sec = 1.0f - gbuf_1240.x;
                        coat_w_raw = 1.0f;
                    }
                } else {
                    // (mat_flags & 0x2000u) != 0u (wet/puddle surface, 0x1fc8..0x2150)
                    flags = mat_flags | 16u;
                    uint q35 = uint(255.0f * gbuf_13c0.x);
                    if (((q35 & 0x80u) | v38_mask) != 0u) {
                        v51_blend_flag = (uint(255.0f * gbuf_fa0.x) >> 6u) & 1u;
                    }
                    float v25_k = 0.0f;
                    if (((gbuf_6c0_y & 3u) == 1u) && (obj_id_16 != 0xffffu)) {
                        RawBufRef raw_540 = open_raw(table0, 0x540u);
                        RawBufRef raw_040 = open_raw(table0, 0x040u);
                        RawBufRef raw_1e0 = open_raw(table0, 0x1e0u);
                        uint i0 = raw_540.load1(obj_id_16 * 48u + 28u) >> 16u;
                        uint i1 = raw_040.load1(i0 * 416u + 356u);
                        v25_k = asfloat(raw_1e0.load1(i1 * 60u + 52u));
                    }
                    coat_inv = 1.0f - gbuf_bc0.w;
                    extra_54 = mad(v25_k, gbuf_13c0.y - rough_base, rough_base);
                    if (v38_mask != 0u) {
                        v53_blend = v10_wet;
                        float3 nc = mad(n_coat - n_prim, v10_wet, n_prim);
                        n_coat = norm_exact(nc);
                        v10_wet = lmul(asfloat(cb_15c0.load1(0x34u)), v10_wet);
                    }
                    rough_sec = 0.0f;
                }

                // Shared blend for 0x2400 branch (0x2158..0x22b4)
                if (((flags & 0x400u) != 0u) || (v38_mask != 0u)) {
                    if ((flags & 0x400u) != 0u) {
                        coat_inv = 1.0f - gbuf_bc0.w;
                    }
                    if (v51_blend_flag != 0u) {
                        float3 nd = mad(n_coat - n_hair_d, v53_blend, n_hair_d);
                        n_hair_d = norm_exact(nd);
                        float3 ng = mad(n_coat - n_hair_g, v53_blend, n_hair_g);
                        n_hair_g = norm_exact(ng);
                    }
                }
                if (((flags >> 11u) & 1u) != 0u) {
                    float s8_48 = asfloat(cb_15c0.load1(0x48u));
                    float lum = mad(asfloat(0x3f372474u), gbuf_920.y, mad(asfloat(0x3e59999au), gbuf_920.x, asfloat(0x3d93a92au) * gbuf_920.z));
                    float mask_l = saturate(asfloat(0x43a6aaabu) * (lum + asfloat(0xbb03126fu)));
                    float w_h = lmul(s8_48, v52_hair);
                    f0 = lmul3(mask_l, mad(w_h, gbuf_920.xyz - f0, f0));
                }
                n_diff_a = n_hair_d;
                n_geom = n_hair_g;
            }
        } else {
            // (mat_flags & 0x80u) != 0u (eye / special dual-normal branch, 0x22e8..0x2474)
            float ox = mad(gbuf_13c0.z, 2.0f, -1.0f);
            float oy = mad(gbuf_13c0.w, 2.0f, -1.0f);
            float oz = (1.0f - abs(ox)) - abs(oy);
            float t_f = saturate(-oz);
            ox += (ox >= 0.0f) ? -t_f : t_f;
            oy += (oy >= 0.0f) ? -t_f : t_f;
            float rsq_e = rsqrt(mad(oz, oz, mad(ox, ox, oy * oy)));
            n_diff_b = float3(lmul(ox, rsq_e), lmul(oy, rsq_e), lmul(oz, rsq_e));

            float3 b1, b2;
            frisvad_basis(n_prim, b1, b2);
            uint q36 = uint(255.0f * gbuf_13c0.y);
            float sv = asfloat(0x3f3504f3u) * gbuf_13c0.x;
            float cv = sqrt(saturate(mad(-sv, sv, 1.0f)));
            bool sw = ((q36 >> 4u) & 1u) != 0u;
            bool n1 = ((q36 >> 5u) & 1u) != 0u;
            bool n2 = ((q36 >> 6u) & 1u) != 0u;
            float w1 = sw ? cv : sv;
            float w2 = sw ? sv : cv;
            w1 = n1 ? -w1 : w1;
            w2 = n2 ? -w2 : w2;
            tangent = mad(b2, w2, lmul3(w1, b1));

            eye_wet_59 = saturate(asfloat(0x41ac3006u) * f0.x);
            float f0_eye = bm_hit ? asfloat(0x3bbf35bau) : asfloat(0x3d3e4dd8u);
            f0 = float3(f0_eye, f0_eye, f0_eye);
            rough_sec = 0.0f;
        }

        // Post-unpack normal/tangent/anisotropy/roughness/F0 adjustments (0x2478..0x2de8)
        rough_add = asfloat(cb_1580.load1(0x1a0u));
        float rsq_v = rsqrt(mad(view_dir_unnorm.z, view_dir_unnorm.z, mad(view_dir_unnorm.x, view_dir_unnorm.x, view_dir_unnorm.y * view_dir_unnorm.y)));
        V = lmul3(-rsq_v, view_dir_unnorm);

        float r_base_c = saturate(rough_add + rough_base);
        float r_sec_c = saturate(rough_add + rough_sec);

        // Compute bitangent (0x24fc..0x25c4)
        if ((flags & 0x8200u) == 0x8200u) {
            float3 ref_v = (abs(n_geom.z) < asfloat(0x3f7d70a4u)) ? float3(0.0f, 0.0f, 1.0f) : float3(1.0f, 0.0f, 0.0f);
            float3 tv = cross_exact(ref_v, n_geom);
            float rsq_tv = rsqrt(mad(tv.x, tv.x, mad(tv.z, tv.z, tv.y * tv.y)));
            tangent = lmul3(rsq_tv, tv);
            bitangent = cross_exact(tangent, n_geom);
        } else {
            float3 bv = cross_exact(tangent, n_geom);
            bitangent = norm_exact(bv);
        }

        float aniso_s = (aniso_neg != 0u) ? -aniso_raw : aniso_raw;
        aniso_val = lmul(clamp(aniso_s, asfloat(0xbf733333u), asfloat(0x3f733333u)), coat_inv);

        float wet_eff = saturate(lmul(wet_scale, v10_wet));
        bool has_bit10 = ((flags >> 10u) & 1u) != 0u;
        float wet_29 = has_bit10 ? lmul(wet_eff, coat_inv) : wet_eff;

        // SSS / translucency scaling (0x261c..0x2658)
        float3 sss_eff = float3(1.0f, 1.0f, 1.0f);
        if (((flags >> 3u) & 1u) != 0u) {
            sss_eff = lmul3(coat_inv, sss_raw);
            if (water_d <= 0.0f) {
                sss_eff = lmul3(1.0f - wet_29, sss_eff);
            }
        }

        // Coat weight & F0 (0x265c..0x2688)
        bool has_coat = (flags & 1u) != 0u;
        float coat_f0_eff = has_coat ? coat_f0 : asfloat(0x3d23d70au);
        float coat_w_eff = has_coat ? lmul(coat_w_raw, coat_inv) : 0.0f;

        // Diffuse normal & eye F0 scale (0x24b4..0x24c4, 0x268c..0x26b0, 0x3d2c..0x3da4):
        if ((flags & 0x80u) == 0u) {
            n_diff_b = n_diff_a;
        } else {
            f0 = lmul3(max(0.5f, eye_wet_59), f0);
            if (surf_type == 5u) {
                float3 nb = mad(asfloat(0x3f7d70a4u), n_geom, n_diff_b);
                n_diff_b = norm_exact(nb);
            }
        }

        // Clear bit 11 if has_bit10 && coat_inv < 1.0 (0x26b4..0x26d4)
        if (has_bit10 && (coat_inv < 1.0f)) {
            flags &= 0x0007f7ffu;
        }
        float r_extra = (((flags >> 13u) & 1u) != 0u) ? extra_54 : 0.0f;

        // Primary roughness adjustments (0x26e0..0x280c)
        rough_1 = 0.0f;
        float r_main = 0.0f;
        if ((flags & 0x4000u) == 0u) {
            if ((flags & 8u) == 0u) {
                if ((flags & 0x2480u) == 0u) {
                    float3 r_adj = asfloat(raw_300.load3(0x634u));
                    r_base_c = saturate(r_adj.x + r_base_c);
                    r_base_c = mad(r_adj.z, r_adj.y - r_base_c, r_base_c);
                }
                r_main = r_base_c;
            } else {
                rough_1 = r_base_c;
                float r_s = sss_rough_a;
                if (((flags >> 1u) & 1u) != 0u) {
                    r_s = r_base_c;
                    rough_1 = asfloat(raw_2c0.load1(0x138u));
                }
                if (water_d <= 0.0f) {
                    uint s26_1c0 = raw_2c0.load1(0x1c0u);
                    float s8_1ac = asfloat(raw_2c0.load1(0x1acu));
                    float h_lo = f16tof32(s26_1c0 & 0xffffu);
                    float h_hi = f16tof32(s26_1c0 >> 16u);
                    float inv_w = safe_rcp_posinf(h_hi - h_lo);
                    float w_t = saturate(lmul(inv_w, wet_29 - h_lo));
                    float inv_r = min(asfloat(0x3f666666u), mad(s8_1ac, w_t, 1.0f - r_s));
                    r_s = 1.0f - inv_r;
                }
                r_main = mad(r_s - rough_1, coat_inv, rough_1);
            }
        }

        // Coat blend into r_main (0x2810..0x2838)
        rough_2 = 0.0f;
        if ((flags & 1u) != 0u) {
            rough_2 = r_sec_c;
            r_main = mad(max(r_main, r_sec_c) - r_main, coat_w_eff, r_main);
        }

        // Wetness coat roughness rough_3 (v58, 0x283c..0x28e0)
        rough_3 = 0.0f;
        if ((((flags >> 10u) & 1u) == 0u) && (wet_29 > 0.0f)) {
            if ((flags & 0x80u) == 0u) {
                if ((flags & 0x2000u) == 0u) {
                    rough_3 = mad(r_main, -(wet_29 * wet_29), r_main);
                } else {
                    float2 s16_17 = asfloat(cb_15c0.load2(0x1cu));
                    float w_lin = lmul(s16_17.y, wet_29);
                    float w2 = saturate(w_lin * w_lin);
                    rough_3 = mad(s16_17.x - r_main, w2, r_main);
                }
            } else {
                rough_3 = mad(asfloat(0xbeccccccu), wet_29, 1.0f);
            }
        }

        // Stochastic lobe selection (0x28e4..0x2a60)
        uint frame_1520 = raw_300.load1(0x5f0u);
        float d_seed = float((frame_1520 + 18u) & 63u);
        float2 d_p = mad(asfloat(0x40b2d2d8u), d_seed, float2(int2(px_center)));
        float d_rng = frac(asfloat(0x4253ee82u) * frac(mad(asfloat(0x3d897143u), d_p.x, asfloat(0x3bbf4590u) * d_p.y)));

        int v51_sel = -1;
        lobe_sel = 0u;
        if (wet_29 > 0.0f) {
            if (has_bit10 || (d_rng < saturate(5.0f * wet_29))) {
                v51_sel = (surf_type == 2u) ? 3 : 0;
                lobe_sel = (surf_type == 2u) ? 0u : 3u;
            }
        }
        if (((flags & 0x401u) == 1u) && (coat_w_eff > 0.0f)) {
            if (d_rng < saturate(coat_w_eff + coat_w_eff)) {
                bool was_none = (v51_sel == -1);
                v51_sel = was_none ? 0 : 2;
                if (was_none) {
                    lobe_sel = 2u;
                }
                if ((surf_type == 2u) && (wet_29 > 0.0f)) {
                    v51_sel = 2;
                    lobe_sel = 3u;
                }
            }
        }
        bool any_sss = (sss_eff.x > 0.0f) || (sss_eff.y > 0.0f) || (sss_eff.z > 0.0f);
        if ((((flags >> 3u) & 1u) != 0u) && any_sss && (v51_sel == -1)) {
            lobe_sel = 1u;
        }
        has_second_lobe = (v51_sel != -1) || (((flags & 8u) != 0u) && any_sss);

        // F0 tint / coat / wetness / water adjustments (0x2a64..0x2dc8)
        if ((flags & 12u) == 12u) {
            float3 f_t = saturate((25.0f * sss_eff) * f0);
            if (sss_flag_56 != 0u) {
                float lum = mad(asfloat(0x3f372474u), f_t.y, mad(asfloat(0x3e59999au), f_t.x, asfloat(0x3d93a92au) * f_t.z));
                float s16 = asfloat(raw_2c0.load1(0x140u));
                f_t = mad(s16, lum - f_t, f_t);
            }
            float w_tint = coat_inv;
            if ((flags & 0x2420u) == 32u) {
                float m = saturate(asfloat(0x42055556u) * max(max(sss_eff.x, sss_eff.y), sss_eff.z));
                w_tint = (m * m * coat_inv) * mad(-2.0f, m, 3.0f);
            }
            f0 = mad(w_tint, f_t - f0, f0);
        }

        if ((flags & 1u) != 0u) {
            float sc = sqrt(coat_f0_eff);
            float inv_1ms = 1.0f / (1.0f - sc);
            float k_m = mad(-(1.0f + sc), inv_1ms, 1.0f);
            float k_p = mad(1.0f + sc, inv_1ms, 1.0f);
            float3 sf = sqrt(f0);
            float3 r = saturate(mad(k_p, sf, k_m) / mad(k_m, sf, k_p));
            f0 = mad(mad(r, r, -f0), coat_w_eff, f0);
        }

        if (((flags & 0x80u) == 0u) && (wet_29 > 0.0f)) {
            float3 fw = f0_ior_water(f0);
            float w_w = ((flags & 1u) == 0u) ? wet_29 : (wet_29 * (1.0f - coat_w_eff));
            f0 = mad(fw - f0, w_w, f0);
        }

        if (((flags & 0x80u) == 0u) && (water_d > 0.0f)) {
            float3 fw = f0_ior_water(f0);
            if ((flags & 1u) != 0u) {
                f0 = mad(fw - f0, 1.0f - coat_w_eff, f0);
            } else {
                f0 = fw;
            }
        }

        rough_0 = (((flags >> 13u) & 1u) != 0u) ? r_extra : r_main;
        coat_rough_base = v10_wet;

        // 2x2 quad mask contribution (0x2dfc..0x2e24)
        uint b1 = (((flags >> 6u) & 2u) | ((flags >> 10u) & 1u)) ^ 1u;
        q_bits = b1 << q_shift;
        q_flag = ((gbuf_6c0_y & 3u) == 1u) ? 1u : 0u;
    }

    // Native Wave32 2x2 Morton quad OR (replaces Wave64 LDS + 2 barriers)
    q_flag |= QuadReadAcrossX(q_flag);
    q_flag |= QuadReadAcrossY(q_flag);
    q_bits |= QuadReadAcrossX(q_bits);
    q_bits |= QuadReadAcrossY(q_bits);

    if ((q_shift == 0u) && (q_flag != 0u)) {
        RWTexture2D<uint4> out_quad = ResourceDescriptorHeap[table_slot(table1, 0x020u)];
        out_quad[px >> 1u] = uint4(q_bits, q_bits, q_bits, q_bits);
    }

    if (is_inactive) {
        return;
    }

    // Select specular lobe normal and roughness (0x2eb4..0x2fa0)
    float3 n_spec = n_geom;
    float r_sel = rough_0;
    if (lobe_sel == 1u) {
        r_sel = rough_1;
    } else if (lobe_sel == 2u) {
        n_spec = n_base;
        r_sel = rough_2;
    } else if (lobe_sel == 3u) {
        n_spec = n_coat;
        r_sel = rough_3;
    }

    float r_out_w = saturate(rough_add + r_sel);
    float v10_cls = r_out_w;
    if ((lobe_sel == 3u) && (coat_rough_base < 0.5f)) {
        v10_cls = saturate(asfloat(0x3f68ba2eu) * (asfloat(0x3dcccccd) + r_out_w));
    }

    float4 cb_2e0 = asfloat(cb_1580.load4(0x2e0u));
    float v17_cls = (surf_type == 2u)
        ? saturate(mad(cb_2e0.z, v10_cls, cb_2e0.w))
        : saturate(mad(cb_2e0.x, v10_cls, cb_2e0.y));
    float4 p4 = (lobe_sel == 3u)
        ? asfloat(cb_1580.load4(0x0c0u))
        : asfloat(cb_1580.load4(0x130u));

    // Specular RT classification (0x2ff4..0x3bd0) — single frustum/dither evaluation site
    bool use_rt_spec = true;
    bool need_dither = false;
    if (cb_1580.load1(0x1fcu) != 0u) {
        if ((flags & 0x400u) != 0u) {
            use_rt_spec = false;
        } else if (((flags & 0x80u) != 0u) || (lobe_sel == 1u)) {
            use_rt_spec = true;
        } else if (cb_1580.load1(0x2b8u) == 0u) {
            need_dither = true;
        } else {
            bool force_rt = (surf_type == 3u) || ((surf_type == 4u) && (((flags >> 4u) & 1u) != 0u) && (v10_cls > 0.0f));
            if (force_rt) {
                use_rt_spec = true;
            } else if (bm_hit) {
                Texture2D<uint4> tex_fe0 = ResourceDescriptorHeap[table_slot(table0, 0xfe0u)];
                uint2 bm_coord = uint2(min(bmask_dim.x - 1u, px.x), min(bmask_dim.y - 1u, px.y >> 4u));
                if ((tex_fe0.Load(int3(bm_coord, 0)).x & row_bit) == 0u) {
                    use_rt_spec = true;
                } else {
                    need_dither = true;
                }
            } else {
                need_dither = true;
            }
        }
    }
    if (need_dither) {
        use_rt_spec = test_spec_frustum_and_dither(
            surf_type, px_center, view_dir_unnorm, depth, depth_ab,
            raw_300, cb_1580, frame_seed, V, n_spec, v10_cls, v17_cls, p4, gbuf_flag_bit3);
    }

    // Anisotropic bent specular normal (0x3bd4..0x3c8c)
    bool is_aniso_lobe0 = (lobe_sel == 0u) && (((flags >> 2u) & 1u) != 0u);
    if (use_rt_spec && is_aniso_lobe0) {
        float3 aniso_dir = (aniso_val < 0.0f) ? tangent : bitangent;
        float r2 = r_out_w * r_out_w;
        float w_bend = lmul(saturate(5.0f * (r2 * r2)), abs(aniso_val));
        float3 bent = cross_exact(cross_exact(aniso_dir, V), aniso_dir);
        n_spec = mad(w_bend, bent - n_spec, n_spec);
        float rsq_ns = rsqrt(mad(n_spec.z, n_spec.z, mad(n_spec.x, n_spec.x, n_spec.y * n_spec.y)));
        n_spec = lmul3(rsq_ns, n_spec);
    }

    // Store outSpecNR (table 1 +0x060)
    out_spec_nr[px] = float4(encode_oct12(n_spec), r_out_w);

    // Store outDiffNR (table 1 +0x0a0): oct12 diffuse normal + packed (rough_0 [0..127] | bit7_eye)
    uint rough_packed = uint(127.0f * rough_0) | (flags & 0x80u);
    out_diff_nr[px] = float4(encode_oct12(n_diff_b), asfloat(0x3b808081u) * float(rough_packed));

    // Pack and store outMatFlags (table 1 +0x0c0)
    uint out_f = (lobe_sel << 4u) | (has_second_lobe ? 8u : 0u);
    if (use_rt_spec) {
        out_f |= 4u;
    } else {
        uint m_code = (root_s6 != 1u) ? mat_id : 30u;
        if (!is_aniso_lobe0) {
            m_code = 0u;
        }
        uint sub = ((m_code == 30u) || (m_code == 2u)) ? 2u : ((m_code == 13u) ? 3u : 1u);
        out_f |= sub;
        float max_f0 = max(max(f0.x, f0.y), f0.z);
        float f0_sat = saturate(asfloat(0x402cf915u) * (max_f0 + asfloat(0xbda3d70au)));
        if ((f0_sat == 1.0f) && (v10_cls < asfloat(0x3d4ccccdu)) && ((lobe_sel - 1u) > 1u)) {
            out_f |= 0x80u;
        }
    }
    out_mat_flags[px] = uint4(out_f, out_f, out_f, out_f);
}
