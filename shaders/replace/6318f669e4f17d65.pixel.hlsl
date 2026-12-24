// xiaohu-dxc: -Gis
// 6318f669e4f17d65.pixel.hlsl — CompositeNMB (full-screen post-process composite with overlay).
// Hand-written native SM 6.6 replacement derived from the original program.
//
// Interface (exact match to translation):
//   user data b0 space0: 12 dwords (ud[2+z].x = table A, ud[2+z].y = table B, ud[2].z = Other(266) USER_ZERO)
//   t252 space1: view table slot lists (SLOT_TABLES)
//   t253 space1: per-slot raw buffer view shifts (SLOT_SHIFTS)
//   s0..s2 space0: immediate samplers (s0 point clamp, s1 linear clamp, s2 linear wrap/clamp)
//   Inputs:  SV_Position (reg 0, xy used), TEXCOORD0 float4 (reg 1, xyz used), TEXCOORD1 float (reg 2, x used)
//   Outputs: SV_Target0 float4 (reg 0, xyzw)
//
// Key optimizations vs translated DXIL (3,049 ops, 110 rawLd, 13 wave ops):
//   1. Removes all 12 v_readfirstlane / wave-ballot ops (operands are uniform CBV / fixed-texel loads).
//   2. Hoists t252/t253 descriptor lookups and CBV handles once; coalesces adjacent CBV Load4 reads.
//   3. Computes the radial vignette falloff (cb 0x250/0x270/0x280) once instead of twice when cb[0x26c] != 0.
//   4. Sinks the exposure-adaptation block (0x05a0..0x091c) into the cb[0x514] == 0 path where its
//      output (v16) is actually consumed, and sinks the depth sample (B+0x400) into the
//      cb[0x514] != 0 && B+0x60[0] >= 1 branch where linear depth (v6) is actually consumed.
//   5. Replaces short-circuit legacy_mul branches, signed-zero max/min bitcast selects, and med3
//      NaN-test bloat with native SM 6.6 FMax/FMin/clamp, branchless legacy_mul only on unguarded
//      reciprocals / HDR texture scales, and 1-op log2(max(x, 2^-126)) guards on LUT lookups.
//
// Float-order / precision notes:
//   - Compiled with -Gis (strict IEEE) so mad() / fmul / fadd match the translated original
//     bit-for-bit without fast-math reassociation or contraction drift.
//   - Preserves NaN-sanitizing clamp/min/max and branchless legacy_mul matching the translator's
//     v_mul_legacy_f32 zero/subnormal flush semantics.

#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);
SamplerState s2 : register(s2, space0);

static const uint MAX_BYTE = 2147483584u;

uint list_word(uint table_base, uint byte_off)
{
    return table_lists.Load(min(((table_base + byte_off) >> 5u) << 2u, MAX_BYTE));
}

uint table_slot(uint table_base, uint byte_off)
{
    return XIAOHU_ONE_SLOT(min(list_word(table_base, byte_off), NULL_SLOT));
}

uint view_shift(uint raw_word)
{
    return view_shifts.Load(min(min(raw_word, 2097151u) << 2u, MAX_BYTE));
}

void open_cbv(uint raw_word, out ByteAddressBuffer buf, out uint base)
{
    bool is_heap = (raw_word >> 31u) != 0u;
    base = is_heap ? (raw_word << 4u) : 0u;
    uint slot = XIAOHU_ONE_SLOT(min(is_heap ? HEAP_VIEW_SLOT : raw_word, NULL_SLOT));
    buf = ResourceDescriptorHeap[slot];
}

void open_raw(uint raw_word, out ByteAddressBuffer buf, out uint base)
{
    bool is_heap = (raw_word >> 31u) != 0u;
    uint slot = XIAOHU_ONE_SLOT(min(is_heap ? HEAP_VIEW_SLOT : raw_word, NULL_SLOT));
    buf = ResourceDescriptorHeap[slot];
    uint heap_off = (raw_word << 4u) | ((raw_word >> 26u) & 12u);
    base = is_heap ? heap_off : view_shift(is_heap ? 0u : raw_word);
}

float4 cb_load4(ByteAddressBuffer buf, uint base, uint off)
{
    return asfloat(buf.Load4(min(base + off, MAX_BYTE)));
}

float cb_load1(ByteAddressBuffer buf, uint base, uint off)
{
    return asfloat(buf.Load(min(base + off, MAX_BYTE)));
}

uint cb_load1u(ByteAddressBuffer buf, uint base, uint off)
{
    return buf.Load(min(base + off, MAX_BYTE));
}

// Exact v_mul_legacy_f32: exponent-zero (0 or subnormal) * anything (incl. Inf/NaN) = +0.0f.
float lmul(float a, float b)
{
    bool za = (asuint(a) & 0x7f800000u) == 0u;
    bool zb = (asuint(b) & 0x7f800000u) == 0u;
    return (za || zb) ? 0.0f : (a * b);
}

float3 lmul3(float a, float3 b)
{
    bool za = (asuint(a) & 0x7f800000u) == 0u;
    bool3 zb = (asuint(b) & 0x7f800000u) == 0u;
    return select(or(bool3(za, za, za), zb), 0.0f, a * b);
}

float3 lmul3v(float3 a, float3 b)
{
    bool3 za = (asuint(a) & 0x7f800000u) == 0u;
    bool3 zb = (asuint(b) & 0x7f800000u) == 0u;
    return select(or(za, zb), 0.0f, a * b);
}

float sanitize_export(float v)
{
    uint u = asuint(v);
    uint a = u & 0x7fffffffu;
    float inf_clamped = asfloat((u & 0x80000000u) | 0x477fe000u);
    float r = (a == 0x7f800000u) ? inf_clamped : v;
    return (a > 0x7f800000u) ? 0.0f : r;
}

uint raw_off(uint base, uint off)
{
    uint s = off + base;
    return min((s < base) ? off : s, MAX_BYTE);
}

// Exact v_med3_f32 matching translator NaN behavior.
float med3_exact(float a, float b, float c)
{
    float mn = min(a, b);
    float mx = max(a, b);
    float mid = max(mn, min(mx, c));
    bool any_nan = ((asuint(a) & 0x7fffffffu) > 0x7f800000u)
                || ((asuint(b) & 0x7fffffffu) > 0x7f800000u)
                || ((asuint(c) & 0x7fffffffu) > 0x7f800000u);
    return any_nan ? min(mn, c) : mid;
}

float sgn_exact(float x)
{
    bool nz = (x > 0.0f) || (x < 0.0f);
    return nz ? asfloat((asuint(x) & 0x80000000u) | 0x3f800000u) : 0.0f;
}

// Radial falloff shared by 0x0470..0x04fc and 0x0940..0x09cc.
float eval_radial_falloff(ByteAddressBuffer cb, uint cb_base, float2 uv, float scale_s11)
{
    float4 c250 = cb_load4(cb, cb_base, 0x250u);
    float4 c270 = cb_load4(cb, cb_base, 0x270u);
    float4 c280 = cb_load4(cb, cb_base, 0x280u);
    float2 d = uv - c250.xy;
    float rx = lmul(c250.z, mad(c270.y, d.y, lmul(c270.x, d.x)));
    float ry = lmul(c250.w, mad(c270.w, d.y, lmul(c270.z, d.x)));
    float dist2 = mad(rx, rx, mad(ry, ry, -c280.x));
    float t = max(0.0f, lmul(c280.w, dist2));
    float f;
    if (t < 1.0f)
    {
        f = 1.0f - exp2(-10.0f * t);
    }
    else
    {
        float t1 = t - 1.0f;
        float t2 = t - 2.0f;
        f = asfloat(0x3f7f8034u) + select(t1 > 0.0f, exp2(10.0f * t2), 0.0f);
    }
    return lmul(scale_s11, f);
}

// 1D shaper curve evaluation at 0x0cb8..0x0e78 (per channel).
float eval_shaper_1d(float x, Texture1D<float4> lut1d, float4 c530, float2 c504, float2 c540)
{
    if (x < c530.x)
    {
        return mad(c540.x, x - c530.x, c530.z);
    }
    else if (x > c530.y)
    {
        return mad(c540.y, x - c530.y, c530.w);
    }
    else
    {
        return lut1d.SampleLevel(s1, mad(c504.x, x, c504.y), 0.0f).x;
    }
}

struct PsInput
{
    float4 pos : SV_Position;
    float4 tc0 : TEXCOORD0;
    float tc1 : TEXCOORD1;
};

struct PsOutput
{
    float4 color : SV_Target0;
};

PsOutput main(PsInput inp)
{
    // As the translation reads them: NVIDIA's drivers give old root constants for some reads at a
    // row known to the compiler, and these two pick everything the final picture is made of.
    uint row = 2u + XIAOHU_HOST_ZERO(ud[2].z);
    uint tableA = ud[row].x;
    uint tableB = ud[row].y;

    float2 uv = inp.tc0.xy;
    float exposure = inp.tc0.z;

    // Main CBV (table B +0x540) and secondary CBV (table B +0x500).
    ByteAddressBuffer cb;
    uint cb_base;
    open_cbv(list_word(tableB, 0x540u), cb, cb_base);

    ByteAddressBuffer cb500;
    uint cb500_base;
    open_cbv(list_word(tableB, 0x500u), cb500, cb500_base);

    // Table A +0xc0 (frame index) and +0x2a0 (blue noise 2D array).
    ByteAddressBuffer buf_aC0;
    uint base_aC0;
    open_raw(list_word(tableA, 0x0c0u), buf_aC0, base_aC0);
    uint slot_a2a0 = table_slot(tableA, 0x2a0u);

    // Mode flags from cb[0x510] (.y = 0x514 ACES/LUT flag, .w = 0x51c).
    float4 r510 = cb_load4(cb, cb_base, 0x510u);
    bool use_aces_lut = (asuint(r510.y) != 0u);
    bool use_shaper_1d = false;
    float4 r500 = 0.0f;
    if (use_aces_lut)
    {
        r500 = cb_load4(cb, cb_base, 0x500u);
        use_shaper_1d = (asuint(r500.x) != 0u);
    }

    // Scene color (table B +0x4c0) composited with NMB overlay (table B +0x140).
    Texture2D<float4> tex_scene = ResourceDescriptorHeap[table_slot(tableB, 0x4c0u)];
    Texture2D<float4> tex_overlay = ResourceDescriptorHeap[table_slot(tableB, 0x140u)];
    float3 scene = tex_scene.Sample(s1, uv).xyz;
    float4 overlay = tex_overlay.SampleLevel(s2, uv, 0.0f);
    scene = mad(1.0f - overlay.w, scene, overlay.xyz);

    // Vertical & horizontal color-grading ramps (table B +0x80 texels (2,0) & (3,0), cb 0x290..0x320).
    Texture2D<float4> tex_b80 = ResourceDescriptorHeap[table_slot(tableB, 0x080u)];
    float4 c290 = cb_load4(cb, cb_base, 0x290u);
    float4 c2a0 = cb_load4(cb, cb_base, 0x2a0u);
    float4 c2b0 = cb_load4(cb, cb_base, 0x2b0u);
    float4 c2c0 = cb_load4(cb, cb_base, 0x2c0u);
    float4 c2d0 = cb_load4(cb, cb_base, 0x2d0u);
    float4 c2e0 = cb_load4(cb, cb_base, 0x2e0u);
    float4 c2f0 = cb_load4(cb, cb_base, 0x2f0u);
    float4 c300 = cb_load4(cb, cb_base, 0x300u);
    float4 c310 = cb_load4(cb, cb_base, 0x310u);
    float c320 = cb_load1(cb, cb_base, 0x320u);

    float3 b80_2 = tex_b80.Load(int3(2, 0, 0)).xyz;
    float3 b80_3 = tex_b80.Load(int3(3, 0, 0)).xyz;

    float ty_hi_s = saturate(uv.y - c2a0.w);
    float ty_hi = saturate(saturate(((asuint(ty_hi_s) & 0x7f800000u) == 0u) ? 0.0f : (c2c0.x * ty_hi_s)) - c2b0.w);
    float ty_lo = saturate(c290.w + saturate(lmul(c2c0.y, uv.y)));
    float3 vy0 = max(c320, mad(c2c0.z, b80_2.x, c290.xyz));
    float3 vy1 = max(c320, mad(c2c0.w, b80_2.y, c2a0.xyz));
    float3 vy2 = max(c320, mad(c2d0.x, b80_2.z, c2b0.xyz));
    vy1 = mad(c310.z, mad(vy2 + vy0, 0.5f, -vy1), vy1);
    float3 vy_a = mad(vy1 - vy0, ty_lo, vy0);
    float3 vy_b = mad(vy2 - vy1, ty_hi, vy1);
    float3 ramp_y = mad(vy_b - vy_a, uv.y, vy_a);

    float tx_hi_s = saturate(uv.x - c2f0.x);
    float tx_hi = saturate(saturate(((asuint(tx_hi_s) & 0x7f800000u) == 0u) ? 0.0f : (c300.y * tx_hi_s)) - c300.x);
    float tx_lo = saturate(c2e0.x + saturate(lmul(c300.z, uv.x)));
    float3 vx0 = max(c320, mad(c300.w, b80_3.x, c2d0.yzw));
    float3 vx1 = max(c320, mad(c310.x, b80_3.y, c2e0.yzw));
    float3 vx2 = max(c320, mad(c310.y, b80_3.z, c2f0.yzw));
    vx1 = mad(c310.w, mad(vx2 + vx0, 0.5f, -vx1), vx1);
    float3 vx_a = mad(vx1 - vx0, tx_lo, vx0);
    float3 vx_b = mad(vx2 - vx1, tx_hi, vx1);
    float3 ramp_x = mad(vx_b - vx_a, uv.x, vx_a);

    // Apply grading ramps to scene color (preserve 0 * Inf = 0 safety on HDR scene color).
    float3 col = lmul3v(lmul3v(ramp_y, scene), ramp_x);

    // Compute radial falloff once if cb[0x26c] != 0 (used by both radial blur mix and color tint).
    float4 c260 = cb_load4(cb, cb_base, 0x260u);
    bool has_falloff = (asuint(c260.w) != 0u);
    float falloff = has_falloff ? eval_radial_falloff(cb, cb_base, uv, c260.w) : 0.0f;

    // Optional radial blur / DOF texture mix (cb[0x050] != 0).
    float4 c040 = cb_load4(cb, cb_base, 0x040u); // .xy = 0x040..0x044 (bloom), .zw = 0x048..0x04c
    float2 c050 = asfloat(cb.Load2(min(cb_base + 0x050u, MAX_BYTE)));
    if (asuint(c050.x) != 0u)
    {
        float mix_w = saturate(mad(saturate(falloff), c050.y, c050.x));
        Texture2D<float4> tex_b480 = ResourceDescriptorHeap[table_slot(tableB, 0x480u)];
        float3 blur_col = tex_b480.Sample(s1, uv).xyz;
        col = mad(blur_col - col, mix_w, col);
    }

    // Exposure scale from table A +0x80[0] (raw buffer with t253 shift or BYTES_IN_HEAP).
    ByteAddressBuffer buf_a80;
    uint base_a80;
    open_raw(list_word(tableA, 0x080u), buf_a80, base_a80);
    float exp_scale = asfloat(buf_a80.Load(min(base_a80, MAX_BYTE)));
    float3 pre_tint = lmul3(exp_scale, col);

    // Scene luma & dark-region blend factor (v7 = 0.04 / (0.04 + luma), consumed at 0x14c8).
    float luma_pre = mad(asfloat(0x3d93a92au), pre_tint.z,
                     mad(asfloat(0x3e59999au), pre_tint.x,
                         asfloat(0x3f372474u) * pre_tint.y));
    float luma_inv_factor = asfloat(0x3d23d70au) * rcp(asfloat(0x3d23d70au) + luma_pre);

    // Apply radial color tint (cb[0x260].xyz) using cached falloff.
    float3 tinted = has_falloff
        ? mad(mad(c260.xyz, pre_tint, -pre_tint), falloff, pre_tint)
        : pre_tint;

    float3 rgb;
    float noise = 0.0f;
    bool have_noise = false;

    if (use_aces_lut)
    {
        // Local tonemapping / bilateral 3D grid gain (cb[0x3c0] != 0).
        float4 c3c0 = cb_load4(cb, cb_base, 0x3c0u);
        float local_gain = 1.0f;
        if (asuint(c3c0.x) != 0u)
        {
            float2 b80_4 = tex_b80.Load(int3(4, 0, 0)).yz;
            float2 c3d0 = asfloat(cb.Load2(min(cb_base + 0x3d0u, MAX_BYTE)));
            float log_luma = log2(asfloat(0x322bcc77u) + luma_pre);
            float log_min = log2(asfloat(0x322bcc77u) + b80_4.x);
            float log_max = log2(asfloat(0x322bcc77u) + b80_4.y);
            float log_exp = log2(exposure);
            float log_range = max(asfloat(0x322bcc77u), log_max - log_min);
            float grid_z = mad((log_luma - log_min) * asfloat(0x3f780000u), rcp(log_range), asfloat(0x3c800000u));

            Texture3D<float4> tex_b4a0 = ResourceDescriptorHeap[table_slot(tableB, 0x4a0u)];
            Texture2D<float4> tex_b3a0 = ResourceDescriptorHeap[table_slot(tableB, 0x3a0u)];
            float2 grid_val = tex_b4a0.Sample(s1, float3(uv, grid_z)).xy;
            float fallback_l = tex_b3a0.Sample(s1, uv).x;
            float base_l = (grid_val.y < asfloat(0x3a83126fu)) ? fallback_l : lmul(grid_val.x, rcp(grid_val.y));
            float adapted = mad(c3d0.x, fallback_l - base_l, base_l + log_exp);
            float log_total = log_exp + log_luma;
            float shifted = adapted + asfloat(0x401e54e3u);
            float slope = (shifted > 0.0f) ? c3c0.z : c3c0.y;
            float gain_log = mad(slope, shifted, mad(c3c0.w, log_total - adapted, asfloat(0xc01e54e3u) - log_total));
            local_gain = exp2(gain_log);
        }

        // Bloom (table B +0x4e0) with blue-noise UV jitter (table A +0x2a0, table B +0x520).
        ByteAddressBuffer cb520;
        uint cb520_base;
        open_cbv(list_word(tableB, 0x520u), cb520, cb520_base);
        float2 cb520_40 = asfloat(cb520.Load2(min(cb520_base + 0x040u, MAX_BYTE)));
        float2 jitter_step = float2(lmul(cb520_40.x, c040.y), lmul(cb520_40.y, c040.y));

        uint frame_idx = buf_aC0.Load(raw_off(base_aC0, 0x5f0u)) & 31u;
        int2 pix64 = int2(inp.pos.xy) & 63;
        Texture2DArray<float4> tex_bn = ResourceDescriptorHeap[slot_a2a0];
        float bn_x = mad(tex_bn.Load(int4(pix64.x, pix64.y, int(frame_idx), 0)).x, 2.0f, -1.0f);
        float bn_y = mad(tex_bn.Load(int4(pix64.y, pix64.x, int(frame_idx), 0)).x, 2.0f, -1.0f);
        noise = bn_x;
        have_noise = true;
        float2 bloom_uv = mad(jitter_step, float2(bn_x, bn_y), uv);

        Texture2D<float4> tex_bloom = ResourceDescriptorHeap[table_slot(tableB, 0x4e0u)];
        float3 bloom = lmul3(exp_scale, tex_bloom.Sample(s2, bloom_uv).xyz);

        float3 c = mad(c040.x, bloom, lmul3(local_gain, tinted));
        c = max(0.0f, lmul3(exposure, c));

        // Optional power curve (cb[0x524] != 0).
        uint2 c524 = cb.Load2(min(cb_base + 0x524u, MAX_BYTE));
        if (c524.x != 0u)
        {
            float c51c = r510.w;
            float c520 = cb_load1(cb, cb_base, 0x520u);
            float inv_c520 = rcp(c520);
            c = lmul3(c520, exp2(lmul3(c51c, log2(lmul3(inv_c520, c)))));
        }

        // Optional 1D shaper LUT (cb[0x500] != 0).
        if (use_shaper_1d)
        {
            float4 c530 = cb_load4(cb, cb_base, 0x530u);
            float2 c540 = asfloat(cb.Load2(min(cb_base + 0x540u, MAX_BYTE)));
            Texture1D<float4> tex_shaper = ResourceDescriptorHeap[table_slot(tableB, 0x2c0u)];
            c.x = eval_shaper_1d(c.x, tex_shaper, c530, r500.yz, c540);
            c.y = eval_shaper_1d(c.y, tex_shaper, c530, r500.yz, c540);
            c.z = eval_shaper_1d(c.z, tex_shaper, c530, r500.yz, c540);
        }

        // Primary 3D color-grading LUT (table B +0x240).
        float3 lut_uv = mad(asfloat(0x3d8dda53u), log2(asfloat(0x3b4b7e21u) + c), asfloat(0x3f179ac4u));
        Texture3D<float4> tex_lut0 = ResourceDescriptorHeap[table_slot(tableB, 0x240u)];
        float3 graded = tex_lut0.SampleLevel(s1, lut_uv, 0.0f).xyz;

        // Optional depth- and mask-blended secondary & tertiary 3D LUTs (table B +0x60[0] >= 1).
        ByteAddressBuffer buf_b60;
        uint base_b60;
        open_raw(list_word(tableB, 0x060u), buf_b60, base_b60);
        int lut_extra_count = asint(buf_b60.Load(min(base_b60, MAX_BYTE)));
        if (lut_extra_count >= 1)
        {
            // Scene depth (table B +0x400) — only consumed in this branch!
            float4 c000 = cb_load4(cb, cb_base, 0x000u);
            Texture2D<float4> tex_depth = ResourceDescriptorHeap[table_slot(tableB, 0x400u)];
            float raw_z = tex_depth.SampleLevel(s0, uv, 0.0f).x;
            float lin_z = lmul(c000.z, rcp((c000.w + 1.0f) - raw_z));

            float3 uv33 = mad(asfloat(0x3f783e10u), graded, asfloat(0x3c783e10u));
            Texture3D<float4> tex_lut1 = ResourceDescriptorHeap[table_slot(tableB, 0x300u)];
            float3 graded1 = tex_lut1.SampleLevel(s1, uv33, 0.0f).xyz;

            Texture2D<float4> tex_mask = ResourceDescriptorHeap[table_slot(tableB, 0x460u)];
            float3 mask_rgb = tex_mask.Sample(s1, uv).xyz;

            float4 b60_10 = asfloat(buf_b60.Load4(raw_off(base_b60, 0x10u)));
            float4 b60_20 = asfloat(buf_b60.Load4(raw_off(base_b60, 0x20u)));
            float2 b60_30 = asfloat(buf_b60.Load2(raw_off(base_b60, 0x30u)));

            float w1_near = saturate(lmul(lin_z - b60_10.x, b60_10.y));
            float w1_far = saturate(lmul(-b60_10.w, lin_z - b60_10.z) + 1.0f);
            float w1 = saturate(select(lin_z < b60_10.z, w1_near, w1_far) + b60_20.x);
            graded = mad(graded1 - graded, w1, graded);

            float3 uv33_2 = mad(asfloat(0x3f783e10u), graded, asfloat(0x3c783e10u));
            Texture3D<float4> tex_lut2 = ResourceDescriptorHeap[table_slot(tableB, 0x0c0u)];
            float3 graded2 = tex_lut2.SampleLevel(s1, uv33_2, 0.0f).xyz;

            float w2_near = saturate(lmul(lin_z - b60_20.y, b60_20.z));
            float w2_far = saturate(lmul(-b60_30.x, lin_z - b60_20.w) + 1.0f);
            float w2 = saturate(select(lin_z < b60_20.w, w2_near, w2_far) + b60_30.y);
            float mask_luma = mad(asfloat(0x3d93dd98u), mask_rgb.z,
                              mad(asfloat(0x3e59b3d0u), mask_rgb.x,
                                  asfloat(0x3f371759u) * mask_rgb.y));
            float3 g2_delta = ((asuint(w2) & 0x7f800000u) == 0u) ? float3(0.0f, 0.0f, 0.0f) : ((graded2 - graded) * w2);
            graded = mad(g2_delta, mask_luma, graded);
        }

        // Display 3D LUT (table B +0x3e0).
        float lut_dim = asfloat(c524.y);
        float inv_dim = rcp(lut_dim);
        float lut_scale = lmul(lut_dim - 1.0f, inv_dim);
        float lut_bias = 0.5f * inv_dim;
        float3 lin_c = mad(asfloat(0x3e3851ecu), exp2(14.0f * (graded + asfloat(0xbed6358du))), asfloat(0x33d6bf95u));
        float3 disp_uv = mad(lut_scale, mad(asfloat(0x3d924925u), log2(lin_c), asfloat(0x3f18579au)), lut_bias);
        Texture3D<float4> tex_disp_lut = ResourceDescriptorHeap[table_slot(tableB, 0x3e0u)];
        rgb = tex_disp_lut.SampleLevel(s1, disp_uv, 0.0f).xyz;
    }
    else
    {
        // Legacy filmic tonemap path (cb[0x514] == 0): exposure adaptation (0x05a0..0x091c) + rational curve.
        bool use_buf_exp = (cb_load1u(cb, cb_base, 0x410u) != 0u);
        float exp_w0, exp_w1;
        if (use_buf_exp)
        {
            Buffer<float4> buf_b0 = ResourceDescriptorHeap[table_slot(tableB, 0x000u)];
            float2 e01 = buf_b0[0].xy;
            exp_w0 = saturate(e01.x);
            exp_w1 = saturate(e01.y);
        }
        else
        {
            float2 c3e8 = asfloat(cb.Load2(min(cb_base + 0x3e8u, MAX_BYTE)));
            exp_w0 = saturate(c3e8.x);
            exp_w1 = saturate(c3e8.y);
        }

        float adapted_exp = exposure;
        if ((asuint(exp_w0) | asuint(exp_w1)) != 0u)
        {
            Texture2D<float4> tex_b100 = ResourceDescriptorHeap[table_slot(tableB, 0x100u)];
            float3 b100_rgb = lmul3(exp_scale, tex_b100.Sample(s1, uv).xyz);
            float b100_luma = mad(asfloat(0x3d93a92au), b100_rgb.z,
                              mad(asfloat(0x3e59999au), b100_rgb.x,
                                  asfloat(0x3f372474u) * b100_rgb.y));
            float2 c434 = asfloat(cb.Load2(min(cb_base + 0x434u, MAX_BYTE)));
            float lum0 = med3_exact(b100_luma, c434.x, c434.y);

            float4 c3f0 = cb_load4(cb, cb_base, 0x3f0u);
            float4 c420 = cb_load4(cb, cb_base, 0x420u);
            float4 c400 = cb_load4(cb, cb_base, 0x400u);
            float4 c380 = 0.0f;
            float c390 = 0.0f;
            if (!use_buf_exp)
            {
                c380 = cb_load4(cb, cb_base, 0x380u);
                c390 = cb_load1(cb, cb_base, 0x390u);
            }
            bool use_const_1d = (asuint(c400.w) != 0u);
            Texture1D<float4> tex_b1c0;
            if (use_buf_exp && !use_const_1d)
            {
                tex_b1c0 = ResourceDescriptorHeap[table_slot(tableB, 0x1c0u)];
            }

            float ev0;
            if (use_buf_exp)
            {
                ev0 = log2(lmul(c400.x, rcp(max(asfloat(0x358637bdu), lum0))));
                float t1d = use_const_1d
                    ? c400.z
                    : med3_exact(tex_b1c0.SampleLevel(s1, lmul(med3_exact(ev0, c3f0.x, c3f0.y) - c3f0.x, rcp(c3f0.y - c3f0.x)), 0.0f).x, c3f0.z, c3f0.w);
                ev0 = mad(c400.y, t1d, ev0);
            }
            else
            {
                ev0 = mad(c380.y, asfloat(0x3f317218u) * log2(c380.w + lum0),
                          c380.z + mad(c390, lum0, -10.0f));
            }
            ev0 = med3_exact(ev0, c420.x, c420.y);
            float sgn0 = sgn_exact(ev0);
            ev0 = med3_exact(c420.z + mad(lmul(c420.w, abs(ev0)), sgn0, ev0), c420.x, c420.y);
            float ev = mad(exp_w0, ev0 - inp.tc1, inp.tc1);

            float ev1;
            if (use_buf_exp)
            {
                ev1 = log2(lmul(c400.x, rcp(max(asfloat(0x358637bdu), luma_pre))));
                float t1d = use_const_1d
                    ? c400.z
                    : med3_exact(tex_b1c0.SampleLevel(s1, lmul(med3_exact(ev1, c3f0.x, c3f0.y) - c3f0.x, rcp(c3f0.y - c3f0.x)), 0.0f).x, c3f0.z, c3f0.w);
                ev1 = mad(c400.y, t1d, ev1);
            }
            else
            {
                ev1 = mad(c380.y, asfloat(0x3f317218u) * log2(c380.w + luma_pre),
                          c380.z + mad(c390, luma_pre, -10.0f));
            }
            ev1 = med3_exact(ev1, c420.x, c420.y);
            float sgn1 = sgn_exact(ev1);
            ev1 = med3_exact(c420.z + mad(lmul(c420.w, abs(ev1)), sgn1, ev1), c420.x, c420.y);
            ev = mad(exp_w1, ev1 - ev, ev);
            adapted_exp = exp2(ev);
        }

        Buffer<float4> buf_b20 = ResourceDescriptorHeap[table_slot(tableB, 0x020u)];
        float3 p0 = buf_b20[0].xyz;
        float4 p1 = buf_b20[1];
        float3 x = max(0.0f, lmul3(adapted_exp, tinted));
        float3 num = mad(mad(x, p0.x, p1.x), x, p1.y);
        float3 den = mad(mad(x, p0.x, p0.y), x, p1.z);
        rgb = saturate(lmul3(p0.z, mad(num, rcp(den), -p1.w)));
    }

    // Optional post-tonemap radial 1D vignette / color-grade (cb[0x22c] != 0).
    float4 c220 = cb_load4(cb, cb_base, 0x220u);
    if (asuint(c220.w) != 0u)
    {
        float4 c210 = cb_load4(cb, cb_base, 0x210u);
        float4 c230 = cb_load4(cb, cb_base, 0x230u);
        float4 c240 = cb_load4(cb, cb_base, 0x240u);
        float2 d = uv - c210.xy;
        float rx = lmul(c210.z, mad(c230.y, d.y, lmul(c230.x, d.x)));
        float ry = lmul(c210.w, mad(c230.w, d.y, lmul(c230.z, d.x)));
        float r2 = saturate(lmul(mad(rx, rx, mad(ry, ry, -c240.x)), c240.w));
        Texture1D<float4> tex_b0a0 = ResourceDescriptorHeap[table_slot(tableB, 0x0a0u)];
        float vw = lmul(c220.w, tex_b0a0.Sample(s1, r2).w);

        bool reinhard_wrap = (c240.z > 1.0f);
        if (!(c240.z <= 1.0f))
        {
            rgb = lmul3v(rgb, rcp(c240.z + rgb));
        }
        float3 target_rgb = reinhard_wrap
            ? float3(med3_exact(c220.x, 0.0f, 0.5f), med3_exact(c220.y, 0.0f, 0.5f), med3_exact(c220.z, 0.0f, 0.5f))
            : c220.xyz;
        rgb = mad(target_rgb - rgb, vw, rgb);
        if (reinhard_wrap)
        {
            rgb = lmul3v(lmul3(c240.z, rgb), rcp(max(asfloat(0x358637bdu), 1.0f - rgb)));
        }
    }

    // sRGB OETF when not using the 3D display LUT (cb[0x514] == 0).
    if (!use_aces_lut)
    {
        float lin_slope = cb_load1(cb500, cb500_base, 0x02cu);
        float4 oetf = cb_load4(cb500, cb500_base, 0x030u);
        float3 lin_part = lmul3(lin_slope, rgb);
        float3 pow_part = mad(exp2(lmul3(oetf.x, log2(rgb))), oetf.y, -oetf.z);
        rgb = select(rgb < asfloat(0x3b4d2e1cu), lin_part, pow_part);
    }

    // Color matrix & dark-area tint blend (0x1428..0x14f4).
    float4 c450 = cb_load4(cb, cb_base, 0x450u);
    float2 c460 = asfloat(cb.Load2(min(cb_base + 0x460u, MAX_BYTE)));
    float4 c480 = cb_load4(cb, cb_base, 0x480u);

    float m0 = mad(asfloat(0x3e248e8au), rgb.z, mad(asfloat(0x3ea617c2u), rgb.y, asfloat(0x3f03d07du) * rgb.x));
    float m1 = mad(asfloat(0x3d837b4au), rgb.z, mad(asfloat(0x3f2b9f56u), rgb.y, asfloat(0x3e87e282u) * rgb.x));
    float m2 = mad(asfloat(0x3f59b3d0u), rgb.z, mad(asfloat(0x3dff9724u), rgb.y, asfloat(0x3ccb295fu) * rgb.x));
    float m1p = max(0.0f, m1);
    float m2p = max(0.0f, m2);
    float ratio = mad(m2p + m1p, rcp(max(asfloat(0x3c23d70au), m0)), 1.0f);
    float sat_gain = lmul(c450.w, lmul(mad(ratio, asfloat(0x3faa3d71u), asfloat(0xbfd70a3du)), m1p));
    float dark_w = saturate(mad(luma_inv_factor, c460.x, c460.y));
    rgb = mad(mad(sat_gain, c450.xyz, -rgb), dark_w, rgb);

    // Optional screen-space overlay (table B +0x420, cb[0x48c] != 0).
    if (asuint(c480.w) != 0u)
    {
        float4 c490 = cb_load4(cb, cb_base, 0x490u);
        float2 ov_uv;
        ov_uv.x = mad(lmul(c480.z, uv.x - 0.5f), rcp(mad(c490.z - c490.w, uv.y, c490.w)), 0.5f - c480.x);
        ov_uv.y = mad(lmul(c480.z, uv.y - 0.5f), rcp(mad(c490.y - c490.x, uv.x, c490.x)), 0.5f - c480.y);
        Texture2D<float4> tex_b420 = ResourceDescriptorHeap[table_slot(tableB, 0x420u)];
        float3 ov2 = tex_b420.Sample(s1, ov_uv).xyz;
        rgb = mad(c480.w, ov2 - rgb, rgb);
    }

    // Blue-noise dither & final luma output (0x159c..0x1680).
    // Reuses bn_x already fetched from the same read-only texel in the ACES/LUT path when pos.xy >= 0.
    if (!have_noise || inp.pos.x < 0.0f || inp.pos.y < 0.0f)
    {
        uint dither_slice = buf_aC0.Load(raw_off(base_aC0, 0x5f0u)) & 31u;
        uint2 pix_u = uint2(inp.pos.xy) & 63u;
        Texture2DArray<float4> tex_bn_final = ResourceDescriptorHeap[slot_a2a0];
        noise = mad(tex_bn_final.Load(int4(pix_u.x, pix_u.y, dither_slice, 0)).x, 2.0f, -1.0f);
    }

    float out_luma = mad(asfloat(0x3d93a92au), rgb.z,
                     mad(asfloat(0x3e59999au), rgb.x,
                         asfloat(0x3f372474u) * rgb.y));

    uint hdr_dither_flag = cb_load1u(cb500, cb500_base, 0x00cu);
    float3 dither_amp = cb_load4(cb, cb_base, 0x180u).xyz;
    if (hdr_dither_flag != 0u)
    {
        float tri = lmul(1.0f - sqrt(1.0f - abs(noise)), sgn_exact(noise));
        rgb = mad(dither_amp, tri, rgb);
    }
    else
    {
        rgb = saturate(mad(dither_amp, noise, rgb));
        out_luma = saturate(out_luma);
    }

    PsOutput o;
    o.color = float4(
        sanitize_export(rgb.x),
        sanitize_export(rgb.y),
        sanitize_export(rgb.z),
        sanitize_export(out_luma));
    return o;
}
