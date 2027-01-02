// 34fb51b8a0312e82, compute: stock-resolution active 8x8 (2-wave) LDS temporal GI resolve at all drawn widths with rays ON
// (`XIAOHU_NATIVE_PC_GATHER_ACTIVE_FAST`, `render/gather_fast.rs`).
// Same root-signature bindings as `gather_rest::MIXING_WANTS`, dispatched at `groups[1].div_ceil(2)`.
//
// Optimizations over stock 8x4 `34fb51b8a0312e82`:
// 1. `[WaveSize(32)] [numthreads(8, 8, 1)]` (2 waves/group): lifts Ada/RTX 40 occupancy past the 24-blocks/SM cap while
//    keeping each 8x8 group strictly inside one 16x16 `tileMaskTex` cell (`group.x >> 1, group.y >> 1`).
// 2. Dispatch-uniform `groupshared` LDS sharing for `Source::Halves` (`ud[1].w != 0u`, `XIAOHU_NATIVE_GI_HALF_GATHER`):
//    - Zero divergent wave shuffles; zero early returns before `GroupMemoryBarrierWithGroupSync()`.
//    - Even `(x+y)&1 == 0` threads publish linearZ, pressed diffuse/specular/translucent light, roughWord, and giFlags.
//    - Odd `(x+y)&1 == 1` threads read interior cardinal neighbors directly from LDS (eliminating 75% of neighbor texture loads),
//      falling back to exact texture loads on the 1-pixel group border for 100% bit-exact `light_nearby.hlsli` `beside_*` math.
// 3. `WaveReadLaneFirst` for `camBuf`/`expBuf`/`prevExpBuf`/`expLutTex`/`t_tables`/`tileMaskTex`, pure-clear wave early-out
//    (after LDS barrier when `halves`), rsqrt-free normal checks on `!isMat1Or2`, direct octahedral normal write, and
//    moving-interior 1-`SampleLevel(s1, ...)` bilinear fast path replacing 3 `Gather4`s + 12 FMAs on `prevDiffTex` & `prevSpecTex`.
//
// Based on `native/shaders/replace/34fb51b8a0312e82.compute.hlsl` & `light_nearby.hlsli` (NOTICE#04 skuza, GPL-3.0-or-later;
// bindings nerofrizzy NOTICE#18).
//
// Made with:
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug 34fb51b8a0312e82.active.fast.compute.hlsl -Fo 34fb51b8a0312e82.active.fast.dxil

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer Main     : register(b128, space1) { uint4 cbMain_d_rows[33]; };
cbuffer Tonemap  : register(b129, space1) { uint4 cbTonemap_d_rows[43]; };
cbuffer Tile     : register(b130, space1) { uint4 cbTile_d_rows[158]; };
cbuffer PrevVP   : register(b131, space1) { uint4 cbPrevVP_d_rows[30]; };

ByteAddressBuffer camBuf     : register(t128, space1);
ByteAddressBuffer prevExpBuf : register(t129, space1);
ByteAddressBuffer expBuf     : register(t130, space1);
ByteAddressBuffer t_tables   : register(t252, space1);

Texture2D<float4> prevSpecTex    : register(t0, space2);
Texture2D<float4> prevDiffTex    : register(t1, space2);
Texture2D<float4> prevTransTex   : register(t2, space2);
Texture2D<float4> expLutTex      : register(t3, space2);
Texture2D<float4> halfDepthAoTex : register(t4, space2);
Texture2D<float4> prevNormTex    : register(t5, space2);
Texture2D<uint4>  tileMaskTex    : register(t6, space2);
Texture2D<uint4>  gbufMatTex     : register(t7, space2);
Texture2D<float4> mvTex          : register(t8, space2);
Texture2D<float4> depthTex       : register(t9, space2);
Texture2D<float4> prevDepthTex   : register(t10, space2);
Texture2D<float4> gbufNormTex    : register(t11, space2);
Texture2D<float4> curTransTex    : register(t12, space2);
Texture2D<float4> prevMetaTex    : register(t13, space2);
Texture2D<uint4>  gbufRoughTex   : register(t14, space2);
Texture2D<uint4>  giFlagsTex     : register(t15, space2);
Texture2D<uint4>  prevHalfTex    : register(t16, space2);
Texture2D<float4> curSpecTex     : register(t17, space2);
Texture2D<uint4>  curHalfTex     : register(t18, space2);
Texture2D<float4> curDiffTex     : register(t19, space2);

RWTexture2D<float4> uavTab1_640 : register(u0, space2);
RWTexture2D<float4> uavTab1_672 : register(u1, space2);
RWTexture2D<float4> uavTab1_512 : register(u2, space2);
RWTexture2D<float4> uavTab1_576 : register(u3, space2);
RWTexture2D<float4> uavTab1_544 : register(u4, space2);
RWTexture2D<float4> uavTab1_608 : register(u5, space2);
RWTexture2D<float4> uavTab1_768 : register(u6, space2);
RWTexture2D<float4> uavTab1_800 : register(u7, space2);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

// 8x8 group-shared neighbor cache for `HALVES != 0` (3 KB total, zero occupancy impact on Ada/Ampere/Turing).
groupshared float  ldsZ[64];
groupshared uint   ldsRough[64];
groupshared uint   ldsFlags[64];
groupshared float3 ldsDiffP[64];
groupshared float3 ldsSpecP[64];
groupshared float3 ldsTransP[64];

uint4 cbMain_d(uint i)    { return cbMain_d_rows[i]; }
uint4 cbTonemap_d(uint i) { return cbTonemap_d_rows[i]; }
uint4 cbTile_d(uint i)    { return cbTile_d_rows[i]; }
uint4 cbPrevVP_d(uint i)  { return cbPrevVP_d_rows[i]; }

uint begins_early(uint k) { return ((ud[1].z >> (2u * k)) & 3u) << 2u; }
uint table_slot(uint b)   { return WaveReadLaneFirst(t_tables.Load(((ud[1].y + b) >> 5u) << 2u) & 0x0fffffffu); }

static const float3 LUMA_WEIGHTS = float3(0.212500006f, 0.715399981f, 0.0720999986f);
static const uint   LEAVES = 3u;
static const int    LEAVES_KEEP = 8;
static const int    NEARBY_KEEPS = 8;
static const int    NEARBY_KEEPS_MIRRORED = 4;
static const float  ALIKE_SQ = 0.5625f;

float3 light_pressed(float3 c)  { return select(c > 1.0f, sqrt(c), c); }
float3 light_released(float3 c) { return select(c > 1.0f, c * c, c); }

float3 decode_oct_unit(float3 normRGB, out float2 octRaw, out float3 spotN, out float spotLen2)
{
    uint3 n8 = uint3(255.0f * normRGB);
    uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
    octRaw = mad(0.000488400517f, float2(n24 & 4095u, (n24 >> 12u) & 4095u), -1.0f);
    float oz = 1.0f - abs(octRaw.x) - abs(octRaw.y);
    float ot = saturate(-oz);
    spotN = float3(octRaw.x + (octRaw.x >= 0.0f ? -ot : ot), octRaw.y + (octRaw.y >= 0.0f ? -ot : ot), oz);
    spotLen2 = dot(spotN, spotN);
    return spotN * rsqrt(spotLen2);
}

uint pack_rgb9e5(float3 rgb)
{
    float3 c = min(max(rgb, 0.0f), 65408.0f);
    float maxC = max(1.52587891e-05f, max(c.x, max(c.y, c.z)));
    uint e = (asuint(maxC) + 125845504u) & 2139095040u;
    float bias = asfloat(e);
    uint r = asuint(bias + c.x) & 511u;
    uint g = asuint(bias + c.y);
    uint b = asuint(bias + c.z);
    return ((e << 4u) + 268435456u) | (b << 18u) | (g << 9u) | r;
}

float3 tonemap_fwd(float3 c, float s) { return c / mad(s, dot(c, LUMA_WEIGHTS), 1.0f); }
float3 tonemap_inv(float3 c, float s) { return c / mad(-dot(c, LUMA_WEIGHTS), s, 1.0f); }

float3 weighted_gather_rgb(float4 w, float4 gR, float4 gG, float4 gB)
{
    bool4 pos = (w > 0.0f);
    return float3(
        dot(select(pos, gR, 0.0f), w),
        dot(select(pos, gG, 0.0f), w),
        dot(select(pos, gB, 0.0f), w));
}

float border_linear_z(int2 at, int2 maxCoordI, bool someTilesOut, float2 toDepth)
{
    if (any(at < 0) || any(at > maxCoordI))
    {
        return 0.0f;
    }
    const float d = depthTex.Load(int3(at, 0)).x;
    if (d == 0.0f)
    {
        return 0.0f;
    }
    if (someTilesOut && tileMaskTex.Load(int3(at >> 4, 0)).x != 0u)
    {
        return 0.0f;
    }
    return toDepth.x / ((toDepth.y + 1.0f) - d);
}

float4 light_nearby(float2 from, float2 corner, float2 texel, float2 last, uint kind, float3 N, float z, float depthScale, float depthBias, float exposure)
{
    static const float2 PLACES[5] = { float2(0.0f, 0.0f), float2(-2.0f, -2.0f), float2(2.0f, 2.0f), float2(2.0f, -2.0f), float2(-2.0f, 2.0f) };
    const float least = select(kind == LEAVES, 0.0f, 0.75f);
    const float invZ  = 1.0f / max(9.99999975e-06f, z);
    float4 sum = 0.0f;
    float weights = 0.0f;
    for (uint i = 0u; i < 5u; ++i)
    {
        const float2 at = corner + PLACES[i];
        const float2 uv = (at + 1.0f) * texel;
        const float4 x  = at.x + float4(0.0f, 1.0f, 1.0f, 0.0f);
        const float4 y  = at.y + float4(1.0f, 1.0f, 0.0f, 0.0f);
        const float4 depths = abs(prevDepthTex.GatherRed(s0, uv));
        const uint4  meta   = asuint(prevMetaTex.GatherRed(s0, uv));
        const bool4  there  = and(and(and(x >= 0.0f, x < last.x), and(y >= 0.0f, y < last.y)), and(depths != 0.0f, (meta >> 6u) == kind));
        const float4 off    = depths - z;
        float4 w = select(there, 1.0f - saturate(min(abs(off), abs(off + depthBias)) * invZ * depthScale), 0.0f);
        if (!any(w > 0.0f))
        {
            continue;
        }
        const float4 ex    = mad(prevNormTex.GatherRed(s0, uv), 2.0f, -1.0f);
        const float4 ey    = mad(prevNormTex.GatherGreen(s0, uv), 2.0f, -1.0f);
        const float4 nz    = 1.0f - abs(ex) - abs(ey);
        const float4 t     = saturate(-nz);
        const float4 ox    = ex + select(ex >= 0.0f, -t, t);
        const float4 oy    = ey + select(ey >= 0.0f, -t, t);
        const float4 alike = (ox * N.x + oy * N.y + nz * N.z) * rsqrt(ox * ox + oy * oy + nz * nz);
        const float4 dx    = x - from.x;
        const float4 dy    = y - from.y;
        w = select(alike >= least, w / (1.0f + dx * dx + dy * dy), 0.0f);
        const float all = w.x + w.y + w.z + w.w;
        if (all > 0.0f)
        {
            const float4 r = max(prevDiffTex.GatherRed(s1, uv) * exposure, 0.0f);
            const float4 g = max(prevDiffTex.GatherGreen(s1, uv) * exposure, 0.0f);
            const float4 b = max(prevDiffTex.GatherBlue(s1, uv) * exposure, 0.0f);
            sum.x += dot(w, select(r > 1.0f, sqrt(r), r));
            sum.y += dot(w, select(g > 1.0f, sqrt(g), g));
            sum.z += dot(w, select(b > 1.0f, sqrt(b), b));
            sum.w += dot(w, (float4)(meta & 15u));
            weights += all;
        }
        if (i == 0u && weights > 0.25f)
        {
            break;
        }
    }
    return weights > 0.0f ? sum / weights : 0.0f;
}

float3 light_round(int2 pix, int2 aside, int2 last, uint kind, float z, float2 toDepth, float3 own, float exposure)
{
    const float invZ = 1.0f / max(9.99999975e-06f, z);
    float4 sum = float4(own, 1.0f);
    for (uint i = 0u; i < 9u; ++i)
    {
        const int2 at = pix + aside + 2 * (int2(i % 3u, i / 3u) - 1);
        if (i == 4u || any(at < 0) || any(at > last))
        {
            continue;
        }
        const float depth = depthTex.Load(int3(at, 0)).x;
        const uint  flags = gbufMatTex.Load(int3(at, 0)).y;
        const uint  low   = flags & 7u;
        const uint  its   = (low & 3u) == 1u ? 1u : low == 2u ? 2u : (low == 3u || (flags & 64u) != 0u) ? 3u : 0u;
        const float off   = abs(toDepth.x / ((toDepth.y + 1.0f) - depth) - z) * invZ;
        const float w     = (depth != 0.0f && its == kind) ? 1.0f - saturate(20.0f * off) : 0.0f;
        if (w > 0.0f)
        {
            sum += w * float4(light_pressed(max(curDiffTex.Load(int3(at, 0)).xyz * exposure, 0.0f)), 1.0f);
        }
    }
    return sum.xyz / sum.w;
}

[WaveSize(32)]
[numthreads(8, 8, 1)]
void main(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID)
{
    const uint2  pix       = uint2((group.x << 3u) + local.x, (group.y << 3u) + local.y);
    const float2 pixF      = float2(pix);
    const uint   ldsIdx    = (local.y << 3u) | local.x;
    const bool   halves    = (ud[1].w != 0u);
    const bool   leftOut   = halves && (((pix.x + pix.y) & 1u) != 0u);

    const float4 screenParams = asfloat(cbMain_d(1));
    const float2 maxCoord     = screenParams.xy - 1.0f;
    const int2   maxCoordI    = int2(maxCoord);
    const bool   inBounds     = (pixF.x <= maxCoord.x) && (pixF.y <= maxCoord.y);

    const uint4 cbMain32     = cbMain_d(2);
    const uint  enableReproj = cbMain32.x;
    const uint  packFlag     = cbMain32.w;

    const uint camBias     = begins_early(0u);
    const uint prevExpBias = begins_early(1u);
    const uint expBias     = begins_early(2u);

    const uint2 tileEnable   = cbTile_d(157).zw;
    const bool  someTilesOut = (tileEnable.x != 0u) && (tileEnable.y != 0u);
    uint tileOut = 0u;
    if (someTilesOut)
    {
        if (WaveIsFirstLane())
        {
            tileOut = tileMaskTex.Load(int3(group.x >> 1u, group.y >> 1u, 0)).x;
        }
        tileOut = WaveReadLaneFirst(tileOut);
    }

    const float depth   = (inBounds && tileOut == 0u) ? depthTex.Load(int3(pix, 0)).x : 0.0f;
    const bool  doClear = !inBounds || (tileOut != 0u) || (depth == 0.0f);

    const float2 expCur  = asfloat(WaveReadLaneFirst(expBuf.Load2(expBias)));
    const float  prevExp = asfloat(WaveReadLaneFirst(prevExpBuf.Load(prevExpBias)));
    const float4 cam8    = asfloat(WaveReadLaneFirst(camBuf.Load4(camBias + 8u)));
    const float4 cam24   = asfloat(WaveReadLaneFirst(camBuf.Load4(camBias + 24u)));
    const float3 cam40   = asfloat(WaveReadLaneFirst(camBuf.Load3(camBias + 40u)));
    const float2 mvScale = asfloat(WaveReadLaneFirst(camBuf.Load2(camBias + 76u)));

    const float linearZ  = doClear ? 0.0f : (cam8.x / ((cam8.y + 1.0f) - depth));
    const uint  giFlags  = doClear ? 0u : giFlagsTex.Load(int3(pix, 0)).y;
    const bool  hasSpec  = ((giFlags >> 2u) & 1u) != 0u;
    const bool  hasTrans = (giFlags & 8u) != 0u;

    uint   roughWord = 255u;
    float3 curDiff   = 0.0f;
    float3 curSpec   = 0.0f;
    float3 curTrans  = 0.0f;

    if (!doClear && !leftOut)
    {
        roughWord = gbufRoughTex.Load(int3(pix, 0)).x;
        curDiff   = curDiffTex.Load(int3(pix, 0)).xyz * expCur.x;
        if (hasSpec)
        {
            curSpec = curSpecTex.Load(int3(pix, 0)).xyz * expCur.x;
        }
        if (hasTrans)
        {
            curTrans = curTransTex.Load(int3(pix, 0)).xyz * expCur.x;
        }
    }

    // Dispatch-uniform LDS sharing for `HALVES != 0`: all 64 threads of the 8x8 group reach the barrier cleanly.
    if (halves)
    {
        if (!doClear && !leftOut)
        {
            ldsZ[ldsIdx]      = linearZ;
            ldsRough[ldsIdx]  = roughWord;
            ldsFlags[ldsIdx]  = giFlags;
            ldsDiffP[ldsIdx]  = light_pressed(max(curDiff, 0.0f));
            ldsSpecP[ldsIdx]  = hasSpec ? light_pressed(max(curSpec, 0.0f)) : 0.0f;
            ldsTransP[ldsIdx] = hasTrans ? light_pressed(max(curTrans, 0.0f)) : 0.0f;
        }
        else
        {
            ldsZ[ldsIdx]      = 0.0f;
            ldsRough[ldsIdx]  = 255u;
            ldsFlags[ldsIdx]  = 0u;
            ldsDiffP[ldsIdx]  = 0.0f;
            ldsSpecP[ldsIdx]  = 0.0f;
            ldsTransP[ldsIdx] = 0.0f;
        }

        GroupMemoryBarrierWithGroupSync();

        if (!doClear && leftOut)
        {
            const int2  pixI   = int2(pix);
            const float invCurZ = 1.0f / max(9.99999975e-06f, linearZ);
            const bool  inL    = (local.x > 0u);
            const bool  inR    = (local.x < 7u);
            const bool  inU    = (local.y > 0u);
            const bool  inD    = (local.y < 7u);

            const float zL = inL ? ldsZ[ldsIdx - 1u] : border_linear_z(pixI + int2(-1, 0), maxCoordI, someTilesOut, cam8.xy);
            const float zR = inR ? ldsZ[ldsIdx + 1u] : border_linear_z(pixI + int2( 1, 0), maxCoordI, someTilesOut, cam8.xy);
            const float zU = inU ? ldsZ[ldsIdx - 8u] : border_linear_z(pixI + int2( 0,-1), maxCoordI, someTilesOut, cam8.xy);
            const float zD = inD ? ldsZ[ldsIdx + 8u] : border_linear_z(pixI + int2( 0, 1), maxCoordI, someTilesOut, cam8.xy);

            const float4 nz = float4(zL, zR, zU, zD);
            const float4 bw = select(nz > 0.0f, 1.0f / (0.002f + abs(nz - linearZ) * invCurZ), 0.0f);

            const float most = max(max(bw.x, bw.y), max(bw.z, bw.w));
            if (most <= 0.0f)
            {
                roughWord = 255u;
            }
            else if (bw.x == most)
            {
                roughWord = inL ? ldsRough[ldsIdx - 1u] : gbufRoughTex.Load(int3(pixI + int2(-1, 0), 0)).x;
            }
            else if (bw.y == most)
            {
                roughWord = inR ? ldsRough[ldsIdx + 1u] : gbufRoughTex.Load(int3(pixI + int2( 1, 0), 0)).x;
            }
            else if (bw.z == most)
            {
                roughWord = inU ? ldsRough[ldsIdx - 8u] : gbufRoughTex.Load(int3(pixI + int2( 0,-1), 0)).x;
            }
            else
            {
                roughWord = inD ? ldsRough[ldsIdx + 8u] : gbufRoughTex.Load(int3(pixI + int2( 0, 1), 0)).x;
            }

            const float3 dL = (bw.x > 0.0f) ? (inL ? ldsDiffP[ldsIdx - 1u] : light_pressed(max(curDiffTex.Load(int3(pixI + int2(-1, 0), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
            const float3 dR = (bw.y > 0.0f) ? (inR ? ldsDiffP[ldsIdx + 1u] : light_pressed(max(curDiffTex.Load(int3(pixI + int2( 1, 0), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
            const float3 dU = (bw.z > 0.0f) ? (inU ? ldsDiffP[ldsIdx - 8u] : light_pressed(max(curDiffTex.Load(int3(pixI + int2( 0,-1), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
            const float3 dD = (bw.w > 0.0f) ? (inD ? ldsDiffP[ldsIdx + 8u] : light_pressed(max(curDiffTex.Load(int3(pixI + int2( 0, 1), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
            const float bwSum = (bw.x + bw.y) + (bw.z + bw.w);
            curDiff = light_released((bw.x * dL + bw.y * dR + bw.z * dU + bw.w * dD) / max(bwSum, 1.0e-6f));

            if (hasSpec || hasTrans)
            {
                const uint fL = (bw.x > 0.0f) ? (inL ? ldsFlags[ldsIdx - 1u] : giFlagsTex.Load(int3(pixI + int2(-1, 0), 0)).y) : 0u;
                const uint fR = (bw.y > 0.0f) ? (inR ? ldsFlags[ldsIdx + 1u] : giFlagsTex.Load(int3(pixI + int2( 1, 0), 0)).y) : 0u;
                const uint fU = (bw.z > 0.0f) ? (inU ? ldsFlags[ldsIdx - 8u] : giFlagsTex.Load(int3(pixI + int2( 0,-1), 0)).y) : 0u;
                const uint fD = (bw.w > 0.0f) ? (inD ? ldsFlags[ldsIdx + 8u] : giFlagsTex.Load(int3(pixI + int2( 0, 1), 0)).y) : 0u;

                if (hasSpec)
                {
                    const float4 sw = float4(
                        ((fL & 4u) != 0u) ? bw.x : 0.0f,
                        ((fR & 4u) != 0u) ? bw.y : 0.0f,
                        ((fU & 4u) != 0u) ? bw.z : 0.0f,
                        ((fD & 4u) != 0u) ? bw.w : 0.0f);
                    const float swSum = (sw.x + sw.y) + (sw.z + sw.w);
                    if (swSum > 0.0f)
                    {
                        const float3 sL = (sw.x > 0.0f) ? (inL ? ldsSpecP[ldsIdx - 1u] : light_pressed(max(curSpecTex.Load(int3(pixI + int2(-1, 0), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
                        const float3 sR = (sw.y > 0.0f) ? (inR ? ldsSpecP[ldsIdx + 1u] : light_pressed(max(curSpecTex.Load(int3(pixI + int2( 1, 0), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
                        const float3 sU = (sw.z > 0.0f) ? (inU ? ldsSpecP[ldsIdx - 8u] : light_pressed(max(curSpecTex.Load(int3(pixI + int2( 0,-1), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
                        const float3 sD = (sw.w > 0.0f) ? (inD ? ldsSpecP[ldsIdx + 8u] : light_pressed(max(curSpecTex.Load(int3(pixI + int2( 0, 1), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
                        curSpec = light_released((sw.x * sL + sw.y * sR + sw.z * sU + sw.w * sD) / swSum);
                    }
                    else
                    {
                        curSpec = curDiff;
                    }
                }

                if (hasTrans)
                {
                    const float4 tw = float4(
                        ((fL & 8u) != 0u) ? bw.x : 0.0f,
                        ((fR & 8u) != 0u) ? bw.y : 0.0f,
                        ((fU & 8u) != 0u) ? bw.z : 0.0f,
                        ((fD & 8u) != 0u) ? bw.w : 0.0f);
                    const float twSum = (tw.x + tw.y) + (tw.z + tw.w);
                    if (twSum > 0.0f)
                    {
                        const float3 tL = (tw.x > 0.0f) ? (inL ? ldsTransP[ldsIdx - 1u] : light_pressed(max(curTransTex.Load(int3(pixI + int2(-1, 0), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
                        const float3 tR = (tw.y > 0.0f) ? (inR ? ldsTransP[ldsIdx + 1u] : light_pressed(max(curTransTex.Load(int3(pixI + int2( 1, 0), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
                        const float3 tU = (tw.z > 0.0f) ? (inU ? ldsTransP[ldsIdx - 8u] : light_pressed(max(curTransTex.Load(int3(pixI + int2( 0,-1), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
                        const float3 tD = (tw.w > 0.0f) ? (inD ? ldsTransP[ldsIdx + 8u] : light_pressed(max(curTransTex.Load(int3(pixI + int2( 0, 1), 0)).xyz * expCur.x, 0.0f))) : 0.0f;
                        curTrans = light_released((tw.x * tL + tw.y * tR + tw.z * tU + tw.w * tD) / twSum);
                    }
                    else
                    {
                        curTrans = curDiff;
                    }
                }
            }
        }
    }

    // Safe post-barrier clear & early exit for sky / masked-tile / out-of-bounds lanes.
    RWTexture2D<float4> outDiff = ResourceDescriptorHeap[table_slot(packFlag != 0u ? 736u : 704u)];
    if (doClear)
    {
        if (inBounds)
        {
            outDiff[pix] = 0.0f;
            if (packFlag != 0u)
                uavTab1_640[pix] = 0.0f;
            else
                uavTab1_672[pix] = 0.0f;
            const float clearDepth = asfloat(WaveReadLaneFirst(camBuf.Load(camBias + 56u)));
            uavTab1_512[pix] = clearDepth.xxxx;
            uavTab1_576[pix] = 0.0f;
        }
        return;
    }

    // 5. Temporal reprojection and diffuse GI accumulation.
    float2 octRaw   = 0.0f;
    float3 spotN    = 0.0f;
    float  spotLen2 = 1.0f;
    const float3 N  = decode_oct_unit(gbufNormTex.Load(int3(pix, 0)).xyz, octRaw, spotN, spotLen2);

    const float2 uv       = saturate((pixF + 0.5f) * screenParams.zw);
    const uint   matFlags = gbufMatTex.Load(int3(pix, 0)).y;
    const float2 mv       = mvTex.SampleLevel(s0, uv, 0.0f).xy;

    const float2 ndc = float2(mad(uv.x, 2.0f, -1.0f), mad(uv.y, -2.0f, 1.0f));
    const float3 rayDir = float3(
        mad(cam8.z,  ndc.x, mad(cam8.w,  ndc.y, cam24.x)),
        mad(cam24.y, ndc.x, mad(cam24.z, ndc.y, cam24.w)),
        mad(cam40.x, ndc.x, mad(cam40.y, ndc.y, cam40.z)));
    const float3 pos = rayDir * linearZ;

    const uint  roughBits3 = (roughWord >> 4u) & 7u;
    const uint  roughBits4 = roughWord & 15u;
    const bool  roughBit7  = ((roughWord >> 7u) & 1u) != 0u;
    const float rough3     = (float)roughBits3 * 0.142857149f;
    const float rough4     = (float)roughBits4 * 0.0666666701f;

    const uint matId3    = matFlags & 7u;
    const uint matId2    = matFlags & 3u;
    const bool isMat1    = (matId2 == 1u);
    const bool isMat2    = (matId3 == 2u);
    const bool isMat1Or2 = isMat1 || isMat2;
    const uint surfaceClass = isMat1 ? 1u : isMat2 ? 2u : ((matId3 == 3u) || ((matFlags & 64u) != 0u)) ? 3u : 0u;

    const float2 prevUV   = mad(mvScale, mv, uv);
    const float2 prevPixF = mad(screenParams.xy, prevUV, -0.5f);
    const float2 gatherUV = (floor(prevPixF) + 1.0f) * screenParams.zw;

    float4 reprojW         = 0.0f;
    float3 diffOut         = curDiff;
    float  blendFactor     = 0.0f;
    float  specHistFactor  = 1.0f;
    int    effHistCount    = 1;
    int    lightFrames     = 1;
    bool   lightFound      = false;
    bool   lightNearby     = false;
    float  negMaxPrevDepth = asfloat(0x80000000u);
    bool4  prevProbe       = false;
    bool   canSampleSpec   = false;
    float2 sampleUVSpec    = 0.0f;

    const bool reprojInBounds = (enableReproj != 0u) &&
        (abs(mad(prevUV.x, 2.0f, -1.0f)) < 1.0f) &&
        (abs(mad(prevUV.y, -2.0f, 1.0f)) < 1.0f);

    if (reprojInBounds)
    {
        const float4 gPrevSigned = prevDepthTex.GatherRed(s0, gatherUV);
        const float4 gPrevDepth  = abs(gPrevSigned);
        prevProbe = gPrevSigned < 0.0f;
        const uint4  gPrevMeta   = asuint(prevMetaTex.GatherRed(s0, gatherUV));

        const float4 r0 = asfloat(cbPrevVP_d(26));
        const float4 r1 = asfloat(cbPrevVP_d(27));
        const float4 r2 = asfloat(cbPrevVP_d(28));
        const float4 r3 = asfloat(cbPrevVP_d(29));

        const float3 clipXYW = pos.x * r0.xyw + pos.y * r1.xyw + pos.z * r2.xyw + r3.xyw;
        const float2 clipNdc = clipXYW.xy / clipXYW.z;
        const float  du      = mad(-0.5f, clipNdc.x, prevUV.x - 0.5f);
        const float  dv      = prevUV.y - mad(clipNdc.y, -0.5f, 0.5f);
        const float  uvDiff  = sqrt(du * du + dv * dv);
        const float  motionFactor     = saturate(999.999939f * uvDiff);
        const float  normalMotionTerm = saturate(250.0f * uvDiff);

        const float maxPrevDepth = max(max(gPrevDepth.w, gPrevDepth.z), max(gPrevDepth.x, gPrevDepth.y));
        negMaxPrevDepth = -maxPrevDepth;

        const float2 cbMain256     = asfloat(cbMain_d(16).zw);
        const float  depthRejSlow  = asfloat(cbMain_d(7).w);
        const float  depthRejScale = (motionFactor > 0.5f) ? cbMain256.x : depthRejSlow;
        const float  depthBias     = cbMain256.y;

        const uint3 cbMain128      = cbMain_d(8).yzw;
        const int   maxHistA       = asint(cbMain128.x);
        const int   maxHistB       = asint(cbMain128.y);
        const float normalRejParam = asfloat(cbMain128.z);

        const int2  basePos  = int2(prevPixF);
        const bool  x0Ok     = (basePos.x >= 0) && (basePos.x < maxCoordI.x);
        const bool  x1Ok     = ((basePos.x + 1) >= 0) && ((basePos.x + 1) < maxCoordI.x);
        const bool  y0Ok     = (basePos.y >= 0) && (basePos.y < maxCoordI.y);
        const bool  y1Ok     = ((basePos.y + 1) >= 0) && ((basePos.y + 1) < maxCoordI.y);
        const bool4 tapValid = and(bool4(x0Ok && y1Ok, x1Ok && y1Ok, x1Ok && y0Ok, x0Ok && y0Ok), (gPrevDepth != 0.0f));

        const float  invSafeZ  = 1.0f / max(9.99999975e-06f, linearZ);
        const float4 dz        = gPrevDepth - linearZ;
        const float4 relDz     = min(abs(dz), abs(dz + depthBias)) * invSafeZ;
        const uint4  tapClass  = gPrevMeta >> 6u;
        const float4 tapRough2 = (float4)((gPrevMeta >> 4u) & 3u) * 0.333333343f;
        const float4 tapHist   = (float4)(gPrevMeta & 15u);

        const bool4 classOk = and(tapValid, tapClass == surfaceClass);
        float4 disocc       = select(tapClass == surfaceClass, saturate(relDz * depthRejScale), 1.0f);
        float  accNormalConf = 0.0f;

        if ((normalRejParam > 0.0f) && WaveActiveAnyTrue(isMat1Or2 || any(classOk)))
        {
            const float4 gPrevNormX = prevNormTex.GatherRed(s0, gatherUV);
            const float4 gPrevNormY = prevNormTex.GatherGreen(s0, gatherUV);
            const float4 ex   = mad(gPrevNormX, 2.0f, -1.0f);
            const float4 ey   = mad(gPrevNormY, 2.0f, -1.0f);
            const float4 nz   = 1.0f - abs(ex) - abs(ey);
            const float4 t    = saturate(-nz);
            const float4 ox   = ex + select(ex >= 0.0f, -t, t);
            const float4 oy   = ey + select(ey >= 0.0f, -t, t);
            const float4 d    = ox * spotN.x + oy * spotN.y + nz * spotN.z;
            const float4 len2 = ox * ox + oy * oy + nz * nz;
            const bool4  normOk = and(d >= 0.0f, (d * d) >= (ALIKE_SQ * spotLen2) * len2);
            disocc = select(normOk, disocc, 1.0f);

            if (isMat1Or2)
            {
                const float  normalMotionScale = normalRejParam * normalMotionTerm;
                const float4 ndot  = d * rsqrt(spotLen2 * len2);
                const float4 nConf = select(tapValid, saturate(100.0f * ((0.00999999978f - normalMotionScale) + ndot)), 0.0f);
                accNormalConf = max(max(nConf.x, nConf.y), max(nConf.z, nConf.w));
            }
            else
            {
                accNormalConf = any(tapValid) ? 1.0f : 0.0f;
            }
        }

        const float2 f      = frac(prevPixF);
        const float2 omf    = 1.0f - f;
        const float4 bilinW = float4(omf.x * f.y, f.x * f.y, f.x * omf.y, omf.x * omf.y);
        reprojW = select(tapValid, bilinW * (1.0f - disocc), 0.0f);

        const float wSum = (reprojW.x + reprojW.y) + (reprojW.z + reprojW.w);
        if (!(wSum > 0.0f) && surfaceClass != LEAVES)
        {
            // Spatial fallback below (`light_round`).
        }
        else if (!(wSum > 0.0f))
        {
            float4 nearby = light_nearby(prevPixF, floor(prevPixF), screenParams.zw, maxCoord, surfaceClass, N, linearZ, depthRejScale, depthBias, prevExp);
            lightNearby = nearby.w > 0.0f;
            lightFound  = lightNearby;
            if (lightNearby)
            {
                lightFrames = clamp((int)(nearby.w + 0.5f) + 1, 2, max(2, min(select(isMat1Or2, maxHistB, maxHistA), NEARBY_KEEPS)));
                diffOut = light_released(lerp(light_pressed(curDiff), nearby.xyz, 1.0f - 1.0f / (float)lightFrames));
            }
        }
        else
        {
            lightFound = true;
            const float invWSum = 1.0f / wSum;
            reprojW *= invWSum;

            const float  histSum      = dot(reprojW, tapHist);
            const int    histCount    = (int)mad(histSum, 1.0f, 0.5f) + 1;
            const float4 depthPenalty = mad(-0.5f * saturate(64.0f * relDz), motionFactor, 1.0f);
            const float  reprojConf   = dot(reprojW, depthPenalty) * accNormalConf;

            // Interior-wave hardware bilinear fast path: 1 SampleLevel instead of 3 Gather4s + 12 FMAs (NaN-clamped via max(..., 0)).
            const bool   allGood   = all(tapValid) && all(disocc < 1.0f);
            const float  uEff      = reprojW.y + reprojW.z;
            const float  vEff      = reprojW.x + reprojW.y;
            const float  delta     = reprojW.y - uEff * vEff;
            const bool   canSample = allGood && all(prevPixF >= 0.0f) && (abs(delta) <= 0.004f);
            const float2 sampleUV  = (floor(prevPixF) + 0.5f + saturate(float2(uEff, vEff))) * screenParams.zw;
            canSampleSpec = canSample && all(prevProbe);
            sampleUVSpec  = sampleUV;

            float3 prevDiff;
            if (WaveActiveAllTrue(canSample))
            {
                prevDiff = max(prevDiffTex.SampleLevel(s1, sampleUV, 0.0f).xyz * prevExp, 0.0f);
            }
            else
            {
                float4 gDiffR = prevDiffTex.GatherRed(s1, gatherUV);
                float4 gDiffG = prevDiffTex.GatherGreen(s1, gatherUV);
                float4 gDiffB = prevDiffTex.GatherBlue(s1, gatherUV);
                prevDiff = max(weighted_gather_rgb(reprojW, gDiffR, gDiffG, gDiffB) * prevExp, 0.0f);
            }

            const float3 cbMain512      = asfloat(cbMain_d(32).xyz);
            const float  useRoughDisocc = asfloat(cbMain_d(13).w);
            const float  specHistScale  = asfloat(cbMain_d(30).z);

            float conf = reprojConf;
            if (((matFlags & 23u) != 3u) && (useRoughDisocc > 0.0f) && !roughBit7 && (matId3 != 5u))
            {
                const float4 gHalfZ    = halfDepthAoTex.GatherGreen(s1, uv);
                const float2 halfF     = frac(mad(cbMain512.xy, uv, -0.5f));
                const float2 halfOmf   = 1.0f - halfF;
                const float  invSafeZ2 = 1.0f / max(0.00100000005f, linearZ);

                const float4 halfPass = select(abs(gHalfZ - linearZ) * invSafeZ2 < 0.0500000007f, 1.0f, 0.0f);
                const float4 hw = halfPass * float4(
                    halfF.y * halfOmf.x,
                    halfF.x * halfF.y,
                    halfF.x * halfOmf.y,
                    halfOmf.x * halfOmf.y);

                float halfAo = 1.0f;
                if (any(hw > 0.0f))
                {
                    float4 gHalfAo = halfDepthAoTex.GatherRed(s1, uv);
                    halfAo = dot(gHalfAo, hw) / ((hw.x + hw.y) + (hw.z + hw.w));
                }

                const float  ao1        = saturate(halfAo);
                const float  ao2        = ao1 * ao1;
                const float  ao4        = ao2 * ao2;
                const float  prevRough2 = dot(reprojW, tapRough2);
                const float2 cbMain176  = asfloat(cbMain_d(11).zw);
                float invDenom = 1.0f / (cbMain176.x - cbMain176.y);
                invDenom = select(isinf(invDenom), abs(invDenom), invDenom);
                const float roughRamp = saturate((abs(rough3 - prevRough2) - cbMain176.y) * invDenom);
                const float roughMod  = mad(cbMain512.z, rough3 - 1.0f, 1.0f);
                conf = (reprojConf * ao4) * roughRamp * roughMod;
            }

            const float2 cbMain400 = asfloat(cbMain_d(25).xy);
            const float  roughMod4 = select(isMat1Or2 && (cbMain400.x > 0.0f), mad(cbMain400.y, 1.0f - rough4, rough4), rough4);

            specHistFactor = specHistScale * roughMod4;
            effHistCount   = min((int)max(1.0f, 16.0f * conf * specHistFactor), histCount);
            const int maxHist     = select(isMat1Or2, maxHistB, maxHistA);
            const int clampedHist = min(maxHist, effHistCount);
            blendFactor = 1.0f - (1.0f / (float)clampedHist);

            lightFrames = (surfaceClass == LEAVES) ? max(effHistCount, min(LEAVES_KEEP, histCount)) : effHistCount;
            const float  lightFactor = 1.0f - (1.0f / (float)min(maxHist, lightFrames));
            const float3 prevComp    = select(prevDiff > 1.0f, sqrt(prevDiff), prevDiff);
            const float3 curComp     = select(curDiff  > 1.0f, sqrt(curDiff),  curDiff);
            const float3 blended     = lerp(curComp, prevComp, lightFactor);
            diffOut = select(blended > 1.0f, blended * blended, blended);
        }
    }

    if ((enableReproj != 0u) && !lightFound)
    {
        diffOut = light_released(light_round(int2(pix), leftOut ? int2(1, 0) : int2(0, 0), maxCoordI, surfaceClass, linearZ, cam8.xy, light_pressed(curDiff), expCur.x));
    }

    // 6. Store diffuse GI, signed linear depth, octahedral normal, and packed history metadata.
    const float3 diffFinal = diffOut * expCur.y;
    if (packFlag != 0u)
    {
        outDiff[pix] = asfloat(pack_rgb9e5(diffFinal)).xxxx;
    }
    else
    {
        outDiff[pix] = float4(diffFinal, 0.0f);
    }

    uavTab1_512[pix] = select(hasSpec, -linearZ, linearZ).xxxx;
    uavTab1_576[pix] = float4(saturate(mad(octRaw, 0.5f, 0.5f)), 0.0f, 0.0f);

    const uint rough2Packed = (uint)(0.428571463f * (float)roughBits3);
    if (lightNearby && (hasSpec || hasTrans))
    {
        lightFrames = min(lightFrames, NEARBY_KEEPS_MIRRORED);
    }
    const uint metaWord = (surfaceClass << 6u) | (rough2Packed << 4u) | (uint)min(15, lightFrames);
    uavTab1_544[pix] = asfloat(metaWord).xxxx;

    // Lazily compute shared tonemap parameters and view-ray alignment only when needed.
    const uint packSpecFlag = cbTonemap_d(42).x;
    float tonemapScale = 0.0f;
    float viewAlign    = 0.0f;
    if (hasSpec || (hasTrans && (blendFactor > 0.0f)))
    {
        tonemapScale = asfloat(cbTonemap_d(9).x) * WaveReadLaneFirst(expLutTex.Load(int3(0, 0, 0)).x);

        if (blendFactor > 0.0f)
        {
            const float3 pr0     = asfloat(cbMain_d(21).xyz);
            const float3 pr1     = asfloat(cbMain_d(22).xyz);
            const float3 pr2     = asfloat(cbMain_d(23).xyz);
            const float2 prevNdc = float2(mad(prevUV.x, 2.0f, -1.0f), mad(prevUV.y, -2.0f, 1.0f));
            const float3 prevRay = float3(
                mad(pr0.x, prevNdc.x, mad(pr0.y, prevNdc.y, pr0.z)),
                mad(pr1.x, prevNdc.x, mad(pr1.y, prevNdc.y, pr1.z)),
                mad(pr2.x, prevNdc.x, mad(pr2.y, prevNdc.y, pr2.z)));
            const float3 prevDir = normalize(prevRay * negMaxPrevDepth);
            const float3 curDir  = normalize(pos);
            viewAlign = saturate((-dot(curDir, prevDir) - 0.995000005f) * 200.000198f);
        }
    }

    // 7. Specular GI temporal accumulation.
    if (hasSpec)
    {
        float3 tmSpec = tonemap_fwd(curSpec, tonemapScale);

        if (blendFactor > 0.0f)
        {
            if (WaveActiveAllTrue(canSampleSpec))
            {
                float3 prevSpec   = max(prevSpecTex.SampleLevel(s1, sampleUVSpec, 0.0f).xyz * prevExp, 0.0f);
                float3 tmPrevSpec = tonemap_fwd(prevSpec, tonemapScale);
                tmSpec = lerp(tmSpec, tmPrevSpec, (blendFactor * specHistFactor) * viewAlign);
            }
            else
            {
                float4 gSpecR   = prevSpecTex.GatherRed(s1, gatherUV);
                float4 gSpecG   = prevSpecTex.GatherGreen(s1, gatherUV);
                float4 gSpecB   = prevSpecTex.GatherBlue(s1, gatherUV);
                float4 specW    = select(prevProbe, reprojW, 0.0f);
                float  specSum  = (specW.x + specW.y) + (specW.z + specW.w);
                bool   anyProbe = specSum > 0.0f;
                specW = select(all(prevProbe), specW, specW / select(anyProbe, specSum, 1.0f));
                float3 prevSpec   = max(weighted_gather_rgb(specW, gSpecR, gSpecG, gSpecB) * prevExp, 0.0f);
                float3 tmPrevSpec = tonemap_fwd(prevSpec, tonemapScale);
                tmSpec = lerp(tmSpec, tmPrevSpec, select(anyProbe, (blendFactor * specHistFactor) * viewAlign, 0.0f));
            }
        }

        const float3 specFinal = tonemap_inv(tmSpec, tonemapScale) * expCur.y;
        if (packSpecFlag != 0u)
        {
            uavTab1_608[pix] = asfloat(pack_rgb9e5(specFinal)).xxxx;
        }
        else
        {
            uavTab1_800[pix] = float4(specFinal, 0.0f);
        }
        uavTab1_768[pix] = float4(specFinal, 0.0f);
    }

    // 8. Secondary specular / translucent GI temporal accumulation.
    float3 transFinal = 0.0f;
    if (hasTrans)
    {
        float3 transVal = curTrans;
        if (blendFactor > 0.0f)
        {
            float4 gTR   = prevTransTex.GatherRed(s1, gatherUV);
            float4 gTG   = prevTransTex.GatherGreen(s1, gatherUV);
            float4 gTB   = prevTransTex.GatherBlue(s1, gatherUV);
            float4 tw    = select((gTR + gTG + gTB) > 0.0f, reprojW, 0.0f);
            float  twSum = (tw.x + tw.y) + (tw.z + tw.w);
            if (twSum > 0.0f)
            {
                float3 prevTransRaw = weighted_gather_rgb(tw, gTR, gTG, gTB) / twSum;
                if (any(prevTransRaw > 0.0f))
                {
                    float3 tmTrans     = tonemap_fwd(transVal, tonemapScale);
                    float3 tmPrevTrans = tonemap_fwd(prevTransRaw * prevExp, tonemapScale);
                    tmTrans  = lerp(tmTrans, tmPrevTrans, (blendFactor * specHistFactor) * viewAlign);
                    transVal = tonemap_inv(tmTrans, tonemapScale);
                }
            }
        }
        transFinal = transVal * expCur.y;
    }

    if (packSpecFlag != 0u)
    {
        uavTab1_640[pix] = select(hasTrans, asfloat(pack_rgb9e5(transFinal)).xxxx, 0.0f);
    }
    else
    {
        uavTab1_672[pix] = float4(transFinal, 0.0f);
    }

    // 9. Half-resolution 6-5-5 temporal accumulation (even pixels only).
    if (((pix.x | pix.y) & 1u) == 0u)
    {
        const uint2 halfPix = pix >> 1u;
        const uint  cur16   = curHalfTex.Load(int3(halfPix, 0)).x;
        float3 c = float3(
            saturate((float)(cur16 & 63u) * 0.0158730168f),
            saturate((float)((cur16 >> 6u) & 31u) * 0.0322580636f),
            saturate((float)((cur16 >> 11u) & 31u) * 0.0322580636f));

        if ((saturate(prevUV.x) == prevUV.x) && (saturate(prevUV.y) == prevUV.y))
        {
            const uint2 prevHalfPix = uint2(round(prevPixF * 0.5f));
            const uint  prev16      = prevHalfTex.Load(int3(prevHalfPix, 0)).x;
            const float3 p = float3(
                saturate((float)(prev16 & 63u) * 0.0158730168f),
                saturate((float)((prev16 >> 6u) & 31u) * 0.0322580636f),
                saturate((float)((prev16 >> 11u) & 31u) * 0.0322580636f));
            c = lerp(c, p, blendFactor);
        }

        const uint p0       = (uint)(63.0f * saturate(c.x));
        const uint p1       = (uint)(31.0f * saturate(c.y));
        const uint p2       = (uint)(31.0f * saturate(c.z));
        const uint packed16 = p0 | (p1 << 6u) | (p2 << 11u);

        RWTexture2D<float4> outHalfTex = ResourceDescriptorHeap[table_slot(832u)];
        outHalfTex[halfPix] = asfloat(packed16).xxxx;
    }
}
