// Shared native SM 6.6 mesh shader implementation for foliage geometry passes:
//   - adc5c689b0552cc2.mesh.hlsl (FOLIAGE_SKINNED 0, rigid foliage)
//   - 89a622617919c92a.mesh.hlsl (FOLIAGE_SKINNED 1, skinned foliage)
//
// Written directly from the console NGG mesh programs, preserving:
//   - Exact binding interface (user data b0 space0, t252/t253/t3 space1, s0 space0, SM 6.6 heaps)
//   - Exact 11-element / 10-vector vertex output signature and zero per-primitive outputs
//   - Exact dynamic SetMeshOutputCounts(emitVerts, emitPrims) and stale-register parity
//   - Exact quantized 24-24-16 vertex unpacking, octahedral TBN decoding, 4-bone skinning (curr & prev)
//   - Exact 32-meter world-cell precision subtraction
//   - Exact 24-bit PRNG hashes, 4-table cantilever branch bending, wind field evaluation (256-iter
//     gust/zone loop bounds), and leaf micro-flutter
//   - Exact NaN/Inf/denormal/-0 parity via branchless FP-pipe lmul/lmul1 + -Gis
//
// No [noinline]: AMD drivers reject leftover DXIL function calls.

#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#include "list_words.hlsli"

#if defined(XIAOHU_LEAF_FAR_WIND) && !defined(XIAOHU_GROUP_VOTE) && !defined(XIAOHU_FAR_LEAVES) && !defined(XIAOHU_SHORT_CHAIN) && !defined(XIAOHU_SHORT_PAIR)
#define XIAOHU_LEAF_FAR_WIND_ACTIVE 1
#endif

// Both of the other builds at once (`short-pair/`).
#ifdef XIAOHU_SHORT_PAIR
#define XIAOHU_SHORT_CHAIN
#define XIAOHU_PAIR_HALVES
#endif

XIAOHU_USER_DATA(ud, 5)

XIAOHU_TABLE_LISTS(table_lists)
ByteAddressBuffer view_shifts : register(t253, space1);
ByteAddressBuffer geom_vb     : register(t3, space1);
SamplerState      s0          : register(s0, space0);

static const uint  MAX_BYTE    = 2147483584u;
static const uint  MAX_ELEMENT = 134217727u;

static const uint  PRNG_MUL    = 0x00c083c5u;
static const uint  PRNG_ADD    = 0x3c6ef35fu;
static const uint  PRNG_ADD2   = 0x4cdf5a75u;

static const float FLT_MIN     = asfloat(0x00800000u); // 2^-126
static const float INV_2P24    = asfloat(0x33800000u); // 2^-24
static const float INV_2P23    = asfloat(0x34000000u); // 2^-23
static const float INV_255     = asfloat(0x3b808081u); // 1/255
static const float INV_127     = asfloat(0x3c010204u); // 1/127
static const float INV_2PI     = 0.15915494f;
static const float CENTI       = asfloat(0x3c23d70au); // 0.01f
static const float EPS_SMALL   = asfloat(0x38d1b717u); // 1e-4f
static const float EPS_MED     = asfloat(0x3a83126fu); // 1e-3f

// Cantilever bending polynomial coefficients (32 dwords copied dword-for-dword from @code[0..31]):
//   disp(t)  = c0 * t^2 + c1 * t^4
//   slope(t) = (d0 + d1 * t^2) * t / max(len, 1e-4)
static const float BEND_C0[8] = {
    asfloat(0x3e633333u), asfloat(0x3eaa4a8cu), asfloat(0x3ebfc7c5u), asfloat(0x3ebac92au),
    asfloat(0x3e99999au), asfloat(0x3e6147aeu), asfloat(0x3df5c28fu), 0.0f
};
static const float BEND_C1[8] = {
    asfloat(0x3f41080bu), asfloat(0x3ecc3fc4u), asfloat(0x3e0488c6u), asfloat(0x3cc955b4u),
    0.0f,                 asfloat(0xbc23d70au), asfloat(0xbca3d70au), 0.0f
};
static const float BEND_D0[8] = {
    asfloat(0x3ee33333u), asfloat(0x3f2a4a8cu), asfloat(0x3f3fc7c5u), asfloat(0x3f3ac92au),
    asfloat(0x3f19999au), asfloat(0x3ee147aeu), asfloat(0x3e75c28fu), 0.0f
};
static const float BEND_D1[8] = {
    asfloat(0x4041080bu), asfloat(0x3fcc3fc4u), asfloat(0x3f0488c6u), asfloat(0x3dc955b4u),
    0.0f,                 asfloat(0xbd23d70au), asfloat(0x3da3d70au), 0.0f
};

// Table 1 byte offsets differ between rigid (0) and skinned (1) due to 3 skinning buffers.
#if FOLIAGE_SKINNED
static const uint T1_RIGS        = 0x0000u;
static const uint T1_SKIN_INFO   = 0x0020u;
static const uint T1_PREV_MATS   = 0x0040u;
static const uint T1_DRAW_PARAMS = 0x0060u;
static const uint T1_PREV_BONES  = 0x0080u;
static const uint T1_CURR_MATS   = 0x00a0u;
static const uint T1_MESHLETS    = 0x00c0u;
static const uint T1_PASS_CB     = 0x00e0u;
static const uint T1_CURR_BONES  = 0x0100u;
static const uint T1_INST_PACK   = 0x0120u;
static const uint T1_VIS_MASK    = 0x0140u;
static const uint T1_CURVE_1D    = 0x0160u;
static const uint T1_VIEW_CB     = 0x0180u;
#else
static const uint T1_RIGS        = 0x0000u;
static const uint T1_PREV_MATS   = 0x0040u;
static const uint T1_DRAW_PARAMS = 0x0060u;
static const uint T1_CURR_MATS   = 0x0080u;
static const uint T1_MESHLETS    = 0x00a0u;
static const uint T1_PASS_CB     = 0x00c0u;
static const uint T1_INST_PACK   = 0x00e0u;
static const uint T1_VIS_MASK    = 0x0100u;
static const uint T1_CURVE_1D    = 0x0120u;
static const uint T1_VIEW_CB     = 0x0140u;
#endif

// ---- Descriptor & Raw/CBV Helpers ----

uint table_entry(uint tableBase, uint byteOff)
{
    return table_lists.Load(((tableBase + byteOff) >> 5u) << 2u);
}

uint tex_slot(uint e)  { return min(e, NULL_SLOT); }
uint heap_slot(uint i) { return min(i & 0x07ffffffu, TITLE_LIMIT); }

struct RawView
{
    uint slot;
    uint shift;
};

RawView make_raw(uint e)
{
    RawView r;
    bool placed = (e >> 31u) != 0u;
    r.slot = select(placed, HEAP_VIEW_SLOT, min(e, NULL_SLOT));
    uint shiftIdx = select(placed, 0u, min(e, 2097151u));
    uint viewShift = view_shifts.Load(shiftIdx << 2u);
    uint placedShift = (e << 4u) | ((e >> 26u) & 12u);
    r.shift = select(placed, placedShift, viewShift);
    return r;
}

uint raw_addr(RawView r, uint off)
{
    return min(max(off + r.shift, off), MAX_BYTE);
}

uint   raw_u1(RawView r, uint off) { ByteAddressBuffer b = ResourceDescriptorHeap[r.slot]; return b.Load(raw_addr(r, off)); }
uint2  raw_u2(RawView r, uint off) { ByteAddressBuffer b = ResourceDescriptorHeap[r.slot]; return b.Load2(raw_addr(r, off)); }
uint3  raw_u3(RawView r, uint off) { ByteAddressBuffer b = ResourceDescriptorHeap[r.slot]; return b.Load3(raw_addr(r, off)); }
uint4  raw_u4(RawView r, uint off) { ByteAddressBuffer b = ResourceDescriptorHeap[r.slot]; return b.Load4(raw_addr(r, off)); }
float  raw_f1(RawView r, uint off) { return asfloat(raw_u1(r, off)); }
float2 raw_f2(RawView r, uint off) { return asfloat(raw_u2(r, off)); }
float3 raw_f3(RawView r, uint off) { return asfloat(raw_u3(r, off)); }
float4 raw_f4(RawView r, uint off) { return asfloat(raw_u4(r, off)); }

struct CbvView
{
    uint slot;
    uint base;
};

CbvView make_cbv(uint e)
{
    CbvView c;
    bool placed = (e >> 31u) != 0u;
    c.slot = select(placed, HEAP_VIEW_SLOT, min(e, NULL_SLOT));
    c.base = select(placed, e << 4u, 0u);
    return c;
}

uint cbv_addr(CbvView c, uint off)
{
    return min(c.base + off, MAX_BYTE);
}

uint   cbv_u1(CbvView c, uint off) { ByteAddressBuffer b = ResourceDescriptorHeap[c.slot]; return b.Load(cbv_addr(c, off)); }
uint4  cbv_u4(CbvView c, uint off) { ByteAddressBuffer b = ResourceDescriptorHeap[c.slot]; return b.Load4(cbv_addr(c, off)); }
float  cbv_f1(CbvView c, uint off) { return asfloat(cbv_u1(c, off)); }
float4 cbv_f4(CbvView c, uint off) { return asfloat(cbv_u4(c, off)); }

// ---- Legacy-Multiply & Exact Math Helpers ----

float lmul1(float a, float b)
{
    return select(abs(a) < FLT_MIN, 0.0f, a * b);
}

float2 lmul1_2(float2 a, float2 b)
{
    return select(abs(a) < FLT_MIN, float2(0.0f, 0.0f), a * b);
}

float4 lmul1_4(float4 a, float4 b)
{
    return select(abs(a) < FLT_MIN, float4(0.0f, 0.0f, 0.0f, 0.0f), a * b);
}

float lmul(float a, float b)
{
    return select(min(abs(a), abs(b)) < FLT_MIN, 0.0f, a * b);
}

float2 lmul2(float2 a, float2 b)
{
    return select(min(abs(a), abs(b)) < FLT_MIN, float2(0.0f, 0.0f), a * b);
}

float3 lmul3(float3 a, float3 b)
{
    return select(min(abs(a), abs(b)) < FLT_MIN, float3(0.0f, 0.0f, 0.0f), a * b);
}

float4 lmul4(float4 a, float4 b)
{
    return select(min(abs(a), abs(b)) < FLT_MIN, float4(0.0f, 0.0f, 0.0f, 0.0f), a * b);
}

float frac_exact(float x)
{
    float f = frac(x);
    return (f >= 1.0f) ? asfloat(0x3f7fffffu) : f;
}

float ieee_rcp(float x)
{
    precise float r = 1.0f / x;
    return r;
}

float dot3_xyz(float3 a, float3 b)
{
    return mad(a.z, b.z, mad(a.y, b.y, lmul(a.x, b.x)));
}

float dot3_yxz(float3 a, float3 b)
{
    return mad(a.z, b.z, mad(a.x, b.x, lmul(a.y, b.y)));
}

float dot3_zyx(float3 a, float3 b)
{
    return mad(a.x, b.x, mad(a.y, b.y, lmul(a.z, b.z)));
}

float dot2_yx(float2 a, float2 b)
{
    return mad(a.x, b.x, lmul(a.y, b.y));
}

float3 cross_exact(float3 a, float3 b)
{
    return float3(
        mad(a.y, b.z, -lmul(a.z, b.y)),
        mad(a.z, b.x, -lmul(a.x, b.z)),
        mad(a.x, b.y, -lmul(a.y, b.x))
    );
}

bool ord_ne_zero(float x)
{
    return (x < 0.0f) || (x > 0.0f);
}

uint mad_u24(uint a, uint b, uint c)
{
    return (a & 0x00ffffffu) * (b & 0x00ffffffu) + c;
}

float unorm8_f(uint byteVal)
{
    precise float f = float(byteVal);
    precise float lo = f * asfloat(0x33808081u);
    precise float v = mad(f, asfloat(0x3b808000u), lo);
    return (byteVal == 255u) ? 1.0f : v;
}

float4 unpack_unorm8x4(uint w)
{
    return float4(
        unorm8_f(w & 0xffu),
        unorm8_f((w >> 8u) & 0xffu),
        unorm8_f((w >> 16u) & 0xffu),
        unorm8_f(w >> 24u)
    );
}

float3 unpack_unorm8x3(uint w)
{
    return float3(
        unorm8_f(w & 0xffu),
        unorm8_f((w >> 8u) & 0xffu),
        unorm8_f((w >> 16u) & 0xffu)
    );
}

float snorm16_f(int s)
{
    precise float f = float(s);
    precise float lo = f * asfloat(0x30800100u);
    precise float v = mad(f, asfloat(0x38000000u), lo);
    return (s >= 32767) ? 1.0f : ((s <= -32767) ? -1.0f : v);
}

float2 unpack_snorm16x2(uint w)
{
    int lo = int(w << 16u) >> 16;
    int hi = int(w) >> 16;
    return float2(snorm16_f(lo), snorm16_f(hi));
}

float3 oct_decode_unit(float u, float v)
{
    float z = (1.0f - abs(u)) - abs(v);
    float t = saturate(-z);
    float x = u + select(u >= 0.0f, -t, t);
    float y = v + select(v >= 0.0f, -t, t);
    float invLen = rsqrt(mad(z, z, mad(x, x, lmul(y, y))));
    return lmul3(float3(x, y, z), float3(invLen, invLen, invLen));
}

void decode_tbn(uint packedNT, out float3 N, out float3 T, out float bitanSign)
{
    if (int(packedNT) < 0)
    {
        float u = mad(asfloat(0x3b002008u), float(packedNT & 0x3ffu), -1.0f);
        float v = mad(asfloat(0x3b002008u), float((packedNT >> 10u) & 0x3ffu), -1.0f);
        float z = (1.0f - abs(u)) - abs(v);
        float t = saturate(-z);
        float x = u + select(u >= 0.0f, -t, t);
        float y = v + select(v >= 0.0f, -t, t);
        float invLen = rsqrt(mad(z, z, mad(x, x, lmul(y, y))));
        N = lmul3(float3(x, y, z), float3(invLen, invLen, invLen));

        float ang = mad(float((packedNT >> 20u) & 0x3ffu), asfloat(0x3bc9422cu), asfloat(0xc0490fdbu));
        float cyc = lmul(INV_2PI, ang);
        float fCyc = mad(ang, INV_2PI, -trunc(cyc));
        float rCyc = select(fCyc == 0.0f, fCyc, fCyc - round(fCyc));
        float rad = rCyc * asfloat(0x40c90fdbu);
        float aCyc = abs(rCyc);
        float s = select(aCyc == 0.5f, 0.0f, sin(rad));
        float c = select(aCyc == 0.25f, 0.0f, cos(rad));

        float sg = select(N.z >= 0.0f, 1.0f, -1.0f);
        float invDen = ieee_rcp(mad(invLen, z, sg));
        float sgNx = lmul(sg, N.x);
        float nyInv = lmul(N.y, invDen);
        float nxInv = lmul(N.x, invDen);
        float xyInv = lmul(nyInv, N.x);

        float b1x = mad(nxInv, sgNx, -1.0f);
        float b1y = lmul(sg, xyInv);
        float b1z = sgNx;

        float b2x = xyInv;
        float b2y = mad(nyInv, N.y, -sg);
        float b2z = N.y;

        T = float3(
            mad(b1x, c, -lmul1(s, b2x)),
            mad(b1y, c, -lmul1(s, b2y)),
            mad(b1z, c, -lmul1(s, b2z))
        );
    }
    else
    {
        float nu = mad(asfloat(0x3c008081u), float(packedNT & 0xffu), -1.0f);
        float nv = mad(asfloat(0x3c008081u), float((packedNT >> 8u) & 0xffu), -1.0f);
        float tu = mad(asfloat(0x3c810204u), float((packedNT >> 16u) & 0x7fu), -1.0f);
        float tv = mad(asfloat(0x3c810204u), float((packedNT >> 23u) & 0x7fu), -1.0f);
        N = oct_decode_unit(nu, nv);
        T = oct_decode_unit(tu, tv);
    }
    bitanSign = select(((packedNT >> 30u) & 1u) != 0u, -1.0f, 1.0f);
}

float3 adjust_world_origin(float3 worldTrans, float3 camOff, float2 cellXY)
{
    float qx = trunc(0.03125f * worldTrans.x);
    float qy = trunc(0.03125f * worldTrans.y);
    return float3(
        mad(32.0f, qx - cellXY.x, mad(-32.0f, qx, worldTrans.x - camOff.x)),
        mad(32.0f, qy - cellXY.y, mad(-32.0f, qy, worldTrans.y - camOff.y)),
        worldTrans.z - camOff.z
    );
}

uint hash_instance_pos(float3 worldTrans)
{
    uint hx = uint(int(worldTrans.x * 10.0f)) * 0x915f77f5u;
    uint hy = uint(int(worldTrans.y * 10.0f)) * 0x915f77f5u + PRNG_ADD;
    uint hz = uint(int(worldTrans.z * 10.0f)) * 0x915f77f5u + PRNG_ADD;
    hx = hy * hz + hx + PRNG_ADD;
    hy = hx * hz + hy;
    hz = hx * hy + hz;
    hy ^= (hy >> 16u);
    hz ^= (hz >> 16u);
    return ((hx >> 16u) ^ hx) + hy * hz;
}

void prng_branch_uv(uint seed, float baseU, float baseV, out float2 uvBase, out float2 randDir, out uint nextSeed)
{
    uint s1 = mad_u24(PRNG_MUL, seed, PRNG_ADD);
    uint s2 = mad_u24(PRNG_MUL, s1, PRNG_ADD);
    s1 = mad_u24(PRNG_MUL, s2, s1);
    s2 = mad_u24(PRNG_MUL, s1, s2);
    s1 ^= (s1 >> 12u);
    s2 ^= (s2 >> 12u);
    uint a1 = mad_u24(PRNG_MUL, s2, s1);
    uint b1 = mad_u24(PRNG_MUL, a1, s2);
    uint rY = (b1 & 0x00ffffffu) ^ (b1 >> 12u);
    uint rXstate = a1 ^ (a1 >> 12u);
    uint rX = rXstate & 0x00ffffffu;

    uvBase = float2(
        (float(rX) + baseU) * INV_2P24,
        (float(rY) + baseV) * INV_2P24
    );

    uint t1 = mad_u24(PRNG_MUL, rXstate, PRNG_ADD);
    uint t2 = mad_u24(PRNG_MUL, t1, PRNG_ADD);
    t1 = mad_u24(PRNG_MUL, t2, t1);
    t2 = mad_u24(PRNG_MUL, t1, t2);
    t1 ^= (t1 >> 12u);
    t2 ^= (t2 >> 12u);
    uint a2 = mad_u24(PRNG_MUL, t2, t1);
    uint b2 = mad_u24(PRNG_MUL, a2, t2);
    uint dY = (b2 & 0x00ffffffu) ^ (b2 >> 12u);
    uint dXstate = a2 ^ (a2 >> 12u);
    uint dX = dXstate & 0x00ffffffu;

    float2 d = float2(mad(INV_2P23, float(dX), -1.0f), mad(INV_2P23, float(dY), -1.0f));
    float invD = rsqrt(mad(d.x, d.x, d.y * d.y));
    randDir = lmul2(d, float2(invD, invD));
    nextSeed = dXstate;
}

uint get_rig_byte(uint2 packed, uint idx)
{
    if (idx >= 8u) return 0u;
    uint word = (idx < 4u) ? packed.x : packed.y;
    return (word >> ((idx & 3u) * 8u)) & 0xffu;
}

// ---- Wind Field Context ----

struct WindContext
{
    RawView windStateBuf;   // T0[0x380] (stride 0x2a8: [0]=curr, [1]=prev)
    RawView gustBufCurr;    // T0[0x400]
    RawView gustBufPrev;    // T0[0x7c0]
    RawView zoneBuf;        // T0[0xa60]
    RawView maskTileBuf;    // T0[0x940]
    RawView timeBuf;        // T0[0x6e0]
    RawView rigBuf;         // T1[0x000]
    RawView passCbBuf;      // T1[T1_PASS_CB]
    CbvView materialCb;     // T2[0x000]

    uint tex3dLocalRgbaCurr; // T0[0x1700]
    uint tex3dLocalRgbCurr;  // T0[0x0f60]
    uint tex3dGlobalCurr;    // T0[0x14c0]
    uint tex3dMidCurr;       // T0[0x1360]

    uint tex3dLocalRgbaPrev; // T0[0x0fa0]
    uint tex3dLocalRgbPrev;  // T0[0x10e0]
    uint tex3dGlobalPrev;    // T0[0x1600]
    uint tex3dMidPrev;       // T0[0x0c20]

    uint tex3dMask;          // T0[0x0d80]
    uint tex2dGustScale;     // T0[0x16e0]
    uint tex2dGustDir;       // T0[0x1320]
    uint tex2dGustWave;      // T0[0x16a0]
    uint tex2dTerrain;       // T0[0x1260]
    uint tex2dNoise;         // T0[0x0f00]
    uint tex1dCurve;         // T1[T1_CURVE_1D]

    uint rootRigIdx;
    uint rootRigWord0;
    float rootRigHeight;
    float3 camPos;           // T1[T1_PASS_CB] + 0x54
    float3 windOrigin;       // T1[T1_VIEW_CB] + 0xc0
    float2 maskTileOrigin;   // T0[0x940] + 0x00
    float currTime;          // T0[0x6e0] + 0x608
    float prevTime;          // T0[0x6e0] + 0x60c
    float matInteriorScale;  // T2[0x000] + 0x48
    float4 matLeaf0;         // T2[0x000] + 0x50
    float4 matLeaf1;         // T2[0x000] + 0x60
    float4 matLeaf2;         // T2[0x000] + 0x70
};

float sample_wind_mask_tile(WindContext ctx, float2 worldRelXY)
{
    float2 rel = ((worldRelXY - ctx.windOrigin.xy) - ctx.maskTileOrigin) * asfloat(0x3b000000u);
    if (rel.x >= 0.0f && rel.y >= 0.0f && rel.x < 2.0f && rel.y < 2.0f)
    {
        uint tx = uint(rel.x);
        uint ty = uint(rel.y);
        uint idx = raw_u1(ctx.maskTileBuf, 8u + ((ty * 2u + tx) << 2u));
        Texture2D<float4> tex = ResourceDescriptorHeap[NonUniformResourceIndex(heap_slot(idx))];
        SamplerState smp = SamplerDescriptorHeap[65];
        return tex.SampleLevel(smp, float2(frac_exact(rel.x), 1.0f - frac_exact(rel.y)), 0.0f).g;
    }
    return 0.0f;
}

float eval_distance_fade(WindContext ctx, float3 instRelPos, float fadeStart, float fadeInvRange)
{
    if (0.0f >= fadeStart)
    {
        return 1.0f;
    }
    float3 d = instRelPos - ctx.camPos;
    float dist = sqrt(dot3_yxz(d, d));
    float u = saturate(lmul(-(dist - fadeStart), fadeInvRange) + 1.0f);
    Texture1D<float4> tex = ResourceDescriptorHeap[ctx.tex1dCurve];
    SamplerState smp = SamplerDescriptorHeap[65];
    return 1.0f - tex.SampleLevel(smp, u, 0.0f).b;
}

float3 eval_wind_field(WindContext ctx, float3 pos, bool usePrev)
{
    uint stOff = usePrev ? 0x2a8u : 0x0u;
    RawView st = ctx.windStateBuf;

    float interiorWeight = lmul(raw_f1(st, stOff + 0x5cu), ctx.matInteriorScale);
    uint stFlags = raw_u1(st, stOff + 0x8cu);
    bool useRgbaVol = ((stFlags >> 2u) & 1u) != 0u;
    bool useMaskVol = (((stFlags >> 1u) & 1u) != 0u) && (interiorWeight > 0.0f);

    SamplerState smp64 = SamplerDescriptorHeap[64];
    SamplerState smp66 = SamplerDescriptorHeap[66];

    float3 wind = float3(0.0f, 0.0f, 0.0f);
    float globalMask = 0.0f;
    float volBlend = 0.0f;

    // Step W1: Local 3D wind volume
    if (useRgbaVol)
    {
        float3 vOrig = raw_f3(st, stOff + 0x1e8u);
        float3 vInv  = raw_f3(st, stOff + 0x20cu);
        float  vSc   = raw_f1(st, stOff + 0x21cu);
        float3 tmp   = lmul3(pos - vOrig, vInv);
        float3 uvw   = lmul3(tmp, float3(vSc, vSc, vSc));
        float3 ac    = abs(mad(tmp, vSc, -0.5f));
        if (ac.x <= 0.5f && ac.y <= 0.5f && ac.z <= 0.5f)
        {
            volBlend = saturate(lmul(-10.0f, max(ac.x, max(ac.y, ac.z)) - 0.5f));
            Texture3D<float4> tex = ResourceDescriptorHeap[usePrev ? ctx.tex3dLocalRgbaPrev : ctx.tex3dLocalRgbaCurr];
            float4 s = tex.SampleLevel(smp64, uvw, 0.0f);
            wind = s.xyz;
            globalMask = saturate(lmul(s.w, interiorWeight));
        }
    }
    else
    {
        float3 vOrig = raw_f3(st, stOff + 0x128u);
        float3 vInv  = raw_f3(st, stOff + 0x14cu);
        float  vSc   = raw_f1(st, stOff + 0x15cu);
        float3 tmp   = lmul3(pos - vOrig, vInv);
        float3 uvw   = lmul3(tmp, float3(vSc, vSc, vSc));
        float3 ac    = abs(mad(tmp, vSc, -0.5f));
        if (ac.x <= 0.5f && ac.y <= 0.5f && ac.z <= 0.5f)
        {
            volBlend = saturate(lmul(-5.0f, max(ac.x, max(ac.y, ac.z)) - 0.5f));
            Texture3D<float4> tex = ResourceDescriptorHeap[usePrev ? ctx.tex3dLocalRgbPrev : ctx.tex3dLocalRgbCurr];
            wind = tex.SampleLevel(smp64, uvw, 0.0f).xyz;
            if (useMaskVol)
            {
                Texture3D<float4> texM = ResourceDescriptorHeap[ctx.tex3dMask];
                float m = texM.SampleLevel(smp64, uvw, 0.0f).x;
                float p0 = raw_f1(st, stOff + 0x60u);
                float p1 = raw_f1(st, stOff + 0x174u);
                float spd = sqrt(dot3_yxz(wind, wind));
                float invP1 = ieee_rcp(p1);
                float expDen = clamp(mad(-spd, invP1, 2.0f - p0), EPS_MED, 1.0f);
                float t = 1.0f - exp2(lmul(log2(1.0f - m), ieee_rcp(expDen)));
                globalMask = saturate(lmul(t, interiorWeight));
            }
        }
    }

    // Step W2: Global 3D wind volume blend
    if (globalMask > 0.0f)
    {
        float  gScale = raw_f1(st, stOff + 0x124u);
        float3 gOrig  = raw_f3(st, stOff + 0x248u);
        float3 gInv   = raw_f3(st, stOff + 0x26cu);
        float  gSc    = raw_f1(st, stOff + 0x27cu);
        float3 uvw    = lmul3(lmul3(pos - gOrig, gInv), float3(gSc, gSc, gSc));
        Texture3D<float4> texG = ResourceDescriptorHeap[usePrev ? ctx.tex3dGlobalPrev : ctx.tex3dGlobalCurr];
        float3 gWind = lmul3(texG.SampleLevel(smp64, uvw, 0.0f).xyz, float3(gScale, gScale, gScale));
        wind = mad(gWind - wind, globalMask, wind);
        volBlend = 1.0f;
    }

    // Step W3: Mid-range 3D wind volume
    if (volBlend < 1.0f)
    {
        float3 mOrig = raw_f3(st, stOff + 0x188u);
        float3 mInv  = raw_f3(st, stOff + 0x1acu);
        float  mSc   = raw_f1(st, stOff + 0x1bcu);
        float3 tmp   = lmul3(pos - mOrig, float3(mSc, mSc, mSc));
        float3 uvw   = lmul3(tmp, mInv);
        float3 ac    = abs(mad(tmp, mInv, -0.5f));
        if (ac.x <= 0.5f && ac.y <= 0.5f && ac.z <= 0.5f)
        {
            Texture3D<float4> texM = ResourceDescriptorHeap[usePrev ? ctx.tex3dMidPrev : ctx.tex3dMidCurr];
            float3 mSample = texM.SampleLevel(smp64, uvw, 0.0f).xyz;
            float4 baseDir = raw_f4(st, stOff + 0xa0u);
            float2 hRange  = raw_f2(st, stOff + 0xb0u);
            float  mScale  = raw_f1(st, stOff + 0x120u);
            float  hAmt    = mad(hRange.y - hRange.x, saturate(lmul(pos.z, baseDir.w)), hRange.x);
            float3 baseW   = lmul3(baseDir.xyz, float3(hAmt, hAmt, hAmt));
            float3 wSubB   = mad(-hAmt, baseDir.xyz, wind);
            float3 mSubB   = mad(-hAmt, baseDir.xyz, mSample);
            float3 deltaW  = mad(-mSubB, mScale, wSubB);
            float3 basePM  = mad(mScale, mSubB, baseW);
            wind = mad(deltaW, volBlend, basePM);
            volBlend = saturate(lmul(-10.0f, max(ac.x, max(ac.y, ac.z)) - 0.5f));
        }
    }

    // Step W4: 2D Gusts + Terrain-following & Wind Zones
    if (globalMask == 0.0f)
    {
        // W4a: 2D Gust bands
        if (volBlend < 1.0f || !useRgbaVol)
        {
            float3 g0  = raw_f3(st, stOff + 0xb8u);
            float3 g1  = raw_f3(st, stOff + 0xc8u);
            float2 uvS = lmul2(pos.xy - g1.xy, float2(g1.z, g1.z));
            Texture2D<float4> texGS = ResourceDescriptorHeap[ctx.tex2dGustScale];
            float3 gustBase = lmul3(texGS.SampleLevel(smp66, uvS, 0.0f).xyz, raw_f3(st, stOff + 0xd4u));
            uint numGusts = raw_u1(st, stOff + 0x11cu);

            float3 maxContrib = float3(0.0f, 0.0f, 0.0f);
            float3 domDir     = float3(0.0f, 0.0f, 0.0f);
            if (numGusts != 0u)
            {
                float2 uvD = lmul2(pos.xy - g0.xy, float2(g0.z, g0.z));
                Texture2D<float4> texGD = ResourceDescriptorHeap[ctx.tex2dGustDir];
                float3 dirS = texGD.SampleLevel(smp66, uvD, 0.0f).xyz;
                float warpAmt = raw_f1(st, stOff + 0xc4u);
                float2 warp = lmul2(mad(dirS.xy, 2.0f, -1.0f), float2(warpAmt, warpAmt));
                float dLenSq = dot3_yxz(dirS, dirS);
                float invDL = rsqrt(dLenSq);
                float3 dNorm = (dLenSq > EPS_MED) ? lmul3(dirS, float3(invDL, invDL, invDL)) : float3(0.0f, 0.0f, 0.0f);

                RawView gBuf = ctx.gustBufCurr;
                if (usePrev) gBuf = ctx.gustBufPrev;
                Texture2D<float4> texGW = ResourceDescriptorHeap[ctx.tex2dGustWave];

                uint gustLim = min(numGusts, 256u);
                [loop]
                for (uint i = 0u; i < gustLim; ++i)
                {
                    uint gb = i * 60u;
                    float4 gw0 = raw_f4(gBuf, gb + 0u);  // p0.xyz, ax1.x
                    float4 gw1 = raw_f4(gBuf, gb + 16u); // ax1.yz, gDir.xy
                    float4 gw2 = raw_f4(gBuf, gb + 32u); // gDir.z, ax2.xyz
                    float2 scAm = raw_f2(gBuf, gb + 52u);

                    float3 p0   = gw0.xyz;
                    float3 ax1  = float3(gw0.w, gw1.xy);
                    float3 gDir = float3(gw1.zw, gw2.x);
                    float3 ax2  = gw2.yzw;

                    float3 rel = float3((pos.x - p0.x) + warp.x, (pos.y - p0.y) + warp.y, pos.z - p0.z);
                    float uG = dot3_yxz(ax2, rel);
                    float vG = mad(-ax1.z, rel.z, -mad(ax1.x, rel.x, lmul(ax1.y, rel.y)));
                    float2 gUv = lmul2(float2(uG, vG), float2(scAm.x, scAm.x));
                    float3 wv  = texGW.SampleLevel(smp66, gUv, 0.0f).xyz;
                    float3 contrib = lmul3(lmul3(lmul3(float3(scAm.y, scAm.y, scAm.y), gustBase), wv), dNorm);

                    maxContrib = max(maxContrib, contrib);
                    domDir.x = select(abs(gDir.x) > abs(domDir.x), gDir.x, domDir.x);
                    domDir.y = select(abs(gDir.y) > abs(domDir.y), gDir.y, domDir.y);
                    domDir.z = select(abs(gDir.z) > abs(domDir.z), gDir.z, domDir.z);
                }
            }
            float gSum = (maxContrib.y + maxContrib.x) + maxContrib.z;
            wind = mad(gSum, domDir, wind);
        }

        // W4b: Terrain height/normal + Wind Zones
        if (volBlend < 1.0f)
        {
            Texture2D<float4> texT = ResourceDescriptorHeap[ctx.tex2dTerrain];
            uint tw, th;
            texT.GetDimensions(tw, th);

            float2 hRange  = raw_f2(st, stOff + 0xb0u);
            float3 tOrig   = raw_f3(st, stOff + 0xecu);
            float3 tScale  = raw_f3(st, stOff + 0x100u);
            float3 tCell   = raw_f3(st, stOff + 0x10cu);
            uint   numZ    = raw_u1(st, stOff + 0x0u);
            float4 baseDir = raw_f4(st, stOff + 0xa0u);

            float u = lmul(pos.x - tOrig.x, tScale.y);
            float v = mad(-(pos.y - tOrig.y), tScale.z, 1.0f);
            uint tw16 = ((tw - 1u) & 0xffffu) + 1u;
            uint th16 = ((th - 1u) & 0xffffu) + 1u;
            float fu = frac_exact(mad(float(int(tw16)), u, -0.5f));
            float fv = frac_exact(mad(float(int(th16)), v, -0.5f));

            float4 g = texT.GatherRed(s0, float2(u, v));
            float gzw = g.z - g.w;
            float gxw = g.x - g.w;
            float gyz = g.y - g.z;
            float top = mad(gzw, fu, g.w);
            float bot = mad(g.y - g.x, fu, g.x);
            float terrainZ = mad(tScale.x, mad(bot - top, fv, top), tOrig.z);

            float dz_gxw = lmul(tCell.z, gxw);
            float dz_gzw = lmul(tCell.z, gzw);
            float dhDy = mad(lmul(tCell.z, gyz - gxw), fu, dz_gxw);
            float dhDxSlope = mad(tCell.z, g.y, mad(-tCell.z, gzw, -lmul(tCell.z, g.x)));
            float dhDx = mad(dhDxSlope, fv, dz_gzw);

            float dx2    = tCell.x + tCell.x;
            float dy2    = tCell.y + tCell.y;
            float negDx2 = lmul(tCell.x, -2.0f);
            float area   = lmul(dy2, dx2);
            float3 tnRaw = float3(lmul(dy2, dhDx), lmul(negDx2, dhDy), -area);
            float invTn = rsqrt(mad(area, area, mad(tnRaw.x, tnRaw.x, lmul(tnRaw.y, tnRaw.y))));
            float3 tn = lmul3(tnRaw, float3(invTn, invTn, invTn));

            float hAmt = mad(hRange.y - hRange.x, saturate(lmul(pos.z, baseDir.w)), hRange.x);
            float3 baseW = lmul3(baseDir.xyz, float3(hAmt, hAmt, hAmt));
            float3 zoneSum = float3(0.0f, 0.0f, 0.0f);

            if (numZ != 0u)
            {
                float aboveBase = pos.z - terrainZ;
                float belowBase = terrainZ - pos.z;
                uint zStart = usePrev ? numZ : 0u;
                uint zLim   = min(numZ, 256u);
                [loop]
                for (uint zi = 0u; zi < zLim; ++zi)
                {
                    uint i = zStart + zi;
                    uint zb = i * 144u;
                    float3 zOrig = raw_f3(ctx.zoneBuf, zb + 0u);
                    float2 zInv  = raw_f2(ctx.zoneBuf, zb + 24u);
                    float4 zP0   = raw_f4(ctx.zoneBuf, zb + 36u);
                    float4 zP1   = raw_f4(ctx.zoneBuf, zb + 52u);
                    float3 zSub  = raw_f3(ctx.zoneBuf, zb + 64u);
                    float3 zMul  = raw_f3(ctx.zoneBuf, zb + 80u);
                    float3 zBias = raw_f3(ctx.zoneBuf, zb + 96u);
                    float3 zGain = raw_f3(ctx.zoneBuf, zb + 112u);
                    uint4  zTail = raw_u4(ctx.zoneBuf, zb + 128u);

                    float zWeight = asfloat(zTail.x);
                    float zLodSc  = asfloat(zTail.y);
                    uint  zNormMd = zTail.z;
                    uint  zTexIdx = zTail.w;

                    float zu = lmul(pos.x - zOrig.x, zInv.x);
                    float zv = mad(-(pos.y - zOrig.y), zInv.y, 1.0f);
                    float zLod = lmul(pos.z - zOrig.z, zLodSc);

                    Texture2D<float4> texZ = ResourceDescriptorHeap[NonUniformResourceIndex(heap_slot(zTexIdx))];
                    float3 zs = texZ.SampleLevel(smp64, float2(zu, zv), zLod).xyz;
                    float3 zv3 = mad(saturate(lmul3(zs - zSub, zMul)), zGain, zBias);

                    if (zNormMd == 1u)
                    {
                        float lsq = mad(zv3.x, zv3.x, lmul(zv3.y, zv3.y));
                        float inv = select(lsq > EPS_SMALL, rsqrt(lsq), 0.0f);
                        zv3.xy = lmul2(zv3.xy, float2(inv, inv));
                    }
                    else if (zNormMd == 2u)
                    {
                        float lsq = dot3_yxz(zv3, zv3);
                        float inv = select(lsq > EPS_SMALL, rsqrt(lsq), 0.0f);
                        zv3 = lmul3(zv3, float3(inv, inv, inv));
                    }

                    float above = saturate(lmul(aboveBase - zP1.y, zP1.z));
                    float below = saturate(lmul(belowBase + zP0.w, zP1.x));
                    float wXY   = select(above > 0.0f, lmul(zP0.y, above), lmul(zP0.x, below));
                    float wZ1   = 1.0f - max(above, below);
                    float wAll  = lmul(zWeight, select(above < 1.0f, 1.0f, 0.0f));

                    zoneSum.x = mad(lmul(wXY, zv3.x), wAll, zoneSum.x);
                    zoneSum.y = mad(lmul(wXY, zv3.y), wAll, zoneSum.y);
                    zoneSum.z = mad(lmul(lmul(zP0.z, zv3.z), wZ1), wAll, zoneSum.z);
                }
            }
            float3 totalW = zoneSum + baseW;

            // Project onto terrain tangent plane
            float dN = dot3_yxz(tn, totalW);
            float3 proj = mad(tn, -dN, totalW);
            float pLenSq = dot3_yxz(proj, proj);
            float3 aligned = float3(0.0f, 0.0f, 0.0f);
            if (pLenSq > EPS_MED)
            {
                float invP = rsqrt(pLenSq);
                float twLen = sqrt(dot3_xyz(totalW, totalW));
                aligned = lmul3(lmul3(proj, float3(invP, invP, invP)), float3(twLen, twLen, twLen));
            }

            float3 hCfg = raw_f3(st, stOff + 0xe0u);
            float hBlend = lmul(saturate(lmul((terrainZ - pos.z) + hCfg.x, hCfg.y)), hCfg.z);
            float3 tWind = mad(aligned - totalW, hBlend, totalW);
            wind = mad(wind - tWind, volBlend, tWind);
        }
    }

    return wind;
}

float3 eval_cantilever_disp(
    float3 A,
    float3 B,
    float3 C,
    float  tVal,
    float  bLen,
    uint   curveIdx,
    float  swayA,
    float  swayB,
    out float sA,
    out float sB)
{
    float t2 = tVal * tVal;
    float t4 = t2 * t2;
    float dispF  = mad(BEND_C1[curveIdx], t4, lmul(t2, BEND_C0[curveIdx]));
    float slopeF = lmul(lmul(mad(t2, BEND_D1[curveIdx], BEND_D0[curveIdx]), tVal), ieee_rcp(bLen));

    sA = lmul(slopeF, swayA);
    float dA = lmul(dispF, swayA);
    float qA = mad(sA, sA, 1.0f);
    float invQA = rsqrt(qA);
    float pullA = select(abs(sA) > EPS_MED, lmul(lmul(dA, ieee_rcp(sA)), sqrt(qA) - 1.0f), 0.0f);

    sB = lmul(slopeF, swayB);
    float dB = lmul(dispF, swayB);
    float qB = mad(sB, sB, 1.0f);
    float invQB = rsqrt(qB);
    float pullB = select(abs(sB) > EPS_MED, lmul(lmul(dB, ieee_rcp(sB)), sqrt(qB) - 1.0f), 0.0f);

    float3 offA = lmul3(mad(pullA, C, -lmul3(float3(dA, dA, dA), A)), float3(invQA, invQA, invQA));
    float3 rawB = mad(pullB, C, -lmul3(float3(dB, dB, dB), B));
    return mad(-rawB, invQB, -offA);
}

float3 eval_foliage_displacement(
    WindContext ctx,
    bool usePrev,
    float3 instRelTrans,
    float3 instRowX,
    float3 instRowY,
    float3 instRowZ,
    float3 localPos,
    float3 localN,
    float3 localT,
    float3 localB,
    uint   rigIdx,
    uint   rigW0,
    uint   rigW12,
    uint   rigW16,
    uint   rigW20,
    uint   rigW24,
    float  rigW28,
    float3 rigAxA,
    float3 rigAxB,
    float3 rigOrig,
    float3 rigAxis,
    uint2  parentRigs,
    float  baseU,
    float  baseV,
    uint   rand2Bits,
    float2 lUvBase,
    float2 lDir,
    float  leafAmpF,
    float  fadeStart,
    float  fadeInvRange
#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
    , bool farWindOn
    , uint instIdx
    , out float3 outTrunkDisp
#endif
)
{
    float fade     = eval_distance_fade(ctx, instRelTrans, fadeStart, fadeInvRange);
#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
    outTrunkDisp     = float3(0.0f, 0.0f, 0.0f);
    bool trunkOnly   = farWindOn && (fade == 0.0f);
    bool uniformInst = farWindOn && WaveActiveAllEqual(instIdx) && WaveActiveAllEqual(usePrev ? 1u : 0u);
    float windMask   = 0.0f;
    if (!trunkOnly)
    {
        if (uniformInst)
        {
            if (WaveIsFirstLane())
            {
                windMask = sample_wind_mask_tile(ctx, instRelTrans.xy);
            }
            windMask = WaveReadLaneFirst(windMask);
        }
        else
        {
            windMask = sample_wind_mask_tile(ctx, instRelTrans.xy);
        }
    }
    float invMask  = 1.0f - windMask;
#else
    float windMask = sample_wind_mask_tile(ctx, instRelTrans.xy);
    float invMask  = 1.0f - windMask;
#endif

    float rootH08 = mad(ctx.rootRigHeight, 0.8f, 0.0f);
    float3 samplePos1 = mad(rootH08, instRowZ, instRelTrans) - ctx.windOrigin;
    float3 samplePos2 = mad(ctx.rootRigHeight, instRowZ, instRelTrans) - ctx.windOrigin;
    float3 worldWind1 = float3(0.0f, 0.0f, 0.0f);
    float3 worldWind2 = float3(0.0f, 0.0f, 0.0f);
#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
    if (uniformInst)
    {
        if (trunkOnly)
        {
            float3 w2 = float3(0.0f, 0.0f, 0.0f);
            if (WaveIsFirstLane())
            {
                float3 wVec   = eval_wind_field(ctx, samplePos2, false);
                float  wScale = raw_f1(ctx.windStateBuf, 0x118u);
                w2 = lmul3(wVec, float3(wScale, wScale, wScale));
            }
            worldWind2 = WaveReadLaneFirst(w2);
        }
        else if (fade < 1.0f)
        {
            uint lane       = WaveGetLaneIndex();
            uint firstLane  = WaveReadLaneFirst(lane);
            uint secondLane = WaveActiveMin((lane > firstLane) ? lane : 64u);
            if (secondLane < 64u)
            {
                float3 wVec = float3(0.0f, 0.0f, 0.0f);
                if (lane == firstLane || lane == secondLane)
                {
                    bool   evalPrev = (lane == firstLane) && usePrev;
                    float3 sPos     = (lane == firstLane) ? samplePos1 : samplePos2;
                    wVec            = eval_wind_field(ctx, sPos, evalPrev);
                    float  wScale   = raw_f1(ctx.windStateBuf, (evalPrev ? 0x2a8u : 0x0u) + 0x118u);
                    wVec            = lmul3(wVec, float3(wScale, wScale, wScale));
                }
                worldWind1 = WaveReadLaneAt(wVec, firstLane);
                worldWind2 = WaveReadLaneAt(wVec, secondLane);
            }
            else
            {
                float3 wVec1   = eval_wind_field(ctx, samplePos1, usePrev);
                float  wScale1 = raw_f1(ctx.windStateBuf, (usePrev ? 0x2a8u : 0x0u) + 0x118u);
                worldWind1     = lmul3(wVec1, float3(wScale1, wScale1, wScale1));
                float3 wVec2   = eval_wind_field(ctx, samplePos2, false);
                float  wScale2 = raw_f1(ctx.windStateBuf, 0x118u);
                worldWind2     = lmul3(wVec2, float3(wScale2, wScale2, wScale2));
            }
        }
        else
        {
            float3 w1 = float3(0.0f, 0.0f, 0.0f);
            if (WaveIsFirstLane())
            {
                float3 wVec   = eval_wind_field(ctx, samplePos1, usePrev);
                float  wScale = raw_f1(ctx.windStateBuf, (usePrev ? 0x2a8u : 0x0u) + 0x118u);
                w1 = lmul3(wVec, float3(wScale, wScale, wScale));
            }
            worldWind1 = WaveReadLaneFirst(w1);
        }
    }
    else if (trunkOnly)
    {
        float3 wVec   = eval_wind_field(ctx, samplePos2, false);
        float  wScale = raw_f1(ctx.windStateBuf, 0x118u);
        worldWind2 = lmul3(wVec, float3(wScale, wScale, wScale));
    }
    else
#endif
    {
        uint numWindEvals = (fade < 1.0f) ? 2u : 1u;
        [loop]
        for (uint wi = 0u; wi < numWindEvals; ++wi)
        {
            bool evalPrev = (wi == 0u) && usePrev;
            float3 sPos   = (wi == 0u) ? samplePos1 : samplePos2;
            float3 wVec   = eval_wind_field(ctx, sPos, evalPrev);
            float  wScale = raw_f1(ctx.windStateBuf, (evalPrev ? 0x2a8u : 0x0u) + 0x118u);
            wVec = lmul3(wVec, float3(wScale, wScale, wScale));
            if (wi == 0u)
            {
                worldWind1 = wVec;
            }
            else
            {
                worldWind2 = wVec;
            }
        }
    }

    float lenSqX = dot3_yxz(instRowX, instRowX);
    float lenSqY = dot3_yxz(instRowY, instRowY);
    float lenSqZ = dot3_yxz(instRowZ, instRowZ);
    float invX = select(lenSqX > 0.0f, rsqrt(lenSqX), 0.0f);
    float invY = select(lenSqY > 0.0f, rsqrt(lenSqY), 0.0f);
    float invZ = select(lenSqZ > 0.0f, rsqrt(lenSqZ), 0.0f);
    float3 disp = float3(0.0f, 0.0f, 0.0f);
    float timeCycles = lmul(usePrev ? ctx.prevTime : ctx.currTime, INV_2PI);
    Texture1D<float4> tex1d = ResourceDescriptorHeap[ctx.tex1dCurve];
    Texture2D<float4> tex2dN = ResourceDescriptorHeap[ctx.tex2dNoise];
    SamplerState smp65 = SamplerDescriptorHeap[65];
    SamplerState smp67 = SamplerDescriptorHeap[67];

#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
    if (!trunkOnly)
#endif
    {
        float3 localWind1 = float3(
            select(lenSqX > 0.0f, lmul(dot3_xyz(worldWind1, instRowX), invX), 0.0f),
            select(lenSqY > 0.0f, lmul(dot3_xyz(worldWind1, instRowY), invY), 0.0f),
            select(lenSqZ > 0.0f, lmul(dot3_xyz(worldWind1, instRowZ), invZ), 0.0f)
        );

        float rigT = saturate(dot3_yxz(localPos - rigOrig, rigAxis));
        uint levelCount = rigW0 & 0xffu;

        float w1LenSq = dot3_xyz(localWind1, localWind1);
        float w1Len   = sqrt(w1LenSq);
        float invW1   = rsqrt(w1LenSq);
        float3 w1Dir  = (w1Len > EPS_SMALL) ? lmul3(localWind1, float3(invW1, invW1, invW1)) : float3(0.0f, 0.0f, 0.0f);

        float3 R0 = float3(1.0f, 0.0f, 0.0f);
        float3 R1 = float3(0.0f, 1.0f, 0.0f);
        float3 R2 = float3(0.0f, 0.0f, 1.0f);
        uint curSeed = rand2Bits;

        // 1. Hierarchical branch bending loop (0..levelCount-1)
        if (levelCount != 0u)
        {
            float leafRigT0 = f16tof32(rigW12 & 0xffffu);

            [loop]
            for (uint lvl = 0u; lvl < levelCount; ++lvl)
            {
                uint bIdx = get_rig_byte(parentRigs, lvl);
                uint bOff = bIdx * 80u;
                uint4  bHdr0 = raw_u4(ctx.rigBuf, bOff + 0u);  // bW0, _, _, bW12
                uint4  bHdr1 = raw_u4(ctx.rigBuf, bOff + 16u); // bW16, bW20, bW24, bW28
                float4 bAx0  = raw_f4(ctx.rigBuf, bOff + 32u); // bAxA.xyz, bAxB.x
                float2 bAx1  = raw_f2(ctx.rigBuf, bOff + 48u); // bAxB.yz

                uint   bW0  = bHdr0.x;
                uint   bW12 = bHdr0.w;
                uint   bW16 = bHdr1.x;
                uint   bW20 = bHdr1.y;
                uint   bW24 = bHdr1.z;
                float  bW28 = asfloat(bHdr1.w);
                float3 bAxA = bAx0.xyz;
                float3 bAxB = float3(bAx0.w, bAx1);

                float tVal = leafRigT0;
                if (lvl + 1u < levelCount)
                {
                    uint nextIdx = get_rig_byte(parentRigs, lvl + 1u);
                    tVal = f16tof32(raw_u1(ctx.rigBuf, nextIdx * 80u + 12u) & 0xffffu);
                }

                float bLen    = max(f16tof32(bW0 >> 16u), EPS_SMALL);
                uint curveIdx = (bW0 >> 8u) & 7u;
                float fadeAmt = mad(f16tof32(bW12 >> 16u), fade, 0.0f);
                float lvlMask = (lvl == 0u) ? invMask : 1.0f;

                float spdLo = f16tof32(bW16 & 0xffffu);
                float spdHi = f16tof32(bW16 >> 16u);
                float spdSpan = spdHi - spdLo;
                float spdU = saturate(lmul(w1Len - spdLo, ieee_rcp(spdSpan)));
                float curveR = tex1d.SampleLevel(smp65, spdU, 0.0f).x;
                float amp = lmul(fadeAmt, curveR);

                float turbLo = f16tof32(bW24 & 0xffffu);
                float turbHi = f16tof32(bW24 >> 16u);
                float turbAmp = mad(amp, turbHi - turbLo, turbLo);
                float windAmp = lmul(amp, bW28);

                float freq0 = lmul(mad(f16tof32(bW20 & 0xffffu), CENTI, 0.0f), timeCycles);
                float freq1 = lmul(mad(f16tof32(bW20 >> 16u), CENTI, 0.0f), timeCycles);

                float2 uvB, rDir;
                prng_branch_uv(curSeed + bIdx, baseU, baseV, uvB, rDir, curSeed);
                float2 n1 = tex2dN.SampleLevel(smp67, mad(freq0, rDir, uvB), 0.0f).xy;
                float2 n0 = tex2dN.SampleLevel(smp67, mad(freq1, rDir, uvB), 0.0f).xy;

                float3 A = float3(dot3_xyz(R0, bAxA), dot3_xyz(R1, bAxA), dot3_xyz(R2, bAxA));
                float3 B = float3(dot3_xyz(R0, bAxB), dot3_xyz(R1, bAxB), dot3_xyz(R2, bAxB));
                float3 C = cross_exact(A, B);

                float swayA = mad(dot3_yxz(A, w1Dir), windAmp, lmul(mad((n0.x - n1.x) * 2.0f, amp, mad(n1.x, 2.0f, -1.0f)), turbAmp));
                float swayB = mad(dot3_yxz(B, w1Dir), windAmp, lmul(mad((n0.y - n1.y) * 2.0f, amp, mad(n1.y, 2.0f, -1.0f)), turbAmp));

                float sA, sB;
                float3 bDisp = eval_cantilever_disp(A, B, C, tVal, bLen, curveIdx, swayA, swayB, sA, sB);
                disp = mad(bDisp, lvlMask, disp);

                float3 rawNA = mad(-sA, C, A);
                float3 rawNB = mad(-sB, C, B);
                float3 rawNC = mad(sB, B, mad(sA, A, C));
                float invNA = rsqrt(dot3_yxz(rawNA, rawNA));
                float invNB = rsqrt(dot3_yxz(rawNB, rawNB));
                float invNC = rsqrt(dot3_yxz(rawNC, rawNC));
                float3 nA = lmul3(rawNA, float3(invNA, invNA, invNA));
                float3 nB = lmul3(rawNB, float3(invNB, invNB, invNB));
                float3 nC = lmul3(rawNC, float3(invNC, invNC, invNC));
                R0 = float3(nA.x, nB.x, nC.x);
                R1 = float3(nA.y, nB.y, nC.y);
                R2 = float3(nA.z, nB.z, nC.z);
            }
        }

        // 2. Vertex's own rig level bend (accumulated frame R and rigT)
        {
            float leafMask = (levelCount == 0u) ? invMask : 1.0f;
            float rLen     = max(f16tof32(rigW0 >> 16u), EPS_SMALL);
            uint  curveIdx = (rigW0 >> 8u) & 7u;
            float fadeAmt  = mad(f16tof32(rigW12 >> 16u), fade, 0.0f);

            float spdLo = f16tof32(rigW16 & 0xffffu);
            float spdHi = f16tof32(rigW16 >> 16u);
            float spdSpan = spdHi - spdLo;
            float spdU = saturate(lmul(w1Len - spdLo, ieee_rcp(spdSpan)));
            float curveR = tex1d.SampleLevel(smp65, spdU, 0.0f).x;
            float amp = lmul(fadeAmt, curveR);

            float turbLo = f16tof32(rigW24 & 0xffffu);
            float turbHi = f16tof32(rigW24 >> 16u);
            float turbAmp = mad(amp, turbHi - turbLo, turbLo);
            float windAmp = lmul(amp, rigW28);

            float freq0 = lmul(mad(f16tof32(rigW20 & 0xffffu), CENTI, 0.0f), timeCycles);
            float freq1 = lmul(mad(f16tof32(rigW20 >> 16u), CENTI, 0.0f), timeCycles);

            float2 uvB, rDir;
            uint unusedSeed;
            prng_branch_uv(curSeed + rigIdx, baseU, baseV, uvB, rDir, unusedSeed);
            float2 n0 = tex2dN.SampleLevel(smp67, mad(freq0, rDir, uvB), 0.0f).xy;
            float2 n1 = tex2dN.SampleLevel(smp67, mad(freq1, rDir, uvB), 0.0f).xy;

            float3 A = float3(dot3_xyz(R0, rigAxA), dot3_xyz(R1, rigAxA), dot3_xyz(R2, rigAxA));
            float3 B = float3(dot3_xyz(R0, rigAxB), dot3_xyz(R1, rigAxB), dot3_xyz(R2, rigAxB));
            float3 C = cross_exact(A, B);

            float swayA = mad(dot3_yxz(A, w1Dir), windAmp, lmul(mad((n1.x - n0.x) * 2.0f, amp, mad(n0.x, 2.0f, -1.0f)), turbAmp));
            float swayB = mad(dot3_yxz(B, w1Dir), windAmp, lmul(mad((n1.y - n0.y) * 2.0f, amp, mad(n0.y, 2.0f, -1.0f)), turbAmp));

            float sA, sB;
            float3 rDisp = eval_cantilever_disp(A, B, C, rigT, rLen, curveIdx, swayA, swayB, sA, sB);
            disp = mad(rDisp, leafMask, disp);
        }
    }

    // 3. Distance LOD fallback: blend with single-level root trunk sway when fade < 1.0
    if (fade < 1.0f)
    {
        float3 localWind2 = float3(
            select(lenSqX > 0.0f, lmul(dot3_xyz(worldWind2, instRowX), invX), 0.0f),
            select(lenSqY > 0.0f, lmul(dot3_xyz(worldWind2, instRowY), invY), 0.0f),
            select(lenSqZ > 0.0f, lmul(dot3_xyz(worldWind2, instRowZ), invZ), 0.0f)
        );
        float w2LenSq = dot3_xyz(localWind2, localWind2);
        float w2Len   = sqrt(w2LenSq);
        float invW2   = rsqrt(w2LenSq);
        float3 w2Dir  = (w2Len > EPS_SMALL) ? lmul3(localWind2, float3(invW2, invW2, invW2)) : float3(0.0f, 0.0f, 0.0f);

        uint rOff = ctx.rootRigIdx * 80u;
        uint   rW12, rW16, rW20, rW24;
        float  rW28;
        float3 rAxA, rAxB, rOrig, rAxis;
        uint   rEnd = rOff + 76u;
        uint   rShiftedEnd = rEnd + ctx.rigBuf.shift;
        if (rOff <= MAX_BYTE - 76u && rShiftedEnd >= rEnd && rShiftedEnd <= MAX_BYTE)
        {
            uint4  rQ1 = raw_u4(ctx.rigBuf, rOff + 12u); // rW12, rW16, rW20, rW24
            float4 rQ2 = raw_f4(ctx.rigBuf, rOff + 28u); // rW28, rAxA.xyz
            float4 rQ3 = raw_f4(ctx.rigBuf, rOff + 44u); // rAxB.xyz, rOrig.x
            float4 rQ4 = raw_f4(ctx.rigBuf, rOff + 60u); // rOrig.yz, rAxis.xy
            float  rAxisZ = raw_f1(ctx.rigBuf, rOff + 76u);

            rW12  = rQ1.x;
            rW16  = rQ1.y;
            rW20  = rQ1.z;
            rW24  = rQ1.w;
            rW28  = rQ2.x;
            rAxA  = rQ2.yzw;
            rAxB  = rQ3.xyz;
            rOrig = float3(rQ3.w, rQ4.xy);
            rAxis = float3(rQ4.zw, rAxisZ);
        }
        else
        {
            rW12  = raw_u1(ctx.rigBuf, rOff + 12u);
            rW16  = raw_u1(ctx.rigBuf, rOff + 16u);
            rW20  = raw_u1(ctx.rigBuf, rOff + 20u);
            rW24  = raw_u1(ctx.rigBuf, rOff + 24u);
            rW28  = raw_f1(ctx.rigBuf, rOff + 28u);
            rAxA  = float3(raw_f1(ctx.rigBuf, rOff + 32u), raw_f1(ctx.rigBuf, rOff + 36u), raw_f1(ctx.rigBuf, rOff + 40u));
            rAxB  = float3(raw_f1(ctx.rigBuf, rOff + 44u), raw_f1(ctx.rigBuf, rOff + 48u), raw_f1(ctx.rigBuf, rOff + 52u));
            rOrig = float3(raw_f1(ctx.rigBuf, rOff + 56u), raw_f1(ctx.rigBuf, rOff + 60u), raw_f1(ctx.rigBuf, rOff + 64u));
            rAxis = float3(raw_f1(ctx.rigBuf, rOff + 68u), raw_f1(ctx.rigBuf, rOff + 72u), raw_f1(ctx.rigBuf, rOff + 76u));
        }

        float rootT = saturate(dot3_yxz(localPos - rOrig, rAxis));
        float spdLo = f16tof32(rW16 & 0xffffu);
        float spdHi = f16tof32(rW16 >> 16u);
        float spdSpan = spdHi - spdLo;
        float amp = mad(f16tof32(rW12 >> 16u), saturate(lmul(w2Len - spdLo, ieee_rcp(spdSpan))), 0.0f);

        float timeCycles2 = lmul(ctx.currTime, INV_2PI);
        float freq0 = lmul(mad(f16tof32(rW20 & 0xffffu), CENTI, 0.0f), timeCycles2);
        float freq1 = lmul(mad(f16tof32(rW20 >> 16u), CENTI, 0.0f), timeCycles2);

        float2 uvB, rDir;
        uint unusedSeed2;
        prng_branch_uv(rand2Bits + ctx.rootRigIdx, baseU, baseV, uvB, rDir, unusedSeed2);
        float2 n0 = tex2dN.SampleLevel(smp67, mad(freq0, rDir, uvB), 0.0f).xy;
        float2 n1 = tex2dN.SampleLevel(smp67, mad(freq1, rDir, uvB), 0.0f).xy;

        float turbLo = f16tof32(rW24 & 0xffffu);
        float turbHi = f16tof32(rW24 >> 16u);
        float turbAmp = mad(amp, turbHi - turbLo, turbLo);
        float windAmp = lmul(amp, rW28);

        float3 C = cross_exact(rAxA, rAxB);
        float swayA = mad(dot3_yxz(rAxA, w2Dir), windAmp, lmul(mad((n1.x - n0.x) * 2.0f, amp, mad(n0.x, 2.0f, -1.0f)), turbAmp));
        float swayB = mad(dot3_yxz(rAxB, w2Dir), windAmp, lmul(mad((n1.y - n0.y) * 2.0f, amp, mad(n0.y, 2.0f, -1.0f)), turbAmp));

        uint curveIdx = (ctx.rootRigWord0 >> 8u) & 7u;
        float rLen = max(ctx.rootRigHeight, EPS_SMALL);
        float unusedSA, unusedSB;
        float3 trunkDisp = eval_cantilever_disp(rAxA, rAxB, C, rootT, rLen, curveIdx, swayA, swayB, unusedSA, unusedSB);

#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
        outTrunkDisp = trunkDisp;
        disp = trunkOnly ? trunkDisp : mad(disp - trunkDisp, fade, trunkDisp);
#else
        disp = mad(disp - trunkDisp, fade, trunkDisp);
#endif
    }

    // 4. Leaf micro-flutter along local TBN basis
#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
    {
        float lScale = CENTI * leafAmpF;
        if (!farWindOn || abs(lScale) >= FLT_MIN)
        {
            if (trunkOnly)
            {
                if (!(abs(ctx.matLeaf1.x) < FLT_MIN && abs(ctx.matLeaf1.z) < FLT_MIN && abs(ctx.matLeaf2.x) < FLT_MIN))
                {
                    float leafTime = mad(ctx.matLeaf2.z, leafAmpF, timeCycles);
                    float f0 = lmul(CENTI * ctx.matLeaf0.z, leafTime);
                    float3 ln0 = tex2dN.SampleLevel(smp67, mad(f0, lDir, lUvBase), 0.0f).xyz;
                    float3 lNoise = mad(ln0, 2.0f, -1.0f);
                    float ampT = lmul(lmul(lScale, lNoise.x), ctx.matLeaf1.x);
                    float ampB = lmul(lmul(lScale, lNoise.y), ctx.matLeaf1.z);
                    float ampN = lmul(lmul(lScale, lNoise.z), ctx.matLeaf2.x);
                    disp = mad(ampB, localB, disp);
                    disp = mad(ampT, localT, disp);
                    disp = mad(ampN, localN, disp);
                }
            }
            else
            {
                float leafTime = mad(ctx.matLeaf2.z, leafAmpF, timeCycles);
                float f0 = lmul(CENTI * ctx.matLeaf0.z, leafTime);
                float f1 = lmul(CENTI * ctx.matLeaf0.w, leafTime);

                float3 ln0 = tex2dN.SampleLevel(smp67, mad(f0, lDir, lUvBase), 0.0f).xyz;
                float3 ln1 = tex2dN.SampleLevel(smp67, mad(f1, lDir, lUvBase), 0.0f).xyz;

                float worldSpd = sqrt(dot3_yxz(worldWind1, worldWind1));
                float lSpan = ctx.matLeaf0.y - ctx.matLeaf0.x;
                float lSpdU = saturate(lmul(worldSpd - ctx.matLeaf0.x, ieee_rcp(lSpan)));
                float lCurve = tex1d.SampleLevel(smp65, lSpdU, 0.0f).y;
                float lWeight = saturate(lmul(lCurve, fade));

                float3 lNoise = mad((ln1 - ln0) * 2.0f, lWeight, mad(ln0, 2.0f, -1.0f));
                float  ampT = lmul(lmul(lScale, lNoise.x), mad(ctx.matLeaf1.y - ctx.matLeaf1.x, lWeight, ctx.matLeaf1.x));
                float  ampB = lmul(lmul(lScale, lNoise.y), mad(ctx.matLeaf1.w - ctx.matLeaf1.z, lWeight, ctx.matLeaf1.z));
                float  ampN = lmul(lmul(lScale, lNoise.z), mad(ctx.matLeaf2.y - ctx.matLeaf2.x, lWeight, ctx.matLeaf2.x));

                disp = mad(ampB, localB, disp);
                disp = mad(ampT, localT, disp);
                disp = mad(ampN, localN, disp);
            }
        }
    }
#else
    {
        float leafTime = mad(ctx.matLeaf2.z, leafAmpF, timeCycles);
        float f0 = lmul(CENTI * ctx.matLeaf0.z, leafTime);
        float f1 = lmul(CENTI * ctx.matLeaf0.w, leafTime);

        float3 ln0 = tex2dN.SampleLevel(smp67, mad(f0, lDir, lUvBase), 0.0f).xyz;
        float3 ln1 = tex2dN.SampleLevel(smp67, mad(f1, lDir, lUvBase), 0.0f).xyz;

        float worldSpd = sqrt(dot3_yxz(worldWind1, worldWind1));
        float lSpan = ctx.matLeaf0.y - ctx.matLeaf0.x;
        float lSpdU = saturate(lmul(worldSpd - ctx.matLeaf0.x, ieee_rcp(lSpan)));
        float lCurve = tex1d.SampleLevel(smp65, lSpdU, 0.0f).y;
        float lWeight = saturate(lmul(lCurve, fade));

        float3 lNoise = mad((ln1 - ln0) * 2.0f, lWeight, mad(ln0, 2.0f, -1.0f));
        float  lScale = CENTI * leafAmpF;
        float  ampT = lmul(lmul(lScale, lNoise.x), mad(ctx.matLeaf1.y - ctx.matLeaf1.x, lWeight, ctx.matLeaf1.x));
        float  ampB = lmul(lmul(lScale, lNoise.y), mad(ctx.matLeaf1.w - ctx.matLeaf1.z, lWeight, ctx.matLeaf1.z));
        float  ampN = lmul(lmul(lScale, lNoise.z), mad(ctx.matLeaf2.y - ctx.matLeaf2.x, lWeight, ctx.matLeaf2.x));

        disp = mad(ampB, localB, disp);
        disp = mad(ampT, localT, disp);
        disp = mad(ampN, localN, disp);
    }
#endif

    return disp;
}

#if FOLIAGE_SKINNED
void eval_skin_matrix(
    RawView boneBuf,
    uint boneBase,
    uint4 bi,
    float4 bw,
    out float4 row0,
    out float4 row1,
    out float4 row2)
{
    uint b0 = (boneBase + (bi.x & 0xfffu)) * 48u;
    float4 bw0 = float4(bw.x, bw.x, bw.x, bw.x);
    row0 = lmul1_4(bw0, raw_f4(boneBuf, b0 + 0u));
    row1 = lmul1_4(bw0, raw_f4(boneBuf, b0 + 16u));
    row2 = lmul1_4(bw0, raw_f4(boneBuf, b0 + 32u));
    if (ord_ne_zero(bw.y))
    {
        uint b1 = (boneBase + (bi.y & 0xfffu)) * 48u;
        row0 = mad(raw_f4(boneBuf, b1 + 0u),  bw.y, row0);
        row1 = mad(raw_f4(boneBuf, b1 + 16u), bw.y, row1);
        row2 = mad(raw_f4(boneBuf, b1 + 32u), bw.y, row2);
        if (ord_ne_zero(bw.z))
        {
            uint b2 = (boneBase + (bi.z & 0xfffu)) * 48u;
            row0 = mad(raw_f4(boneBuf, b2 + 0u),  bw.z, row0);
            row1 = mad(raw_f4(boneBuf, b2 + 16u), bw.z, row1);
            row2 = mad(raw_f4(boneBuf, b2 + 32u), bw.z, row2);
            if (ord_ne_zero(bw.w))
            {
                uint b3 = (boneBase + (bi.w & 0xfffu)) * 48u;
                row0 = mad(raw_f4(boneBuf, b3 + 0u),  bw.w, row0);
                row1 = mad(raw_f4(boneBuf, b3 + 16u), bw.w, row1);
                row2 = mad(raw_f4(boneBuf, b3 + 32u), bw.w, row2);
            }
        }
    }
}
#endif

#ifdef XIAOHU_GROUP_VOTE
#define FOLIAGE_VOTE
#include "foliage_group_vote.hlsli"
#endif
#ifdef XIAOHU_FAR_LEAVES
#if !defined(XIAOHU_GROUP_VOTE) && !defined(XIAOHU_SHORT_CHAIN)
#error "XIAOHU_FAR_LEAVES: with the vote, or in the shorter chain"
#endif
#include "foliage_leaves.hlsli"
#endif

// ---- Output Vertex Signature (11 elements, 10 vectors, 0 primitive outputs) ----

#ifdef XIAOHU_PAIR_HALVES
// 21 numbers for the 29 the pixel programs read (`foliage_pair.hlsli`): a plant's colour and fade are
// one flat word, the pixel program makes TEXCOORD11 of TEXCOORD4 and TEXCOORD3 of the corners' normal and
// tangent. Only with the pixel programs' own XIAOHU_PAIR_HALVES builds.
struct VertexOut
{
    precise float4 pos         : SV_Position; // reg 0 xyzw, noperspective
    float4 tc0                 : TEXCOORD0;   // reg 1 xyzw, linear (zw: read by none)
    nointerpolation float3 tc1 : TEXCOORD1;   // reg 2 xyz, the corners' normal
    nointerpolation float side : TEXCOORD12;  // reg 2 w, the corners' sign of the bitangent
    nointerpolation float3 tc2 : TEXCOORD2;   // reg 3 xyz, the corners' tangent
    nointerpolation uint plant : COLOR3;      // reg 3 w, tint (bytes 0 to 2) and fade (byte 3)
    float3 tc4                 : TEXCOORD4;   // reg 4 xyz, linear
    float  col1                : COLOR1;      // reg 4 w, linear
    float4 tc6                 : TEXCOORD6;   // reg 5 xyzw, linear (z: read by none)
};
#else
struct VertexOut
{
    precise float4 pos        : SV_Position; // reg 0 xyzw, noperspective
    float4 tc0                : TEXCOORD0;   // reg 1 xyzw, linear
    float3 tc1                : TEXCOORD1;   // reg 2 xyz,  linear
    float  col3               : COLOR3;      // reg 2 w,    linear
    float3 tc11               : TEXCOORD11;  // reg 3 xyz,  linear
    float3 tc2                : TEXCOORD2;   // reg 4 xyz,  linear
    float3 tc3                : TEXCOORD3;   // reg 5 xyz,  linear
    float3 tc4                : TEXCOORD4;   // reg 6 xyz,  linear
    nointerpolation uint tc5  : TEXCOORD5;   // reg 7 x,    nointerpolation uint
    float4 col1               : COLOR1;      // reg 8 xyzw, linear
    float4 tc6                : TEXCOORD6;   // reg 9 xyzw, linear
};
#endif

#ifdef XIAOHU_SHORT_CHAIN
#include "foliage_mesh_short.hlsli"
#else
groupshared uint2 gs_waveCounts[4];
#ifdef FOLIAGE_VOTE
groupshared uint gs_past[4];
#endif

[outputtopology("triangle")]
[numthreads(128, 1, 1)]
void main(
    uint gtid : SV_GroupIndex,
    uint3 gid3 : SV_GroupID,
    out vertices VertexOut verts[128],
    out indices uint3 tris[128])
{
    uint gid = gid3.x;
#ifndef FOLIAGE_VOTE
#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
    uint leafWindWord = ud[4].y;
    bool leafFarWindOn = (leafWindWord & 1u) != 0u;
    uint udShift = XIAOHU_HOST_ZERO(leafWindWord >> 1u);
#else
    uint udShift = XIAOHU_HOST_ZERO(ud[4].y);
#endif
#else
    uint udShift = XIAOHU_VOTE_ZERO(ud[4].y);
#endif
    uint4 ud2 = ud[2u + udShift];
    uint4 ud3 = ud[3u + udShift];
    uint t0Base = ud2.x;
    uint t1Base = ud2.y;
    uint t2Base = ud2.z;
    uint rootConst0 = ud3.y;
    uint batchShift = rootConst0 >> 29u;

    RawView meshletBuf = make_raw(table_entry(t1Base, T1_MESHLETS));
    RawView drawParams = make_raw(table_entry(t1Base, T1_DRAW_PARAMS));
    RawView matTable   = make_raw(table_entry(t0Base, 0x0b20u));
    RawView globalBuf  = make_raw(table_entry(t0Base, 0x0640u));

    uint matRowIdx = raw_u1(drawParams, 0x14u);
    uint matWord   = raw_u1(matTable, matRowIdx * 48u + 36u);
    uint matId     = matWord & 0xffffu;

    uint2 meshletMeta = raw_u2(meshletBuf, 0u);
    uint meshletCount = meshletMeta.x & 0x0001ffffu;
    uint primBaseByte = ((meshletMeta.x << 4u) & 0x001ffff0u) | 12u;
    uint vIdxBaseByte = primBaseByte + (meshletMeta.y << 2u);

    // Multi-meshlet threadgroup packing
    uint baseMeshlet = gid;
    uint vertSubIdx  = 0u;
    uint primSubIdx  = 0u;
    uint linearIdx   = gid;
    if (batchShift != 0u)
    {
        baseMeshlet = gid << batchShift;
        uint hdr0 = raw_u1(meshletBuf, 12u);
        uint maxV = (hdr0 & 0x7fu) + 1u;
        uint maxP = ((hdr0 >> 7u) & 0x7fu) + 1u;
        vertSubIdx = gtid / maxV;
        primSubIdx = gtid / maxP;
        linearIdx  = baseMeshlet + vertSubIdx;
    }

    uint totalBatchMeshlets = 0u;
    uint instEntryIdx;
    uint meshletIdx;
#if FOLIAGE_SKINNED
    instEntryIdx = (meshletCount != 0u) ? (linearIdx / meshletCount) : 0u;
    meshletIdx   = (meshletCount != 0u) ? (linearIdx % meshletCount) : 0u;
    if (batchShift != 0u && ((rootConst0 & 0x08000000u) != 0u))
    {
        RawView batchTable = make_raw(table_entry(t0Base, 0x0ac0u));
        uint batchEntry = raw_u1(batchTable, (rootConst0 << 2u) & 0x1ffffffcu);
        totalBatchMeshlets = batchEntry >> 15u;
    }
#else
    uint packedIndir = 0xffffffffu;
    if ((rootConst0 & 0x10000000u) != 0u)
    {
        if ((rootConst0 & 0x08000000u) == 0u)
        {
            uint indirSlot = heap_slot(rootConst0 & 0x3ffu);
            uint indirIdx  = ((rootConst0 >> 6u) & 0x001ffff0u) + linearIdx;
            Buffer<float4> indirBuf = ResourceDescriptorHeap[indirSlot];
            packedIndir = asuint(indirBuf.Load(min(indirIdx, MAX_ELEMENT)).x);
        }
        else
        {
            RawView batchTable = make_raw(table_entry(t0Base, 0x0ac0u));
            uint batchEntry = raw_u1(batchTable, (rootConst0 << 2u) & 0x1ffffffcu);
            uint clampedIdx = linearIdx;
            if (batchShift != 0u)
            {
                totalBatchMeshlets = batchEntry >> 15u;
                clampedIdx = min(totalBatchMeshlets - 1u, linearIdx);
            }
            uint chunk = batchEntry & 0x7fffu;
            if (chunk != 0x7fffu)
            {
                uint indirSlot = heap_slot(raw_u1(globalBuf, 0x07f8u));
                uint indirIdx  = (chunk << 4u) + clampedIdx;
                Buffer<float4> indirBuf = ResourceDescriptorHeap[indirSlot];
                packedIndir = asuint(indirBuf.Load(min(indirIdx, MAX_ELEMENT)).x);
            }
        }
    }

    // Divided in every case, then chosen: the driver of the RTX 4070 gets the division wrong for some
    // waves when it stands inside the branch, and whole groups showed another plant or none.
    uint divisor = max(meshletCount, 1u);
    uint wholeIdx = select(meshletCount != 0u, linearIdx / divisor, 0u);
    uint restIdx  = select(meshletCount != 0u, linearIdx % divisor, 0u);
    bool noEntry  = int(packedIndir) < 0;
    instEntryIdx = select(noEntry, wholeIdx, packedIndir >> 16u);
    meshletIdx   = select(noEntry, restIdx, packedIndir & 0xffffu);
#endif

    uint2 mHdr = raw_u2(meshletBuf, 12u + (meshletIdx << 4u));
    uint vertsPerM = (mHdr.x & 0x7fu) + 1u;
    uint primsPerM = ((mHdr.x >> 7u) & 0x7fu) + 1u;
    uint vertStart = ((mHdr.x << 2u) & 0x10000u) | (mHdr.y & 0xffffu);
    uint primStart = ((mHdr.x << 1u) & 0x10000u) | (mHdr.y >> 16u);
    uint vIdxByteOff = vIdxBaseByte + (vertStart << 1u);

    uint totalVerts = vertsPerM;
    uint totalPrims = primsPerM;
    uint localVIdx  = gtid;
    uint localPIdx  = gtid;
    uint primVBase  = 0u;
    if (batchShift != 0u)
    {
        uint groupSpan = min(baseMeshlet + (1u << batchShift), totalBatchMeshlets) - baseMeshlet;
        localVIdx  = gtid - vertsPerM * vertSubIdx;
        localPIdx  = gtid - primsPerM * primSubIdx;
        primVBase  = vertsPerM * primSubIdx;
        totalVerts = groupSpan * vertsPerM;
        totalPrims = groupSpan * primsPerM;
    }

    uint waveVerts = WaveReadLaneFirst(totalVerts);
    uint wavePrims = WaveReadLaneFirst(totalPrims);
    bool waveValid = (waveVerts != 0u) && (wavePrims != 0u) && (waveVerts <= 128u) && (wavePrims <= 128u);
    uint wEmitV = waveValid ? waveVerts : 0u;
    uint wEmitP = waveValid ? wavePrims : 0u;

    if ((gtid & 31u) == 0u)
    {
        gs_waveCounts[gtid >> 5u] = uint2(wEmitV, wEmitP);
    }
#ifdef FOLIAGE_VOTE
    // The group's vote (`group_vote.hlsli`): what the place of a vertex takes is read here, ahead of
    // the one barrier, and used again below.
    const bool voteOn = XIAOHU_VOTE_ON(ud[4].y);
    const bool works = waveValid && (gtid < totalVerts) && ((gtid < waveVerts) || ((gtid < wavePrims) && (gtid >= totalPrims)));
    uint vIdx = 0u;
    uint4 vbDesc = uint4(0u, 0u, 0u, 0u), boneIndices = uint4(0u, 0u, 0u, 0u);
    float4 q1 = float4(0.0f, 0.0f, 0.0f, 0.0f), boneWeights = q1;
    float3 localPos = float3(0.0f, 0.0f, 0.0f), folAttr = localPos;
    uint instPack = 0u, instIdx = 0u, visBit = 0u, visMask = 0u, instColorPacked = 0u, instExtraPacked = 0u;
    uint2 defBones = uint2(0u, 0u);
    RawView passCb = (RawView)0, bonePalette = (RawView)0, folMatBuf = (RawView)0, rigView = (RawView)0;
    CbvView viewCb = (CbvView)0;
    float3 camOff = localPos, currRelTrans = localPos, currSkinPos = localPos, restPos = localPos;
    float2 cellXY = float2(0.0f, 0.0f);
    float4 cM0 = q1, cM1 = q1, cM2 = q1, sR0 = q1, sR1 = q1, sR2 = q1;
    float4 vp0 = q1, vp1 = q1, vp2 = q1, vp3 = q1;
    uint seedMode = 0u, folMatOff = 0u;
    bool skipWind = true;
    // Bits 0 to 3: this vertex is certain to end up past the left, right, lower, upper side of the
    // picture. A lane without a vertex, or with one the title hides, says yes to all.
    uint past = (waveValid && (waveVerts == totalVerts) && (wavePrims == totalPrims)) ? 15u : 0u;
#ifdef XIAOHU_FAR_LEAVES
    // One of the mesh groups a far plant goes without (`foliage_leaves.hlsli`) says yes to all as well.
    Leaves leaves = leaves_whole();
    [branch]
    if (works && XIAOHU_VOTE_SHARE(ud[4].y) != 0u)
    {
        RawView packs = make_raw(table_entry(t1Base, T1_INST_PACK));
        leaves = leaves_at(XIAOHU_VOTE_SHARE(ud[4].y), meshletBuf, make_raw(table_entry(t1Base, T1_CURR_MATS)),
                           make_raw(table_entry(t1Base, T1_PASS_CB)), make_cbv(table_entry(t1Base, T1_VIEW_CB)),
                           meshletCount, meshletIdx, raw_u1(packs, instEntryIdx * 4u) & 0xffffu);
    }
    const bool stands = works && leaves.stays > 0.0f;
#else
    const bool stands = works;
#endif
    if (stands)
    {
        uint viByte = vIdxByteOff + (localVIdx << 1u);
        uint viWord = raw_u1(meshletBuf, viByte & 0x7ffffffcu);
        vIdx = (((viByte >> 1u) & 1u) != 0u) ? (viWord >> 16u) : (viWord & 0xffffu);

        vbDesc = geom_vb.Load4(0u);
        float4 q0 = asfloat(geom_vb.Load4(0x60u));
        q1 = asfloat(geom_vb.Load4(0x70u));
        uint2 posRaw = geom_vb.Load2(((vbDesc.x >> 3u) & 60u) * vIdx + ((vbDesc.x >> 7u) & 0x01fffffcu));
        float qxVal = mad(float(posRaw.x >> 8u), q1.x, q0.x);
        float qyVal = mad(float((posRaw.x & 0xffu) | ((posRaw.y & 0xffffu) << 8u)), q1.y, q0.y);
        float qzVal = mad(float(posRaw.y >> 16u), q1.z, q0.z);
        uint swiz = asuint(q0.w);
        if (swiz == 0u)
        {
            localPos = float3(qzVal, qyVal, qxVal);
        }
        else if (swiz == 1u)
        {
            localPos = float3(qyVal, qzVal, qxVal);
        }
        else
        {
            localPos = float3(qxVal, qyVal, qzVal);
        }

        uint bwDesc = geom_vb.Load(0x18u);
        uint biDesc = geom_vb.Load(0x20u);
        uint bwOff  = ((bwDesc >> 3u) & 60u) * vIdx + ((bwDesc >> 7u) & 0x01fffffcu);
        uint biOff  = ((biDesc >> 3u) & 60u) * vIdx + ((biDesc >> 7u) & 0x01fffffcu);
        boneWeights = unpack_unorm8x4(geom_vb.Load(bwOff));
        if ((biDesc & 15u) == 5u)
        {
            uint biRaw = geom_vb.Load(biOff);
            boneIndices = uint4(biRaw & 0xffu, (biRaw >> 8u) & 0xffu, (biRaw >> 16u) & 0xffu, biRaw >> 24u);
        }
        else
        {
            boneIndices = geom_vb.Load4(biOff);
        }

        uint folOff = ((vbDesc.y >> 3u) & 60u) * vIdx + ((vbDesc.y >> 7u) & 0x01fffffcu);
        if ((vbDesc.y & 15u) == 6u)
        {
            folAttr = unpack_unorm8x3(geom_vb.Load(folOff));
        }
        else
        {
            folAttr = asfloat(geom_vb.Load3(folOff));
        }

        RawView instPackBuf = make_raw(table_entry(t1Base, T1_INST_PACK));
        viewCb              = make_cbv(table_entry(t1Base, T1_VIEW_CB));
        RawView currMatBuf  = make_raw(table_entry(t1Base, T1_CURR_MATS));
        passCb              = make_raw(table_entry(t1Base, T1_PASS_CB));
        RawView visMaskBuf  = make_raw(table_entry(t1Base, T1_VIS_MASK));

        instPack = raw_u1(instPackBuf, instEntryIdx * 4u);
        instIdx  = instPack & 0xffffu;
        visMask  = 1u << (instIdx & 31u);
        visBit   = raw_u1(visMaskBuf, (instIdx >> 5u) << 2u) & visMask;

        uint4 camCellRaw = cbv_u4(viewCb, 0xd0u);
        camOff = asfloat(camCellRaw.xyz);
        cellXY = float2(float(int(camCellRaw.w << 16u) >> 16), float(int(camCellRaw.w) >> 16));

        uint mOff = instIdx * 64u;
        cM0 = raw_f4(currMatBuf, mOff + 0u);
        cM1 = raw_f4(currMatBuf, mOff + 16u);
        cM2 = raw_f4(currMatBuf, mOff + 32u);
        instColorPacked = raw_u1(currMatBuf, mOff + 52u);
        instExtraPacked = raw_u1(currMatBuf, mOff + 60u);
        currRelTrans = adjust_world_origin(float3(cM0.w, cM1.w, cM2.w), camOff, cellXY);

        RawView skinInfoB = make_raw(table_entry(t1Base, T1_SKIN_INFO));
        RawView currBoneB = make_raw(table_entry(t1Base, T1_CURR_BONES));
        bonePalette       = make_raw(table_entry(t0Base, 0x00a0u));
        defBones = raw_u2(skinInfoB, 0x30u);
        uint cBoneBase = raw_u1(currBoneB, instIdx * 4u);
        if (cBoneBase == 0xffffffffu) cBoneBase = defBones.x;
        eval_skin_matrix(bonePalette, cBoneBase, boneIndices, boneWeights, sR0, sR1, sR2);
        currSkinPos = float3(
            dot3_xyz(sR0.xyz, localPos) + sR0.w,
            dot3_xyz(sR1.xyz, localPos) + sR1.w,
            dot3_xyz(sR2.xyz, localPos) + sR2.w
        );

        seedMode  = raw_u1(drawParams, 0x24u);
        folMatBuf = make_raw(table_entry(t0Base, 0x0320u));
        folMatOff = matId * 76u;
        float windFlag = float((instExtraPacked >> 16u) & 0xffu) * INV_255;
        skipWind = ord_ne_zero(raw_f1(drawParams, 0u)) || (ord_ne_zero(windFlag) && (seedMode != 0u))
                || ((raw_u1(folMatBuf, folMatOff + 0x48u) & 1u) != 0u);
        rigView = make_raw(table_entry(t1Base, T1_RIGS));

        vp0 = cbv_f4(viewCb, 0x160u);
        vp1 = cbv_f4(viewCb, 0x170u);
        vp2 = cbv_f4(viewCb, 0x180u);
        vp3 = cbv_f4(viewCb, 0x190u);

        if (!voteOn)
        {
            past = 0u;
        }
        else if (visBit == 0u)
        {
            restPos = mad(currSkinPos.z, cM2.xyz, mad(currSkinPos.y, cM1.xyz, currSkinPos.x * cM0.xyz)) + currRelTrans;
            past &= vote_past(restPos, 0.0f, cM0.xyz, cM1.xyz, cM2.xyz, vp0, vp1, vp2, vp3);
        }
    }
    uint wavePast = WaveActiveBitAnd(past);
    [branch]
    if (wavePast != 0u)
    {
        // All past one side in a calm: only now is it worth asking how far the wind reaches.
        if (works && visBit == 0u && !skipWind)
        {
            float sway = vote_sway(rigView, uint(mad(255.0f, folAttr.x, 0.5f)), localPos)
                     + vote_flutter(make_cbv(table_entry(t2Base, 0u)), folAttr.z);
            past &= vote_past(restPos, sway, cM0.xyz, cM1.xyz, cM2.xyz, vp0, vp1, vp2, vp3);
        }
        wavePast = WaveActiveBitAnd(past);
    }
    if (WaveGetLaneCount() != 32u || !WaveActiveAllEqual(gtid >> 5u))
    {
        wavePast = 0u;
    }
    if ((gtid & 31u) == 0u)
    {
        gs_past[gtid >> 5u] = wavePast;
    }
#endif
    GroupMemoryBarrierWithGroupSync();

    uint2 wc0 = gs_waveCounts[0];
    uint2 wc1 = gs_waveCounts[1];
    uint2 wc2 = gs_waveCounts[2];
    uint2 wc3 = gs_waveCounts[3];
    uint emitVerts = max(max(wc0.x, wc1.x), max(wc2.x, wc3.x));
    uint emitPrims = max(max(wc0.y, wc1.y), max(wc2.y, wc3.y));
#ifdef FOLIAGE_VOTE
    // All of the group past one side, in waves that hold the same meshlets' counts: nothing is sent.
    // (No branch and no `&&`: the compiler would copy SetMeshOutputCounts into both ways.)
    uint4 waveDiffers = uint4((wc0 ^ wc1) | (wc0 ^ wc2), wc0 ^ wc3);
    uint groupPast = gs_past[0] & gs_past[1] & gs_past[2] & gs_past[3];
    uint sameCounts = select((waveDiffers.x | waveDiffers.y | waveDiffers.z | waveDiffers.w) == 0u, 15u, 0u);
    uint sent = select((groupPast & sameCounts) == 0u, 0xffffffffu, 0u);
    emitVerts &= sent;
    emitPrims &= sent;
#endif
    SetMeshOutputCounts(emitVerts, emitPrims);
    if (emitVerts == 0u || emitPrims == 0u)
    {
        return;
    }

#if FOLIAGE_SKINNED
    uint stalePrimWord = instEntryIdx;
#else
    uint stalePrimWord = 0u;
#endif

#ifdef FOLIAGE_VOTE
    if (stands)
#else
    if (waveValid && (gtid < totalVerts) && ((gtid < waveVerts) || ((gtid < wavePrims) && (gtid >= totalPrims))))
#endif
    {
#ifndef FOLIAGE_VOTE
        uint viByte = vIdxByteOff + (localVIdx << 1u);
        uint viWord = raw_u1(meshletBuf, viByte & 0x7ffffffcu);
        uint vIdx   = (((viByte >> 1u) & 1u) != 0u) ? (viWord >> 16u) : (viWord & 0xffffu);

        uint4 vbDesc = geom_vb.Load4(0u);
        float4 q0    = asfloat(geom_vb.Load4(0x60u));
        float4 q1    = asfloat(geom_vb.Load4(0x70u));

        uint posStride = (vbDesc.x >> 3u) & 60u;
        uint posOffset = (vbDesc.x >> 7u) & 0x01fffffcu;
        uint2 posRaw   = geom_vb.Load2(posStride * vIdx + posOffset);
        uint pxU = posRaw.x >> 8u;
        uint pyU = (posRaw.x & 0xffu) | ((posRaw.y & 0xffffu) << 8u);
        uint pzU = posRaw.y >> 16u;

        float qxVal = mad(float(pxU), q1.x, q0.x);
        float qyVal = mad(float(pyU), q1.y, q0.y);
        float qzVal = mad(float(pzU), q1.z, q0.z);

        uint swiz = asuint(q0.w);
        float3 localPos;
        if (swiz == 0u)
        {
            localPos = float3(qzVal, qyVal, qxVal);
        }
        else if (swiz == 1u)
        {
            localPos = float3(qyVal, qzVal, qxVal);
        }
        else
        {
            localPos = float3(qxVal, qyVal, qzVal);
        }

#if FOLIAGE_SKINNED
        uint bwDesc = geom_vb.Load(0x18u);
        uint biDesc = geom_vb.Load(0x20u);
        uint bwOff  = ((bwDesc >> 3u) & 60u) * vIdx + ((bwDesc >> 7u) & 0x01fffffcu);
        uint biOff  = ((biDesc >> 3u) & 60u) * vIdx + ((biDesc >> 7u) & 0x01fffffcu);
        float4 boneWeights = unpack_unorm8x4(geom_vb.Load(bwOff));
        uint4  boneIndices;
        if ((biDesc & 15u) == 5u)
        {
            uint bwRaw = geom_vb.Load(biOff);
            boneIndices = uint4(bwRaw & 0xffu, (bwRaw >> 8u) & 0xffu, (bwRaw >> 16u) & 0xffu, bwRaw >> 24u);
        }
        else
        {
            boneIndices = geom_vb.Load4(biOff);
        }
#endif

#endif
        uint ntOff = ((vbDesc.z >> 3u) & 60u) * vIdx + ((vbDesc.z >> 7u) & 0x01fffffcu);
        uint packedNT = geom_vb.Load(ntOff);
        float3 localN, localT;
        float bitanSign;
        decode_tbn(packedNT, localN, localT, bitanSign);

#ifndef FOLIAGE_VOTE
        uint folOff = ((vbDesc.y >> 3u) & 60u) * vIdx + ((vbDesc.y >> 7u) & 0x01fffffcu);
        float3 folAttr;
        if ((vbDesc.y & 15u) == 6u)
        {
            folAttr = unpack_unorm8x3(geom_vb.Load(folOff));
        }
        else
        {
            folAttr = asfloat(geom_vb.Load3(folOff));
        }
#endif
        uint rigIdx = uint(mad(255.0f, folAttr.x, 0.5f));

        uint colDesc = geom_vb.Load(0x30u);
        uint colOff  = ((colDesc >> 3u) & 60u) * vIdx + ((colDesc >> 7u) & 0x01fffffcu);
        float4 vertColor = unpack_unorm8x4(geom_vb.Load(colOff));

        uint uvOff = ((vbDesc.w >> 3u) & 60u) * vIdx + ((vbDesc.w >> 7u) & 0x01fffffcu);
        float2 uv0;
        if ((vbDesc.w & 15u) == 2u)
        {
            uv0 = asfloat(geom_vb.Load2(uvOff));
        }
        else
        {
            uv0 = lmul1_2(unpack_snorm16x2(geom_vb.Load(uvOff)), float2(q1.w, q1.w));
        }

#ifndef FOLIAGE_VOTE
        RawView instPackBuf = make_raw(table_entry(t1Base, T1_INST_PACK));
        CbvView viewCb      = make_cbv(table_entry(t1Base, T1_VIEW_CB));
        RawView currMatBuf  = make_raw(table_entry(t1Base, T1_CURR_MATS));
#endif
        RawView prevMatBuf  = make_raw(table_entry(t1Base, T1_PREV_MATS));
#ifndef FOLIAGE_VOTE
        RawView passCb      = make_raw(table_entry(t1Base, T1_PASS_CB));

        uint instPack = raw_u1(instPackBuf, instEntryIdx * 4u);
        uint instIdx  = instPack & 0xffffu;
#endif
        float instFade = float((instPack >> 16u) & 0xffu) * INV_255;

#ifndef FOLIAGE_VOTE
        uint4 camCellRaw = cbv_u4(viewCb, 0xd0u);
        float3 camOff    = asfloat(camCellRaw.xyz);
        float2 cellXY    = float2(float(int(camCellRaw.w << 16u) >> 16), float(int(camCellRaw.w) >> 16));

        uint mOff = instIdx * 64u;
        float4 cM0 = raw_f4(currMatBuf, mOff + 0u);
        float4 cM1 = raw_f4(currMatBuf, mOff + 16u);
        float4 cM2 = raw_f4(currMatBuf, mOff + 32u);
        uint instColorPacked = raw_u1(currMatBuf, mOff + 52u);
        uint instExtraPacked = raw_u1(currMatBuf, mOff + 60u);

#else
        uint mOff = instIdx * 64u;
#endif
        float4 pM0 = raw_f4(prevMatBuf, mOff + 0u);
        float4 pM1 = raw_f4(prevMatBuf, mOff + 16u);
        float4 pM2 = raw_f4(prevMatBuf, mOff + 32u);

#ifndef FOLIAGE_VOTE
        float3 currRelTrans = adjust_world_origin(float3(cM0.w, cM1.w, cM2.w), camOff, cellXY);
#endif
        float3 prevRelTrans = adjust_world_origin(float3(pM0.w, pM1.w, pM2.w), camOff, cellXY);

        float3 instTint = float3(
            float(instColorPacked & 0xffu) * INV_255,
            float((instColorPacked >> 8u) & 0xffu) * INV_255,
            float((instColorPacked >> 16u) & 0xffu) * INV_255
        );
        float instAlphaScale = (((instColorPacked >> 31u) & 1u) != 0u)
            ? (float((instColorPacked >> 24u) & 0x7fu) * INV_127)
            : 1.0f;
        float instWindFlag = float((instExtraPacked >> 16u) & 0xffu) * INV_255;

        float3 currLocalPos = localPos;
        float3 prevLocalPos = localPos;

#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
        // Read per-instance visibility mask early: hidden instances collapse every triangle
        // to clipPos = (0,0,0,1) (zero area, never rasterized) and stalePrimWord = visMask
        // does not depend on clipPos, so skipping skinning and wind produces identical pixels.
        RawView visMaskBuf = make_raw(table_entry(t1Base, T1_VIS_MASK));
        uint visWord = raw_u1(visMaskBuf, (instIdx >> 5u) << 2u);
        uint visMask = 1u << (instIdx & 31u);
        uint visBit  = visWord & visMask;
        bool visHidden = leafFarWindOn && (visBit != 0u);
#endif

#if FOLIAGE_SKINNED
#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
        if (!visHidden)
#endif
        {
#ifndef FOLIAGE_VOTE
            RawView skinInfoBuf  = make_raw(table_entry(t1Base, T1_SKIN_INFO));
            RawView currBoneIdxB = make_raw(table_entry(t1Base, T1_CURR_BONES));
#endif
            RawView prevBoneIdxB = make_raw(table_entry(t1Base, T1_PREV_BONES));
#ifndef FOLIAGE_VOTE
            RawView bonePalette  = make_raw(table_entry(t0Base, 0x00a0u));

            uint2 defBones = raw_u2(skinInfoBuf, 0x30u);
            uint cBoneBase = raw_u1(currBoneIdxB, instIdx * 4u);
            if (cBoneBase == 0xffffffffu) cBoneBase = defBones.x;
#endif
            uint pBoneBase = raw_u1(prevBoneIdxB, instIdx * 4u);
            if (pBoneBase == 0xffffffffu) pBoneBase = defBones.y;

#ifndef FOLIAGE_VOTE
            float4 sR0, sR1, sR2;
            eval_skin_matrix(bonePalette, cBoneBase, boneIndices, boneWeights, sR0, sR1, sR2);
            currLocalPos = float3(
                dot3_xyz(sR0.xyz, localPos) + sR0.w,
                dot3_xyz(sR1.xyz, localPos) + sR1.w,
                dot3_xyz(sR2.xyz, localPos) + sR2.w
            );
#else
            currLocalPos = currSkinPos;
#endif
            float3 skinN = float3(dot3_xyz(sR0.xyz, localN), dot3_xyz(sR1.xyz, localN), dot3_xyz(sR2.xyz, localN));
            float3 skinT = float3(dot3_xyz(sR0.xyz, localT), dot3_xyz(sR1.xyz, localT), dot3_xyz(sR2.xyz, localT));
            float invSN = rsqrt(dot3_yxz(skinN, skinN));
            float invST = rsqrt(dot3_yxz(skinT, skinT));
            localN = lmul3(skinN, float3(invSN, invSN, invSN));
            localT = lmul3(skinT, float3(invST, invST, invST));

#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
            if (leafFarWindOn && (pBoneBase == cBoneBase))
            {
                prevLocalPos = currLocalPos;
            }
            else
#endif
            {
                float4 pR0, pR1, pR2;
                eval_skin_matrix(bonePalette, pBoneBase, boneIndices, boneWeights, pR0, pR1, pR2);
                prevLocalPos = float3(
                    dot3_xyz(pR0.xyz, localPos) + pR0.w,
                    dot3_xyz(pR1.xyz, localPos) + pR1.w,
                    dot3_xyz(pR2.xyz, localPos) + pR2.w
                );
            }
        }
#endif

        float3 localB = lmul3(cross_exact(localT, localN), float3(bitanSign, bitanSign, bitanSign));

#ifndef FOLIAGE_VOTE
        uint seedMode = raw_u1(drawParams, 0x24u);
#endif
        uint instSeed;
        if (seedMode != 0u)
        {
            instSeed = asuint(float(instExtraPacked >> 24u) * INV_255);
        }
        else
        {
            uint2 dp28 = raw_u2(drawParams, 0x28u);
            if ((dp28.x & 1u) != 0u)
            {
                instSeed = dp28.y;
            }
            else
            {
                instSeed = hash_instance_pos(float3(cM0.w, cM1.w, cM2.w));
            }
        }

#ifndef FOLIAGE_VOTE
        RawView folMatBuf = make_raw(table_entry(t0Base, 0x0320u));
        uint folMatOff = matId * 76u;
        float windDisableF = raw_f1(drawParams, 0u);
        bool skipWind = ord_ne_zero(windDisableF) || (ord_ne_zero(instWindFlag) && (seedMode != 0u));
        if (!skipWind)
        {
            skipWind = (raw_u1(folMatBuf, folMatOff + 0x48u) & 1u) != 0u;
        }

#endif
        float3 currDisp = float3(0.0f, 0.0f, 0.0f);
        float3 prevDisp = float3(0.0f, 0.0f, 0.0f);

#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
        if (!skipWind && !visHidden)
#else
        if (!skipWind)
#endif
        {
            float fadeStart    = lmul(raw_f1(globalBuf, 0x07f0u), raw_f1(folMatBuf, folMatOff + 52u));
            float fadeInvRange = raw_f1(folMatBuf, folMatOff + 60u);

            WindContext wctx;
            wctx.windStateBuf   = make_raw(table_entry(t0Base, 0x0380u));
            wctx.gustBufCurr    = make_raw(table_entry(t0Base, 0x0400u));
            wctx.gustBufPrev    = make_raw(table_entry(t0Base, 0x07c0u));
            wctx.zoneBuf        = make_raw(table_entry(t0Base, 0x0a60u));
            wctx.maskTileBuf    = make_raw(table_entry(t0Base, 0x0940u));
            wctx.timeBuf        = make_raw(table_entry(t0Base, 0x06e0u));
#ifndef FOLIAGE_VOTE
            wctx.rigBuf         = make_raw(table_entry(t1Base, T1_RIGS));
#else
            wctx.rigBuf         = rigView;
#endif
            wctx.passCbBuf      = passCb;
            wctx.materialCb     = make_cbv(table_entry(t2Base, 0u));

            wctx.tex3dLocalRgbaCurr = tex_slot(table_entry(t0Base, 0x1700u));
            wctx.tex3dLocalRgbCurr  = tex_slot(table_entry(t0Base, 0x0f60u));
            wctx.tex3dGlobalCurr    = tex_slot(table_entry(t0Base, 0x14c0u));
            wctx.tex3dMidCurr       = tex_slot(table_entry(t0Base, 0x1360u));

            wctx.tex3dLocalRgbaPrev = tex_slot(table_entry(t0Base, 0x0fa0u));
            wctx.tex3dLocalRgbPrev  = tex_slot(table_entry(t0Base, 0x10e0u));
            wctx.tex3dGlobalPrev    = tex_slot(table_entry(t0Base, 0x1600u));
            wctx.tex3dMidPrev       = tex_slot(table_entry(t0Base, 0x0c20u));

            wctx.tex3dMask          = tex_slot(table_entry(t0Base, 0x0d80u));
            wctx.tex2dGustScale     = tex_slot(table_entry(t0Base, 0x16e0u));
            wctx.tex2dGustDir       = tex_slot(table_entry(t0Base, 0x1320u));
            wctx.tex2dGustWave      = tex_slot(table_entry(t0Base, 0x16a0u));
            wctx.tex2dTerrain       = tex_slot(table_entry(t0Base, 0x1260u));
            wctx.tex2dNoise         = tex_slot(table_entry(t0Base, 0x0f00u));
            wctx.tex1dCurve         = tex_slot(table_entry(t1Base, T1_CURVE_1D));

            uint rigBytes;
            ByteAddressBuffer rigB = ResourceDescriptorHeap[XIAOHU_SIZE_SLOT(wctx.rigBuf.slot)];
            rigB.GetDimensions(rigBytes);
            wctx.rootRigIdx    = (max(rigBytes, wctx.rigBuf.shift) - wctx.rigBuf.shift) / 80u - 1u;
            wctx.rootRigWord0  = raw_u1(wctx.rigBuf, wctx.rootRigIdx * 80u);
            wctx.rootRigHeight = f16tof32(wctx.rootRigWord0 >> 16u);

            wctx.camPos         = raw_f3(wctx.passCbBuf, 0x54u);
            wctx.windOrigin     = cbv_f4(viewCb, 0xc0u).xyz;
            wctx.maskTileOrigin = raw_f2(wctx.maskTileBuf, 0u);
            float2 times        = raw_f2(wctx.timeBuf, 0x608u);
            wctx.currTime       = times.x;
            wctx.prevTime       = times.y;

            wctx.matInteriorScale = cbv_f1(wctx.materialCb, 0x48u);
            wctx.matLeaf0         = cbv_f4(wctx.materialCb, 0x50u);
            wctx.matLeaf1         = cbv_f4(wctx.materialCb, 0x60u);
            wctx.matLeaf2         = cbv_f4(wctx.materialCb, 0x70u);

            uint pa = mad_u24(instSeed, PRNG_MUL, PRNG_ADD);
            uint pb = mad_u24(PRNG_MUL, pa, PRNG_ADD);
            uint pc = mad_u24(pa, PRNG_MUL, PRNG_ADD2);
            pc = mad_u24(PRNG_MUL, pc, PRNG_ADD);
            pa = mad_u24(pb, pc, pa);
            pb = mad_u24(pa, pc, pb);
            pc = mad_u24(pa, pb, pc);
            pa ^= (pa >> 12u); pb ^= (pb >> 12u); pc ^= (pc >> 12u);
            pa = mad_u24(pb, pc, pa);
            pb = mad_u24(pa, pc, pb);
            pc = mad_u24(pa, pb, pc);
            float baseU = float(pa & 0x00ffffffu);
            float baseV = float(pb & 0x00ffffffu);
            float rand0F = baseU * INV_2P24;
            float rand1F = baseV * INV_2P24;
            uint  rand2Bits = asuint(float(pc & 0x00ffffffu) * INV_2P24);

            uint la = mad_u24(PRNG_MUL, asuint(rand0F), PRNG_ADD);
            uint lb = mad_u24(PRNG_MUL, asuint(rand1F), PRNG_ADD);
            uint lc = mad_u24(asuint(folAttr.y), PRNG_MUL, PRNG_ADD);
            la = mad_u24(lb, lc, la);
            lb = mad_u24(la, lc, lb);
            lc = mad_u24(la, lb, lc);
            la ^= (la >> 12u); lb ^= (lb >> 12u); lc ^= (lc >> 12u);
            la = mad_u24(lb, lc, la);
            lb = mad_u24(la, lc, lb);
            lc = mad_u24(la, lb, lc);
            float2 lUvBase = float2(float(la & 0x00ffffffu) * INV_2P24, float(lb & 0x00ffffffu) * INV_2P24);

            uint da = mad_u24(PRNG_MUL, la, PRNG_ADD);
            uint db = mad_u24(PRNG_MUL, lb, PRNG_ADD);
            uint dc = mad_u24(PRNG_MUL, lc, PRNG_ADD);
            da = mad_u24(db, dc, da);
            db = mad_u24(da, dc, db);
            dc = mad_u24(da, db, dc);
            da ^= (da >> 12u); db ^= (db >> 12u); dc ^= (dc >> 12u);
            da = mad_u24(db, dc, da);
            db = mad_u24(da, dc, db);
            float2 lDirRaw = float2(
                mad(INV_2P23, float(da & 0x00ffffffu), -1.0f),
                mad(INV_2P23, float(db & 0x00ffffffu), -1.0f)
            );
            float lDirInv = rsqrt(mad(lDirRaw.x, lDirRaw.x, lDirRaw.y * lDirRaw.y));
            float2 lDir = lmul2(lDirRaw, float2(lDirInv, lDirInv));

            uint rigOff = rigIdx * 80u;
            uint4  r0 = raw_u4(wctx.rigBuf, rigOff + 0u);
            uint4  r1 = raw_u4(wctx.rigBuf, rigOff + 16u);
            float4 r2 = raw_f4(wctx.rigBuf, rigOff + 32u);
            float4 r3 = raw_f4(wctx.rigBuf, rigOff + 48u);
            float4 r4 = raw_f4(wctx.rigBuf, rigOff + 64u);

            uint   rigW0   = r0.x;
            uint2  parentR = ((rigW0 & 0xffu) != 0u) ? r0.yz : uint2(0u, 0u);
            uint   rigW12  = r0.w;
            uint   rigW16  = r1.x;
            uint   rigW20  = r1.y;
            uint   rigW24  = r1.z;
            float  rigW28  = asfloat(r1.w);
            float3 rigAxA  = r2.xyz;
            float3 rigAxB  = float3(r2.w, r3.xy);
            float3 rigOrig = float3(r3.zw, r4.x);
            float3 rigAxis = r4.yzw;

#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
            // When leafFarWindOn && currFade == 0.0f and prev/curr transforms match bit-for-bit,
            // Pass 1 root trunk sway uses identical currTime, evalPrev=false, unskinned localPos,
            // and transform inputs as Pass 0, so reuse cachedTrunkDisp and evaluate only Pass 1's
            // single-tap ln0 micro-flutter (if non-zero).
            bool reusePrevTrunk = false;
            if (leafFarWindOn)
            {
                float currFadeCheck = eval_distance_fade(wctx, currRelTrans, fadeStart, fadeInvRange);
                reusePrevTrunk = (currFadeCheck == 0.0f)
                    && all(asuint(prevRelTrans) == asuint(currRelTrans))
                    && all(asuint(pM0.xyz) == asuint(cM0.xyz))
                    && all(asuint(pM1.xyz) == asuint(cM1.xyz))
                    && all(asuint(pM2.xyz) == asuint(cM2.xyz));
            }
            float3 cachedTrunkDisp = float3(0.0f, 0.0f, 0.0f);
            uint passCount = reusePrevTrunk ? 1u : 2u;
#else
            uint passCount = 2u;
#endif
            [loop]
            for (uint passIdx = 0u; passIdx < passCount; ++passIdx)
            {
                bool isPrev = (passIdx != 0u);
                float3 pTrans = isPrev ? prevRelTrans : currRelTrans;
                float3 pRowX  = isPrev ? pM0.xyz : cM0.xyz;
                float3 pRowY  = isPrev ? pM1.xyz : cM1.xyz;
                float3 pRowZ  = isPrev ? pM2.xyz : cM2.xyz;

#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
                float3 passTrunkDisp;
#endif
                float3 pDisp = eval_foliage_displacement(
                    wctx, isPrev,
                    pTrans, pRowX, pRowY, pRowZ,
                    localPos, localN, localT, localB,
                    rigIdx, rigW0, rigW12, rigW16, rigW20, rigW24, rigW28,
                    rigAxA, rigAxB, rigOrig, rigAxis, parentR,
                    baseU, baseV, rand2Bits, lUvBase, lDir, folAttr.z,
                    fadeStart, fadeInvRange
#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
                    , leafFarWindOn
                    , instIdx
                    , passTrunkDisp
#endif
                );
                if (isPrev)
                {
                    prevDisp = pDisp;
                }
                else
                {
                    currDisp = pDisp;
#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
                    cachedTrunkDisp = passTrunkDisp;
#endif
                }
            }
#ifdef XIAOHU_LEAF_FAR_WIND_ACTIVE
            if (reusePrevTrunk)
            {
                if (asuint(wctx.prevTime) == asuint(wctx.currTime))
                {
                    prevDisp = currDisp;
                }
                else
                {
                    prevDisp = cachedTrunkDisp;
                    float lScale = CENTI * folAttr.z;
                    if (abs(lScale) >= FLT_MIN
                        && !(abs(wctx.matLeaf1.x) < FLT_MIN && abs(wctx.matLeaf1.z) < FLT_MIN && abs(wctx.matLeaf2.x) < FLT_MIN))
                    {
                        float prevTimeCycles = lmul(wctx.prevTime, INV_2PI);
                        float leafTime = mad(wctx.matLeaf2.z, folAttr.z, prevTimeCycles);
                        float f0 = lmul(CENTI * wctx.matLeaf0.z, leafTime);
                        Texture2D<float4> tex2dN = ResourceDescriptorHeap[wctx.tex2dNoise];
                        SamplerState smp67 = SamplerDescriptorHeap[67];
                        float3 ln0 = tex2dN.SampleLevel(smp67, mad(f0, lDir, lUvBase), 0.0f).xyz;
                        float3 lNoise = mad(ln0, 2.0f, -1.0f);
                        float ampT = lmul(lmul(lScale, lNoise.x), wctx.matLeaf1.x);
                        float ampB = lmul(lmul(lScale, lNoise.y), wctx.matLeaf1.z);
                        float ampN = lmul(lmul(lScale, lNoise.z), wctx.matLeaf2.x);
                        prevDisp = mad(ampB, localB, prevDisp);
                        prevDisp = mad(ampT, localT, prevDisp);
                        prevDisp = mad(ampN, localN, prevDisp);
                    }
                }
            }
#endif
        }

        precise float3 defCurrLocal = currLocalPos + currDisp;
        precise float3 defPrevLocal = prevLocalPos + prevDisp;

        precise float3 currWorld = mad(defCurrLocal.z, cM2.xyz, mad(defCurrLocal.y, cM1.xyz, lmul3(float3(defCurrLocal.x, defCurrLocal.x, defCurrLocal.x), cM0.xyz))) + currRelTrans;
        precise float3 prevWorld = mad(defPrevLocal.z, pM2.xyz, mad(defPrevLocal.y, pM1.xyz, lmul3(float3(defPrevLocal.x, defPrevLocal.x, defPrevLocal.x), pM0.xyz))) + prevRelTrans;

        float3 worldN = mad(localN.z, cM2.xyz, mad(localN.y, cM1.xyz, lmul3(float3(localN.x, localN.x, localN.x), cM0.xyz)));
        float3 worldT = mad(localT.z, cM2.xyz, mad(localT.y, cM1.xyz, lmul3(float3(localT.x, localT.x, localT.x), cM0.xyz)));
        float3 worldB = lmul3(cross_exact(worldT, worldN), float3(bitanSign, bitanSign, bitanSign));

#ifndef FOLIAGE_VOTE
        float4 vp0  = cbv_f4(viewCb, 0x160u);
        float4 vp1  = cbv_f4(viewCb, 0x170u);
        float4 vp2  = cbv_f4(viewCb, 0x180u);
        float4 vp3  = cbv_f4(viewCb, 0x190u);
#endif
        precise float4 clipPos = mad(vp2, currWorld.z, mad(vp1, currWorld.y, lmul4(vp0, float4(currWorld.x, currWorld.x, currWorld.x, currWorld.x)))) + vp3;

#if !defined(FOLIAGE_VOTE) && !defined(XIAOHU_LEAF_FAR_WIND_ACTIVE)
        RawView visMaskBuf = make_raw(table_entry(t1Base, T1_VIS_MASK));
        uint visWord = raw_u1(visMaskBuf, (instIdx >> 5u) << 2u);
        uint visMask = 1u << (instIdx & 31u);
        uint visBit  = visWord & visMask;
#endif
        if (visBit != 0u)
        {
            clipPos = float4(0.0f, 0.0f, 0.0f, 1.0f);
        }
#if FOLIAGE_SKINNED
        stalePrimWord = visMask;
#else
        stalePrimWord = visBit;
#endif

        float4 vm0 = cbv_f4(viewCb, 0x00u);
        float4 vm1 = cbv_f4(viewCb, 0x10u);
        float4 vm2 = cbv_f4(viewCb, 0x20u);
        float4 vm3 = cbv_f4(viewCb, 0x30u);
        float3 viewPos = mad(vm2.xyz, currWorld.z, mad(vm1.xyz, currWorld.y, lmul3(vm0.xyz, float3(currWorld.x, currWorld.x, currWorld.x)))) + vm3.xyz;

        float4 pvp0 = cbv_f4(viewCb, 0x1a0u);
        float4 pvp1 = cbv_f4(viewCb, 0x1b0u);
        float4 pvp2 = cbv_f4(viewCb, 0x1c0u);
        float4 pvp3 = cbv_f4(viewCb, 0x1d0u);
        precise float4 prevClip = mad(pvp2, prevWorld.z, mad(pvp1, prevWorld.y, lmul4(pvp0, float4(prevWorld.x, prevWorld.x, prevWorld.x, prevWorld.x)))) + pvp3;

        float2 mvScale = raw_f2(passCb, 0x44u);
        precise float4 tc6Out = float4(
            lmul(mvScale.x, prevClip.x * 0.5f),
            lmul(mvScale.y, lmul(-0.5f, prevClip.y)),
            prevClip.z,
            prevClip.w
        );

        if (gtid < waveVerts)
        {
            VertexOut vout;
            vout.pos  = clipPos;
            vout.tc0  = float4(uv0, 1.0f, 1.0f);
#ifdef XIAOHU_PAIR_HALVES
            vout.tc1  = worldN;
            vout.side = bitanSign;
            vout.tc2  = worldT;
            vout.plant = (instColorPacked & 0x00ffffffu) | (((instPack >> 16u) & 0xffu) << 24u);
#ifdef XIAOHU_FAR_LEAVES
            vout.tc0.z = leaves_fade(instFade, raw_f1(globalBuf, 0x0260u), leaves);
#endif
            vout.tc4  = currWorld;
            vout.col1 = lmul(vertColor.w, instAlphaScale);
#else
            vout.tc1  = worldN;
#ifdef XIAOHU_FAR_LEAVES
            vout.col3 = leaves_fade(instFade, raw_f1(globalBuf, 0x0260u), leaves);
#else
            vout.col3 = instFade;
#endif
            vout.tc11 = viewPos;
            vout.tc2  = worldT;
            vout.tc3  = worldB;
            vout.tc4  = currWorld;
            vout.tc5  = ((rigIdx & 0xffu) << 16u) | instIdx;
            vout.col1 = float4(instTint, lmul(vertColor.w, instAlphaScale));
#endif
            vout.tc6  = tc6Out;
            verts[gtid] = vout;
        }
        else if (gtid < emitVerts)
        {
            VertexOut zout = (VertexOut)0;
            verts[gtid] = zout;
        }
    }
    else if (gtid < emitVerts)
    {
        VertexOut zout = (VertexOut)0;
#ifdef XIAOHU_FAR_LEAVES
        if (works)
        {
            // Left out in a group that holds other meshlets as well: all its corners in one place.
            zout.pos = float4(0.0f, 0.0f, 0.0f, 1.0f);
        }
#endif
        if (waveValid && (gtid < waveVerts))
        {
            zout.tc0 = float4(
                asfloat(primSubIdx),
                asfloat(vertStart),
                asfloat((batchShift != 0u) ? (primsPerM * primSubIdx) : (vertsPerM - 1u)),
                asfloat(primsPerM - 1u)
            );
        }
        verts[gtid] = zout;
    }

    if (gtid < emitPrims)
    {
        uint3 tri = uint3(0u, 0u, 0u);
        if (waveValid && (gtid < wavePrims))
        {
            uint primW = stalePrimWord;
            if (gtid < totalPrims)
            {
                uint packedPrim = raw_u1(meshletBuf, primBaseByte + ((primStart + localPIdx) << 2u));
                uint p0 = (packedPrim & 0x7fu) + primVBase;
                uint p1 = ((packedPrim >> 7u) & 0x7fu) + primVBase;
                uint p2 = ((packedPrim >> 14u) & 0x7fu) + primVBase;
                primW = p0 | (p1 << 10u) | (p2 << 20u);
            }
            if (int(primW) >= 0)
            {
                uint i0 = primW & 0x3ffu;
                uint i1 = (primW >> 10u) & 0x3ffu;
                uint i2 = (primW >> 20u) & 0x3ffu;
                if (i0 < waveVerts && i1 < waveVerts && i2 < waveVerts)
                {
                    tri = uint3(i0, i1, i2);
                }
            }
        }
        tris[gtid] = tri;
    }
}
#endif
