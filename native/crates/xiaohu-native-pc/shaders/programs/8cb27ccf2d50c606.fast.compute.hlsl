// Lean native compute stand-in for CS_ScreenProbes_RadianceSpatialFilter (8cb27ccf2d50c606).
//
// Exact bindings from 8cb27ccf2d50c606.3.0.bind (render.pack, USUAL):
//   cb0 (space0):          uint4 ud[2] (ud[1].y = table_1, ud[1].z = FirstGroupX, ud[1].w = raw shifts)
//   cb128 (space1):        (1,16)
//   t128..t131 (space1):   (0,28), (0,23), (1,3), (0,38)
//   t252 (space1):         slot views table (entries (1,13) at +416 and (1,14) at +448)
//   t0..t11 (space2):      currHdr(raw), prevHdr(raw), currRad(2D), currDist(2D),
//                          prevMean(Buf), prevAge(Buf), prevResp(Buf), currMean(Buf),
//                          prevRad(2D), prevDist(2D), exposure(2D), motion(2D)
//   u0..u2 (space2):       RWBuffer<float4> (1,10), (1,11), (1,12)
//   s0 (space0):           static sampler
//
// Compile:
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 8cb27ccf2d50c606.fast.dxil 8cb27ccf2d50c606.fast.compute.hlsl
//
// Licensed under GPL-3.0-or-later.

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer Cb128 : register(b128, space1) { uint4 cb128[4096]; };

SamplerState s0 : register(s0, space0);

ByteAddressBuffer t128 : register(t128, space1);
ByteAddressBuffer t129 : register(t129, space1);
ByteAddressBuffer t130 : register(t130, space1);
ByteAddressBuffer t131 : register(t131, space1);
ByteAddressBuffer t252 : register(t252, space1);

ByteAddressBuffer t0  : register(t0,  space2);
ByteAddressBuffer t1  : register(t1,  space2);
Texture2D<float4> t2  : register(t2,  space2);
Texture2D<float4> t3  : register(t3,  space2);
Buffer<float4>    t4  : register(t4,  space2);
Buffer<float4>    t5  : register(t5,  space2);
Buffer<float4>    t6  : register(t6,  space2);
Buffer<float4>    t7  : register(t7,  space2);
Texture2D<float4> t8  : register(t8,  space2);
Texture2D<float4> t9  : register(t9,  space2);
Texture2D<float4> t10 : register(t10, space2);
Texture2D<float4> t11 : register(t11, space2);

RWBuffer<float4>  u0  : register(u0,  space2);
RWBuffer<float4>  u1  : register(u1,  space2);
RWBuffer<float4>  u2  : register(u2,  space2);

// Groupshared 8x8 probe radiance cache (eliminates 512 global textureLoads/probe in Loop 3 with 0 extra barriers),
// thread-(0,0) offloaded mean accumulators (frees 15 VGPRs across Loop 2 for all 64 lanes),
// and Wave32 clamp-sum reduction (eliminates 2 LDS atomics).
groupshared float3 g_rad[64];
groupshared float  g_mean[7];
groupshared uint   g_clamp[2];

static const float3 LUM_W = float3(0.212599993f, 0.715200007f, 0.0722000003f);

float3 unpackRGB9E5(uint p)
{
    int expBits = int(p >> 27) - 24;
    float scale = exp2(float(expBits));
    return float3(float(p & 511u), float((p >> 9) & 511u), float((p >> 18) & 511u)) * scale;
}

uint packRGB9E5(float3 rgb)
{
    float3 c = clamp(rgb, 0.0f, 65408.0f);
    float m = max(max(0.000015258789f, c.x), max(c.y, c.z));
    uint expWord = (asuint(m) + 125845504u) & 0x7F800000u;
    float bias = asfloat(expWord);
    uint r = asuint(bias + c.x) & 511u;
    uint g = asuint(bias + c.y) & 511u;
    uint b = asuint(bias + c.z) & 511u;
    return ((expWord << 4) + 268435456u) | (b << 18) | (g << 9) | r;
}

// Equal-area hemisphere direction -> 2D [0..1] octahedron-like UV used by the engine's 8x8 probe atlas.
float2 dirToProbeOct(float3 d)
{
    float ax = abs(d.x);
    float ay = abs(d.y);
    float mx = max(ax, ay);
    float mn = min(ax, ay);
    float t  = mn * rcp(mx + 5.96046448e-8f);
    float p  = mad(mad(mad(mad(mad(-0.0251391008f, t, 0.0419038832f), t, 0.0881751627f), t, -0.247350022f), t, 0.00615720171f), t, 0.636226535f);
    float phi = (ax < ay) ? mad(-p, t, 0.999995947f) : mad(p, t, 1.24234538e-6f);
    float sr = sqrt(1.0f - abs(d.z));
    float u = mad(-phi, sr, sr);
    float v = phi * sr;
    float x = (d.z < 0.0f) ? mad(-phi, sr, 1.0f) : u;
    float y = (d.z < 0.0f) ? (1.0f - u) : v;
    x = asfloat(asuint(x) ^ (asuint(d.x) & 0x80000000u));
    y = asfloat(asuint(y) ^ (asuint(d.y) & 0x80000000u));
    return float2(x + y, x - y);
}

float3 decodeProbeNormal(uint packed)
{
    float3 v = mad(0.00784313772f, float3(float(packed & 255u), float((packed >> 8) & 255u), float((packed >> 16) & 255u)), -1.0f);
    return v * rsqrt(dot(v, v));
}

float3 worldPosFromPx(float pxC, float pyC, float depth, float2 invRes, float3 cx, float3 cy, float3 cz)
{
    float nx = mad(invRes.x * pxC,  2.0f, -1.0f);
    float ny = mad(invRes.y * pyC, -2.0f,  1.0f);
    return depth * float3(
        mad(cx.x, nx, mad(cx.y, ny, cx.z)),
        mad(cy.x, nx, mad(cy.y, ny, cy.z)),
        mad(cz.x, nx, mad(cz.y, ny, cz.z)));
}

[WaveSize(32)]
[numthreads(8, 8, 1)]
void main(uint3 gid : SV_GroupID, uint3 tid : SV_GroupThreadID)
{
    const uint probeIdx = gid.x + ud[1].z;
    const uint shifts   = ud[1].w;
    const uint shift_t0 = (shifts >> 28) & 12u;
    const uint shift_t1 = (shifts >> 26) & 12u;
    const uint shift_128 = (shifts << 2) & 12u;
    const uint shift_129 = shifts & 12u;
    const uint shift_130 = (shifts >> 2) & 12u;
    const uint shift_131 = (shifts >> 4) & 12u;

    const uint3 hdr = t0.Load3(min(probeIdx * 12u, 2147483584u - shift_t0) + shift_t0);
    const float selfDepth = asfloat(hdr.y);
    if (selfDepth < 0.0f)
        return;

    const uint tx = tid.x;
    const uint ty = tid.y;
    const uint linTid = (ty << 3) + tx;
    const bool isFirst = (linTid == 0u);

    const uint selfPx = hdr.x & 8191u;
    const uint selfPy = (hdr.x >> 13) & 8191u;
    const uint selfFlags = hdr.x >> 26;
    const float3 selfN = decodeProbeNormal(hdr.z);

    // Camera ray basis + inverse resolution from t130
    const float2 invRes = asfloat(t130.Load2(76u + shift_130));
    const float3 camX   = asfloat(t130.Load3(16u + shift_130));
    const float3 camY   = asfloat(t130.Load3(28u + shift_130));
    const float3 camZ   = asfloat(t130.Load3(40u + shift_130));

    const float selfPxC = float(selfPx) + 0.5f;
    const float selfPyC = float(selfPy) + 0.5f;
    const float selfUvX = invRes.x * selfPxC;
    const float selfUvY = invRes.y * selfPyC;
    const float3 selfPos = worldPosFromPx(selfPxC, selfPyC, selfDepth, invRes, camX, camY, camZ);

    // Orthonormal basis around selfN (matching exact sign conventions in 8cb27ccf)
    const float selfS = (selfN.z >= 0.0f) ? 1.0f : -1.0f;
    const float selfInvDen = rcp(selfN.z + selfS);
    const float selfNxA = selfN.x * selfInvDen;
    const float selfNyA = selfN.y * selfInvDen;
    const float selfB   = selfN.x * selfNyA;
    const float selfT0x = mad(selfNxA, selfN.x * selfS, -1.0f);
    const float selfT1y = mad(selfNyA, selfN.y, -selfS);
    const float selfSB  = selfS * selfB;

    // Decode this thread's hemisphere ray direction in world space (native sincos)
    const float ox = mad(0.25f, float(tx) + 0.5f, -1.0f);
    const float oy = mad(0.25f, float(ty) + 0.5f, -1.0f);
    const float su = (ox + oy) * 0.5f;
    const float sv = (ox - oy) * 0.5f;
    const float sd = 1.0f - abs(su) - abs(sv);
    const float r  = 1.0f - abs(sd);
    const float phi = (r != 0.0f) ? (0.785398185f * mad(abs(sv) - abs(su), rcp(r), 1.0f)) : 0.0f;
    float sPhi, cPhi;
    sincos(phi, sPhi, cPhi);
    const float sr = r * sqrt(mad(-r, r, 2.0f));
    const float lx = ((su < 0.0f) ? -abs(cPhi) : abs(cPhi)) * sr;
    const float ly = ((sv < 0.0f) ? -abs(sPhi) : abs(sPhi)) * sr;
    const float lz = (sd < 0.0f) ? -abs(mad(-r, r, 1.0f)) : abs(mad(-r, r, 1.0f));

    const float3 rayDir = float3(
        mad(selfN.x, lz, mad(ly, selfB,   lx * selfT0x)),
        mad(selfN.y, lz, mad(ly, selfT1y, lx * selfSB)),
        mad(selfN.z, lz, mad(ly, selfN.y, lx * (selfN.x * selfS))));

    // Atlas coordinates & grid metadata (hoisted out of loops!)
    const uint probeAtlasX = ((probeIdx << 3) & 2040u) | tx;
    const uint probeAtlasY = ((probeIdx >> 5) & 134217720u) + ty;
    const uint3 gridInfo   = t128.Load3(1796u + shift_128);
    const uint  gridW      = gridInfo.x;
    const uint  gridH      = gridInfo.y;
    const uint  tileSize   = gridInfo.z;
    const uint  gridCount  = gridW * gridH;
    const float2 atlasInv  = asfloat(t128.Load2(1812u + shift_128)); // hoisted out of Loop 2!

    const float2 motion    = t11.Load(int3(selfPx, selfPy, 0)).xy;
    const float  selfDist  = t3.Load(int3(probeAtlasX, probeAtlasY, 0)).x;
    const float  exposure  = t10.Load(int3(0, 0, 0)).x; // deduplicated (was loaded 2x)
    const float2 radScale  = asfloat(t129.Load2(shift_129)); // deduplicated (was loaded 7x)
    const float  prevScale = asfloat(t131.Load(shift_131));  // deduplicated (was loaded 2x)

    const float  cb5y   = asfloat(cb128[5].y);
    const float  cb7x   = asfloat(cb128[7].x);
    const int    maxLayers = int(cb128[31].y);
    const float  prevDz = asfloat(cb128[16].w);
    const float3 pCamX  = asfloat(cb128[21].xyz);
    const float3 pCamY  = asfloat(cb128[22].xyz);
    const float3 pCamZ  = asfloat(cb128[23].xyz);

    const float  invOneMinusCb7 = rcp(1.0f - cb7x);
    const float  tonemapK = WaveReadLaneFirst(cb5y * exposure);
    const int    filterRadius = (probeIdx >= gridCount) ? 1 : 2;
    const int    tileX = int(selfPx / tileSize);
    const int    tileY = int(selfPy / tileSize);

    // ---- Loop 1: 2x2 temporal history probe gather ----
    const int2 prevCell0 = int2(
        WaveReadLaneFirst(int(mad(float(gridW), invRes.x * (selfPxC + motion.x), -0.5f))),
        WaveReadLaneFirst(int(mad(float(gridH), invRes.y * (selfPyC + motion.y), -0.5f))));

    float3 histRadSum = float3(0.0f, 0.0f, 0.0f);
    float  histRadW   = 0.0f;

    // Probe-uniform history accumulators: only lane 0 of each wave computes histAge (broadcast via WaveReadLaneFirst),
    // and only thread (0,0) computes histMean & histResp!
    float3 histMeanRgb = float3(0.0f, 0.0f, 0.0f);
    float  histMeanW   = 0.0f;
    float  histRespSum = 0.0f;
    float  histRespW   = 0.0f;
    float  histAgeSum  = 0.0f;
    float  histAgeW    = 0.0f;
    const bool lane0   = WaveIsFirstLane();

    const float invSelfDepth = rcp(max(0.0001f, selfDepth));

    for (int ox1 = 0; ox1 < 2; ++ox1)
    {
        const int cx = prevCell0.x + ox1;
        for (int oy1 = 0; oy1 < 2; ++oy1)
        {
            const int cy = prevCell0.y + oy1;
            if ((cx | cy) < 0 || uint(cx) >= gridW || uint(cy) >= gridH || maxLayers <= 0)
                continue;

            const uint baseCell = uint(cy) * gridW + uint(cx);
            for (int layer = 0; layer < maxLayers; ++layer)
            {
                const uint pIdx = baseCell + uint(layer) * gridCount;
                const uint byteOff = min(pIdx * 12u + shift_t1, 2147483584u);
                const uint3 pHdr = t1.Load3(byteOff);
                const float pDepth = asfloat(pHdr.y);
                if (pDepth < 0.0f)
                    break;

                const uint pPx = pHdr.x & 8191u;
                const uint pPy = (pHdr.x >> 13) & 8191u;
                const uint pFlags = pHdr.x >> 26;
                const float3 pN = decodeProbeNormal(pHdr.z);

                const float pPxC = float(pPx) + 0.5f;
                const float pPyC = float(pPy) + 0.5f;
                const float dU = float(gridW) * mad(-pPxC, invRes.x, selfUvX);
                const float dV = float(gridH) * mad(-pPyC, invRes.y, selfUvY);
                const float spW = rcp(mad(0.25f, mad(dU, dU, dV * dV), 1.0f));

                const float pDepthShift = pDepth + prevDz;
                const float dRel = min(abs(pDepth - selfDepth), abs(pDepthShift - selfDepth)) * invSelfDepth;
                const float dW = saturate(mad(-4.0f, dRel, 1.0f));
                const float nDot = max(0.0f, dot(selfN, pN));
                const float combW = spW * dW;

                if (isFirst)
                {
                    const uint pRespBits = asuint(t6[min(pIdx, 134217727u)].x);
                    histRespSum = mad(float(pRespBits), dW, histRespSum);
                    histRespW  += dW;

                    if (layer == 0 && (pFlags & 1u) != 0u)
                    {
                        const uint meanBits = asuint(t4[min(pIdx, 134217727u)].x);
                        const float mw = combW * nDot;
                        histMeanRgb = mad(unpackRGB9E5(meanBits), mw, histMeanRgb);
                        histMeanW  += mw;
                    }
                }
                if (lane0)
                {
                    const uint ageBits = asuint(t5[min(pIdx, 134217727u)].x);
                    const float aw = nDot * dW;
                    histAgeSum = mad(float(ageBits), aw, histAgeSum);
                    histAgeW  += aw;
                }

                // Project rayDir into previous probe's local frame
                const float pS = (pN.z >= 0.0f) ? 1.0f : -1.0f;
                const float pInvDen = rcp(pN.z + pS);
                const float pNxA = pN.x * pInvDen;
                const float pNyA = pN.y * pInvDen;
                const float pB   = pN.x * pNyA;
                const float pT0x = mad(pNxA, pN.x * pS, -1.0f);
                const float pT1y = mad(pNyA, pN.y, -pS);
                const float pSB  = pS * pB;

                const float3 localDir = float3(
                    mad(pS * pN.x, rayDir.z, mad(pSB, rayDir.y, pT0x * rayDir.x)),
                    mad(pN.y,      rayDir.z, mad(pT1y, rayDir.y, pB  * rayDir.x)),
                    mad(pN.z,      rayDir.z, mad(pN.y, rayDir.y, pN.x * rayDir.x)));

                const float2 oct = dirToProbeOct(localDir);
                const uint ox8 = min(7u, uint(mad(oct.x, 4.0f, 4.0f)));
                const uint oy8 = min(7u, uint(mad(oct.y, 4.0f, 4.0f)));
                const uint prevAtlasX = ((pIdx << 3) & 2040u) | ox8;
                const uint prevAtlasY = ((pIdx >> 5) & 134217720u) | oy8;

                const float  pHitDist = t9.Load(int3(prevAtlasX, prevAtlasY, 0)).x;
                const float3 pRad     = t8.Load(int3(prevAtlasX, prevAtlasY, 0)).rgb;

                const float3 pPos = worldPosFromPx(pPxC, pPyC, pDepthShift, invRes, pCamX, pCamY, pCamZ);
                const float  minDist = min(selfDist, pHitDist);
                const float3 reprj = normalize(mad(rayDir, minDist, pPos - selfPos));
                const float  angW = saturate((dot(reprj, rayDir) - cb7x) * invOneMinusCb7);
                const float  w = (localDir.z > 0.0f) ? (combW * angW) : 0.0f;

                histRadSum = mad(pRad, w, histRadSum);
                histRadW  += w;

                if ((pFlags & 32u) == 0u)
                    break;
            }
        }
    }

    const bool hasHistRad = (histRadW > 0.0f);
    const float3 histRad = hasHistRad ? (histRadSum * (prevScale * rcp(histRadW))) : float3(0.0f, 0.0f, 0.0f);

    const uint histAgeLocal = (histAgeW > 0.0f) ? uint(mad(histAgeSum, rcp(histAgeW), 0.5f)) : 0u;
    const uint histAge = WaveReadLaneFirst(histAgeLocal);

    const bool hasHistMean = (histMeanW > 0.0f);
    const float3 histMean = (isFirst && hasHistMean) ? (histMeanRgb * (prevScale * rcp(histMeanW))) : float3(0.0f, 0.0f, 0.0f);
    const bool hasHistResp = (histRespW > 0.0f);
    const float histRespVal = (isFirst && hasHistResp) ? (histRespSum * rcp(histRespW)) : 0.0f;

    // Load self current radiance (seeded into Loop 2 + stored into groupshared g_rad for Loop 3!)
    const float3 selfRad = radScale.x * t2.Load(int3(probeAtlasX, probeAtlasY, 0)).rgb;
    g_rad[linTid] = selfRad;

    const float selfLum = dot(selfRad, LUM_W);
    const float selfTmW = rcp(mad(selfLum, tonemapK, 1.0f));

    // ---- Loop 2: 5x5x4 spatial radiance filter ----
    const float stepScale = (histAge == 0u) ? 0.0625f : 0.5f;
    const float spScaleX  = stepScale * float(gridW);
    const float spScaleY  = stepScale * float(gridH);
    const bool  selfHasMean = ((selfFlags & 1u) != 0u);
    const bool  singleLayer = ((selfFlags & 32u) == 0u);

    float  localCount = 1.0f;
    float3 m1Rad = selfRad;
    float3 m2Rad = selfRad * selfRad;
    float3 filtRad = selfRad * selfTmW;
    float  filtW   = selfTmW;

    // Thread (0,0) offloads its 7 mean-irradiance accumulators to groupshared g_mean[0..6]
    // so the other 63 threads keep fewer VGPRs live across the nested 5x5x4 loop!
    if (isFirst)
    {
        [unroll]
        for (uint m = 0u; m < 7u; ++m) g_mean[m] = 0.0f;
    }

    for (int dx = -filterRadius; dx <= filterRadius; ++dx)
    {
        const int nx = tileX + dx;
        for (int dy = -filterRadius; dy <= filterRadius; ++dy)
        {
            const int ny = tileY + dy;
            if ((nx | ny) < 0 || uint(nx) >= gridW || uint(ny) >= gridH || maxLayers <= 0)
                continue;

            const uint baseCell = uint(ny) * gridW + uint(nx);
            const bool notCenter = ((dx | dy) != 0);

            for (int layer = 0; layer < maxLayers; ++layer)
            {
                if (layer > 0 && notCenter)
                    break;

                const uint nbIdx = baseCell + uint(layer) * gridCount;
                const uint3 nbHdr = t0.Load3(min(nbIdx * 12u, 2147483584u - shift_t0) + shift_t0);
                const float nbDepth = asfloat(nbHdr.y);
                if (nbDepth < 0.0f)
                    break;

                const uint nbPx = nbHdr.x & 8191u;
                const uint nbPy = (nbHdr.x >> 13) & 8191u;
                const uint nbFlags = nbHdr.x >> 26;
                const float3 nbN = decodeProbeNormal(nbHdr.z);

                const float dW = saturate(mad(-4.0f, abs(nbDepth - selfDepth) * invSelfDepth, 1.0f));
                const float nbPxC = float(nbPx) + 0.5f;
                const float nbPyC = float(nbPy) + 0.5f;
                const float sdx = spScaleX * mad(nbPxC, invRes.x, -selfUvX);
                const float sdy = spScaleY * mad(nbPyC, invRes.y, -selfUvY);
                const float baseW = dW * rcp(mad(sdx, sdx, mad(sdy, sdy, 1.0f)));

                if (isFirst && layer == 0 && selfHasMean && (nbFlags & 1u) != 0u)
                {
                    const uint meanBits = asuint(t7[min(nbIdx, 134217727u)].x);
                    const float3 mRgb = radScale.x * unpackRGB9E5(meanBits);
                    const float nW = saturate(dot(selfN, nbN));
                    const float mLum = dot(mRgb, LUM_W);
                    const float mTmW = rcp(mad(mLum, tonemapK, 1.0f));
                    const float3 mTm = mRgb * mTmW;
                    const float mw = baseW * nW;

                    g_mean[0] += mw;
                    g_mean[1]  = mad(mw, mTm.x, g_mean[1]);
                    g_mean[2]  = mad(mw, mTm.y, g_mean[2]);
                    g_mean[3]  = mad(mw, mTm.z, g_mean[3]);
                    g_mean[4]  = mad(mw, mTm.x * mTm.x, g_mean[4]);
                    g_mean[5]  = mad(mw, mTm.y * mTm.y, g_mean[5]);
                    g_mean[6]  = mad(mw, mTm.z * mTm.z, g_mean[6]);
                }

                if (nbIdx != probeIdx)
                {
                    const float nbS = (nbN.z >= 0.0f) ? 1.0f : -1.0f;
                    const float nbInvDen = rcp(nbN.z + nbS);
                    const float nbNxA = nbN.x * nbInvDen;
                    const float nbNyA = nbN.y * nbInvDen;
                    const float nbB   = nbN.x * nbNyA;
                    const float nbT0x = mad(nbNxA, nbN.x * nbS, -1.0f);
                    const float nbT1y = mad(nbNyA, nbN.y, -nbS);
                    const float nbSB  = nbS * nbB;

                    const float3 localDir = float3(
                        mad(nbS * nbN.x, rayDir.z, mad(nbSB, rayDir.y, nbT0x * rayDir.x)),
                        mad(nbN.y,       rayDir.z, mad(nbT1y, rayDir.y, nbB  * rayDir.x)),
                        mad(nbN.z,       rayDir.z, mad(nbN.y, rayDir.y, nbN.x * rayDir.x)));

                    const float2 oct = dirToProbeOct(localDir);
                    const float fx = mad(oct.x, 4.0f, 4.0f);
                    const float fy = mad(oct.y, 4.0f, 4.0f);
                    const uint nbBaseX = (nbIdx << 3) & 2040u;
                    const uint nbBaseY = (nbIdx >> 5) & 134217720u;

                    const float2 sampleUv = float2(
                        atlasInv.x * (float(nbBaseX) + clamp(fx, 0.5f, 7.5f)),
                        atlasInv.y * (float(nbBaseY) + clamp(fy, 0.5f, 7.5f)));
                    const float3 nbRad = radScale.x * t2.SampleLevel(s0, sampleUv, 0.0f).rgb;
                    const float  nbDist = t3.Load(int3(nbBaseX + uint(min(7.0f, fx)), nbBaseY + uint(min(7.0f, fy)), 0)).x;

                    const float3 nbPos = worldPosFromPx(nbPxC, nbPyC, nbDepth, invRes, camX, camY, camZ);
                    const float  minDist = min(selfDist, nbDist);
                    const float3 reprj = normalize(mad(rayDir, minDist, nbPos - selfPos));
                    const float  angW = saturate((dot(reprj, rayDir) - 0.949999988f) * 19.9999981f);

                    const float  nbLum = dot(nbRad, LUM_W);
                    const float  nbTmW = rcp(mad(nbLum, tonemapK, 1.0f));
                    const float  vis = (localDir.z > 0.0f) ? 1.0f : 0.0f;
                    const float  wRad = baseW * angW * vis;
                    const float  wTm  = wRad * nbTmW;
                    const float  wLoc = dW * vis;

                    filtRad = mad(nbRad, wTm, filtRad);
                    filtW  += wTm;
                    localCount += wLoc;
                    m1Rad = mad(nbRad, wLoc, m1Rad);
                    m2Rad = mad(nbRad * nbRad, wLoc, m2Rad);
                }

                if (singleLayer)
                    break;
            }
        }
    }

    const float3 spatialRad = (filtW > 0.0f) ? (filtRad * rcp(filtW)) : filtRad;

    // Barrier #1: g_rad[0..63] is now ready for all 64 lanes in Loop 3!
    GroupMemoryBarrierWithGroupSync();

    // ---- Loop 3: 3x3 local radiance variance from groupshared g_rad (0 global loads!) ----
    // Preserves the pack's exact (nx | ny) > 0 && nx <= 7 && ny <= 7 neighborhood check.
    [unroll]
    for (int lx3 = -1; lx3 <= 1; ++lx3)
    {
        const int nx = int(tx) + lx3;
        [unroll]
        for (int ly3 = -1; ly3 <= 1; ++ly3)
        {
            const int ny = int(ty) + ly3;
            if ((nx | ny) > 0 && nx <= 7 && ny <= 7)
            {
                const float3 nbR = g_rad[(ny << 3) + nx];
                localCount += 1.0f;
                m1Rad += nbR;
                m2Rad = mad(nbR, nbR, m2Rad);
            }
        }
    }

    // ---- Temporal blend with variance clamping ----
    const uint cb2x = cb128[2].x;
    const uint cb2w = cb128[2].w;
    uint   nextAge = 1u;
    float  blendAlpha = 0.0f;
    float  clampFactor = 0.0f;
    float3 outRad = spatialRad;

    if (cb2x != 0u)
    {
        const uint maxAge = cb128[28].z;
        nextAge = min(histAge + 1u, maxAge);
        blendAlpha = min(asfloat(cb128[3].z), 1.0f - rcp(float(nextAge)));

        if (hasHistRad)
        {
            const float  invC = rcp(localCount);
            const float3 mean = m1Rad * invC;
            const float3 stdD = sqrt(abs(mad(-mean, mean, m2Rad * invC)));

            const float3 cb33 = asfloat(cb128[33].xyz);
            const float  lumScale = mad(cb33.x, exposure, cb33.y);
            const float  hLum = dot(histRad * lumScale, LUM_W);
            const float  mLum = dot(mean * lumScale, LUM_W);
            const float  sLum = max(0.01f, dot(stdD * lumScale, LUM_W));
            const float  tmH = (hLum > 1.0f) ? sqrt(hLum) : hLum;
            const float  tmM = (mLum > 1.0f) ? sqrt(mLum) : mLum;
            const float  tmS = (sLum > 1.0f) ? sqrt(sLum) : sLum;

            clampFactor = (abs(tmH - tmM) - cb33.z * tmS > 0.0f) ? 1.0f : 0.0f;

            const float3 clampedHist = clamp(histRad, mean - stdD, mean + stdD);
            const float3 usedHist = mad(clampFactor, clampedHist - histRad, histRad);

            // Perceptual sqrt-above-1 blend
            const float3 tmCur = float3(
                (spatialRad.x > 1.0f) ? sqrt(spatialRad.x) : spatialRad.x,
                (spatialRad.y > 1.0f) ? sqrt(spatialRad.y) : spatialRad.y,
                (spatialRad.z > 1.0f) ? sqrt(spatialRad.z) : spatialRad.z);
            const float3 tmPrv = float3(
                (usedHist.x > 1.0f) ? sqrt(usedHist.x) : usedHist.x,
                (usedHist.y > 1.0f) ? sqrt(usedHist.y) : usedHist.y,
                (usedHist.z > 1.0f) ? sqrt(usedHist.z) : usedHist.z);
            const float3 tmOut = mad(blendAlpha, tmPrv - tmCur, tmCur);
            outRad = float3(
                (tmOut.x > 1.0f) ? (tmOut.x * tmOut.x) : tmOut.x,
                (tmOut.y > 1.0f) ? (tmOut.y * tmOut.y) : tmOut.y,
                (tmOut.z > 1.0f) ? (tmOut.z * tmOut.z) : tmOut.z);
        }
    }

    // Wave32 clamp-sum reduction (replaces 2 LDS atomicrmw adds; denominator is constant 64*2047 = 131008)
    const uint waveClamp = WaveActiveSum((clampFactor > 0.0f) ? uint(2047.0f * clampFactor) : 0u);
    if (lane0)
        g_clamp[ty >> 2] = waveClamp;
    GroupMemoryBarrierWithGroupSync();

    // Write filtered 8x8 radiance tile via ResourceDescriptorHeap (t252 entries (1,13) +416 or (1,14) +448)
    const float3 scaledOut = radScale.y * outRad;
    const uint slotOff = ((ud[1].y + ((cb2w != 0u) ? 448u : 416u)) >> 5) << 2;
    const uint heapIdx = t252.Load(slotOff) & 0x0FFFFFFFu;
    RWTexture2D<float4> outAtlas = ResourceDescriptorHeap[heapIdx];
    if (cb2w != 0u)
    {
        const float pVal = asfloat(packRGB9E5(scaledOut));
        outAtlas[uint2(probeAtlasX, probeAtlasY)] = float4(pVal, pVal, pVal, pVal);
    }
    else
    {
        outAtlas[uint2(probeAtlasX, probeAtlasY)] = float4(scaledOut, 0.0f);
    }

    // ---- Thread (0,0) only: probe responsiveness, mean irradiance, and history age ----
    if (!isFirst)
        return;

    const uint clampTotal = g_clamp[0] + g_clamp[1];
    float clampResp = 0.0f;
    if (clampTotal != 0u)
    {
        const float fracClamp = float(clampTotal) * (1.0f / 131008.0f);
        const float s0v = saturate(asfloat(cb128[29].y) * fracClamp);
        const float s1v = saturate(mad(1.11111116f, s0v - 0.100000001f, 0.0f));
        clampResp = exp2(0.150000006f * log2(s1v));
    }

    const uint u0Idx = min(probeIdx, 134217727u);
    const float4 u0Prev = u0[u0Idx];

    const uint flagBits = hdr.z >> 24;
    float disoccResp = 0.0f;
    if ((flagBits & 3u) != 1u && (flagBits & 7u) != 2u && hasHistResp)
    {
        const float diff = abs(float(asuint(u0Prev.x)) - histRespVal) * 0.00392156886f;
        disoccResp = saturate(asfloat(cb128[30].y) * diff);
    }

    const float maxResp = max(clampResp, disoccResp);

    const float meanW = g_mean[0];
    float3 meanOut = (meanW > 0.0f) ? (float3(g_mean[1], g_mean[2], g_mean[3]) * rcp(meanW))
                                    : float3(g_mean[1], g_mean[2], g_mean[3]);

    if (hasHistMean)
    {
        const float  invM2W = rcp(g_mean[0]);
        const float  invLoc = rcp(localCount);
        const float3 mMean  = float3(g_mean[1], g_mean[2], g_mean[3]) * invLoc;
        const float3 mM2    = float3(g_mean[4], g_mean[5], g_mean[6]) * invM2W;
        const float3 mStd   = sqrt(abs(mad(-mMean, mMean, mM2)));

        const float  hmLum  = dot(histMean, LUM_W);
        const float3 hmTm   = histMean * rcp(mad(hmLum, tonemapK, 1.0f));
        const float3 hmClp  = clamp(hmTm, mMean - mStd, mMean + mStd);

        const float  decay  = exp2(asfloat(cb128[8].x) * log2(1.0f - clampResp));
        const float  alphaM = decay * blendAlpha;
        const float3 mBlend = mad(alphaM, hmClp - meanOut, meanOut);
        const float  mbLum  = dot(mBlend, LUM_W);
        meanOut = mBlend * rcp(mad(-mbLum, tonemapK, 1.0f));
    }

    const uint packedResp = (uint(15.0f * disoccResp) << 4) | uint(15.0f * clampResp);
    const int  outAge = max(int((1.0f - maxResp) * float(nextAge)), 1);
    const uint packedMean = packRGB9E5(radScale.y * meanOut);

    u0[u0Idx] = float4(u0Prev.x, asfloat(packedResp), u0Prev.z, u0Prev.w);
    u1[u0Idx] = float4(asfloat(packedMean), 0.0f, 0.0f, 0.0f);
    const float ageF = asfloat(uint(outAge));
    u2[u0Idx] = float4(ageF, ageF, ageF, ageF);
}
