// xiaohu-dxc: -Gis
// Optimized SM 6.6 pixel shader replacement candidate for 43e24028d4a1faef
// World/material 5-RT G-buffer PS (paired with mesh b7a81f5b96f4ca93).
// Exact ABI & bit-exact semantics (-O3 -Gis); compiled for 1M and 2M view heaps.
#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[5]; };
ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
SamplerComparisonState s0 : register(s0, space0);
SamplerState           s1 : register(s1, space0);

struct PSIn {
    float4 pos  : SV_Position;
    float4 col1 : COLOR1;
    float2 tc0  : TEXCOORD0;
    float  tc9  : TEXCOORD9;
    float3 tc1  : TEXCOORD1;
    float4 tc4  : TEXCOORD4;
    float3 tc3  : TEXCOORD3;
    float4 tc10 : TEXCOORD10;
};

struct PSOut {
    float4 rt0 : SV_Target0;
    float4 rt1 : SV_Target1;
    float4 rt2 : SV_Target2;
    float4 rt3 : SV_Target3;
    float2 rt4 : SV_Target4;
};

// Exact GCN v_mul_legacy_f32 (two-sided): 0/denorm * anything = +0.0f.
static float lmul(float a, float b) {
    return select(min(abs(a), abs(b)) < asfloat(0x00800000u), 0.0f, a * b);
}

// Exact one-sided legacy_mul when only `checked` has an exponent-zero test in baseline.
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

// Exact GCN v_class_f32(r, 0x204) ? abs(r) : r (turns -Inf into +Inf, leaves all other values exact).
static float rcp_posinf(float x) {
    float r = 1.0f / x;
    uint ur = asuint(r);
    bool is_inf = (ur & 0x7fffffffu) == 0x7f800000u;
    return select(is_inf, asfloat(ur & 0x7fffffffu), r);
}

// Exact console f16 round-trip: finite >65504 clamps to +/-65504 (0x7bff), +/-Inf stays +/-Inf, NaN stays NaN.
static float quant_f16(float x) {
    uint a = asuint(x) & 0x7fffffffu;
    float xc = select(a < 0x7f800000u, clamp(x, -65504.0f, 65504.0f), x);
    return f16tof32(f32tof16(xc));
}

// Exact GCN v_sin_f32 / v_cos_f32 argument reduction (turns).
static float reduce_turns(float scale, float x) {
    float t = trunc(scale * x);
    float rem = mad(scale, x, -t);
    float r = rem - round(rem);
    return select(rem == 0.0f, rem, r);
}

static float sin_turns_r(float r) {
    float s = sin(r * asfloat(0x40c90fdbu));
    return select(abs(r) == 0.5f, 0.0f, s);
}

static float cos_turns_r(float r) {
    float c = cos(r * asfloat(0x40c90fdbu));
    return select(abs(r) == 0.25f, 0.0f, c);
}

static float srgb_to_lin(float c) {
    if (asfloat(0x3d25aee6u) < c) {
        return exp2(asfloat(0x4019999au) * log2(asfloat(0x3f72a76fu) * (c + asfloat(0x3d6147aeu))));
    }
    return asfloat(0x3d9e8391u) * c;
}

static float sanitize_export(float v) {
    uint u = asuint(v);
    uint a = u & 0x7fffffffu;
    float inf_clamped = asfloat((u & 0x80000000u) | 0x477fe000u);
    float r = select(a == 0x7f800000u, inf_clamped, v);
    return select(a > 0x7f800000u, 0.0f, r);
}

static uint shift_add(uint off, uint sh) {
    return max(off + sh, off);
}

static uint table_entry(uint table_base, uint byte_off) {
    return table_lists.Load(((table_base + byte_off) >> 5u) << 2u);
}

static ByteAddressBuffer open_raw(uint e, out uint base_shift) {
    bool in_heap = (e >> 31u) != 0u;
    uint slot = XIAOHU_ONE_SLOT(select(in_heap, HEAP_VIEW_SLOT, min(e, NULL_SLOT)));
    uint sh_slot = select(in_heap, 0u, min(e, 2097151u));
    uint sh = view_shifts.Load(sh_slot << 2u);
    uint heap_off = (e << 4u) | ((e >> 26u) & 12u);
    base_shift = select(in_heap, heap_off, sh);
    return ResourceDescriptorHeap[slot];
}

static ByteAddressBuffer open_cbv(uint e, out uint base_off) {
    bool in_heap = (e >> 31u) != 0u;
    uint slot = XIAOHU_ONE_SLOT(select(in_heap, HEAP_VIEW_SLOT, min(e, NULL_SLOT)));
    base_off = select(in_heap, e << 4u, 0u);
    return ResourceDescriptorHeap[slot];
}

static void quad_derivs(float v, out float dx, out float dy) {
    uint u = asuint(v);
    float q0 = asfloat(QuadReadLaneAt(u, 0u));
    float q1 = asfloat(QuadReadLaneAt(u, 1u));
    float q2 = asfloat(QuadReadLaneAt(u, 2u));
    dx = q1 - q0;
    dy = q2 - q0;
}

static float mad_unfused_exact(float x) {
    return ((x * 0.5f) + 0.5f) * -2.0f + 1.0f;
}

PSOut main(PSIn inp) {
    PSOut outv = (PSOut)0;

    uint row = XIAOHU_HOST_ZERO(ud[4].y);
    uint4 ud2 = ud[2u + row];
    uint4 ud3 = ud[3u + row];
    uint t0_base = ud2.x;
    uint t1_base = ud2.y;
    uint t2_base = ud2.z;
    uint mat_off = ud3.z;

    // 1. Load material texture IDs (coalesced Load2 + Load3 from table0+2752)
    uint sh_mat;
    ByteAddressBuffer buf_mat = open_raw(table_entry(t0_base, 2752u), sh_mat);
    uint2 tex_id01;
    uint3 tex_id35;
    [branch] if (mat_off <= 0xFFFFFFEBu) {
        uint mo = min(mat_off, 0xFFFFFFEBu);
        tex_id01 = buf_mat.Load2(min(shift_add(mo +  0u, sh_mat), 0x7fffffc0u)); // +0, +4
        tex_id35 = buf_mat.Load3(min(shift_add(mo + 12u, sh_mat), 0x7fffffc0u)); // +12, +16, +20
    } else {
        tex_id01.x = buf_mat.Load(min(shift_add(mat_off +  0u, sh_mat), 0x7fffffc0u));
        tex_id01.y = buf_mat.Load(min(shift_add(mat_off +  4u, sh_mat), 0x7fffffc0u));
        tex_id35.x = buf_mat.Load(min(shift_add(mat_off + 12u, sh_mat), 0x7fffffc0u));
        tex_id35.y = buf_mat.Load(min(shift_add(mat_off + 16u, sh_mat), 0x7fffffc0u));
        tex_id35.z = buf_mat.Load(min(shift_add(mat_off + 20u, sh_mat), 0x7fffffc0u));
    }

    // 2. Load view/ray matrix & jitter (13 scalar loads -> 3 Load4 + 1 Load from table1+96)
    uint sh_t1_96;
    ByteAddressBuffer buf_t1_96 = open_raw(table_entry(t1_base, 96u), sh_t1_96);
    float4 v96_16 = asfloat(buf_t1_96.Load4(min(shift_add(16u, sh_t1_96), 0x7fffffc0u))); // 16,20,24,28
    float4 v96_32 = asfloat(buf_t1_96.Load4(min(shift_add(32u, sh_t1_96), 0x7fffffc0u))); // 32,36,40,44
    float  v96_48 = asfloat(buf_t1_96.Load (min(shift_add(48u, sh_t1_96), 0x7fffffc0u))); // 48
    float4 v96_68 = asfloat(buf_t1_96.Load4(min(shift_add(68u, sh_t1_96), 0x7fffffc0u))); // 68,72,76,80

    // 3. Load table0+1600 header (offsets 532, 536) + table2+0 (offset 144) + table1+160 (offset 192)
    uint sh_t1600;
    ByteAddressBuffer buf_t1600 = open_raw(table_entry(t0_base, 1600u), sh_t1600);
    uint2 t1600_532 = buf_t1600.Load2(min(shift_add(532u, sh_t1600), 0x7fffffc0u));
    uint  wet_flags = t1600_532.x;
    float wet_scale = asfloat(t1600_532.y);

    uint cb2_off;
    ByteAddressBuffer buf_cb2 = open_cbv(table_entry(t2_base, 0u), cb2_off);
    float2 c144_zw = asfloat(buf_cb2.Load2(min(cb2_off + 152u, 0x7fffffc0u)));

    uint cb_cam_off;
    ByteAddressBuffer buf_cam = open_cbv(table_entry(t1_base, 160u), cb_cam_off);
    float3 cam_orig = asfloat(buf_cam.Load3(min(cb_cam_off + 192u, 0x7fffffc0u)));

    // 4. Native f16 TBN quantization & bitangent reconstruction (replaces 7 x 28-inst software f32->f16)
    float t4x = quant_f16(inp.tc4.x);
    float t4y = quant_f16(inp.tc4.y);
    float t4z = quant_f16(inp.tc4.z);
    float t4w = quant_f16(inp.tc4.w);
    float t1x = quant_f16(inp.tc1.x);
    float t1y = quant_f16(inp.tc1.y);
    float t1z = quant_f16(inp.tc1.z);

    float bx_raw = mad(t1z, t4y, -mad(t1y, t4z, 0.0f));
    float by_raw = mad(t1x, t4z, -mad(t1z, t4x, 0.0f));
    float bz_raw = mad(t1y, t4x, -mad(t1x, t4y, 0.0f));
    float bx = mad(bx_raw, t4w, 0.0f);
    float by = mad(by_raw, t4w, 0.0f);
    float bz = mad(bz_raw, t4w, 0.0f);

    // Reconstruct pixel view-space position from SV_Position
    float ndc_y = mad(-(inp.pos.y + inp.pos.y), v96_68.w, 1.0f);
    float ndc_x = mad(inp.pos.x + inp.pos.x, v96_68.z, -1.0f);
    float ray_x = mad(v96_16.x, ndc_x, mad(ndc_y, v96_16.y, v96_16.z));
    float ray_y = mad(v96_16.w, ndc_x, mad(ndc_y, v96_32.x, v96_32.y));
    float ray_z = mad(v96_32.z, ndc_x, mad(ndc_y, v96_32.w, v96_48));
    float3 vp_cam = float3(lmul(ray_x, inp.pos.w), lmul(ray_y, inp.pos.w), lmul(ray_z, inp.pos.w));
    float3 rel_pos = inp.tc3 - cam_orig;

    // 5. Roof / rain occlusion shadow map lookup (wetness mask)
    uint t1600_504 = buf_t1600.Load(min(shift_add(504u, sh_t1600), 0x7fffffc0u));
    float rain_occ;
    [branch]
    if ((wet_flags & 1u) != 0u) {
        float4 r_p0 = asfloat(buf_t1600.Load4(min(shift_add(172u, sh_t1600), 0x7fffffc0u))); // 172,176,180,184
        float2 r_p1 = asfloat(buf_t1600.Load2(min(shift_add(188u, sh_t1600), 0x7fffffc0u))); // 188,192
        uint2  r_h  = buf_t1600.Load2(min(shift_add(468u, sh_t1600), 0x7fffffc0u));          // 468,472

        float ru = mad(r_p0.x, rel_pos.x, r_p0.w);
        float rv = mad(r_p0.y, rel_pos.y, r_p1.x);
        float rz = saturate(mad(r_p0.z, rel_pos.z, r_p1.y));

        uint rtex_slot = XIAOHU_ONE_SLOT(min(table_entry(t0_base, 5184u), NULL_SLOT));
        Texture2D<float4> rtex = ResourceDescriptorHeap[rtex_slot];
        float r_depth = rtex.Sample(s1, float2(ru, rv)).x;

        float h_lo = f16tof32(r_h.y);
        float h_hi = f16tof32(r_h.y >> 16u);
        float r_rng0 = mad(h_lo, 1.0f, -h_hi);
        float h_a = f16tof32(r_h.x);
        float h_b = f16tof32(t1600_504);
        float r_rng1 = mad(h_a, 1.0f, -h_b);

        float inv_rng0 = rcp_posinf(r_rng0);
        float inv_rng1 = rcp_posinf(r_rng1);

        float dz_occ = saturate(lmul(inv_rng0, mad(rz - r_depth, 1.0f, -h_hi)));
        float exp_arg = mad(asfloat(0xbfb8aa3bu) * dz_occ, f16tof32(r_h.x >> 16u), 0.0f);
        rain_occ = saturate(lmul(inv_rng1, mad(exp2(exp_arg), 1.0f, -h_b)));
    } else {
        float4 r_s0 = asfloat(buf_t1600.Load4(min(shift_add(148u, sh_t1600), 0x7fffffc0u))); // 148,152,156,160
        float2 r_s1 = asfloat(buf_t1600.Load2(min(shift_add(164u, sh_t1600), 0x7fffffc0u))); // 164,168

        float su = mad(r_s0.x, rel_pos.x, r_s0.w);
        float sv = mad(r_s0.y, rel_pos.y, r_s1.x);
        float sz = saturate(mad(r_s0.z, rel_pos.z, r_s1.y));

        uint stex_slot = XIAOHU_ONE_SLOT(min(table_entry(t0_base, 5216u), NULL_SLOT));
        Texture2D<float4> stex = ResourceDescriptorHeap[stex_slot];
        rain_occ = stex.SampleCmpLevelZero(s0, float2(su, sv), sz);
    }

    // 6. Material CBV loads & base texture samples (albedo, normal, mask)
    float  c96_w   = asfloat(buf_cb2.Load (min(cb2_off + 108u, 0x7fffffc0u)));
    float3 c176_yzw = asfloat(buf_cb2.Load3(min(cb2_off + 180u, 0x7fffffc0u)));
    float4 c192    = asfloat(buf_cb2.Load4(min(cb2_off + 192u, 0x7fffffc0u)));
    float4 c16     = asfloat(buf_cb2.Load4(min(cb2_off +  16u, 0x7fffffc0u)));
    float3 c32_xyz = asfloat(buf_cb2.Load3(min(cb2_off +  32u, 0x7fffffc0u)));
    float3 c208_xyz = asfloat(buf_cb2.Load3(min(cb2_off + 208u, 0x7fffffc0u)));

    SamplerState smp67 = SamplerDescriptorHeap[67u];
    SamplerState smp82 = SamplerDescriptorHeap[82u];
    SamplerState smp75 = SamplerDescriptorHeap[75u];
    SamplerState smp66 = SamplerDescriptorHeap[66u];

    Texture2D<float4> tex_mask = ResourceDescriptorHeap[XIAOHU_ONE_SLOT(min(tex_id01.y & 0x07ffffffu, TITLE_LIMIT))];
    float4 mask_s = tex_mask.Sample(smp67, inp.tc0);

    Texture2D<float4> tex_mr = ResourceDescriptorHeap[XIAOHU_ONE_SLOT(min(tex_id35.y & 0x07ffffffu, TITLE_LIMIT))];
    float2 mr_rg = tex_mr.Sample(smp67, inp.tc0).xy;

    Texture2D<float4> tex_alb = ResourceDescriptorHeap[XIAOHU_ONE_SLOT(min(tex_id01.x & 0x07ffffffu, TITLE_LIMIT))];
    float3 alb_s = tex_alb.Sample(smp82, inp.tc0).xyz;

    // Normalize T, B, N (exact baseline f16-roundtripped values)
    float t_inv = rsqrt(mad(t4z, t4z, mad(t4x, t4x, mad(t4y, t4y, 0.0f))));
    float b_inv = rsqrt(mad(bz, bz, mad(bx, bx, by * by)));
    float n_inv = rsqrt(mad(t1z, t1z, mad(t1x, t1x, mad(t1y, t1y, 0.0f))));

    float3 T_n = float3(mad(t_inv, t4x, 0.0f), mad(t_inv, t4y, 0.0f), mad(t_inv, t4z, 0.0f));
    float3 B_n = float3(lmul(b_inv, bx), lmul(b_inv, by), lmul(b_inv, bz));
    float3 N_n = float3(mad(n_inv, t1x, 0.0f), mad(n_inv, t1y, 0.0f), mad(n_inv, t1z, 0.0f));

    float inv_mask_a = 1.0f - mask_s.w;
    float mask_16 = 16.0f * mask_s.y;
    float blend_sat = saturate(inv_mask_a - c144_zw.x);
    float mask_prod = lmul(c144_zw.x, inv_mask_a);
    float inv_blend = mad(-inv_mask_a, c144_zw.x, 1.0f);
    float sat_val = saturate(c32_xyz.z + blend_sat);

    // 7. Optional UV rotation + detail texture array lookup
    float2 det_uv = inp.tc0;
    [branch]
    if (asuint(c192.w) != 0u) {
        float rr = reduce_turns(asfloat(0x3b360b60u), c192.w);
        float sr = sin_turns_r(rr);
        float cr = cos_turns_r(rr);
        det_uv.x = mad(cr, inp.tc0.x, -lmul(sr, inp.tc0.y));
        det_uv.y = mad(cr, inp.tc0.y,  lmul(sr, inp.tc0.x));
    }

    float det_nx = 0.0f;
    float det_ny = 0.0f;
    float det_h = 0.5f;
    [branch]
    if (!((24.0f == c176_yzw.y) && (24.0f == c176_yzw.z))) {
        float det_w = mad(select(c192.x < 0.0f, 0.0f, 1.0f), c192.x - mask_s.x, mask_s.x);
        float det_u = lmul(lmul(c176_yzw.y, inp.tc9), det_uv.x);
        float det_v = lmul(lmul(c176_yzw.z, inp.tc9), det_uv.y);

        float slice_raw = c192.y;
        [branch]
        if (!(c192.y >= 0.0f)) {
            uint3 lut_p = buf_cb2.Load3(min(cb2_off + 240u, 0x7fffffc0u));
            uint sh_bit = ((uint)mask_16 << 1u) & 31u;
            uint idx = ((lut_p.x >> sh_bit) & 3u)
                     | (((lut_p.y >> sh_bit) & 3u) << 2u)
                     | (((lut_p.z >> sh_bit) & 3u) << 4u);
            slice_raw = (float)(idx & 255u);
        }
        float slice_idx = round(trunc(slice_raw));

        Texture2DArray<float4> tex_det = ResourceDescriptorHeap[XIAOHU_ONE_SLOT(min(tex_id35.x & 0x07ffffffu, TITLE_LIMIT))];
        float3 det_s;
        [branch]
        if (c192.z != 0.0f) {
            float du_x, du_y, dv_x, dv_y;
            quad_derivs(det_u, du_x, du_y);
            quad_derivs(det_v, dv_x, dv_y);

            Texture2DArray<float4> tex_noise = ResourceDescriptorHeap[XIAOHU_ONE_SLOT(min(table_entry(t0_base, 5056u), NULL_SLOT))];
            float noise_v = tex_noise.SampleLevel(smp66, float3(asfloat(0x3ca3d70au) * det_u, asfloat(0x3ca3d70au) * det_v, 0.0f), 0.0f).x;
            float n8 = 8.0f * noise_v;
            float nf = frac(n8);
            nf = select(nf >= 1.0f, asfloat(0x3f7fffffu), nf);
            float ni = floor(n8);
            float off0 = sin_turns_r(reduce_turns(asfloat(0x3ef47644u), ni));
            float off1 = sin_turns_r(reduce_turns(asfloat(0x3ef47644u), ni + 1.0f));

            float3 s0_d = tex_det.SampleGrad(smp75, float3(off0 + det_u, off0 + det_v, slice_idx), float2(du_x, dv_x), float2(du_y, dv_y)).xyz;
            float3 s1_d = tex_det.SampleGrad(smp75, float3(off1 + det_u, off1 + det_v, slice_idx), float2(du_x, dv_x), float2(du_y, dv_y)).xyz;

            float sum0 = (s0_d.x + s0_d.z) + s0_d.y;
            float diff_sum = ((sum0 - s1_d.z) - s1_d.x) - s1_d.y;
            float blend_t = saturate(mad(asfloat(0xbdcccccdu), diff_sum, nf));
            det_s = float3(
                mad(s1_d.x - s0_d.x, blend_t, s0_d.x),
                mad(s1_d.y - s0_d.y, blend_t, s0_d.y),
                mad(s1_d.z - s0_d.z, blend_t, s0_d.z)
            );
        } else {
            det_s = tex_det.Sample(smp75, float3(det_u, det_v, slice_idx)).xyz;
        }

        float dnx = lmul(det_w, lmul(c176_yzw.x, mad(det_s.x, 2.0f, -1.0f)));
        float dny = lmul(det_w, lmul(c176_yzw.x, mad(det_s.y, 2.0f, -1.0f)));
        det_h = mad(det_s.z - 0.5f, det_w, 0.5f);
        det_nx = mad_unfused_exact(dnx);
        det_ny = mad_unfused_exact(dny);
    }

    // 8. Base normal map & detail-normal RNM/blend
    Texture2D<float4> tex_nm = ResourceDescriptorHeap[XIAOHU_ONE_SLOT(min(tex_id35.z & 0x07ffffffu, TITLE_LIMIT))];
    float2 nm_rg = tex_nm.Sample(smp75, inp.tc0).xy;

    float3 c160_xyz = asfloat(buf_cb2.Load3(min(cb2_off + 160u, 0x7fffffc0u)));
    float  c224_w   = asfloat(buf_cb2.Load (min(cb2_off + 236u, 0x7fffffc0u)));

    float two_z = mask_s.z + mask_s.z;
    float s_a = saturate((0.5f - mask_prod) * 2.0f);
    float two_1mz = (1.0f - mask_s.z) * 2.0f;
    float one_m_dh = 1.0f - det_h;
    float h_hi_t = mad(-two_1mz, one_m_dh, mad(-two_z, det_h, 1.0f));
    float h_lo_t = mad(two_z, det_h, -mask_s.z);
    float h_delta = mad(h_hi_t, select(0.5f > mask_s.z, 0.0f, 1.0f), h_lo_t);
    float h_scaled = lmul(c224_w, h_delta);

    float s_b = saturate(inv_blend + inv_blend);
    float s_b_smooth = mad(c144_zw.y, mad(s_b * s_b, mad(s_b, -2.0f, 3.0f), -inv_blend), inv_blend);
    float s_a_smooth = lmul_1((s_a * s_a) * mad(s_a, -2.0f, 3.0f), c144_zw.y);

    float rough_det = saturate(mad(0.5f * saturate(mad(det_h, 2.0f, -1.0f)), c208_xyz.z,
                      mad(c208_xyz.y, saturate((det_h * -2.0f) + 1.0f), mr_rg.y)));
    float alb_det_k = mad(mad(saturate(det_h), 2.0f, -1.0f), c208_xyz.x, 1.0f);

    float nm_x = mad(nm_rg.x, 2.0f, -1.0f);
    float nm_y = mad(nm_rg.y, 2.0f, -1.0f);
    float dot_det = mad(nm_x, det_nx, mad(nm_y, det_ny, 2.0f)) * 0.5f;
    float bn_y = mad(dot_det, nm_y, -det_ny);
    float bn_x = mad(dot_det, nm_x, -det_nx);
    float bn_z = sqrt(max(asfloat(0x38d1b717u), mad(-bn_x, bn_x, mad(-bn_y, bn_y, 1.0f))));

    bool c96_ne1 = (c96_w < 1.0f) || (c96_w > 1.0f);
    float tn_y = select(c96_ne1, lmul(c96_w, bn_y), bn_y);
    float tn_x = select(c96_ne1, lmul(c96_w, bn_x), bn_x);

    float3 wn_raw;
    wn_raw.y = mad(T_n.y, tn_x, mad(B_n.y, tn_y, lmul(N_n.y, bn_z)));
    wn_raw.x = mad(T_n.x, tn_x, mad(B_n.x, tn_y, lmul(N_n.x, bn_z)));
    wn_raw.z = mad(T_n.z, tn_x, mad(B_n.z, tn_y, lmul(N_n.z, bn_z)));
    float wn_inv = rsqrt(mad(wn_raw.z, wn_raw.z, mad(wn_raw.x, wn_raw.x, wn_raw.y * wn_raw.y)));
    float3 wn = float3(lmul(wn_raw.x, wn_inv), lmul(wn_raw.y, wn_inv), lmul(wn_raw.z, wn_inv));

    float3 alb_det = float3(lmul(alb_det_k, alb_s.x), lmul(alb_det_k, alb_s.y), lmul(alb_det_k, alb_s.z));
    float3 c160_lin = float3(srgb_to_lin(c160_xyz.x), srgb_to_lin(c160_xyz.y), srgb_to_lin(c160_xyz.z));

    // 9. Wetness / porosity / puddle & view-space lighting parameters
    uint sh_t1760;
    ByteAddressBuffer buf_t1760 = open_raw(table_entry(t0_base, 1760u), sh_t1760);
    float4 t1760_304 = asfloat(buf_t1760.Load4(min(shift_add(304u, sh_t1760), 0x7fffffc0u))); // 304,308,312,316
    float2 t1760_320 = asfloat(buf_t1760.Load2(min(shift_add(320u, sh_t1760), 0x7fffffc0u))); // 320,324

    float t1600_232 = asfloat(buf_t1600.Load(min(shift_add(232u, sh_t1600), 0x7fffffc0u)));
    uint  t1600_548 = buf_t1600.Load(min(shift_add(548u, sh_t1600), 0x7fffffc0u));

    uint sh_t1_32;
    ByteAddressBuffer buf_t1_32 = open_raw(table_entry(t1_base, 32u), sh_t1_32);
    float t1_32_0  = asfloat(buf_t1_32.Load(min(shift_add( 0u, sh_t1_32), 0x7fffffc0u)));
    uint  t1_32_12 = buf_t1_32.Load(min(shift_add(12u, sh_t1_32), 0x7fffffc0u));
    uint  t1_32_20 = buf_t1_32.Load(min(shift_add(20u, sh_t1_32), 0x7fffffc0u));

    float c0_w = asfloat(buf_cb2.Load(min(cb2_off + 12u, 0x7fffffc0u)));

    float2 wet_uv = float2(mad(wet_scale, vp_cam.x - cam_orig.x, 0.5f), mad(wet_scale, vp_cam.y - cam_orig.y, 0.5f));
    Texture2D<float4> tex_wet = ResourceDescriptorHeap[XIAOHU_ONE_SLOT(min(table_entry(t0_base, 3136u), NULL_SLOT))];
    float wet_tex = tex_wet.SampleLevel(smp66, wet_uv, 0.0f).x;

    float v_neg_inv = -rsqrt(mad(vp_cam.z, vp_cam.z, mad(vp_cam.x, vp_cam.x, vp_cam.y * vp_cam.y)));
    float3 neg_v = float3(lmul(vp_cam.x, v_neg_inv), lmul(vp_cam.y, v_neg_inv), lmul(vp_cam.z, v_neg_inv));

    float ndotv = mad(-wn.z, -neg_v.z, mad(wn.x, neg_v.x, -lmul(wn.y, -neg_v.y)));
    float f1 = saturate(1.0f - ndotv);
    float f2 = f1 * f1;
    float f4 = f2 * f2;
    float f8 = f4 * f4;
    float f10 = f8 * f2;
    float rough_fres = lmul_1(f10, mad(c16.w + 1.0f, rough_det, -rough_det));

    float wet_up = saturate(asfloat(0x3fc4ec4fu) * mad(-t1600_232, 1.0f, t1z));
    float wet_lo = f16tof32(t1600_548 & 0xffffu);
    float wet_hi = f16tof32(t1600_548 >> 16u);
    float wet_m = lmul(med3_gcn(wet_tex, wet_lo, wet_hi), rain_occ);
    float wet_f = lmul_1(wet_up, wet_m);
    float wet_cap = mad(asfloat(0x3f010101u), 1.0f, -f16tof32(t1600_504 >> 16u));

    float wet_u8 = asfloat(0x3b808081u) * (float)(t1_32_12 & 255u);
    bool  wet_flag11 = ((t1_32_12 >> 11u) & 1u) == 1u;
    float wet_a = select(t1_32_0 <= 0.0f, lmul(wet_f, wet_cap), 0.0f);
    float wet_b = select(wet_flag11, 0.0f, lmul_1(wet_u8, wet_cap));
    float wet_max = fmax_gcn(wet_a, wet_b);
    float wet_c = fmax_gcn(c16.y, select(wet_flag11, wet_u8, 0.0f));
    float wet_fade = saturate((-wet_max) * 10.0f + 1.0f);
    float wet_out = med3_gcn(mad(-wet_fade, wet_c, wet_max), -1.0f, 1.0f);

    // Albedo color tinting
    float3 vc_t = float3(
        mad(s_b_smooth, inp.col1.x - 1.0f, 1.0f),
        mad(s_b_smooth, inp.col1.y - 1.0f, 1.0f),
        mad(s_b_smooth, inp.col1.z - 1.0f, 1.0f)
    );
    float3 tint_rgb = float3(
        mad(c160_lin.x - vc_t.x, s_a_smooth, vc_t.x),
        mad(c160_lin.y - vc_t.y, s_a_smooth, vc_t.y),
        mad(c160_lin.z - vc_t.z, s_a_smooth, vc_t.z)
    );
    float3 col_rgb = float3(
        lmul(alb_det.x, tint_rgb.x),
        lmul(alb_det.y, tint_rgb.y),
        lmul(alb_det.z, tint_rgb.z)
    );

    // Distance-based porosity / contrast curve (1 fdiv instead of 2!)
    float dist_s = saturate(lmul(rcp_posinf(t1760_304.w - t1760_304.z), inp.pos.w - t1760_304.z));
    float curve_k = 1.0f - sqrt(abs(t1760_320.x));
    if (t1760_320.x > 0.0f) {
        curve_k = 1.0f / curve_k;
    }
    float d_k = lmul(t1760_320.y - dist_s, curve_k);
    bool  gt_c = t1760_320.y > dist_s;
    float den_t = d_k + dist_s;
    float den_f = (asfloat(0x3f800008u) - dist_s) - d_k;
    float inv_den = 1.0f / select(gt_c, den_t, den_f);
    float curve_res = select(
        gt_c,
        lmul(lmul_1(dist_s, t1760_320.y), inv_den),
        mad(lmul(1.0f - t1760_320.y, dist_s - 1.0f), inv_den, 1.0f)
    );
    float curve_sat = saturate(curve_res);

    float ndotv_geo = mad(t1z, neg_v.z, mad(t1x, neg_v.x, mad(t1y, neg_v.y, 0.0f)));
    float ndotv_cl = max(asfloat(0x3e31ceafu), ndotv_geo);
    float por_val = lmul(mad(t1760_304.y - t1760_304.x, curve_sat, t1760_304.x),
                         c16.x + lmul(c0_w, (mask_s.z + asfloat(0xbefcfcfdu)) + h_scaled));

    // IGN dither
    uint frame_seed = buf_t1760.Load(min(shift_add(1520u, sh_t1760), 0x7fffffc0u));
    float fseed = (float)((frame_seed + 19u) & 63u);
    float ign_f1 = frac(mad(asfloat(0x3d897143u), mad(asfloat(0x40b2d2d8u), fseed, inp.pos.x),
                            asfloat(0x3bbf4590u) * mad(asfloat(0x40b2d2d8u), fseed, inp.pos.y)));
    ign_f1 = select(ign_f1 >= 1.0f, asfloat(0x3f7fffffu), ign_f1);
    float ign_f2 = frac(asfloat(0x4253ee82u) * ign_f1);
    ign_f2 = select(ign_f2 >= 1.0f, asfloat(0x3f7fffffu), ign_f2);

    // Quad material classification (provably always enters %1975 since QuadOp(0) == 0)
    uint mat_b = select(0.5f < mask_s.w, (uint)c32_xyz.x, 0u);
    float q_sat = sat_val + asfloat(QuadReadAcrossX(asuint(sat_val)));
    q_sat = q_sat + asfloat(QuadReadAcrossY(asuint(q_sat)));
    bool quad_has_sat = (0.0f < q_sat);
    uint q_mb_x = mat_b + QuadReadAcrossX(mat_b);
    uint q_mb_y = QuadReadAcrossY(q_mb_x);
    bool quad_has_mb = (q_mb_x != (0u - q_mb_y));

    // 10. Optional specular anti-aliasing via quad normal derivatives
    float c128_y = asfloat(buf_cb2.Load(min(cb2_off + 132u, 0x7fffffc0u)));
    float rough_final = rough_fres + rough_det;
    [branch]
    if (!(c128_y <= 0.0f)) {
        float3 dnx, dny;
        quad_derivs(wn.x, dnx.x, dny.x);
        quad_derivs(wn.y, dnx.y, dny.y);
        quad_derivs(wn.z, dnx.z, dny.z);
        float dn_var = mad(dny.z, dny.z, mad(dny.x, dny.x, dny.y * dny.y))
                     + mad(dnx.z, dnx.z, mad(dnx.x, dnx.x, dnx.y * dnx.y));
        float spec_aa_k = asfloat(buf_t1760.Load(min(shift_add(1568u, sh_t1760), 0x7fffffc0u)));
        float var_s = lmul(lmul(c128_y * asfloat(0x3e22f983u), dn_var), spec_aa_k + 1.0f);
        rough_final = saturate(sqrt(min(asfloat(0x3e3851ecu), var_s)) + rough_final);
    }

    // 11. 24-bit Oct12 normal encoding (3x8-bit UNORM)
    float l1 = (abs(wn.y) + abs(wn.x)) + abs(wn.z);
    float inv_l1 = 1.0f / l1;
    float ox_n = lmul(wn.x, inv_l1);
    float oy_n = lmul(wn.y, inv_l1);
    float oz_neg = saturate(lmul(wn.z, -inv_l1));
    float fx = select(0.0f <= ox_n, oz_neg, -oz_neg);
    float fy = select(0.0f <= oy_n, oz_neg, -oz_neg);
    uint qx = (uint)mad(2047.5f, mad(wn.x, inv_l1, fx), 2047.5f);
    uint qy = (uint)mad(2047.5f, mad(wn.y, inv_l1, fy), 2047.5f);
    uint oct24 = (qy << 12u) | qx;
    float3 oct_rgb = float3(
        asfloat(0x3b808081u) * (float)(oct24 & 255u),
        asfloat(0x3b808081u) * (float)((oct24 >> 8u) & 255u),
        asfloat(0x3b808081u) * (float)((oct24 >> 16u) & 255u)
    );

    // Material ID & aux channel packing
    uint  mat_id = select(quad_has_sat, 5u, 0u);
    float mat_aux = select(quad_has_sat, sat_val, 0.0f);
    if (quad_has_mb) {
        if (quad_has_sat) {
            uint q_s = (uint)(15.0f * saturate(mad(asfloat(0x3e088889u), ign_f2, sat_val + asfloat(0xbd888889u))));
            mat_aux = asfloat(0x3b808081u) * (float)(((q_s << 4u) | mat_b) & 255u);
            mat_id = 27u;
        } else {
            mat_aux = asfloat(0x3b808081u) * (float)mat_b;
            mat_id = 26u;
        }
    }
    float out_mat_aux = select(mat_id != 0u, mat_aux, 0.5f);
    float out_mat_id = asfloat(0x3b808081u) * (float)(mat_id & 255u);

    // 12. Diffuse/specular split, F0, cavity/porosity, and motion vectors
    float2 t1760_1728 = asfloat(buf_t1760.Load2(min(shift_add(1728u, sh_t1760), 0x7fffffc0u)));
    float col_max = fmax_gcn(fmax_gcn(col_rgb.x, col_rgb.y), col_rgb.z);
    float f0_bias = saturate(mad(c32_xyz.y, asfloat(0x3d23d70au), asfloat(0x3d23d70au)));
    float spec_t = saturate(lmul(rcp_posinf(t1760_1728.y - t1760_1728.x), col_max - t1760_1728.x));
    float one_m_met = saturate(1.0f - mr_rg.x);

    float3 diff_rgb = float3(
        lmul_1(one_m_met, col_rgb.x),
        lmul_1(one_m_met, col_rgb.y),
        lmul_1(one_m_met, col_rgb.z)
    );
    float spec_k = mad(-spec_t, f0_bias, 1.0f);
    float3 spec_f0 = float3(
        sqrt(1.0f - sqrt(mad(mr_rg.x, -mad(-spec_t, f0_bias, col_rgb.x), spec_k))),
        sqrt(1.0f - sqrt(mad(mr_rg.x, -mad(-spec_t, f0_bias, col_rgb.y), spec_k))),
        sqrt(1.0f - sqrt(mad(-mad(-spec_t, f0_bias, col_rgb.z), mr_rg.x, spec_k)))
    );

    float por_den = lmul(asfloat(0x40384a12u) * ndotv_cl, t1760_304.y);
    float por_raw = lmul(por_val, 1.0f / por_den);
    float por_signed = asfloat((asuint(por_raw) & 0x80000000u) | (asuint(sqrt(abs(por_raw))) & 0x7fffffffu));
    float dither_u8 = mad(ign_f2, asfloat(0x3c008081u), asfloat(0xbb808081u));
    float rt3_x = saturate(saturate(mad(por_signed, 0.5f, 0.5f)) + dither_u8);
    float rt3_y = saturate(dither_u8 + wet_out);
    float rt3_z = asfloat(0x3b808081u) * (float)(t1_32_20 & 255u);
    float rt3_w = asfloat(0x3b808081u) * (float)((t1_32_20 >> 8u) & 255u);

    float inv_prev_w = 1.0f / inp.tc10.w;
    float mv_x = (lmul(inp.tc10.x, inv_prev_w) - inp.pos.x) + (v96_68.x * 0.5f);
    float mv_y = (lmul(inp.tc10.y, inv_prev_w) - inp.pos.y) + (v96_68.y * 0.5f);

    outv.rt0 = float4(
        sanitize_export(diff_rgb.x),
        sanitize_export(diff_rgb.y),
        sanitize_export(diff_rgb.z),
        sanitize_export(out_mat_id)
    );
    outv.rt1 = float4(
        sanitize_export(1.0f - rough_final),
        sanitize_export(oct_rgb.x),
        sanitize_export(oct_rgb.y),
        sanitize_export(oct_rgb.z)
    );
    outv.rt2 = float4(
        sanitize_export(spec_f0.x),
        sanitize_export(spec_f0.y),
        sanitize_export(spec_f0.z),
        sanitize_export(out_mat_aux)
    );
    outv.rt3 = float4(
        sanitize_export(rt3_x),
        sanitize_export(rt3_y),
        sanitize_export(rt3_z),
        sanitize_export(rt3_w)
    );
    outv.rt4 = float2(mv_x, mv_y);
    return outv;
}
