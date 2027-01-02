// xiaohu-dxc: -Gis
// Bit-exact SM 6.6 early-out pixel shader for rigid (64ea0f3428db6a24) and skinned (6539386abadf88c7)
// foliage G-buffer passes (whole `OWN` and pair `OWN_PAIR` forms).
//
// Live toggle: bit 0 of `ud[4].y` (`Source::Zero`, dword 17) enables early-out (`XIAOHU_NATIVE_PC_LEAF_PIXELS_FAST`);
// `ud[4].y >> 1u` remains 0u for `XIAOHU_HOST_ZERO`.
//
// When enabled:
//  1. Pre-voxel wave early-out kills waves where every non-helper lane fails grazing alpha or has
//     `alpha_scaled == 0.0f && ign_f2 > 0.0f` (`lmul(0, x) == 0`, so voxel_vis cannot rescue it).
//  2. Post-voxel, pre-texture SM 6.6 2x2-quad early-out (`QuadReadLaneAt` OR-reduction) kills dead quads
//     before `XIAOHU_PAIR_HALVES` TBN reconstruction, `tex1` (normal, 16x AF), `tex2` (material, 16x AF),
//     TBN normalization, and SpecAA `quad_derivs(wn)`. Any quad with >= 1 live lane keeps all 4 lanes
//     active through textures and `quad_derivs(wn)` for 0-bit derivative parity.
//  3. Post-derivative per-lane discard skips Fresnel, roughness, tint, motion vectors, and oct encode
//     for dead lanes inside partially-live quads.
#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#include "list_words.hlsli"

#ifndef XIAOHU_LEAF_T1_JITTER
#error "XIAOHU_LEAF_T1_JITTER must be defined before including leaf_pixels_early.hlsli"
#endif
#ifndef XIAOHU_LEAF_T1_VIEW_CB
#error "XIAOHU_LEAF_T1_VIEW_CB must be defined before including leaf_pixels_early.hlsli"
#endif
#ifndef XIAOHU_LEAF_VOXEL_WAVE_FIRST
#error "XIAOHU_LEAF_VOXEL_WAVE_FIRST must be defined before including leaf_pixels_early.hlsli"
#endif
#ifndef XIAOHU_LEAF_BASE_GRAZING_EARLY_OUT
#error "XIAOHU_LEAF_BASE_GRAZING_EARLY_OUT must be defined before including leaf_pixels_early.hlsli"
#endif

XIAOHU_USER_DATA(ud, 5)
XIAOHU_TABLE_LISTS(table_lists)
ByteAddressBuffer view_shifts : register(t253, space1);

struct PSIn {
    float4 pos       : SV_Position;
    float4 tc0       : TEXCOORD0;
    float3 tc1       : TEXCOORD1;
    float  col3      : COLOR3;
    float3 tc11      : TEXCOORD11;
    float3 tc2       : TEXCOORD2;
    float3 tc3       : TEXCOORD3;
    float3 tc4       : TEXCOORD4;
    nointerpolation uint tc5 : TEXCOORD5;
    bool   front     : SV_IsFrontFace;
    float4 col1      : COLOR1;
    float4 tc6       : TEXCOORD6;
};

#ifdef XIAOHU_PAIR_HALVES
#include "foliage_pair.hlsli"

struct PairIn {
    float4 pos         : SV_Position;
    float4 tc0         : TEXCOORD0;
    nointerpolation float3 tc1 : TEXCOORD1;
    nointerpolation float side : TEXCOORD12;
    nointerpolation float3 tc2 : TEXCOORD2;
    nointerpolation uint plant : COLOR3;
    float3 tc4         : TEXCOORD4;
    float  col1        : COLOR1;
    float4 tc6         : TEXCOORD6;
    bool   front       : SV_IsFrontFace;
    float3 bary        : SV_Barycentrics;
};
#endif

struct PSOut {
    float4 rt0 : SV_Target0;
    float3 rt1 : SV_Target1;
    float2 rt2 : SV_Target2;
};

// Exact GCN v_mul_legacy_f32: 0/denorm * anything (incl. Inf/NaN) = +0.0f.
static float lmul(float a, float b) {
    return select(min(abs(a), abs(b)) < asfloat(0x00800000u), 0.0f, a * b);
}

// One-sided legacy_mul where `a` is proven normal (e.g. +/-1.0f).
static float lmul_n1(float a_norm, float b) {
    return select(abs(b) < asfloat(0x00800000u), 0.0f, a_norm * b);
}

// Exact signed-zero tie-break for GCN v_min_f32 (when both are +/-0, OR sign bits).
static float fmin_gcn(float a, float b) {
    uint ua = asuint(a);
    uint ub = asuint(b);
    uint o = ua | ub;
    return select((o & 0x7fffffffu) == 0u, asfloat(o), min(a, b));
}

// Exact GCN v_med3_f32(x, 0.0, hi) where hi is uitofp(0..1023) >= 0 and finite.
static float clamp_pos_gcn(float x, float hi) {
    float lo = min(x, 0.0f);
    float mx = max(x, 0.0f);
    float mn = min(mx, hi);
    float clamped = max(lo, mn);
    bool is_nan = (asuint(x) & 0x7fffffffu) > 0x7f800000u;
    return select(is_nan, min(lo, hi), clamped);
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

// Exact console FP16 RT export sanitizer: NaN -> +0.0f, +/-Inf -> +/-65504.0f.
static float sanitize_export(float v) {
    uint u = asuint(v);
    uint a = u & 0x7fffffffu;
    float inf_clamped = asfloat((u & 0x80000000u) | 0x477fe000u);
    float r = select(a == 0x7f800000u, inf_clamped, v);
    return select(a > 0x7f800000u, 0.0f, r);
}

// Exact unsigned-wrap-guarded shift add: (off + sh < sh) ? off : (off + sh) == max(off + sh, off).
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

#ifdef XIAOHU_PAIR_HALVES
PSOut main(PairIn sent) {
    PSIn inp = (PSIn)0;
    inp.pos   = sent.pos;
    inp.tc0   = sent.tc0;
    inp.col3  = pair_fade(sent.plant >> 24u);
    inp.tc4   = sent.tc4;
    inp.front = sent.front;
    inp.col1  = float4(pair_tint(sent.plant), sent.col1);
    inp.tc6   = sent.tc6;
#else
PSOut main(PSIn inp) {
#endif
    PSOut outv = (PSOut)0;

    uint live_word = ud[4].y;
    bool early_out = (live_word & 1u) != 0u;
    uint row = XIAOHU_HOST_ZERO(live_word >> 1u);
    uint4 ud2 = ud[2u + row];
    uint4 ud3 = ud[3u + row];
    uint t0_base = ud2.x;
    uint t1_base = ud2.y;
    uint t2_base = ud2.z;
    uint mat_off = ud3.z;

    // 1. Load material texture IDs (3 contiguous dwords at table0+2752, offset mat_off + 0/4/8)
    uint sh_mat;
    ByteAddressBuffer buf_mat = open_raw(table_entry(t0_base, 2752u), sh_mat);
    uint3 tex_ids;
    [branch] if (mat_off <= 0xFFFFFFF7u) {
        uint mo = min(mat_off, 0xFFFFFFF7u);
        tex_ids = buf_mat.Load3(min(shift_add(mo, sh_mat), 0x7fffffc0u));
    } else {
        tex_ids.x = buf_mat.Load(min(shift_add(mat_off + 0u, sh_mat), 0x7fffffc0u));
        tex_ids.y = buf_mat.Load(min(shift_add(mat_off + 4u, sh_mat), 0x7fffffc0u));
        tex_ids.z = buf_mat.Load(min(shift_add(mat_off + 8u, sh_mat), 0x7fffffc0u));
    }

    // 2. Sample albedo + alpha texture (Texture 0, sampler 82)
    uint tex0_slot = XIAOHU_ONE_SLOT(min(tex_ids.x & 0x07ffffffu, TITLE_LIMIT));
    Texture2D<float4> tex0 = ResourceDescriptorHeap[tex0_slot];
    SamplerState smp0 = SamplerDescriptorHeap[82u];
    float4 albedo = tex0.Sample(smp0, inp.tc0.xy);

    // 3. Load CBV table2+0 header (offsets 160, 144, and 128.yzw for alpha_scaled)
    uint cb2_off;
    ByteAddressBuffer buf_cb2 = open_cbv(table_entry(t2_base, 0u), cb2_off);
    float2 c160_xy  = asfloat(buf_cb2.Load2(min(cb2_off + 160u, 0x7fffffc0u)));
    float2 c144_zw  = asfloat(buf_cb2.Load2(min(cb2_off + 152u, 0x7fffffc0u)));
    float3 c128_yzw = asfloat(buf_cb2.Load3(min(cb2_off + 132u, 0x7fffffc0u)));

    // 4. Grazing-angle silhouette alpha test
    bool c160x_nz = (c160_xy.x < 0.0f) || (c160_xy.x > 0.0f);
    bool c144w_nz = (c144_zw.y < 0.0f) || (c144_zw.y > 0.0f);
    bool alive_grazing = true;
    [branch]
    if (c160x_nz || c144w_nz) {
#ifdef XIAOHU_PAIR_HALVES
        uint cb_view_off;
        ByteAddressBuffer buf_view = open_cbv(table_entry(t1_base, XIAOHU_LEAF_T1_VIEW_CB), cb_view_off);
        float3 vm0 = asfloat(buf_view.Load3(min(cb_view_off, 0x7fffffc0u)));
        float3 vm1 = asfloat(buf_view.Load3(min(cb_view_off + 16u, 0x7fffffc0u)));
        float3 vm2 = asfloat(buf_view.Load3(min(cb_view_off + 32u, 0x7fffffc0u)));
        float3 vm3 = asfloat(buf_view.Load3(min(cb_view_off + 48u, 0x7fffffc0u)));
        float3 wp = mad(vm2, inp.tc4.z, mad(vm1, inp.tc4.y, pair_lmul3(vm0, inp.tc4.xxx))) + vm3;
#else
        float3 wp = inp.tc11;
#endif
        float3 dpx, dpy;
        quad_derivs(wp.x, dpx.x, dpy.x);
        quad_derivs(wp.y, dpx.y, dpy.y);
        quad_derivs(wp.z, dpx.z, dpy.z);

        float ny = mad(dpx.z, dpy.x, -lmul(dpx.x, dpy.z));
        float nx = mad(dpx.y, dpy.z, -lmul(dpx.z, dpy.y));
        float nz = mad(dpx.x, dpy.y, -lmul(dpx.y, dpy.x));

        float v_len2 = mad(wp.z, wp.z, mad(wp.x, wp.x, wp.y * wp.y));
        float n_len2 = mad(nz, nz, mad(nx, nx, ny * ny));
        float v_inv = rsqrt(v_len2);
        float n_inv = rsqrt(n_len2);

        float vn_y = lmul(wp.y, v_inv);
        float vn_x = lmul(wp.x, v_inv);
        float vn_z = lmul(wp.z, v_inv);

        float n1_y = lmul(ny, n_inv);
        float n1_x = lmul(nx, n_inv);
        float n1_z = lmul(n_inv, nz);

        float n2_inv = rsqrt(mad(n1_z, n1_z, mad(n1_x, n1_x, n1_y * n1_y)));
        float n2_y = lmul(n2_inv, n1_y);
        float n2_x = lmul(n2_inv, n1_x);
        float n2_z = lmul(n2_inv, n1_z);

        float ndotv = mad(-vn_z, n2_z, mad(-vn_x, n2_x, -lmul(vn_y, n2_y)));
        float log_ndotv = log2(abs(ndotv));
        float alpha_sat = saturate(albedo.w);
        float thresh_raw = c144_zw.y + (1.0f - exp2(lmul(c160_xy.x, log_ndotv)));
        float thresh = fmin_gcn(c160_xy.y, thresh_raw);
        alive_grazing = !(thresh > alpha_sat);
    }

#if XIAOHU_LEAF_BASE_GRAZING_EARLY_OUT
    [branch]
    if (WaveActiveAllTrue(!alive_grazing || IsHelperLane())) {
        discard;
        return outv;
    }
#else
    [branch]
    if (early_out && WaveActiveAllTrue(!alive_grazing || IsHelperLane())) {
        discard;
        return outv;
    }
#endif

    // 5. Instance metadata + distance-fade & IGN dither inputs (hoisted before voxel/textures)
    uint sh_t1_96;
    ByteAddressBuffer buf_t1_96 = open_raw(table_entry(t1_base, 96u), sh_t1_96);
    uint inst_id = buf_t1_96.Load(min(shift_add(20u, sh_t1_96), 0x7fffffc0u));

    uint sh_inst;
    ByteAddressBuffer buf_inst = open_raw(table_entry(t0_base, 2848u), sh_inst);
    uint inst_w = buf_inst.Load(min(shift_add(inst_id * 48u + 36u, sh_inst), 0x7fffffc0u));
    uint mat_rec_off = (inst_w & 0xffffu) * 76u;

    uint sh_t288;
    ByteAddressBuffer buf_t288 = open_raw(table_entry(t0_base, 288u), sh_t288);
    uint t288_flags = buf_t288.Load(min(shift_add(40u, sh_t288), 0x7fffffc0u));

    uint sh_t800;
    ByteAddressBuffer buf_t800 = open_raw(table_entry(t0_base, 800u), sh_t800);
    uint rec_flags = buf_t800.Load(min(shift_add(mat_rec_off + 72u, sh_t800), 0x7fffffc0u));

    uint sh_t1760;
    ByteAddressBuffer buf_t1760 = open_raw(table_entry(t0_base, 1760u), sh_t1760);

    bool do_dist_fade = ((rec_flags & 2u) == 0u) && (asuint(c144_zw.x) != 0u);
    float fd = 1.0f;
    float fd3 = 1.0f;
    int dither_idx = (int)(10.0f * inp.tc0.y);
    [branch]
    if (do_dist_fade) {
        float2 dist_p = asfloat(buf_t1760.Load2(min(shift_add(1512u, sh_t1760), 0x7fffffc0u)));
        fd = saturate(lmul(dist_p.y, inp.pos.w - dist_p.x));
        float fd2 = fd * fd;
        fd3 = lmul(fd2, fd);
        dither_idx = (int)lmul(fd3, (float)dither_idx);
    }

    uint frame_seed = buf_t1760.Load(min(shift_add(1520u, sh_t1760), 0x7fffffc0u));

    uint sh_t1600;
    ByteAddressBuffer buf_t1600 = open_raw(table_entry(t0_base, 1600u), sh_t1600);
    float fade_k0 = asfloat(buf_t1600.Load(min(shift_add(608u, sh_t1600), 0x7fffffc0u)));
    float fade_k1 = asfloat(buf_t1600.Load(min(shift_add(620u, sh_t1600), 0x7fffffc0u)));

    uint sh_t1_32;
    ByteAddressBuffer buf_t1_32 = open_raw(table_entry(t1_base, 32u), sh_t1_32);
    uint fade_mode = buf_t1_32.Load(min(shift_add(32u, sh_t1_32), 0x7fffffc0u));

    uint ign_seed = (frame_seed + ((uint)dither_idx << 4u | 9u)) & 63u;
    float fseed = (float)ign_seed;
    float ign_a = mad(5.588237762451172f, fseed, inp.pos.y);
    float ign_b = mad(5.588237762451172f, fseed, inp.pos.x);
    float ign_f1 = frac(mad(0.06711056083440781f, ign_b, 0.005837149918079376f * ign_a));
    ign_f1 = select(ign_f1 >= 1.0f, asfloat(0x3f7fffffu), ign_f1);
    float ign_f2 = frac(52.98291778564453f * ign_f1);
    ign_f2 = select(ign_f2 >= 1.0f, asfloat(0x3f7fffffu), ign_f2);

    float alpha_scaled = saturate(lmul(lmul(c128_yzw.z, albedo.w), fade_k1));

    // Exact pre-voxel wave early-out: when alpha_scaled == 0.0f, lmul(0.0f, dither_m) == 0.0f
    // regardless of voxel_vis, so ign_f2 > 0.0f guarantees discard.
    [branch]
    if (early_out) {
        bool dead_pre = !alive_grazing || (alpha_scaled == 0.0f && ign_f2 > 0.0f);
        if (WaveActiveAllTrue(dead_pre || IsHelperLane())) {
            discard;
            return outv;
        }
    }

    // 6. Optional voxel cutout attenuation
    float voxel_vis = 1.0f;
    [branch]
    if (((t288_flags & 1u) == 1u) && ((rec_flags & 16u) == 0u)) {
        uint cb_cam_off;
        ByteAddressBuffer buf_cam = open_cbv(table_entry(t1_base, XIAOHU_LEAF_T1_VIEW_CB), cb_cam_off);
        float3 cam_orig = asfloat(buf_cam.Load3(min(cb_cam_off + 192u, 0x7fffffc0u)));
        float3 rel_pos = inp.tc4 - cam_orig;

        uint box_count = buf_t800.Load(min(shift_add(mat_rec_off, sh_t800), 0x7fffffc0u));
        uint found_flag = 0xffffffffu;
        uint hit_dx = 0u, hit_dy = 0u, hit_dz = 0u;
        uint hit_vox_off = 0u;
        float hit_dist = 0.0f;
        float3 hit_vpos = float3(0.0f, 0.0f, 0.0f);

        [branch]
        if (box_count > 0u) {
            uint sh_box;
            ByteAddressBuffer buf_box = open_raw(table_entry(t0_base, 2272u), sh_box);
            float t288_d32 = asfloat(buf_t288.Load(min(shift_add(32u, sh_t288), 0x7fffffc0u)));
            float dist_thresh = select((asuint(t288_d32) & 0x7fffffffu) == 0u, 0.0f, max(t288_d32, 0.0f));

            uint max_boxes = min(box_count, 512u);
            [loop]
            for (uint bi = 0u; bi < max_boxes; ++bi) {
                uint box_id = buf_t800.Load(min(shift_add(mat_rec_off + (bi << 2u) + 4u, sh_t800), 0x7fffffc0u));
                uint b_base = box_id * 84u;

                uint4 r0, r1, r2, r3, r4;
                [branch] if (b_base <= 0xFFFFFFB3u) {
                    uint bb = min(b_base, 0xFFFFFFB3u);
                    r0 = buf_box.Load4(min(shift_add(bb +  0u, sh_box), 0x7fffffc0u));
                    r1 = buf_box.Load4(min(shift_add(bb + 16u, sh_box), 0x7fffffc0u));
                    r2 = buf_box.Load4(min(shift_add(bb + 32u, sh_box), 0x7fffffc0u));
                    r3 = buf_box.Load4(min(shift_add(bb + 48u, sh_box), 0x7fffffc0u));
                    r4 = buf_box.Load4(min(shift_add(bb + 64u, sh_box), 0x7fffffc0u));
                } else {
                    r0 = uint4(buf_box.Load(min(shift_add(b_base +  0u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base +  4u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base +  8u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 12u, sh_box), 0x7fffffc0u)));
                    r1 = uint4(buf_box.Load(min(shift_add(b_base + 16u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 20u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 24u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 28u, sh_box), 0x7fffffc0u)));
                    r2 = uint4(buf_box.Load(min(shift_add(b_base + 32u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 36u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 40u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 44u, sh_box), 0x7fffffc0u)));
                    r3 = uint4(buf_box.Load(min(shift_add(b_base + 48u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 52u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 56u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 60u, sh_box), 0x7fffffc0u)));
                    r4 = uint4(buf_box.Load(min(shift_add(b_base + 64u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 68u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 72u, sh_box), 0x7fffffc0u)), buf_box.Load(min(shift_add(b_base + 76u, sh_box), 0x7fffffc0u)));
                }

                uint vox_off = r0.x;
                float3 m_c0 = asfloat(r0.yzw);
                float  ox   = asfloat(r1.x);
                float3 m_c1 = asfloat(r1.yzw);
                float  oy   = asfloat(r2.x);
                float3 m_c2 = asfloat(r2.yzw);
                float  oz   = asfloat(r3.x);
                uint dims_p = r3.y;
                float3 bmin = float3(asfloat(r3.z), asfloat(r3.w), asfloat(r4.x));
                float3 bmax = asfloat(r4.yzw);

                uint dx = dims_p & 1023u;
                uint dy = (dims_p >> 10u) & 1023u;
                uint dz = (dims_p >> 20u) & 1023u;
                float fdx = (float)dx;
                float fdy = (float)dy;
                float fdz = (float)dz;

                float cell_x = lmul(bmax.x - bmin.x, 1.0f / fdx);
                float cell_y = lmul(bmax.y - bmin.y, 1.0f / fdy);
                float cell_z = lmul(bmax.z - bmin.z, 1.0f / fdz);

#if XIAOHU_LEAF_VOXEL_WAVE_FIRST
                bool is_hlp = IsHelperLane();
                float u_cy = asfloat(select(is_hlp, asuint(cell_y), WaveReadLaneFirst(asuint(cell_y))));
                float u_cz = asfloat(select(is_hlp, asuint(cell_z), WaveReadLaneFirst(asuint(cell_z))));
                float u_cx = asfloat(select(is_hlp, asuint(cell_x), WaveReadLaneFirst(asuint(cell_x))));
#else
                float u_cx = cell_x;
                float u_cy = cell_y;
                float u_cz = cell_z;
#endif

                float inv_cx = rcp_rounded(u_cx);
                float inv_cy = rcp_rounded(u_cy);
                float inv_cz = rcp_rounded(u_cz);

                float d0 = rel_pos.x - ox;
                float d1 = rel_pos.y - oy;
                float d2 = rel_pos.z - oz;
                float lx = mad(m_c2.x, d2, mad(m_c1.x, d1, lmul(m_c0.x, d0)));
                float ly = mad(m_c2.y, d2, mad(m_c1.y, d1, lmul(m_c0.y, d0)));
                float lz = mad(m_c2.z, d2, mad(m_c1.z, d1, lmul(m_c0.z, d0)));

                float3 vp;
                vp.x = lmul(lx - bmin.x, inv_cx);
                vp.y = lmul(ly - bmin.y, inv_cy);
                vp.z = lmul(lz - bmin.z, inv_cz);

                bool ge_zero = (0.0f <= vp.x) && (0.0f <= vp.y) && (0.0f <= vp.z);
                bool inside = ge_zero && (vp.x < fdx) && (vp.y < fdy) && (vp.z < fdz);

                float dist;
                [branch]
                if (inside) {
                    float ex = fmin_gcn(fdx - vp.x, vp.x);
                    float ey = fmin_gcn(fdy - vp.y, vp.y);
                    float ez = fmin_gcn(fdz - vp.z, vp.z);
                    float sx = lmul(u_cx, ex);
                    float sy = lmul(u_cy, ey);
                    float sz = lmul(u_cz, ez);
                    dist = 0.0f - fmin_gcn(fmin_gcn(sx, sy), sz);
                } else {
                    float cx = clamp_pos_gcn(vp.x, fdx);
                    float cy = clamp_pos_gcn(vp.y, fdy);
                    float cz = clamp_pos_gcn(vp.z, fdz);
                    float qx = lmul(u_cx, vp.x - cx);
                    float qy = lmul(u_cy, vp.y - cy);
                    float qz = lmul(u_cz, vp.z - cz);
                    dist = sqrt(mad(qz, qz, mad(qy, qy, qx * qx)));
                }

                if ((dist <= dist_thresh) && (vox_off != 0xffffffffu)) {
                    found_flag = 0u;
                    hit_dx = dx; hit_dy = dy; hit_dz = dz;
                    hit_vox_off = vox_off;
                    hit_dist = dist;
                    hit_vpos = vp;
                    break;
                }
            }
        }

        [branch]
        if (found_flag != 0xffffffffu) {
            if (0.0f >= hit_dist) {
                int ix = (int)floor(hit_vpos.x);
                int iy = (int)floor(hit_vpos.y);
                int iz = (int)floor(hit_vpos.z);
                float vox_pow = asfloat(buf_t288.Load(min(shift_add(12u, sh_t288), 0x7fffffc0u)));
                float half_sub_x = 0.5f - hit_vpos.x;
                float half_sub_y = 0.5f - hit_vpos.y;
                float half_sub_z = 0.5f - hit_vpos.z;

                float total_w = 0.0f;
                float occ_w = 0.0f;
                [loop]
                for (int ox = -1; ox < 2; ++ox) {
                    int gx = ox + ix;
                    float dx_f = half_sub_x + (float)gx;
                    float dx2 = dx_f * dx_f;
                    bool x_ok = ((uint)gx < hit_dx);
                    [loop]
                    for (int oy = -1; oy < 2; ++oy) {
                        int gy = oy + iy;
                        float dy_f = half_sub_y + (float)gy;
                        float dxy2 = mad(dy_f, dy_f, dx2);
                        bool xy_ok = x_ok && ((uint)gy < hit_dy);
                        int or_xy = gy | gx;
                        [loop]
                        for (int oz = -1; oz < 2; ++oz) {
                            int gz = oz + iz;
                            float dz_f = half_sub_z + (float)gz;
                            float d = sqrt(mad(dz_f, dz_f, dxy2));
                            float s = saturate(-0.6666666865348816f * (-1.5f + d));
                            float w = exp2(lmul(vox_pow, log2(s)));
                            bool in_bounds = xy_ok && ((uint)gz < hit_dz) && ((or_xy | gz) >= 0);
                            if (in_bounds) {
                                uint lin = (uint)(((gz * (int)hit_dy + gy) * (int)hit_dx) + gx);
                                uint byte_off = ((lin >> 3u) & 0x1ffffffcu) + hit_vox_off;
                                uint bits = buf_mat.Load(min(shift_add(byte_off, sh_mat), 0x7fffffc0u));
                                if ((bits & (1u << (lin & 31u))) != 0u) {
                                    occ_w = w + occ_w;
                                }
                            }
                            total_w = w + total_w;
                        }
                    }
                }
                voxel_vis = mad(-occ_w, 1.0f / total_w, 1.0f);
            }
        }
    }

    // 7. Complete exact IGN alpha-dither decision before pair TBN, tex1, tex2, and SpecAA
    float fade_vis = lmul(voxel_vis, inp.col3);
    if (do_dist_fade) {
        fade_vis = lmul(fd, fade_vis);
    }
    float inv_fade = 1.0f - fade_vis;
    float dither_m = select(fade_mode != 0u, lmul(fade_k0, inv_fade), mad(-fade_k0, inv_fade, 1.0f));
    float dither_thresh = lmul(alpha_scaled, dither_m);
    bool alive = alive_grazing && !(ign_f2 > dither_thresh);

    // Exact SM 6.6 quad-uniform early-out: kills 2x2 quads with zero live non-helper lanes,
    // while keeping all 4 lanes active in every surviving quad for exact texture & SpecAA derivatives.
    [branch]
    if (early_out) {
        uint q_live = (alive && !IsHelperLane()) ? 1u : 0u;
        uint q_any = QuadReadLaneAt(q_live, 0u) | QuadReadLaneAt(q_live, 1u)
                   | QuadReadLaneAt(q_live, 2u) | QuadReadLaneAt(q_live, 3u);
        if (q_any == 0u) {
            discard;
            return outv;
        }
    }

#ifdef XIAOHU_PAIR_HALVES
    float3 pairN[3] = { GetAttributeAtVertex(sent.tc1, 0), GetAttributeAtVertex(sent.tc1, 1), GetAttributeAtVertex(sent.tc1, 2) };
    float3 pairT[3] = { GetAttributeAtVertex(sent.tc2, 0), GetAttributeAtVertex(sent.tc2, 1), GetAttributeAtVertex(sent.tc2, 2) };
    float3 pairS = float3(GetAttributeAtVertex(sent.side, 0), GetAttributeAtVertex(sent.side, 1), GetAttributeAtVertex(sent.side, 2));
    float3 pairB[3];
    [unroll]
    for (uint corner = 0u; corner < 3u; ++corner)
    {
        pairB[corner] = pair_lmul3(pair_cross(pairT[corner], pairN[corner]), pairS[corner].xxx);
    }
    inp.tc1 = pair_mix3(pairN[0], pairN[1], pairN[2], sent.bary);
    inp.tc2 = pair_mix3(pairT[0], pairT[1], pairT[2], sent.bary);
    inp.tc3 = pair_mix3(pairB[0], pairB[1], pairB[2], sent.bary);
#endif

    // 8. Sample normal map (Texture 1, sampler 75) and material map (Texture 2, sampler 67)
    float face_sign = inp.front ? 1.0f : -1.0f;
    float3 vn_signed = float3(
        lmul_n1(face_sign, inp.tc1.x),
        lmul_n1(face_sign, inp.tc1.y),
        lmul_n1(face_sign, inp.tc1.z)
    );

    uint tex1_slot = XIAOHU_ONE_SLOT(min(tex_ids.z & 0x07ffffffu, TITLE_LIMIT));
    Texture2D<float4> tex1 = ResourceDescriptorHeap[tex1_slot];
    SamplerState smp1 = SamplerDescriptorHeap[75u];
    float2 nm_rg = tex1.Sample(smp1, inp.tc0.xy).xy;

    uint tex2_slot = XIAOHU_ONE_SLOT(min(tex_ids.y & 0x07ffffffu, TITLE_LIMIT));
    Texture2D<float4> tex2 = ResourceDescriptorHeap[tex2_slot];
    SamplerState smp2 = SamplerDescriptorHeap[67u];
    float4 mat_s = tex2.Sample(smp2, inp.tc0.xy);

    // 9. Remaining CBV & view/frame constants + TBN + SpecAA quad derivatives
    float2 c32_xy = asfloat(buf_cb2.Load2(min(cb2_off + 32u, 0x7fffffc0u)));

    float nm_x = mad(nm_rg.x, 2.0f, -1.0f);
    float nm_y = mad(nm_rg.y, 2.0f, -1.0f);
    float nm_z2 = mad(-nm_x, nm_x, mad(-nm_y, nm_y, 1.0f));
    bool nm_scale_ne1 = (c128_yzw.x < 1.0f) || (c128_yzw.x > 1.0f);
    float nm_xs = select(nm_scale_ne1, lmul(c128_yzw.x, nm_x), nm_x);
    float nm_ys = select(nm_scale_ne1, lmul(c128_yzw.x, nm_y), nm_y);
    float nm_z = sqrt(max(0.0001f, nm_z2));

    uint sh_t1_jit;
    ByteAddressBuffer buf_t1_jit = open_raw(table_entry(t1_base, XIAOHU_LEAF_T1_JITTER), sh_t1_jit);
    float2 jitter = asfloat(buf_t1_jit.Load2(min(shift_add(68u, sh_t1_jit), 0x7fffffc0u)));

    float spec_aa_k = asfloat(buf_t1760.Load(min(shift_add(1568u, sh_t1760), 0x7fffffc0u)));

    float3 wn_raw;
    wn_raw.y = mad(nm_xs, inp.tc2.y, mad(nm_ys, inp.tc3.y, lmul(vn_signed.y, nm_z)));
    wn_raw.x = mad(nm_xs, inp.tc2.x, mad(nm_ys, inp.tc3.x, lmul(vn_signed.x, nm_z)));
    wn_raw.z = mad(nm_xs, inp.tc2.z, mad(nm_ys, inp.tc3.z, lmul(vn_signed.z, nm_z)));

    float wn_inv = rsqrt(mad(wn_raw.z, wn_raw.z, mad(wn_raw.x, wn_raw.x, wn_raw.y * wn_raw.y)));
    float3 wn = float3(lmul(wn_raw.x, wn_inv), lmul(wn_raw.y, wn_inv), lmul(wn_raw.z, wn_inv));

    float3 dnx, dny;
    quad_derivs(wn.x, dnx.x, dny.x);
    quad_derivs(wn.y, dnx.y, dny.y);
    quad_derivs(wn.z, dnx.z, dny.z);

    // No quad or wave operations remain: dead lanes in partially-live quads can discard now.
    if (early_out && !alive) {
        discard;
        return outv;
    }

    float v_inv2 = rsqrt(mad(inp.tc4.z, inp.tc4.z, mad(inp.tc4.x, inp.tc4.x, inp.tc4.y * inp.tc4.y)));
    float3 view_n = float3(lmul(inp.tc4.x, v_inv2), lmul(inp.tc4.y, v_inv2), lmul(inp.tc4.z, v_inv2));

    float dny_len2 = mad(dny.z, dny.z, mad(dny.x, dny.x, dny.y * dny.y));
    float dnx_len2 = mad(dnx.z, dnx.z, mad(dnx.x, dnx.x, dnx.y * dnx.y));
    float dn_var = dny_len2 + dnx_len2;

    float ndotv2 = mad(-wn.z, view_n.z, mad(wn.x, -view_n.x, -lmul(wn.y, view_n.y)));
    float fres1 = saturate(1.0f - ndotv2);
    float fres2 = fres1 * fres1;
    float fres4 = fres2 * fres2;
    float fres8 = fres4 * fres4;
    float fres10 = lmul(fres8, fres2);

    float rough_base = mad(fres10, mad(c128_yzw.y + 1.0f, mat_s.y, -mat_s.y), mat_s.y);
    float spec_aa = sqrt(min(0.18f, lmul(0.15915493667125702f * dn_var, spec_aa_k + 1.0f)));
    float rough_sat = saturate(rough_base + spec_aa);

    float luma = mad(asfloat(0x3d93a92au), albedo.z, mad(asfloat(0x3e59999au), albedo.x, asfloat(0x3f372474u) * albedo.y));
    float tint_scale = lmul(c32_xy.y, luma);
    float tint_w = lmul(c32_xy.x, lmul(mat_s.w, inp.col1.w));
    float3 out_albedo;
    out_albedo.x = mad(mad(tint_scale, inp.col1.x, -albedo.x), tint_w, albedo.x);
    out_albedo.y = mad(mad(tint_scale, inp.col1.y, -albedo.y), tint_w, albedo.y);
    out_albedo.z = mad(mad(tint_scale, inp.col1.z, -albedo.z), tint_w, albedo.z);

    float inv_prev_w = 1.0f / inp.tc6.w;
    float mv_x = mad(jitter.x, 0.5f, mad(inp.tc6.x, inv_prev_w, -inp.pos.x));
    float mv_y = mad(jitter.y, 0.5f, mad(inp.tc6.y, inv_prev_w, -inp.pos.y));
    if (do_dist_fade) {
        mv_x = lmul(fd3, mv_x);
        mv_y = lmul(fd3, mv_y);
    }

    if (!alive) {
        discard;
        return outv;
    }

    // 10. Octahedral normal encode + RT export
    float l1 = (abs(wn.y) + abs(wn.x)) + abs(wn.z);
    float inv_l1 = 1.0f / l1;
    float ox_n = lmul(wn.x, inv_l1);
    float oy_n = lmul(wn.y, inv_l1);
    float oz_neg = saturate(lmul(wn.z, -inv_l1));
    float fold_x = select(0.0f <= ox_n, oz_neg, -oz_neg);
    float fold_y = select(0.0f <= oy_n, oz_neg, -oz_neg);
    float oct_x = mad(mad(wn.x, inv_l1, fold_x), 0.5f, 0.5f);
    float oct_y = mad(mad(wn.y, inv_l1, fold_y), 0.5f, 0.5f);

    outv.rt0 = float4(
        sanitize_export(out_albedo.x),
        sanitize_export(out_albedo.y),
        sanitize_export(out_albedo.z),
        sanitize_export(1.0f - rough_sat)
    );
    outv.rt1 = float3(
        sanitize_export(oct_x),
        sanitize_export(oct_y),
        sanitize_export(1.0f - mat_s.x)
    );
    outv.rt2 = float2(mv_x, mv_y);
    return outv;
}
