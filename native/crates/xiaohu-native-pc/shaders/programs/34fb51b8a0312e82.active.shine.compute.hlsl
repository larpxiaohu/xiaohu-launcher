// 34fb51b8a0312e82, compute: shine-only active form without ray tracing (`XIAOHU_NATIVE_PC_PROBES_SHINE`, `render/probes_shine.rs`).
// Same bindings (`MIXING_WANTS`, `34fb51b8a0312e82.compute.tabled`) and same non-diffuse outputs as the pack's active program.
//
// Used only when ray tracing is off, `SKY_LIGHT` and `REFLECT_SKY` are off, and `render/estimate.rs` (`Role::Resolves`) immediately overwrites
// `lightOut` (`u1.22`/`u1.23`) unread on every non-sky pixel (`depth > 0`). Sky and masked-tile clears still write `lightOut = 0` so
// `ESTIMATE_RAISE_FAST` remains exact.
//
// Eliminated work vs stock active `34fb51b8a0312e82.compute.hlsl`:
// 1. Drops all diffuse inputs (`prevDiffTex` 3x Gather4, normal `curDiffTex` load, `light_nearby` up to 30 Gather4s, `light_round` 24 loads),
//    diffuse HDR blend, and non-sky `lightOut` UAV stores.
// 2. Static-warp fast path (`WaveActiveAllTrue(enableReproj != 0 && mv == 0 && pix < maxCoord && !isMat1Or2)`): single-texel Loads for
//    `prevDepthTex`, `prevNormTex`, `prevMetaTex`, `prevSpecTex`, and `prevTransTex` instead of 4-tap Gather4s (bit-exact).
// 3. Wave-uniform loads via `WaveReadLaneFirst` (`camBuf`, `expBuf`, `prevExpBuf`, `expLutTex`, `t_tables`, 1-per-group `tileMaskTex`),
//    deferred exposure loads behind `WaveActiveAnyTrue(hasSpec || hasTrans)`, rsqrt-free normal checks on `!isMat1Or2`, and direct `normalOut` write.
//
// Made with: dxc -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug 34fb51b8a0312e82.active.shine.compute.hlsl -Fo 34fb51b8a0312e82.active.shine.dxil

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer Main : register(b128, space1) { uint4 cbMain[33]; };
cbuffer Tonemap : register(b129, space1) { uint4 cbTonemap[43]; };
cbuffer Tile : register(b130, space1) { uint4 cbTile[158]; };
cbuffer PrevVP : register(b131, space1) { uint4 cbPrevVP[30]; };

ByteAddressBuffer camBuf : register(t128, space1);
ByteAddressBuffer prevExpBuf : register(t129, space1);
ByteAddressBuffer expBuf : register(t130, space1);
ByteAddressBuffer t_tables : register(t252, space1);

Texture2D<float4> prevSpecTex : register(t0, space2);
Texture2D<float4> prevTransTex : register(t2, space2);
Texture2D<float4> expLutTex : register(t3, space2);
Texture2D<float4> halfDepthAoTex : register(t4, space2);
Texture2D<float4> prevNormTex : register(t5, space2);
Texture2D<uint4> tileMaskTex : register(t6, space2);
Texture2D<uint4> gbufMatTex : register(t7, space2);
Texture2D<float4> mvTex : register(t8, space2);
Texture2D<float4> depthTex : register(t9, space2);
Texture2D<float4> prevDepthTex : register(t10, space2);
Texture2D<float4> gbufNormTex : register(t11, space2);
Texture2D<float4> curTransTex : register(t12, space2);
Texture2D<float4> prevMetaTex : register(t13, space2);
Texture2D<uint4> gbufRoughTex : register(t14, space2);
Texture2D<uint4> giFlagsTex : register(t15, space2);
Texture2D<uint4> prevHalfTex : register(t16, space2);
Texture2D<float4> curSpecTex : register(t17, space2);
Texture2D<uint4> curHalfTex : register(t18, space2);
Texture2D<float4> curDiffTex : register(t19, space2);

RWTexture2D<float4> glossPackedOut : register(u0, space2);
RWTexture2D<float4> glossOut : register(u1, space2);
RWTexture2D<float4> depthOut : register(u2, space2);
RWTexture2D<float4> normalOut : register(u3, space2);
RWTexture2D<float4> noteOut : register(u4, space2);
RWTexture2D<float4> coatPackedOut : register(u5, space2);
RWTexture2D<float4> coatKeptOut : register(u6, space2);
RWTexture2D<float4> coatOut : register(u7, space2);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

#define HALVES (ud[1].w != 0u)
#define LIGHT 704u
#define LIGHT_PACKED 736u
#define DISTANCE 832u

static const float3 LUMA_WEIGHTS = float3(0.212500006f, 0.715399981f, 0.0720999986f);
static const uint LEAVES = 3u;
static const int LEAVES_KEEP = 8;
static const float ALIKE_SQ = 0.5625f;
static const int2 BESIDE[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };

uint Nudge(uint i) { return ((ud[1].z >> (i << 1u)) & 3u) << 2u; }
#define VIEW(o) (Nudge(0u) + (o))
#define PAST_EXPOSURE(o) (Nudge(1u) + (o))
#define EXPOSURE(o) (Nudge(2u) + (o))

uint Slot(uint entry)
{
    return WaveReadLaneFirst(t_tables.Load(((ud[1].y + entry) >> 5u) << 2u) & 0x0fffffffu);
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

float3 tonemap_fwd(float3 c, float s)
{
    return c / mad(s, dot(c, LUMA_WEIGHTS), 1.0f);
}

float3 tonemap_inv(float3 c, float s)
{
    return c / mad(-dot(c, LUMA_WEIGHTS), s, 1.0f);
}

float3 light_pressed(float3 c) { return select(c > 1.0f, sqrt(c), c); }
float3 light_released(float3 c) { return select(c > 1.0f, c * c, c); }

float3 weighted_gather_rgb(float4 w, float4 gR, float4 gG, float4 gB)
{
    bool4 pos = (w > 0.0f);
    return float3(
        dot(select(pos, gR, 0.0f), w),
        dot(select(pos, gG, 0.0f), w),
        dot(select(pos, gB, 0.0f), w));
}

float4 beside_weights(int2 pix, int2 last, float z, float2 toDepth)
{
    const float4 depth = float4(
        depthTex.Load(int3(pix + BESIDE[0], 0)).x,
        depthTex.Load(int3(pix + BESIDE[1], 0)).x,
        depthTex.Load(int3(pix + BESIDE[2], 0)).x,
        depthTex.Load(int3(pix + BESIDE[3], 0)).x);
    const bool4 there = and(depth != 0.0f, bool4(pix.x > 0, pix.x < last.x, pix.y > 0, pix.y < last.y));
    const float4 off = abs(toDepth.x / ((toDepth.y + 1.0f) - depth) - z) / max(9.99999975e-06f, z);
    return select(there, 1.0f / (0.002f + off), 0.0f);
}

bool4 beside_tile_out(int2 pix)
{
    return uint4(
        tileMaskTex.Load(int3((pix + BESIDE[0]) >> 4, 0)).x,
        tileMaskTex.Load(int3((pix + BESIDE[1]) >> 4, 0)).x,
        tileMaskTex.Load(int3((pix + BESIDE[2]) >> 4, 0)).x,
        tileMaskTex.Load(int3((pix + BESIDE[3]) >> 4, 0)).x) != 0u;
}

uint beside_word(int2 pix, float4 w)
{
    const float most = max(max(w.x, w.y), max(w.z, w.w));
    if (most <= 0.0f)
    {
        return 255u;
    }
    const uint which = w.x == most ? 0u : w.y == most ? 1u : w.z == most ? 2u : 3u;
    return gbufRoughTex.Load(int3(pix + BESIDE[which], 0)).x;
}

// Mirrors of the four half-gather neighbours (`flag`); falls back to `curDiffTex` only if none mirrors.
float3 beside_mirrored_or_diff(Texture2D<float4> from, uint flag, int2 pix, float4 w, float exposure)
{
    float4 sum = 0.0f;
    for (uint i = 0u; i < 4u; ++i)
    {
        const int3 at = int3(pix + BESIDE[i], 0);
        if (w[i] > 0.0f && (giFlagsTex.Load(at).y & flag) != 0u)
        {
            sum += w[i] * float4(light_pressed(max(from.Load(at).xyz * exposure, 0.0f)), 1.0f);
        }
    }
    if (sum.w > 0.0f)
    {
        return light_released(sum.xyz / sum.w);
    }
    float3 dsum = 0.0f;
    for (uint j = 0u; j < 4u; ++j)
    {
        dsum += w[j] * light_pressed(max(curDiffTex.Load(int3(pix + BESIDE[j], 0)).xyz * exposure, 0.0f));
    }
    return light_released(dsum / max(w.x + w.y + w.z + w.w, 1.0e-6f));
}

[numthreads(8, 4, 1)]
void main(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID)
{
    const uint2 pix = uint2((group.x << 3u) + local.x, (group.y << 2u) + local.y);
    const float2 pixF = float2(pix);

    float4 screenParams = asfloat(cbMain[1]);
    float2 maxCoord = screenParams.xy - 1.0f;
    if (pixF.x > maxCoord.x || pixF.y > maxCoord.y)
    {
        return;
    }

    uint4 cbMain32 = cbMain[2];
    const uint enableReproj = cbMain32.x;
    const uint packFlag = cbMain32.w;

    float depth = depthTex.Load(int3(pix, 0)).x;
    bool holeEnabled = (cbTile[157].z != 0u) && (cbTile[157].w != 0u);
    uint hole = 0u;
    if (holeEnabled)
    {
        if (WaveIsFirstLane())
        {
            hole = tileMaskTex.Load(int3(group.x >> 1u, group.y >> 2u, 0)).x;
        }
        hole = WaveReadLaneFirst(hole);
    }
    bool doClear = (depth == 0.0f) || (holeEnabled && (hole != 0u));

    if (doClear)
    {
        RWTexture2D<float4> lightOut = ResourceDescriptorHeap[Slot(packFlag != 0u ? LIGHT_PACKED : LIGHT)];
        lightOut[pix] = 0.0f;
        if (packFlag != 0u)
        {
            glossPackedOut[pix] = 0.0f;
        }
        else
        {
            glossOut[pix] = 0.0f;
        }
        depthOut[pix] = asfloat(WaveReadLaneFirst(camBuf.Load(VIEW(56u)))).xxxx;
        normalOut[pix] = 0.0f;
        return;
    }

    const float2 uv = saturate((pixF + 0.5f) * screenParams.zw);

    float3 normRGB = gbufNormTex.Load(int3(pix, 0)).xyz;
    uint matFlags = gbufMatTex.Load(int3(pix, 0)).y;
    float2 mv = mvTex.SampleLevel(s0, uv, 0.0f).xy;

    float4 cam8 = asfloat(WaveReadLaneFirst(camBuf.Load4(VIEW(8u))));
    float4 cam24 = asfloat(WaveReadLaneFirst(camBuf.Load4(VIEW(24u))));
    float3 cam40 = asfloat(WaveReadLaneFirst(camBuf.Load3(VIEW(40u))));
    float2 mvScale = asfloat(WaveReadLaneFirst(camBuf.Load2(VIEW(76u))));

    uint3 n8 = uint3(255.0f * normRGB);
    uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
    float2 octRaw = mad(0.000488400517f, float2(n24 & 4095u, (n24 >> 12u) & 4095u), -1.0f);
    float oz = 1.0f - abs(octRaw.x) - abs(octRaw.y);
    float ot = saturate(-oz);
    float3 spotN = float3(octRaw.x + (octRaw.x >= 0.0f ? -ot : ot), octRaw.y + (octRaw.y >= 0.0f ? -ot : ot), oz);
    float spotLen2 = dot(spotN, spotN);
    float alikeThresh = ALIKE_SQ * spotLen2;

    float2 ndc = float2(mad(uv.x, 2.0f, -1.0f), mad(uv.y, -2.0f, 1.0f));
    float linearZ = cam8.x / ((cam8.y + 1.0f) - depth);
    float3 rayDir = float3(
        mad(cam8.z, ndc.x, mad(cam8.w, ndc.y, cam24.x)),
        mad(cam24.y, ndc.x, mad(cam24.z, ndc.y, cam24.w)),
        mad(cam40.x, ndc.x, mad(cam40.y, ndc.y, cam40.z)));
    float3 pos = rayDir * linearZ;

    const bool leftOut = HALVES && (((pix.x + pix.y) & 1u) != 0u);
    float4 besideW = 0.0f;
    uint roughWord;
    [branch]
    if (leftOut)
    {
        besideW = beside_weights(int2(pix), int2(maxCoord), linearZ, cam8.xy);
        if (holeEnabled)
        {
            besideW = select(beside_tile_out(int2(pix)), float4(0.0f, 0.0f, 0.0f, 0.0f), besideW);
        }
        roughWord = beside_word(int2(pix), besideW);
    }
    else
    {
        roughWord = gbufRoughTex.Load(int3(pix, 0)).x;
    }

    uint roughBits3 = (roughWord >> 4u) & 7u;
    uint roughBits4 = roughWord & 15u;
    bool roughBit7 = ((roughWord >> 7u) & 1u) != 0u;
    float rough3 = (float)roughBits3 * 0.142857149f;
    float rough4 = (float)roughBits4 * 0.0666666701f;

    uint matId3 = matFlags & 7u;
    uint matId2 = matFlags & 3u;
    bool isMat1 = (matId2 == 1u);
    bool isMat2 = (matId3 == 2u);
    bool isMat1Or2 = isMat1 || isMat2;
    uint surfaceClass = isMat1 ? 1u : isMat2 ? 2u : ((matId3 == 3u) || ((matFlags & 64u) != 0u)) ? 3u : 0u;

    float2 prevUV = mad(mvScale, mv, uv);
    float2 prevPixF = mad(screenParams.xy, prevUV, -0.5f);
    float2 gatherUV = (floor(prevPixF) + 1.0f) * screenParams.zw;

    float4 reprojW = 0.0f;
    float blendFactor = 0.0f;
    float specHistFactor = 1.0f;
    int effHistCount = 1;
    int lightFrames = 1;
    float negMaxPrevDepth = asfloat(0x80000000u);
    bool4 prevProbe = false;
    bool prevProbeSingle = false;
    bool staticHit = false;

    int2 maxCoordI = int2(maxCoord);
    bool staticLane = (enableReproj != 0u) && all(mv == 0.0f) && all(int2(pix) < maxCoordI) && !isMat1Or2;

    if (WaveActiveAllTrue(staticLane))
    {
        float gPrevSigned = prevDepthTex.Load(int3(pix, 0)).x;
        float gPrevDepth = abs(gPrevSigned);
        prevProbeSingle = gPrevSigned < 0.0f;
        uint gPrevMeta = asuint(prevMetaTex.Load(int3(pix, 0)).x);
        bool tapValid = (gPrevDepth != 0.0f);

        float4 r0 = asfloat(cbPrevVP[26]);
        float4 r1 = asfloat(cbPrevVP[27]);
        float4 r2 = asfloat(cbPrevVP[28]);
        float4 r3 = asfloat(cbPrevVP[29]);
        float3 clipXYW = pos.x * r0.xyw + pos.y * r1.xyw + pos.z * r2.xyw + r3.xyw;
        float2 clipNdc = clipXYW.xy / clipXYW.z;
        float du = mad(-0.5f, clipNdc.x, prevUV.x - 0.5f);
        float dv = prevUV.y - mad(clipNdc.y, -0.5f, 0.5f);
        float uvDiff = sqrt(du * du + dv * dv);
        float motionFactor = saturate(999.999939f * uvDiff);

        negMaxPrevDepth = -gPrevDepth;

        float2 cbMain256 = asfloat(cbMain[16].zw);
        float depthRejSlow = asfloat(cbMain[7].w);
        float depthRejScale = motionFactor > 0.5f ? cbMain256.x : depthRejSlow;
        float depthBias = cbMain256.y;

        uint3 cbMain128 = cbMain[8].yzw;
        int maxHistA = asint(cbMain128.x);
        float normalRejParam = asfloat(cbMain128.z);

        float invSafeZ = 1.0f / max(9.99999975e-06f, linearZ);
        float dz = gPrevDepth - linearZ;
        float relDz = min(abs(dz), abs(dz + depthBias)) * invSafeZ;
        uint tapClass = gPrevMeta >> 6u;
        float tapRough2 = (float)((gPrevMeta >> 4u) & 3u) * 0.333333343f;
        uint tapHist = gPrevMeta & 15u;

        float disocc = (tapClass == surfaceClass) ? saturate(relDz * depthRejScale) : 1.0f;
        float accNormalConf = 0.0f;
        if (normalRejParam > 0.0f)
        {
            float2 pn = prevNormTex.Load(int3(pix, 0)).xy;
            float ex = mad(pn.x, 2.0f, -1.0f);
            float ey = mad(pn.y, 2.0f, -1.0f);
            float nz = 1.0f - abs(ex) - abs(ey);
            float t = saturate(-nz);
            float ox = ex + (ex >= 0.0f ? -t : t);
            float oy = ey + (ey >= 0.0f ? -t : t);
            float d = mad(ox, spotN.x, mad(oy, spotN.y, nz * spotN.z));
            float len2 = mad(ox, ox, mad(oy, oy, nz * nz));
            if (!(d >= 0.0f && d * d >= alikeThresh * len2))
            {
                disocc = 1.0f;
            }
            accNormalConf = tapValid ? 1.0f : 0.0f;
        }

        float wSingle = tapValid ? (1.0f - disocc) : 0.0f;
        if (wSingle > 0.0f)
        {
            staticHit = true;
            int histCount = (int)tapHist + 1;
            float depthPenalty = mad(-0.5f * saturate(64.0f * relDz), motionFactor, 1.0f);
            float reprojConf = depthPenalty * accNormalConf;

            float3 cbMain512 = asfloat(cbMain[32].xyz);
            float useRoughDisocc = asfloat(cbMain[13].w);
            float specHistScale = asfloat(cbMain[30].z);

            float conf = reprojConf;
            if (((matFlags & 23u) != 3u) && (useRoughDisocc > 0.0f) && !roughBit7 && (matId3 != 5u))
            {
                float4 gHalfZ = halfDepthAoTex.GatherGreen(s1, uv);
                float2 halfF = frac(mad(cbMain512.xy, uv, -0.5f));
                float2 halfOmf = 1.0f - halfF;
                float invSafeZ2 = 1.0f / max(0.00100000005f, linearZ);

                float4 halfPass = select(abs(gHalfZ - linearZ) * invSafeZ2 < 0.0500000007f, 1.0f, 0.0f);
                float4 hw = halfPass * float4(
                    halfF.y * halfOmf.x,
                    halfF.x * halfF.y,
                    halfF.x * halfOmf.y,
                    halfOmf.x * halfOmf.y);

                float halfAo = 1.0f;
                if (any(hw > 0.0f))
                {
                    float4 gHalfAo = halfDepthAoTex.GatherRed(s1, uv);
                    halfAo = dot(gHalfAo, hw) / (hw.x + hw.y + hw.z + hw.w);
                }

                float ao1 = saturate(halfAo);
                float ao2 = ao1 * ao1;
                float ao4 = ao2 * ao2;
                float2 cbMain176 = asfloat(cbMain[11].zw);
                float invDenom = 1.0f / (cbMain176.x - cbMain176.y);
                invDenom = isinf(invDenom) ? abs(invDenom) : invDenom;
                float roughRamp = saturate((abs(rough3 - tapRough2) - cbMain176.y) * invDenom);
                float roughMod = mad(cbMain512.z, rough3 - 1.0f, 1.0f);
                conf = (reprojConf * ao4) * roughRamp * roughMod;
            }

            specHistFactor = specHistScale * rough4;
            effHistCount = min((int)max(1.0f, 16.0f * conf * specHistFactor), histCount);
            int clampedHist = min(maxHistA, effHistCount);
            blendFactor = 1.0f - (1.0f / (float)clampedHist);
            lightFrames = surfaceClass == LEAVES ? max(effHistCount, min(LEAVES_KEEP, histCount)) : effHistCount;
        }
    }
    else
    {
        bool reprojInBounds = (enableReproj != 0u)
            && (abs(mad(prevUV.x, 2.0f, -1.0f)) < 1.0f)
            && (abs(mad(prevUV.y, -2.0f, 1.0f)) < 1.0f);

        if (reprojInBounds)
        {
            float4 gPrevSigned = prevDepthTex.GatherRed(s0, gatherUV);
            float4 gPrevDepth = abs(gPrevSigned);
            prevProbe = gPrevSigned < 0.0f;
            uint4 gPrevMeta = asuint(prevMetaTex.GatherRed(s0, gatherUV));

            float4 r0 = asfloat(cbPrevVP[26]);
            float4 r1 = asfloat(cbPrevVP[27]);
            float4 r2 = asfloat(cbPrevVP[28]);
            float4 r3 = asfloat(cbPrevVP[29]);

            float3 clipXYW = pos.x * r0.xyw + pos.y * r1.xyw + pos.z * r2.xyw + r3.xyw;
            float2 clipNdc = clipXYW.xy / clipXYW.z;
            float du = mad(-0.5f, clipNdc.x, prevUV.x - 0.5f);
            float dv = prevUV.y - mad(clipNdc.y, -0.5f, 0.5f);
            float uvDiff = sqrt(du * du + dv * dv);
            float motionFactor = saturate(999.999939f * uvDiff);
            float normalMotionTerm = saturate(250.0f * uvDiff);

            float maxPrevDepth = max(max(gPrevDepth.w, gPrevDepth.z), max(gPrevDepth.x, gPrevDepth.y));
            negMaxPrevDepth = -maxPrevDepth;

            float2 cbMain256 = asfloat(cbMain[16].zw);
            float depthRejSlow = asfloat(cbMain[7].w);
            float depthRejScale = motionFactor > 0.5f ? cbMain256.x : depthRejSlow;
            float depthBias = cbMain256.y;

            uint3 cbMain128 = cbMain[8].yzw;
            int maxHistA = asint(cbMain128.x);
            int maxHistB = asint(cbMain128.y);
            float normalRejParam = asfloat(cbMain128.z);

            int2 basePos = int2(prevPixF);
            bool x0Ok = (basePos.x >= 0) && (basePos.x < maxCoordI.x);
            bool x1Ok = ((basePos.x + 1) >= 0) && ((basePos.x + 1) < maxCoordI.x);
            bool y0Ok = (basePos.y >= 0) && (basePos.y < maxCoordI.y);
            bool y1Ok = ((basePos.y + 1) >= 0) && ((basePos.y + 1) < maxCoordI.y);
            bool4 tapValid = and(bool4(x0Ok && y1Ok, x1Ok && y1Ok, x1Ok && y0Ok, x0Ok && y0Ok), (gPrevDepth != 0.0f));

            float invSafeZ = 1.0f / max(9.99999975e-06f, linearZ);
            float4 dz = gPrevDepth - linearZ;
            float4 relDz = min(abs(dz), abs(dz + depthBias)) * invSafeZ;
            uint4 tapClass = gPrevMeta >> 6u;
            float4 tapRough2 = (float4)((gPrevMeta >> 4u) & 3u) * 0.333333343f;
            float4 tapHist = (float4)(gPrevMeta & 15u);

            float4 disocc = select(tapClass == surfaceClass, saturate(relDz * depthRejScale), 1.0f);
            float accNormalConf = 0.0f;

            if (normalRejParam > 0.0f && WaveActiveAnyTrue(isMat1Or2 || any(and(tapValid, tapClass == surfaceClass))))
            {
                float4 gPrevNormX = prevNormTex.GatherRed(s0, gatherUV);
                float4 gPrevNormY = prevNormTex.GatherGreen(s0, gatherUV);
                float4 ex = mad(gPrevNormX, 2.0f, -1.0f);
                float4 ey = mad(gPrevNormY, 2.0f, -1.0f);
                float4 nz = 1.0f - abs(ex) - abs(ey);
                float4 t = saturate(-nz);
                float4 ox = ex + select(ex >= 0.0f, -t, t);
                float4 oy = ey + select(ey >= 0.0f, -t, t);
                float4 d = mad(ox, spotN.x, mad(oy, spotN.y, nz * spotN.z));
                float4 len2 = mad(ox, ox, mad(oy, oy, nz * nz));
                bool4 normOk = and(d >= 0.0f, d * d >= alikeThresh * len2);
                disocc = select(normOk, disocc, 1.0f);

                if (isMat1Or2)
                {
                    float normalMotionScale = normalRejParam * normalMotionTerm;
                    float4 ndot = d * rsqrt(spotLen2 * len2);
                    float4 nConf = select(tapValid, saturate(100.0f * ((0.00999999978f - normalMotionScale) + ndot)), 0.0f);
                    accNormalConf = max(max(nConf.x, nConf.y), max(nConf.z, nConf.w));
                }
                else
                {
                    accNormalConf = any(tapValid) ? 1.0f : 0.0f;
                }
            }

            float2 f = frac(prevPixF);
            float2 omf = 1.0f - f;
            float4 bilinW = float4(omf.x * f.y, f.x * f.y, f.x * omf.y, omf.x * omf.y);
            reprojW = select(tapValid, bilinW * (1.0f - disocc), 0.0f);

            float wSum = reprojW.x + reprojW.y + reprojW.z + reprojW.w;
            if (wSum > 0.0f)
            {
                reprojW *= (1.0f / wSum);

                float histSum = dot(reprojW, tapHist);
                int histCount = (int)mad(histSum, 1.0f, 0.5f) + 1;

                float4 depthPenalty = mad(-0.5f * saturate(64.0f * relDz), motionFactor, 1.0f);
                float reprojConf = dot(reprojW, depthPenalty) * accNormalConf;

                float3 cbMain512 = asfloat(cbMain[32].xyz);
                float useRoughDisocc = asfloat(cbMain[13].w);
                float specHistScale = asfloat(cbMain[30].z);

                float conf = reprojConf;
                if (((matFlags & 23u) != 3u) && (useRoughDisocc > 0.0f) && !roughBit7 && (matId3 != 5u))
                {
                    float4 gHalfZ = halfDepthAoTex.GatherGreen(s1, uv);
                    float2 halfF = frac(mad(cbMain512.xy, uv, -0.5f));
                    float2 halfOmf = 1.0f - halfF;
                    float invSafeZ2 = 1.0f / max(0.00100000005f, linearZ);

                    float4 halfPass = select(abs(gHalfZ - linearZ) * invSafeZ2 < 0.0500000007f, 1.0f, 0.0f);
                    float4 hw = halfPass * float4(
                        halfF.y * halfOmf.x,
                        halfF.x * halfF.y,
                        halfF.x * halfOmf.y,
                        halfOmf.x * halfOmf.y);

                    float halfAo = 1.0f;
                    if (any(hw > 0.0f))
                    {
                        float4 gHalfAo = halfDepthAoTex.GatherRed(s1, uv);
                        halfAo = dot(gHalfAo, hw) / (hw.x + hw.y + hw.z + hw.w);
                    }

                    float ao1 = saturate(halfAo);
                    float ao2 = ao1 * ao1;
                    float ao4 = ao2 * ao2;
                    float prevRough2 = dot(reprojW, tapRough2);
                    float2 cbMain176 = asfloat(cbMain[11].zw);
                    float invDenom = 1.0f / (cbMain176.x - cbMain176.y);
                    invDenom = isinf(invDenom) ? abs(invDenom) : invDenom;
                    float roughRamp = saturate((abs(rough3 - prevRough2) - cbMain176.y) * invDenom);
                    float roughMod = mad(cbMain512.z, rough3 - 1.0f, 1.0f);
                    conf = (reprojConf * ao4) * roughRamp * roughMod;
                }

                float2 cbMain400 = asfloat(cbMain[25].xy);
                float roughMod4 = (isMat1Or2 && (cbMain400.x > 0.0f)) ? mad(cbMain400.y, 1.0f - rough4, rough4) : rough4;

                specHistFactor = specHistScale * roughMod4;
                effHistCount = min((int)max(1.0f, 16.0f * conf * specHistFactor), histCount);
                int maxHist = isMat1Or2 ? maxHistB : maxHistA;
                int clampedHist = min(maxHist, effHistCount);
                blendFactor = 1.0f - (1.0f / (float)clampedHist);
                lightFrames = surfaceClass == LEAVES ? max(effHistCount, min(LEAVES_KEEP, histCount)) : effHistCount;
            }
        }
    }

    uint giFlags = giFlagsTex.Load(int3(pix, 0)).y;
    bool hasSpec = ((giFlags >> 2u) & 1u) != 0u;
    bool hasTrans = (giFlags & 8u) != 0u;

    depthOut[pix] = (hasSpec ? -linearZ : linearZ).xxxx;
    normalOut[pix] = float4(saturate(mad(octRaw, 0.5f, 0.5f)), 0.0f, 0.0f);

    uint rough2Packed = (uint)(0.428571463f * (float)roughBits3);
    uint metaWord = (surfaceClass << 6u) | (rough2Packed << 4u) | (uint)min(15, lightFrames);
    noteOut[pix] = asfloat(metaWord).xxxx;

    uint packSpecFlag = cbTonemap[42].x;
    float3 transFinal = 0.0f;

    if (WaveActiveAnyTrue(hasSpec || hasTrans))
    {
        float2 expCur = asfloat(WaveReadLaneFirst(expBuf.Load2(EXPOSURE(0u))));
        float prevExp = asfloat(WaveReadLaneFirst(prevExpBuf.Load(PAST_EXPOSURE(0u))));

        float tonemapScale = 0.0f;
        float viewAlign = 0.0f;
        if (hasSpec || (hasTrans && (blendFactor > 0.0f)))
        {
            tonemapScale = asfloat(cbTonemap[9].x) * WaveReadLaneFirst(expLutTex.Load(int3(0, 0, 0)).x);

            if (blendFactor > 0.0f)
            {
                float3 pr0 = asfloat(cbMain[21].xyz);
                float3 pr1 = asfloat(cbMain[22].xyz);
                float3 pr2 = asfloat(cbMain[23].xyz);
                float2 prevNdc = float2(mad(prevUV.x, 2.0f, -1.0f), mad(prevUV.y, -2.0f, 1.0f));
                float3 prevRay = float3(
                    mad(pr0.x, prevNdc.x, mad(pr0.y, prevNdc.y, pr0.z)),
                    mad(pr1.x, prevNdc.x, mad(pr1.y, prevNdc.y, pr1.z)),
                    mad(pr2.x, prevNdc.x, mad(pr2.y, prevNdc.y, pr2.z)));
                float3 prevDir = normalize(prevRay * negMaxPrevDepth);
                float3 curDir = normalize(pos);
                viewAlign = saturate((-dot(curDir, prevDir) - 0.995000005f) * 200.000198f);
            }
        }

        if (hasSpec)
        {
            float3 curSpec = leftOut
                ? beside_mirrored_or_diff(curSpecTex, 4u, int2(pix), besideW, expCur.x)
                : curSpecTex.Load(int3(pix, 0)).xyz * expCur.x;
            float3 tmSpec = tonemap_fwd(curSpec, tonemapScale);

            if (blendFactor > 0.0f)
            {
                if (staticHit)
                {
                    if (prevProbeSingle)
                    {
                        float3 prevSpec = prevSpecTex.Load(int3(pix, 0)).xyz * prevExp;
                        float3 tmPrevSpec = tonemap_fwd(prevSpec, tonemapScale);
                        tmSpec = lerp(tmSpec, tmPrevSpec, (blendFactor * specHistFactor) * viewAlign);
                    }
                }
                else
                {
                    float4 gSpecR = prevSpecTex.GatherRed(s1, gatherUV);
                    float4 gSpecG = prevSpecTex.GatherGreen(s1, gatherUV);
                    float4 gSpecB = prevSpecTex.GatherBlue(s1, gatherUV);
                    float4 specW = select(prevProbe, reprojW, 0.0f);
                    float specSum = specW.x + specW.y + specW.z + specW.w;
                    bool anyProbe = specSum > 0.0f;
                    specW = all(prevProbe) ? specW : (specW / (anyProbe ? specSum : 1.0f));
                    float3 prevSpec = weighted_gather_rgb(specW, gSpecR, gSpecG, gSpecB) * prevExp;
                    float3 tmPrevSpec = tonemap_fwd(prevSpec, tonemapScale);
                    tmSpec = lerp(tmSpec, tmPrevSpec, anyProbe ? ((blendFactor * specHistFactor) * viewAlign) : 0.0f);
                }
            }

            float3 specFinal = tonemap_inv(tmSpec, tonemapScale) * expCur.y;
            if (packSpecFlag != 0u)
            {
                coatPackedOut[pix] = asfloat(pack_rgb9e5(specFinal)).xxxx;
            }
            else
            {
                coatOut[pix] = float4(specFinal, 0.0f);
            }
            coatKeptOut[pix] = float4(specFinal, 0.0f);
        }

        if (hasTrans)
        {
            float3 transVal = leftOut
                ? beside_mirrored_or_diff(curTransTex, 8u, int2(pix), besideW, expCur.x)
                : curTransTex.Load(int3(pix, 0)).xyz * expCur.x;

            if (blendFactor > 0.0f)
            {
                if (staticHit)
                {
                    float3 prevTransRaw = prevTransTex.Load(int3(pix, 0)).xyz;
                    if (((prevTransRaw.x + prevTransRaw.y + prevTransRaw.z) > 0.0f) && any(prevTransRaw > 0.0f))
                    {
                        float3 tmTrans = tonemap_fwd(transVal, tonemapScale);
                        float3 tmPrevTrans = tonemap_fwd(prevTransRaw * prevExp, tonemapScale);
                        tmTrans = lerp(tmTrans, tmPrevTrans, (blendFactor * specHistFactor) * viewAlign);
                        transVal = tonemap_inv(tmTrans, tonemapScale);
                    }
                }
                else
                {
                    float4 gTR = prevTransTex.GatherRed(s1, gatherUV);
                    float4 gTG = prevTransTex.GatherGreen(s1, gatherUV);
                    float4 gTB = prevTransTex.GatherBlue(s1, gatherUV);
                    float4 tw = select((gTR + gTG + gTB) > 0.0f, reprojW, 0.0f);
                    float twSum = tw.x + tw.y + tw.z + tw.w;
                    if (twSum > 0.0f)
                    {
                        float3 prevTransRaw = weighted_gather_rgb(tw, gTR, gTG, gTB) / twSum;
                        if (any(prevTransRaw > 0.0f))
                        {
                            float3 tmTrans = tonemap_fwd(transVal, tonemapScale);
                            float3 tmPrevTrans = tonemap_fwd(prevTransRaw * prevExp, tonemapScale);
                            tmTrans = lerp(tmTrans, tmPrevTrans, (blendFactor * specHistFactor) * viewAlign);
                            transVal = tonemap_inv(tmTrans, tonemapScale);
                        }
                    }
                }
            }

            transFinal = transVal * expCur.y;
        }
    }

    if (packSpecFlag != 0u)
    {
        glossPackedOut[pix] = hasTrans ? asfloat(pack_rgb9e5(transFinal)).xxxx : 0.0f;
    }
    else
    {
        glossOut[pix] = float4(transFinal, 0.0f);
    }

    if (((pix.x | pix.y) & 1u) == 0u)
    {
        uint2 halfPix = pix >> 1u;
        uint cur16 = curHalfTex.Load(int3(halfPix, 0)).x;
        float3 c = float3(
            saturate((float)(cur16 & 63u) * 0.0158730168f),
            saturate((float)((cur16 >> 6u) & 31u) * 0.0322580636f),
            saturate((float)((cur16 >> 11u) & 31u) * 0.0322580636f));

        if ((saturate(prevUV.x) == prevUV.x) && (saturate(prevUV.y) == prevUV.y))
        {
            uint2 prevHalfPix = uint2(round(prevPixF * 0.5f));
            uint prev16 = prevHalfTex.Load(int3(prevHalfPix, 0)).x;
            float3 p = float3(
                saturate((float)(prev16 & 63u) * 0.0158730168f),
                saturate((float)((prev16 >> 6u) & 31u) * 0.0322580636f),
                saturate((float)((prev16 >> 11u) & 31u) * 0.0322580636f));
            c = lerp(c, p, blendFactor);
        }

        uint p0 = (uint)(63.0f * saturate(c.x));
        uint p1 = (uint)(31.0f * saturate(c.y));
        uint p2 = (uint)(31.0f * saturate(c.z));
        uint packed16 = p0 | (p1 << 6u) | (p2 << 11u);

        RWTexture2D<float4> outHalfTex = ResourceDescriptorHeap[Slot(DISTANCE)];
        outHalfTex[halfPix] = asfloat(packed16).xxxx;
    }
}
