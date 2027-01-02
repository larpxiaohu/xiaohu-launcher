// Shared native SM 6.6 pixel shader implementation for DeferredTex G-buffer passes:
//   - b0e293b1b8fa5a77.pixel.hlsl (T1_CAMERA_OFF = 0x00e0u, T1_ORIGIN_OFF = 0x01a0u)
//   - 47ec43235084505f.pixel.hlsl (T1_CAMERA_OFF = 0x00c0u, T1_ORIGIN_OFF = 0x0160u)
//
// Compiled with -Gis (strict IEEE float order; wrappers carry `// xiaohu-dxc: -Gis`).
// Preserves bit-exact parity with the translated console pixel programs:
//   - Exact binding interface: b0 space0 (20 dwords, respecting ud[4].y Other(266) row shift),
//     t252/t253 space1, immediate samplers s0 (comparison) & s1 (regular), SM 6.6 resource/sampler heaps.
//   - Exact 10-element / 9-vector input signature and 5-target output signature.
//   - Exact console v_interp_p2_f16 (f32 -> f16 RTZ -> f32) quantization on normal.xyz and tangent.xyzw
//     using hardware f32tof16/f16tof32 with finite >65504 clamping (matching software RTZ bit-for-bit).
//   - Exact FP-pipe lmul (0/denorm * x = +0.0f) at every console v_mul_legacy_f32 site.
//   - Exact 512-iteration cap on the voxel cutout box loop (prevents GPU TDR hang on large boxCount).
//   - Exact (ox, oy, oz) FP summation order in the 3x3x3 voxel neighborhood while prefetching occupancy
//     into a 27-bit mask in (oz, oy, ox) order with a 1-word cache (27 -> ~9-11 raw loads).
//   - Exact frc >= 1.0 -> 0x3f7fffff clamping, exact turn reduction for sin/cos, exact v_med3_f32,
//     exact FMad Oct12 normal encoding, exact rcp_rounded on the 3 voxel 1/cellSize reciprocals,
//     and exact NaN->0 / +-Inf->+-65504 export sanitization.
//
// No [noinline]: AMD drivers reject leftover DXIL function calls.

#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#include "list_words.hlsli"

XIAOHU_USER_DATA(ud, 5)

XIAOHU_TABLE_LISTS(table_lists)
ByteAddressBuffer view_shifts : register(t253, space1);

SamplerComparisonState s0 : register(s0, space0);
SamplerState           s1 : register(s1, space0);

static const uint  MAX_BYTE = 2147483584u;
static const float FLT_MIN  = asfloat(0x00800000u);
static const float TWO_PI   = asfloat(0x40c90fdbu);
static const float INV_255  = asfloat(0x3b808081u);

uint list_word(uint table_base, uint byte_off)
{
    return table_lists.Load(((table_base + byte_off) >> 5u) << 2u);
}

uint table_slot(uint table_base, uint byte_off)
{
    return XIAOHU_ONE_SLOT(min(list_word(table_base, byte_off), NULL_SLOT));
}

uint bindless_slot(uint raw_idx)
{
    return XIAOHU_ONE_SLOT(min(raw_idx & 0x07ffffffu, TITLE_LIMIT));
}

void open_cbv(uint raw_word, out ByteAddressBuffer buf, out uint base)
{
    bool is_placed = (raw_word >> 31u) != 0u;
    base = select(is_placed, raw_word << 4u, 0u);
    uint slot = XIAOHU_ONE_SLOT(select(is_placed, HEAP_VIEW_SLOT, min(raw_word, NULL_SLOT)));
    buf = ResourceDescriptorHeap[slot];
}

// Branchless raw view open: allows all hot-path descriptor & t253 loads to issue in one
// parallel burst without serializing the entry CFG into per-view diamonds.
void open_raw_view(uint raw_word, out ByteAddressBuffer buf, out uint base)
{
    bool is_placed = (raw_word >> 31u) != 0u;
    uint slot = XIAOHU_ONE_SLOT(select(is_placed, HEAP_VIEW_SLOT, min(raw_word, NULL_SLOT)));
    buf = ResourceDescriptorHeap[slot];
    uint shift_idx = select(is_placed, 0u, min(raw_word, 2097151u));
    uint view_shift = view_shifts.Load(shift_idx << 2u);
    uint placed_base = (raw_word << 4u) | ((raw_word >> 26u) & 12u);
    base = select(is_placed, placed_base, view_shift);
}

// Exact 32-bit wrap-safe offset + clamp for raw buffer offsets.
uint raw_addr(uint base, uint off)
{
    return min(max(base + off, off), MAX_BYTE);
}

// Exact CBV offset + clamp (matches translator's placed-CBV add + UMin).
uint cbv_addr(uint base, uint off)
{
    return min(base + off, MAX_BYTE);
}

// Branchless FP-pipe v_mul_legacy_f32: 0 or denorm times anything (incl. Inf/NaN) -> +0.0f.
float lmul(float a, float b)
{
    return select(min(abs(a), abs(b)) < FLT_MIN, 0.0f, a * b);
}

// Single-operand legacy_mul matching translator sites where the other operand is proven finite
// (preserves denormals and -0.0 on the unchecked operand `b`).
float lmul_lhs(float a, float b)
{
    return select(abs(a) < FLT_MIN, 0.0f, a * b);
}

float3 lmul3(float3 a, float3 b)
{
    return float3(lmul(a.x, b.x), lmul(a.y, b.y), lmul(a.z, b.z));
}

float3 lmul3s(float3 a, float s)
{
    return float3(lmul(a.x, s), lmul(a.y, s), lmul(a.z, s));
}

// Exact console v_interp_p2_f16 (f32 -> f16 RTZ -> f32) quantization:
// finite |x| > 65504 clamps to +-65504 (0x7bff); +-Inf stays +-Inf (0x7c00); NaN stays NaN.
float quantize_f16_rtz(float x)
{
    float s65504 = asfloat((asuint(x) & 0x80000000u) | 0x477fe000u);
    float clamped = select((abs(x) > 65504.0f) & (!isinf(x)), s65504, x);
    return f16tof32(f32tof16(clamped));
}

// Exact console v_fract_f32: clamp frac(x) >= 1.0f to 0x3f7fffff (0.99999994).
float frc_clamped(float x)
{
    float f = frac(x);
    return select(f >= 1.0f, asfloat(0x3f7fffffu), f);
}

// Console v_rcp_f32 followed by v_cmp_class_f32(+-Inf) -> +Inf.
float safe_rcp_posinf(float x)
{
    float r = 1.0f / x;
    return select(isinf(r), abs(r), r);
}

// Exact translator Lower::rcp_rounded: moves host 1/a to the correctly rounded reciprocal
// for normal exponents 1..=251 (leaves zero/denorm/Inf/NaN and exp > 251 untouched).
float rcp_rounded(float a)
{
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

// Console turn-range reduction into [-0.5, 0.5] before v_sin_f32 / v_cos_f32.
float reduce_turns(float t)
{
    return select(t == 0.0f, t, t - round(t));
}

// Console v_sin_f32 / v_cos_f32 on reduced turns with exact zero at +-0.5 / +-0.25.
float rdns_sin_turns(float t)
{
    float r = reduce_turns(t);
    return select(abs(r) == 0.5f, 0.0f, sin(r * TWO_PI));
}

float rdns_cos_turns(float t)
{
    float r = reduce_turns(t);
    return select(abs(r) == 0.25f, 0.0f, cos(r * TWO_PI));
}

// Branchless vectorized sRGB -> linear matching 0x092c..0x09f8 (uniform per draw).
float3 srgb_to_linear_3(float3 c)
{
    float3 lin_lo = asfloat(0x3d9e8391u) * c;
    float3 t = (c + asfloat(0x3d6147aeu)) * asfloat(0x3f72a76fu);
    float3 lin_hi = exp2(asfloat(0x4019999au) * log2(t));
    return select(c > asfloat(0x3d25aee6u), lin_hi, lin_lo);
}

// Exact console v_med3_f32(a, b, c) including NaN behavior:
// if any operand is NaN, returns min(min(a, b), c); otherwise median of the three.
float med3_f32(float a, float b, float c)
{
    float mn = min(a, b);
    float mx = max(a, b);
    float mid = max(mn, min(mx, c));
    float nanRes = min(mn, c);
    return select(isnan(a) | isnan(b) | isnan(c), nanRes, mid);
}

// Interleaved gradient noise matching 0x0d20..0x0d88 and 0x1540..0x1584.
float ign_dither(float2 pos_xy, uint frame_idx, uint phase)
{
    float f = (float)((frame_idx + phase) & 63u);
    float px = mad(asfloat(0x40b2d2d8u), f, pos_xy.x);
    float py = mad(asfloat(0x40b2d2d8u), f, pos_xy.y);
    float h = frc_clamped(mad(asfloat(0x3d897143u), px, asfloat(0x3bbf4590u) * py));
    return frc_clamped(asfloat(0x4253ee82u) * h);
}

// Match translator's export sanitization bit-for-bit:
// NaN -> +0.0f, +-Inf -> +-65504.0f, finite values (including |x| > 65504) pass unchanged.
float sanitize_export(float x)
{
    float s65504 = asfloat((asuint(x) & 0x80000000u) | 0x477fe000u);
    float r = select(isinf(x), s65504, x);
    return select(isnan(x), 0.0f, r);
}

#ifdef XIAOHU_PAIR_HALVES
#include "foliage_pair.hlsli"

struct PairInput
{
    noperspective float4 pos       : SV_Position;  // reg 0: xyzw (xy w used)
    linear float2        uv0       : TEXCOORD0;    // reg 1: xy
    linear float         detFade   : TEXCOORD9;    // reg 1: z
    linear float3        normal    : TEXCOORD1;    // reg 2: xyz
    linear float3        tangent   : TEXCOORD4;    // reg 3: xyz
    linear float3        worldPos  : TEXCOORD3;    // reg 4: xyz
    linear float4        prevClip  : TEXCOORD10;   // reg 5: xyzw (xy w used)
    nointerpolation uint corner    : COLOR1;       // place in the palette (22), sign (2), fade (8)
    nointerpolation uint plant     : COLOR2;       // the instance's word
    float3               bary      : SV_Barycentrics;
};

// What the rows of the ordinary build hold (those read).
struct PsInput
{
    float4 pos;
    float4 color1;
    float2 uv0;
    float  detFade;
    float3 normal;
    float4 tangent;
    float3 worldPos;
    float4 color2;
    float4 prevClip;
    float4 alphaFade;
};
#else
struct PsInput
{
    noperspective float4 pos       : SV_Position;  // reg 0: xyzw (xy w used)
    linear float4        color1    : COLOR1;       // reg 1: xyzw (xyz used)
    linear float2        uv0       : TEXCOORD0;    // reg 2: xy
    linear float         detFade   : TEXCOORD9;    // reg 2: z
    linear float3        normal    : TEXCOORD1;    // reg 3: xyz
    linear float4        tangent   : TEXCOORD4;    // reg 4: xyzw
    linear float3        worldPos  : TEXCOORD3;    // reg 5: xyz
    linear float4        color2    : COLOR2;       // reg 6: xyzw
    linear float4        prevClip  : TEXCOORD10;   // reg 7: xyzw (xy w used)
    nointerpolation float4 alphaFade : TEXCOORD17; // reg 8: xyzw (x used)
};
#endif

struct PsOutput
{
    float4 mrt0 : SV_Target0;
    float4 mrt1 : SV_Target1;
    float4 mrt2 : SV_Target2;
    float4 mrt3 : SV_Target3;
    float2 mrt4 : SV_Target4;
};

#ifdef XIAOHU_PAIR_HALVES
PsOutput main(PairInput sent)
{
    PsInput inp;
    inp.pos      = sent.pos;
    inp.uv0      = sent.uv0;
    inp.detFade  = sent.detFade;
    inp.normal   = sent.normal;
    inp.worldPos = sent.worldPos;
    inp.prevClip = sent.prevClip;
#else
PsOutput main(PsInput inp)
{
#endif
    // --- User data & batched uniform descriptor-table loads ---
#ifdef XIAOHU_TRUNK_DRY_FAST
    uint live_word = ud[4].y;
    bool dry_fast_on = (live_word & 1u) != 0u;
    uint udShift = XIAOHU_HOST_ZERO(live_word >> 1u);
#else
    uint udShift = XIAOHU_HOST_ZERO(ud[4].y);
#endif
    uint4 ud2 = ud[2u + udShift];
    uint4 ud3 = ud[3u + udShift];
    uint t0 = ud2.x;
    uint t1 = ud2.y;
    uint t2 = ud2.z;
    uint matIdxOff = ud3.z;

    // Issue all hot-path t252 lookups in one parallel burst.
    uint w_cam    = list_word(t1, T1_CAMERA_OFF);
    uint w_t0_6e0 = list_word(t0, 0x06e0u);
    uint w_t0_640 = list_word(t0, 0x0640u);
    uint w_t1_060 = list_word(t1, 0x0060u);
    uint w_t0_ac0 = list_word(t0, 0x0ac0u);
    uint w_t0_120 = list_word(t0, 0x0120u);
    uint w_t1_020 = list_word(t1, 0x0020u);
    uint w_cb_mat = list_word(t2, 0x0000u);
    uint w_cb_org = list_word(t1, T1_ORIGIN_OFF);
    uint slot_wet = XIAOHU_ONE_SLOT(min(list_word(t0, 0x0c40u), NULL_SLOT));

    ByteAddressBuffer buf_cam;     uint cam_base;
    ByteAddressBuffer buf_t0_6e0;  uint t0_6e0_base;
    ByteAddressBuffer buf_t0_640;  uint t0_640_base;
    ByteAddressBuffer buf_t1_060;  uint t1_060_base;
    ByteAddressBuffer buf_t0_ac0;  uint t0_ac0_base;
    ByteAddressBuffer buf_t0_120;  uint t0_120_base;
    ByteAddressBuffer buf_t1_020;  uint t1_020_base;
    ByteAddressBuffer cb_mat;      uint cb_mat_base;
    ByteAddressBuffer cb_orig;     uint cb_orig_base;

    open_raw_view(w_cam,    buf_cam,    cam_base);
    open_raw_view(w_t0_6e0, buf_t0_6e0, t0_6e0_base);
    open_raw_view(w_t0_640, buf_t0_640, t0_640_base);
    open_raw_view(w_t1_060, buf_t1_060, t1_060_base);
    open_raw_view(w_t0_ac0, buf_t0_ac0, t0_ac0_base);
    open_raw_view(w_t0_120, buf_t0_120, t0_120_base);
    open_raw_view(w_t1_020, buf_t1_020, t1_020_base);
    open_cbv(w_cb_mat,      cb_mat,     cb_mat_base);
    open_cbv(w_cb_org,      cb_orig,    cb_orig_base);

    // Coalesced material bindless texture indices (s14 + 0, 4, [8], 12, 16, 20).
    uint4 matIdx03 = buf_t0_ac0.Load4(raw_addr(t0_ac0_base, matIdxOff));
    uint2 matIdx45 = buf_t0_ac0.Load2(raw_addr(t0_ac0_base, matIdxOff + 16u));
    uint slot_albedo = bindless_slot(matIdx03.x);
    uint slot_orm    = bindless_slot(matIdx03.y);
    uint slot_detail = bindless_slot(matIdx03.w);
    uint slot_spec   = bindless_slot(matIdx45.x);
    uint slot_norm   = bindless_slot(matIdx45.y);

#ifdef XIAOHU_PAIR_HALVES
    // What the mesh program no longer sends. The palette is the material's own (its third word).
    uint3 corners = uint3(
        GetAttributeAtVertex(sent.corner, 0),
        GetAttributeAtVertex(sent.corner, 1),
        GetAttributeAtVertex(sent.corner, 2));
    Texture1D<float4> tex_palette = ResourceDescriptorHeap[bindless_slot(matIdx03.z)];
    inp.color1 = float4(pair_mix3(
        tex_palette.Load(int2(int(corners.x & 0x003fffffu), 0)).xyz,
        tex_palette.Load(int2(int(corners.y & 0x003fffffu), 0)).xyz,
        tex_palette.Load(int2(int(corners.z & 0x003fffffu), 0)).xyz, sent.bary), 0.0f);
    uint3 signs = (corners >> 22u) & 3u;
    float3 side = select((signs & 2u) != 0u, float3(-1.0f, -1.0f, -1.0f), float3(signs));
    inp.tangent = float4(sent.tangent, pair_mix(side, sent.bary));
    inp.color2 = float4(pair_tint(sent.plant),
        (sent.plant >> 31u) != 0u ? float((sent.plant >> 24u) & 0x7fu) * asfloat(0x3c010204u) : 1.0f);
    inp.alphaFade = float4(pair_fade(corners.x >> 24u), 0.0f, 0.0f, 0.0f);
#endif

    // Per-object header, world origin, camera inverse-projection, rain flags.
    float  objWetFlag = asfloat(buf_t1_060.Load(raw_addr(t1_060_base, 0x0000u)));
    uint   objIdx     = buf_t1_060.Load(raw_addr(t1_060_base, 0x0014u));
    float3 orig       = asfloat(cb_orig.Load3(cbv_addr(cb_orig_base, 0x00c0u)));
    float4 cam0       = asfloat(buf_cam.Load4(raw_addr(cam_base, 0x0010u)));
    float4 cam1       = asfloat(buf_cam.Load4(raw_addr(cam_base, 0x0020u)));
    float  cam2       = asfloat(buf_cam.Load(raw_addr(cam_base, 0x0030u)));
    float4 cam44      = asfloat(buf_cam.Load4(raw_addr(cam_base, 0x0044u)));
    uint2  rainFlags  = buf_t0_640.Load2(raw_addr(t0_640_base, 0x0214u));
    uint   g64_1f8    = buf_t0_640.Load(raw_addr(t0_640_base, 0x01f8u));
#ifdef XIAOHU_TRUNK_DRY_FAST
    uint   g64_224    = buf_t0_640.Load(raw_addr(t0_640_base, 0x0224u));
    float  wetLo      = f16tof32(g64_224 & 0xffffu);
    float  wetHi      = f16tof32(g64_224 >> 16u);
    float  wetScale   = mad(asfloat(0x3f010101u), 1.0f, -f16tof32(g64_1f8 >> 16u));
#endif

    // Coalesced material CBV loads (cb_mat).
    float2 c20      = asfloat(cb_mat.Load2(cbv_addr(cb_mat_base, 0x0020u)));
    float4 c4c      = asfloat(cb_mat.Load4(cbv_addr(cb_mat_base, 0x004cu))); // +4c, +50(s72), +54(s73), +58(s74)
    float2 c5c      = asfloat(cb_mat.Load2(cbv_addr(cb_mat_base, 0x005cu))); // +5c(s75), +60(s0)
    float  normalStr = asfloat(cb_mat.Load(cbv_addr(cb_mat_base, 0x0074u)));
    float  specAAStrength = asfloat(cb_mat.Load(cbv_addr(cb_mat_base, 0x0084u)));
    float4 c98_a4   = asfloat(cb_mat.Load4(cbv_addr(cb_mat_base, 0x0098u))); // +98, +9c, +a0(tint.r), +a4(tint.g)
    float  ca8_b    = asfloat(cb_mat.Load(cbv_addr(cb_mat_base, 0x00a8u)));  // +a8(tint.b)
    float3 cd4      = asfloat(cb_mat.Load3(cbv_addr(cb_mat_base, 0x00d4u))); // s80, s81, s82
    float4 ce0      = asfloat(cb_mat.Load4(cbv_addr(cb_mat_base, 0x00e0u))); // s20, s21, s22, s23
    float3 cf0      = asfloat(cb_mat.Load3(cbv_addr(cb_mat_base, 0x00f0u))); // s24, s25, s26
    float  c108_z   = asfloat(cb_mat.Load(cbv_addr(cb_mat_base, 0x0108u)));  // s38

    float3 relPos = inp.worldPos - orig;
    float  ndcX = mad(inp.pos.x + inp.pos.x, cam44.z, -1.0f);
    float  ndcY = mad(-(inp.pos.y + inp.pos.y), cam44.w, 1.0f);
    float  rayX_w = mad(cam0.x, ndcX, mad(ndcY, cam0.y, cam0.z));
    float  rayY_w = mad(cam0.w, ndcX, mad(ndcY, cam1.x, cam1.y));
    float  rayZ_w = mad(cam1.z, ndcX, mad(ndcY, cam1.w, cam2));
    float3 camRay = float3(lmul(rayX_w, inp.pos.w), lmul(rayY_w, inp.pos.w), lmul(rayZ_w, inp.pos.w));

    // --- Issue all 5 unconditional texture fetches in one latency-hiding burst ---
    SamplerState smp67 = SamplerDescriptorHeap[67];
    SamplerState smp82 = SamplerDescriptorHeap[82];
    SamplerState smp75 = SamplerDescriptorHeap[75];
    SamplerState smp66 = SamplerDescriptorHeap[66];

    Texture2D<float4> tex_orm    = ResourceDescriptorHeap[slot_orm];
    Texture2D<float4> tex_spec   = ResourceDescriptorHeap[slot_spec];
    Texture2D<float4> tex_albedo = ResourceDescriptorHeap[slot_albedo];
    Texture2D<float4> tex_norm   = ResourceDescriptorHeap[slot_norm];

    float3 orm       = tex_orm.Sample(smp67, inp.uv0).xyz;
    float2 specRough = tex_spec.Sample(smp67, inp.uv0).xy;
    float3 albedoTex = tex_albedo.Sample(smp82, inp.uv0).xyz;
    float2 nmRaw     = tex_norm.Sample(smp75, inp.uv0).xy;

    // --- Wetness map + rain shadow visibility (0x02b8..0x0408) ---
    float wetSamp;
    float rainVis;
#ifdef XIAOHU_TRUNK_DRY_FAST
    // Draw-uniform dry skip: when objWetFlag blocks wetness, wetScale is zero/denorm,
    // or both wet clamp bounds are zero, lmul guarantees wet == 0.0f bit-for-bit.
    bool dry_skip = dry_fast_on && (!(objWetFlag <= 0.0f) || (abs(wetScale) < FLT_MIN)
        || ((abs(wetLo) < FLT_MIN) && (abs(wetHi) < FLT_MIN)));
    [branch]
    if (dry_skip)
    {
        wetSamp = 0.0f;
        rainVis = 0.0f;
    }
    else
#endif
    {
        Texture2D<float4> tex_wet = ResourceDescriptorHeap[slot_wet];
        float2 wetUV = mad(asfloat(rainFlags.y), camRay.xy - orig.xy, 0.5f);
        wetSamp = tex_wet.SampleLevel(smp66, wetUV, 0.0f).x;

        [branch]
        if ((rainFlags.x & 1u) == 0u)
        {
            float4 rA = asfloat(buf_t0_640.Load4(raw_addr(t0_640_base, 0x0094u)));
            float2 rB = asfloat(buf_t0_640.Load2(raw_addr(t0_640_base, 0x00a4u)));
            float u = mad(rA.x, relPos.x, rA.w);
            float v = mad(rA.y, relPos.y, rB.x);
            float z = saturate(mad(rA.z, relPos.z, rB.y));
            Texture2D<float4> tex_rain_cmp = ResourceDescriptorHeap[table_slot(t0, 0x1460u)];
            rainVis = tex_rain_cmp.SampleCmpLevelZero(s0, float2(u, v), z);
        }
        else
        {
            float4 rA = asfloat(buf_t0_640.Load4(raw_addr(t0_640_base, 0x00acu)));
            float2 rB = asfloat(buf_t0_640.Load2(raw_addr(t0_640_base, 0x00bcu)));
            uint2  rPack = buf_t0_640.Load2(raw_addr(t0_640_base, 0x01d4u));
            float u = mad(rA.x, relPos.x, rA.w);
            float v = mad(rA.y, relPos.y, rB.x);
            float z = saturate(mad(rA.z, relPos.z, rB.y));
            Texture2D<float4> tex_rain = ResourceDescriptorHeap[table_slot(t0, 0x1440u)];
            float sampZ = tex_rain.Sample(s1, float2(u, v)).x;

            float s37_lo = f16tof32(rPack.y & 0xffffu);
            float s37_hi = f16tof32(rPack.y >> 16u);
            float s36_lo = f16tof32(rPack.x & 0xffffu);
            float s36_hi = f16tof32(rPack.x >> 16u);
            float s3_lo  = f16tof32(g64_1f8 & 0xffffu);

            float invD1 = safe_rcp_posinf(mad(s37_lo, 1.0f, -s37_hi));
            float invD2 = safe_rcp_posinf(mad(s36_lo, 1.0f, -s3_lo));
            float t1_r = saturate(lmul(invD1, mad(z - sampZ, 1.0f, -s37_hi)));
            float e1 = exp2(mad(asfloat(0xbfb8aa3bu) * t1_r, s36_hi, 0.0f));
            rainVis = saturate(lmul(invD2, mad(e1, 1.0f, -s3_lo)));
        }
    }

    // --- TBN reconstruction & normalization (0x0118..0x04f0) ---
    // Exact console v_interp_p2_f16 quantization on all 7 normal/tangent components.
    float3 N_raw = float3(
        quantize_f16_rtz(inp.normal.x),
        quantize_f16_rtz(inp.normal.y),
        quantize_f16_rtz(inp.normal.z));
    float3 T_raw = float3(
        quantize_f16_rtz(inp.tangent.x),
        quantize_f16_rtz(inp.tangent.y),
        quantize_f16_rtz(inp.tangent.z));
    float bitanSign = quantize_f16_rtz(inp.tangent.w);

    float p_zx = mad(N_raw.z, T_raw.x, 0.0f);
    float p_xy = mad(N_raw.x, T_raw.y, 0.0f);
    float p_yz = mad(N_raw.y, T_raw.z, 0.0f);
    float3 B_raw = float3(
        mad(mad(N_raw.z, T_raw.y, -p_yz), bitanSign, 0.0f),
        mad(mad(N_raw.x, T_raw.z, -p_zx), bitanSign, 0.0f),
        mad(mad(N_raw.y, T_raw.x, -p_xy), bitanSign, 0.0f));

    float T_len2 = mad(T_raw.z, T_raw.z, mad(T_raw.x, T_raw.x, mad(T_raw.y, T_raw.y, 0.0f)));
    float B_len2 = mad(B_raw.z, B_raw.z, mad(B_raw.x, B_raw.x, B_raw.y * B_raw.y));
    float N_len2 = mad(N_raw.z, N_raw.z, mad(N_raw.x, N_raw.x, mad(N_raw.y, N_raw.y, 0.0f)));

    float3 T_norm = mad(rsqrt(T_len2), T_raw, 0.0f);
    float3 B_norm = lmul3s(B_raw, rsqrt(B_len2));
    float3 N_norm = mad(rsqrt(N_len2), N_raw, 0.0f);

    // Draw-uniform specular detail parameter (eliminates v_readfirstlane & helper-lane quad sum).
    float specDetailParam = saturate(c5c.y + saturate(-c98_a4.x));
    bool  hasSpecDetail   = (specDetailParam > 0.0f);

    // --- Optional detail normal & height (0x0514..0x07bc) ---
    float2 detailN = float2(0.0f, 0.0f);
    float  detailHeight = 0.5f;

    [branch]
    if (!(cd4.y == 24.0f && cd4.z == 24.0f))
    {
        float2 rotUV = inp.uv0;
        [branch]
        if (asuint(ce0.w) != 0u)
        {
            float t = mad(asfloat(0x3b360b60u), ce0.w, -trunc(asfloat(0x3b360b60u) * ce0.w));
            float sinA = rdns_sin_turns(t);
            float cosA = rdns_cos_turns(t);
            rotUV.x = mad(cosA, inp.uv0.x, -lmul(sinA, inp.uv0.y));
            rotUV.y = mad(cosA, inp.uv0.y, lmul(sinA, inp.uv0.x));
        }

        float detMask = mad((ce0.x < 0.0f) ? 0.0f : 1.0f, ce0.x - orm.x, orm.x);
        float detLayer;
        [branch]
        if (ce0.y >= 0.0f)
        {
            detLayer = ce0.y;
        }
        else
        {
            uint3 c110 = cb_mat.Load3(cbv_addr(cb_mat_base, 0x0110u));
            uint sh = (((uint)(orm.y * 16.0f)) << 1u) & 31u;
            uint b0 = (c110.x >> sh) & 3u;
            uint b1 = (c110.y >> sh) & 3u;
            uint b2 = (c110.z >> sh) & 3u;
            detLayer = (float)((b2 << 4u) | (b1 << 2u) | b0);
        }
        float sliceIdx = round(trunc(detLayer));
        float2 detUV = float2(
            lmul(lmul(cd4.y, inp.detFade), rotUV.x),
            lmul(lmul(cd4.z, inp.detFade), rotUV.y));

        Texture2DArray<float4> tex_detail = ResourceDescriptorHeap[slot_detail];
        float3 detSamp;
        [branch]
        if (ce0.z == 0.0f)
        {
            detSamp = tex_detail.Sample(smp75, float3(detUV, sliceIdx)).xyz;
        }
        else
        {
            Texture2DArray<float4> tex_noise = ResourceDescriptorHeap[table_slot(t0, 0x13c0u)];
            float n = tex_noise.SampleLevel(smp66, float3(detUV * asfloat(0x3ca3d70au), 0.0f), 0.0f).x;

            // Exact quad derivatives matching console ds_swizzle (lanes 0, 1, 2).
            float u0 = QuadReadLaneAt(detUV.x, 0);
            float u1 = QuadReadLaneAt(detUV.x, 1);
            float u2 = QuadReadLaneAt(detUV.x, 2);
            float v0_q = QuadReadLaneAt(detUV.y, 0);
            float v1_q = QuadReadLaneAt(detUV.y, 1);
            float v2_q = QuadReadLaneAt(detUV.y, 2);
            float2 ddx_uv = float2(u1 - u0, v1_q - v0_q);
            float2 ddy_uv = float2(u2 - u0, v2_q - v0_q);

            float n8 = n * 8.0f;
            float f = frc_clamped(n8);
            float i0 = floor(n8);
            float i1 = i0 + 1.0f;
            const float K_SIN = asfloat(0x3ef47644u);
            float t0_s = mad(K_SIN, i0, -trunc(K_SIN * i0));
            float t1_s = mad(K_SIN, i1, -trunc(K_SIN * i1));
            float off0 = rdns_sin_turns(t0_s);
            float off1 = rdns_sin_turns(t1_s);

            float3 sA = tex_detail.SampleGrad(smp75, float3(off0 + detUV.x, off0 + detUV.y, sliceIdx), ddx_uv, ddy_uv).xyz;
            float3 sB = tex_detail.SampleGrad(smp75, float3(off1 + detUV.x, off1 + detUV.y, sliceIdx), ddx_uv, ddy_uv).xyz;

            float diffSum = (((sA.x + sA.z) + sA.y) - sB.z - sB.x) - sB.y;
            float blend = saturate(mad(asfloat(0xbdcccccd), diffSum, f));
            detSamp = mad(sB - sA, blend, sA);
        }

        float detStrength = lmul(cd4.x, detMask);
        detailN.x = lmul(detStrength, mad(detSamp.x, 2.0f, -1.0f));
        detailN.y = lmul(detStrength, mad(detSamp.y, 2.0f, -1.0f));
        detailHeight = mad(detSamp.z - 0.5f, detMask, 0.5f);
    }

    // --- Detail modulation & world normal (0x07bc..0x0928) ---
    float albScale = mad(mad(saturate(detailHeight), 2.0f, -1.0f), cf0.x, 1.0f);
    float3 albedoDet = lmul3s(albedoTex, albScale);

    float rDark = saturate(detailHeight * -2.0f + 1.0f);
    float rBright = saturate(mad(detailHeight, 2.0f, -1.0f)) * 0.5f;
    float roughness = saturate(mad(rBright, cf0.z, mad(cf0.y, rDark, specRough.y)));

    float twoOrmZ = orm.z + orm.z;
    float twoOmOrmZ = (1.0f - orm.z) * 2.0f;
    float cavLow = mad(twoOrmZ, detailHeight, -orm.z);
    float cavHigh = mad(-twoOmOrmZ, 1.0f - detailHeight, mad(-twoOrmZ, detailHeight, 1.0f));
    float cav = mad((0.5f > orm.z) ? 0.0f : 1.0f, cavHigh, cavLow);
    float cavityMod = lmul(c108_z, cav);

    float2 nm = mad(nmRaw, 2.0f, -1.0f);
    float kN = (mad(nm.x, -detailN.x, -lmul(nm.y, detailN.y)) + 2.0f) * 0.5f;
    float2 blendN = float2(mad(kN, nm.x, detailN.x), mad(kN, nm.y, detailN.y));
    float nz = sqrt(max(asfloat(0x38d1b717u), mad(-blendN.x, blendN.x, mad(-blendN.y, blendN.y, 1.0f))));
    bool  scaleNormal = (normalStr < 1.0f) | (normalStr > 1.0f);
    float2 scaledN = select(scaleNormal, float2(lmul(normalStr, blendN.x), lmul(normalStr, blendN.y)), blendN);

    float3 wnRaw = float3(
        mad(T_norm.x, scaledN.x, mad(B_norm.x, scaledN.y, lmul(N_norm.x, nz))),
        mad(T_norm.y, scaledN.x, mad(B_norm.y, scaledN.y, lmul(N_norm.y, nz))),
        mad(T_norm.z, scaledN.x, mad(B_norm.z, scaledN.y, lmul(N_norm.z, nz))));
    float wnLen2 = mad(wnRaw.z, wnRaw.z, mad(wnRaw.x, wnRaw.x, wnRaw.y * wnRaw.y));
    float3 wn = lmul3s(wnRaw, rsqrt(wnLen2));

    // --- Uniform sRGB -> linear tint & global constants (0x092c..0x0c44) ---
    float3 tintLin = srgb_to_linear_3(float3(c98_a4.z, c98_a4.w, ca8_b));

    float4 g130_13c   = asfloat(buf_t0_6e0.Load4(raw_addr(t0_6e0_base, 0x0130u)));
    float2 g140_144   = asfloat(buf_t0_6e0.Load2(raw_addr(t0_6e0_base, 0x0140u)));
    float  g64_e8     = asfloat(buf_t0_640.Load(raw_addr(t0_640_base, 0x00e8u)));
#ifndef XIAOHU_TRUNK_DRY_FAST
    uint   g64_224    = buf_t0_640.Load(raw_addr(t0_640_base, 0x0224u));
#endif
    uint   g_frameIdx = buf_t0_6e0.Load(raw_addr(t0_6e0_base, 0x05f0u));
    float2 g6c0       = asfloat(buf_t0_6e0.Load2(raw_addr(t0_6e0_base, 0x06c0u)));
    uint   voxFlags   = buf_t0_120.Load(raw_addr(t0_120_base, 0x0028u));
    uint   invertFlag = buf_t1_020.Load(raw_addr(t1_020_base, 0x0020u));

    // View vector, NdotV, grazing roughness boost.
    float  camRayLen2 = mad(camRay.z, camRay.z, mad(camRay.x, camRay.x, camRay.y * camRay.y));
    float  negInvRayLen = -rsqrt(camRayLen2);
    float3 V = lmul3s(camRay, negInvRayLen);
    float  ndotv = mad(-wn.z, -V.z, mad(wn.x, V.x, -lmul(wn.y, -V.y)));
    float  omNdotV = saturate(1.0f - ndotv);
    float  om2 = omNdotV * omNdotV;
    float  om4 = om2 * om2;
    float  om8 = om4 * om4;
    float  om10 = om8 * om2;
    float  grazingRough = lmul_lhs(om10, mad(c4c.w + 1.0f, roughness, -roughness));

    // Wetness factor.
    float upMask = saturate(asfloat(0x3fc4ec4fu) * mad(-g64_e8, 1.0f, N_raw.z));
#ifdef XIAOHU_TRUNK_DRY_FAST
    float wetClamp = med3_f32(wetSamp, wetLo, wetHi);
#else
    float wetClamp = med3_f32(wetSamp, f16tof32(g64_224 & 0xffffu), f16tof32(g64_224 >> 16u));
    float wetScale = mad(asfloat(0x3f010101u), 1.0f, -f16tof32(g64_1f8 >> 16u));
#endif
    float wetProd = lmul(lmul_lhs(upMask, lmul(wetClamp, rainVis)), wetScale);
    float wet = select(objWetFlag <= 0.0f, wetProd, 0.0f);
    float dryBias = saturate(10.0f * (-wet) + 1.0f);
    float wetFinal = med3_f32(mad(-dryBias, c4c.z, wet), -1.0f, 1.0f);

    // Vertex-color tint & decal blend.
    float3 vc = mad(tintLin - inp.color1.xyz, c98_a4.y, inp.color1.xyz);
    float3 albedo = lmul3(albedoDet, vc);
    float  luma = lmul(c20.y, mad(asfloat(0x3d93a92au), albedo.b,
                                  mad(asfloat(0x3e59999au), albedo.r, asfloat(0x3f372474u) * albedo.g)));
    float  decalW = lmul(c20.x, inp.color2.w);
    albedo = mad(mad(luma, inp.color2.rgb, -albedo), decalW, albedo);

    // Distance bias curve (0x0aa4..0x0ca8, branchless).
    float invRange = safe_rcp_posinf(g130_13c.w - g130_13c.z);
    float distT = saturate(lmul(invRange, inp.pos.w - g130_13c.z));
    float biasK0 = 1.0f - sqrt(abs(g140_144.x));
    float biasK = (g140_144.x > 0.0f) ? (1.0f / biasK0) : biasK0;
    float dBias = lmul(g140_144.y - distT, biasK);
    float curveA = lmul(lmul_lhs(distT, g140_144.y), 1.0f / (dBias + distT));
    float curveB = mad(lmul(1.0f - g140_144.y, distT - 1.0f), 1.0f / ((asfloat(0x3f800008u) - distT) - dBias), 1.0f);
    float curveSat = saturate(select(g140_144.y > distT, curveA, curveB));

    // Cavity / porosity term & raw geometric NdotV.
    float cavPor = lmul(
        mad(g130_13c.y - g130_13c.x, curveSat, g130_13c.x),
        c4c.y + lmul(c4c.x, (orm.z + asfloat(0xbefcfcfdu)) + cavityMod));
    float rawNdotV = max(asfloat(0x3e31ceafu), mad(N_raw.z, V.z, mad(N_raw.x, V.x, mad(N_raw.y, V.y, 0.0f))));

    // Motion vectors (SV_Target4.xy).
    float  invPrevW = 1.0f / inp.prevClip.w;
    float2 mv = float2(
        (lmul(inp.prevClip.x, invPrevW) - inp.pos.x) + (cam44.x * 0.5f),
        (lmul(inp.prevClip.y, invPrevW) - inp.pos.y) + (cam44.y * 0.5f));

    // Dither #1 for G-buffer porosity & wetness quantization.
    float ign1 = ign_dither(inp.pos.xy, g_frameIdx, 19u);
    float ditherOffset = mad(ign1, asfloat(0x3c008081u), asfloat(0xbb808081u));

    // --- Specular AA (0x0df4..0x0eb8) ---
    float roughFinal = grazingRough + roughness;
    [branch]
    if (!(specAAStrength <= 0.0f))
    {
        float3 wn0 = QuadReadLaneAt(wn, 0);
        float3 dnx = QuadReadLaneAt(wn, 1) - wn0;
        float3 dny = QuadReadLaneAt(wn, 2) - wn0;
        float  dnx2 = mad(dnx.z, dnx.z, mad(dnx.x, dnx.x, dnx.y * dnx.y));
        float  dny2 = mad(dny.z, dny.z, mad(dny.x, dny.x, dny.y * dny.y));
        float  dn2 = dny2 + dnx2;
        float  g_aaScale = asfloat(buf_t0_6e0.Load(raw_addr(t0_6e0_base, 0x0620u))) + 1.0f;
        float  var = min(asfloat(0x3e3851ecu), lmul(lmul(specAAStrength * asfloat(0x3e22f983u), dn2), g_aaScale));
        roughFinal = saturate(sqrt(var) + roughFinal);
    }
    float smoothness = 1.0f - roughFinal;

    // --- G-Buffer packing (0x0eb8..0x10b0) ---
    float c18 = lmul(cavPor, 1.0f / lmul(rawNdotV * asfloat(0x40384a12u), g130_13c.y));
    float sgnSqrt = asfloat((asuint(c18) & 0x80000000u) | (asuint(sqrt(abs(c18))) & 0x7fffffffu));
    float mrt3_x = saturate(saturate(mad(sgnSqrt, 0.5f, 0.5f)) + ditherOffset);

    // 24-bit Oct12 normal encoding (MRT1.yzw) with exact FMad matching orig.
    float invL1 = 1.0f / ((abs(wn.y) + abs(wn.x)) + abs(wn.z));
    float ox = lmul(wn.x, invL1);
    float oy = lmul(wn.y, invL1);
    float negZ = saturate(lmul(wn.z, -invL1));
    float fx = mad(wn.x, invL1, (0.0f <= ox) ? negZ : -negZ);
    float fy = mad(wn.y, invL1, (0.0f <= oy) ? negZ : -negZ);
    uint  qx = (uint)mad(asfloat(0x44fff000u), fx, asfloat(0x44fff000u));
    uint  qy = (uint)mad(asfloat(0x44fff000u), fy, asfloat(0x44fff000u));
    uint  packed24 = (qy << 12u) | qx;
    float mrt1_y = (float)(qx & 0xffu) * INV_255;
    float mrt1_z = (float)((packed24 >> 8u) & 0xffu) * INV_255;
    float mrt1_w = (float)((packed24 >> 16u) & 0xffu) * INV_255;

    // Diffuse / specular split (MRT0, MRT2).
    float  maxAlb = max(max(albedo.r, albedo.g), albedo.b);
    float  invG6c0 = safe_rcp_posinf(g6c0.y - g6c0.x);
    float  tAlb = saturate(lmul(invG6c0, maxAlb - g6c0.x));
    float  f0Base = saturate(mad(c5c.x, asfloat(0x3d23d70au), asfloat(0x3d23d70au)));
    float  metal = specRough.x;
    float  oneMinusMetal = saturate(1.0f - metal);
    float3 diffAlb = float3(
        lmul_lhs(oneMinusMetal, albedo.r),
        lmul_lhs(oneMinusMetal, albedo.g),
        lmul_lhs(oneMinusMetal, albedo.b));
    float  mrt0_w = hasSpecDetail ? asfloat(0x3ca0a0a1u) : 0.0f;

    float3 f0Term = mad(-tAlb, f0Base, albedo);
    float  baseScale = mad(-tAlb, f0Base, 1.0f);
    float3 specR = mad(metal, -f0Term, baseScale);
    float3 mrt2_rgb = sqrt(1.0f - sqrt(specR));
    float  mrt2_w = hasSpecDetail ? specDetailParam : 0.5f;

    float mrt3_y = saturate(ditherOffset + wetFinal);
    float mrt3_z = (float)(objIdx & 0xffu) * INV_255;
    float mrt3_w = (float)((objIdx >> 8u) & 0xffu) * INV_255;

    // --- Optional voxel cutout (0x10b4..0x1508; sunk when disabled) ---
    float voxelVis = 1.0f;
    [branch]
    if ((voxFlags & 1u) != 0u)
    {
        ByteAddressBuffer buf_t0_b20; uint t0_b20_base;
        ByteAddressBuffer buf_t0_320; uint t0_320_base;
        open_raw_view(list_word(t0, 0x0b20u), buf_t0_b20, t0_b20_base);
        open_raw_view(list_word(t0, 0x0320u), buf_t0_320, t0_320_base);

        uint voxObjId = buf_t0_b20.Load(raw_addr(t0_b20_base, objIdx * 48u + 36u)) & 0xffffu;
        uint objOff   = voxObjId * 0x4cu;
        uint objFlags = buf_t0_320.Load(raw_addr(t0_320_base, objOff + 0x48u));

        [branch]
        if ((objFlags & 16u) == 0u)
        {
            ByteAddressBuffer buf_t0_8e0; uint t0_8e0_base;
            open_raw_view(list_word(t0, 0x08e0u), buf_t0_8e0, t0_8e0_base);
            uint  boxCount = buf_t0_320.Load(raw_addr(t0_320_base, objOff));
            uint  nBoxes   = min(boxCount, 512u); // Exact 512-iter cap matching orig (prevents TDR hang).
            float maxDist  = max(asfloat(buf_t0_120.Load(raw_addr(t0_120_base, 0x0020u))), 0.0f);

            bool   hitBox   = false;
            float  hitDist  = 1.0f;
            float3 hitVPos  = float3(0.0f, 0.0f, 0.0f);
            uint3  hitDim   = uint3(0u, 0u, 0u);
            uint   hitBase  = 0u;

            [loop]
            for (uint bi = 0u; bi < nBoxes; ++bi)
            {
                uint boxIdx = buf_t0_320.Load(raw_addr(t0_320_base, objOff + 4u + (bi << 2u)));
                uint boxOff = boxIdx * 0x54u;

                uint   bitBase = buf_t0_8e0.Load(raw_addr(t0_8e0_base, boxOff));
                float4 r0 = asfloat(buf_t0_8e0.Load4(raw_addr(t0_8e0_base, boxOff + 0x04u)));
                float4 r1 = asfloat(buf_t0_8e0.Load4(raw_addr(t0_8e0_base, boxOff + 0x14u)));
                float4 r2 = asfloat(buf_t0_8e0.Load4(raw_addr(t0_8e0_base, boxOff + 0x24u)));
                uint4  r3 = buf_t0_8e0.Load4(raw_addr(t0_8e0_base, boxOff + 0x34u));
                float3 boxMax = asfloat(buf_t0_8e0.Load3(raw_addr(t0_8e0_base, boxOff + 0x44u)));

                uint   dimX = r3.x & 0x3ffu;
                uint   dimY = (r3.x >> 10u) & 0x3ffu;
                uint   dimZ = (r3.x >> 20u) & 0x3ffu;
                float3 boxMin = asfloat(r3.yzw);
                float3 fdim = float3((float)dimX, (float)dimY, (float)dimZ);

                float3 dp = relPos - float3(r0.w, r1.w, r2.w);
                float  lx = mad(r2.x, dp.z, mad(r1.x, dp.y, lmul(r0.x, dp.x)));
                float  ly = mad(r2.y, dp.z, mad(r1.y, dp.y, lmul(r0.y, dp.x)));
                float  lz = mad(r2.z, dp.z, mad(r1.z, dp.y, lmul(r0.z, dp.x)));

                float3 cellSize = lmul3(boxMax - boxMin, float3(1.0f / fdim.x, 1.0f / fdim.y, 1.0f / fdim.z));
                float3 invCell  = float3(rcp_rounded(cellSize.x), rcp_rounded(cellSize.y), rcp_rounded(cellSize.z));
                float3 vpos     = lmul3(float3(lx, ly, lz) - boxMin, invCell);

                bool inside = (0.0f <= vpos.x) & (0.0f <= vpos.y) & (0.0f <= vpos.z) &
                              (vpos.x < fdim.x) & (vpos.y < fdim.y) & (vpos.z < fdim.z);
                float dist;
                if (inside)
                {
                    float3 dEdge = lmul3(min(fdim - vpos, vpos), cellSize);
                    dist = 0.0f - min(min(dEdge.x, dEdge.y), dEdge.z);
                }
                else
                {
                    float3 clamped = float3(
                        med3_f32(vpos.x, 0.0f, fdim.x),
                        med3_f32(vpos.y, 0.0f, fdim.y),
                        med3_f32(vpos.z, 0.0f, fdim.z));
                    float3 dOut = lmul3(vpos - clamped, cellSize);
                    dist = sqrt(mad(dOut.z, dOut.z, mad(dOut.y, dOut.y, dOut.x * dOut.x)));
                }

                if (bitBase != 0xffffffffu && dist <= maxDist)
                {
                    hitBox  = true;
                    hitDist = dist;
                    hitVPos = vpos;
                    hitDim  = uint3(dimX, dimY, dimZ);
                    hitBase = bitBase;
                    break;
                }
            }

            if (hitBox && hitDist <= 0.0f)
            {
                float expPow = asfloat(buf_t0_120.Load(raw_addr(t0_120_base, 0x000cu)));
                int3  cell = int3((int)floor(hitVPos.x), (int)floor(hitVPos.y), (int)floor(hitVPos.z));
                float3 offBase = 0.5f - hitVPos;

                // Prefetch the 3x3x3 occupancy bits in (oz, oy, ox) order with a 1-word cache
                // (adjacent X-neighbors share the same 32-bit word: 27 -> ~9-11 raw loads).
                uint occMask    = 0u;
                uint cachedOff  = 0xffffffffu;
                uint cachedWord = 0u;

                [loop]
                for (int oz = -1; oz <= 1; ++oz)
                {
                    int pz = cell.z + oz;
                    if ((uint)pz >= hitDim.z) continue;
                    uint zRow = (uint)pz * hitDim.y;

                    [loop]
                    for (int oy = -1; oy <= 1; ++oy)
                    {
                        int py = cell.y + oy;
                        if ((uint)py >= hitDim.y) continue;
                        uint rowBase = (zRow + (uint)py) * hitDim.x;
                        uint yzBit   = (uint)((oy + 1) * 3 + (oz + 1));

                        [loop]
                        for (int ox = -1; ox <= 1; ++ox)
                        {
                            int px = cell.x + ox;
                            if ((uint)px < hitDim.x)
                            {
                                uint bitIdx  = rowBase + (uint)px;
                                uint wordOff = ((bitIdx >> 3u) & 0x1ffffffcu) + hitBase;
                                if (wordOff != cachedOff)
                                {
                                    cachedOff  = wordOff;
                                    cachedWord = buf_t0_ac0.Load(raw_addr(t0_ac0_base, wordOff));
                                }
                                if ((cachedWord & (1u << (bitIdx & 31u))) != 0u)
                                {
                                    occMask |= 1u << ((uint)((ox + 1) * 9) + yzBit);
                                }
                            }
                        }
                    }
                }

                // Accumulate weights in exact console (ox, oy, oz) order for 0-ULP FP parity.
                float totalW = 0.0f;
                float occW   = 0.0f;
                uint  bitPos = 0u;

                [loop]
                for (int ox = -1; ox <= 1; ++ox)
                {
                    float dx  = offBase.x + (float)(cell.x + ox);
                    float dx2 = dx * dx;

                    [loop]
                    for (int oy = -1; oy <= 1; ++oy)
                    {
                        float dy   = offBase.y + (float)(cell.y + oy);
                        float dxy2 = mad(dy, dy, dx2);

                        [loop]
                        for (int oz = -1; oz <= 1; ++oz)
                        {
                            float dz = offBase.z + (float)(cell.z + oz);
                            float r  = sqrt(mad(dz, dz, dxy2));
                            float w  = exp2(lmul(expPow, log2(saturate(asfloat(0xbf2aaaabu) * (r - 1.5f)))));
                            if ((occMask & (1u << bitPos)) != 0u)
                            {
                                occW = w + occW;
                            }
                            totalW = w + totalW;
                            ++bitPos;
                        }
                    }
                }
                voxelVis = mad(-occW, 1.0f / totalW, 1.0f);
            }
        }
    }

    // --- Dithered discard & 5 MRT exports (0x150c..0x162c) ---
    float fadeInv  = mad(-voxelVis, inp.alphaFade.x, 1.0f);
    float fadeNorm = lmul(voxelVis, inp.alphaFade.x);
    float thresh   = (invertFlag != 0u) ? fadeInv : fadeNorm;
    float ign2     = ign_dither(inp.pos.xy, g_frameIdx, 9u);

    if (ign2 > thresh)
    {
        discard;
    }

    PsOutput outp;
    outp.mrt0 = float4(sanitize_export(diffAlb.r), sanitize_export(diffAlb.g), sanitize_export(diffAlb.b), mrt0_w);
    outp.mrt1 = float4(sanitize_export(smoothness), mrt1_y, mrt1_z, mrt1_w);
    outp.mrt2 = float4(sanitize_export(mrt2_rgb.r), sanitize_export(mrt2_rgb.g), sanitize_export(mrt2_rgb.b), mrt2_w);
    outp.mrt3 = float4(mrt3_x, mrt3_y, mrt3_z, mrt3_w);
    outp.mrt4 = mv;
    return outp;
}
