// Lean native compute stand-in for CS_ScreenProbes_EvaluateRayRequests_RayBinning (cb6adcc6da2613ff).
//
// Exact bindings from cb6adcc6da2613ff.3.0.bind (render.pack, USUAL):
//   cb0 (space0):          uint4 ud[2] (ud[1].y = table_1, ud[1].z = FirstGroupX, ud[1].w = raw shifts)
//   cb128..cb129 (space1): (1,16), (1,15)
//   t128..t132 (space1):   (1,3), (0,23), (0,28), (0,31), (0,38)
//   t0..t15 (space2):      ByteAddressBuffer t0,t1,t2; Texture2D t3..t9,t12..t15; Buffer t10,t11
//   u0..u4 (space2):       RWByteAddressBuffer u0,u1; RWBuffer<float4> u2,u3,u4
//   s0, s1 (space0):       static samplers
//
// Compile:
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo cb6adcc6da2613ff.fast.dxil cb6adcc6da2613ff.fast.compute.hlsl
//
// Licensed under GPL-3.0-or-later.

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer Cb128 : register(b128, space1) { uint4 cb128[4096]; };
cbuffer Cb129 : register(b129, space1) { uint4 cb129[4096]; };

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

ByteAddressBuffer t128 : register(t128, space1);
ByteAddressBuffer t129 : register(t129, space1);
ByteAddressBuffer t130 : register(t130, space1);
ByteAddressBuffer t131 : register(t131, space1);
ByteAddressBuffer t132 : register(t132, space1);

ByteAddressBuffer t0  : register(t0,  space2);
ByteAddressBuffer t1  : register(t1,  space2);
ByteAddressBuffer t2  : register(t2,  space2);
Texture2D<float4> t3  : register(t3,  space2);
Texture2D<float4> t4  : register(t4,  space2);
Texture2D<float4> t5  : register(t5,  space2);
Texture2D<float4> t6  : register(t6,  space2);
Texture2D<float4> t7  : register(t7,  space2);
Texture2D<float4> t8  : register(t8,  space2);
Texture2D<float4> t9  : register(t9,  space2);
Buffer<float4>    t10 : register(t10, space2);
Buffer<float4>    t11 : register(t11, space2);
Texture2D<float4> t12 : register(t12, space2);
Texture2D<float4> t13 : register(t13, space2);
Texture2D<float4> t14 : register(t14, space2);
Texture2D<float4> t15 : register(t15, space2);

RWByteAddressBuffer u0 : register(u0, space2);
RWByteAddressBuffer u1 : register(u1, space2);
RWBuffer<float4>    u2 : register(u2, space2);
RWBuffer<float4>    u3 : register(u3, space2);
RWBuffer<float4>    u4 : register(u4, space2);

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

float3 decodeOct12(float3 rgb)
{
    uint r8 = uint(rgb.x * 255.0f);
    uint g8 = uint(rgb.y * 255.0f);
    uint b8 = uint(rgb.z * 255.0f);
    uint p24 = (b8 << 16) | (g8 << 8) | r8;
    float ox = mad(float(p24 & 4095u) * 0.000244200259f, 2.0f, -1.0f);
    float oy = mad(float((p24 >> 12) & 4095u) * 0.000244200259f, 2.0f, -1.0f);
    float oz = 1.0f - abs(ox) - abs(oy);
    float fold = saturate(-oz);
    ox += (ox >= 0.0f) ? -fold : fold;
    oy += (oy >= 0.0f) ? -fold : fold;
    float3 n = float3(ox, oy, oz);
    return n * rsqrt(max(dot(n, n), 1.17549435e-38f));
}

[WaveSize(32)]
[numthreads(32, 1, 1)]
void main(uint3 gid : SV_GroupID, uint3 tid : SV_GroupThreadID)
{
    const uint groupIdx = gid.x + ud[1].z;
    const uint rayIdx   = (groupIdx << 5) + tid.x;
    const uint probeIdx = groupIdx >> 2; // 100% wave-uniform (all 32 lanes share ONE probe)
    const uint shifts   = ud[1].w;

    const uint shift_128 = (shifts << 2) & 12u;
    const uint shift_129 = shifts & 12u;
    const uint shift_130 = (shifts >> 2) & 12u;
    const uint shift_131 = (shifts >> 4) & 12u;
    const uint shift_132 = (shifts >> 6) & 12u;
    const uint shift_t0  = (shifts >> 28) & 12u;
    const uint shift_t1  = (shifts >> 26) & 12u;
    const uint shift_t2  = (shifts >> 24) & 12u;
    const uint shift_u0  = (shifts >> 22) & 12u;
    const uint shift_u1  = (shifts >> 20) & 12u;

    // Wave-uniform grid bounds & probe header (1 load per 32 lanes via WaveReadLaneFirst!)
    const uint2 gridDim = t130.Load2(1796u + shift_130);
    const uint  maxProbes = gridDim.x * gridDim.y * cb128[31].y;
    if (probeIdx >= maxProbes)
        return;

    const uint3 pHdr = t2.Load3(probeIdx * 12u + shift_t2);
    const float pDepth = asfloat(pHdr.y);
    if (pDepth < 0.0f)
        return;

    const uint raySlot = min(rayIdx, 134217727u);
    const uint req = asuint(u2[raySlot].x);
    if (int(req) < 0)
        return;

    // Wave-uniform probe world position & metadata
    const uint  pPx = pHdr.x & 8191u;
    const uint  pPy = (pHdr.x >> 13) & 8191u;
    const uint  pInfo = asuint(t10[probeIdx].x);
    const uint  cellCount = asuint(t11[pInfo >> 8].x);

    const float4 resInfo = asfloat(t128.Load4(68u + shift_128));
    const float3 camX    = asfloat(t128.Load3(16u + shift_128));
    const float3 camY    = asfloat(t128.Load3(28u + shift_128));
    const float3 camZ    = asfloat(t128.Load3(40u + shift_128));
    const float2 depthAB = asfloat(t128.Load2(8u  + shift_128));
    const float  depthBPlus1 = depthAB.y + 1.0f;

    const float pNdcX = mad(resInfo.z * (float(pPx) + 0.5f),  2.0f, -1.0f);
    const float pNdcY = mad(resInfo.w * (float(pPy) + 0.5f), -2.0f,  1.0f);
    const float3 pPos = pDepth * float3(
        mad(camX.x, pNdcX, mad(camX.y, pNdcY, camX.z)),
        mad(camY.x, pNdcX, mad(camY.y, pNdcY, camY.z)),
        mad(camZ.x, pNdcX, mad(camZ.y, pNdcY, camZ.z)));

    const uint  localRay = rayIdx & 127u;
    const uint  octU_i   = req & 8191u;
    const uint  octV_i   = (req >> 13) & 8191u;
    const uint  dirBin   = (req >> 26) & 7u;
    const uint  reqFlag  = req >> 31;

    const float rayBudgetFrac = (cellCount != 0u) ? (float(pInfo & 255u) * rcp(float(cellCount))) : 1.0f;
    const bool  isSpecialProbe = ((pHdr.x >> 26) & 1u) == 1u;
    const bool  above31 = (localRay > 31u);
    const bool  above119 = (localRay > 119u);

    uint skipFlag = reqFlag;
    if (isSpecialProbe ? (above31 && !above119) : above31)
    {
        const uint capped = min(cb128[28].x, cellCount);
        const bool withinBudget = (localRay - 32u) <= uint(rayBudgetFrac * float(capped));
        skipFlag = withinBudget ? reqFlag : 1u;
    }

    const bool forceSkip = (skipFlag != 0u) || (isSpecialProbe && above119);

    uint   hitValid = 0u;
    float3 hitPos   = pPos;
    uint   u1Add    = 0u;

    if (!forceSkip)
    {
        // Decode equal-area ray direction (native sincos)
        const float octU = mad(float(octU_i) * 0.000122085214f, 2.0f, -1.0f);
        const float octV = mad(float(octV_i) * 0.000122085214f, 2.0f, -1.0f);
        const float sd   = 1.0f - abs(octU) - abs(octV);
        const float r    = 1.0f - abs(sd);
        const float phi  = (r != 0.0f) ? (0.785398185f * mad(abs(octV) - abs(octU), rcp(r), 1.0f)) : 0.0f;
        float sPhi, cPhi;
        sincos(phi, sPhi, cPhi);
        const float sr = r * sqrt(mad(-r, r, 2.0f));
        const float3 rayDir = float3(
            ((octU < 0.0f) ? -abs(cPhi) : abs(cPhi)) * sr,
            ((octV < 0.0f) ? -abs(sPhi) : abs(sPhi)) * sr,
            (sd < 0.0f) ? -abs(mad(-r, r, 1.0f)) : abs(mad(-r, r, 1.0f)));

        const float2 cb10zw = asfloat(cb128[10].zw);
        const float  cb19z  = asfloat(cb128[19].z);
        const int    steps  = int(cb128[19].w);
        const float  cb30x  = asfloat(cb128[30].x);
        const uint   cb2x   = cb128[2].x;
        const uint   cb2z   = cb128[2].z;

        const float4 m0 = asfloat(cb129[22]);
        const float4 m1 = asfloat(cb129[23]);
        const float4 m2 = asfloat(cb129[24]);
        const float4 m3 = asfloat(cb129[25]);

        const float  rayLen = min(min(pDepth, cb10zw.x * max(1.0f, (cb30x * pDepth) * rcp(asfloat(cb129[5].y)))), cb10zw.y);
        const float3 endPos = mad(rayDir, rayLen, pPos);

        const float4 cStart = m0 * pPos.x   + m1 * pPos.y   + m2 * pPos.z   + m3;
        const float4 cEnd   = m0 * endPos.x + m1 * endPos.y + m2 * endPos.z + m3;
        const float  invWs  = rcp(cStart.w);
        const float  invWe  = rcp(cEnd.w);
        const float3 ndcS   = cStart.xyz * invWs;
        const float3 ndcE   = cEnd.xyz   * invWe;
        const float3 ndcD   = ndcE - ndcS;

        const float maxDxy = max(abs(ndcD.x), abs(ndcD.y));
        const float edge   = (maxDxy == abs(ndcD.x)) ? ndcS.x : ndcS.y;
        const float tClip  = min(1.0f, (1.0f - abs(edge)) * rcp(maxDxy));

        const float2 uv0   = float2(mad(ndcS.x, 0.5f, 0.5f), mad(ndcS.y, -0.5f, 0.5f));
        const float2 uvD   = float2(0.5f * (ndcD.x * tClip), -0.5f * (ndcD.y * tClip));
        const float  z0    = ndcS.z;
        const float  zD    = ndcD.z * tClip;
        const float  invSteps = rcp(float(steps));
        const float  zTol  = invSteps * (cb19z * abs(zD));

        float tHit = 1.0f;
        float tBehind = 0.0f;
        float hitF = 0.0f;

        if (steps > 1)
        {
            // Exact 24-bit LCG/hash jitter
            uint h0 = (localRay * 12616645u + 1013904223u);
            uint h1 = ((cb2z & 16777215u) * 12616645u + 1013904223u);
            uint h2 = ((h1 & 16777215u) * 3110692u + h0);
            uint h3 = ((h2 & 16777215u) * 3110692u + h1);
            uint h4 = ((h2 & 16777215u) * (h3 & 16777215u) + 1026520868u);
            uint jBits = ((((h3 >> 12) ^ h3) & 16777215u) * (((h4 >> 12) ^ h4) & 16777215u) + ((h2 >> 12) ^ h2)) & 16777215u;
            float tCur = (float(jBits) * 5.96046448e-8f + 1.0f) * invSteps;

            float depthDiff = mad(zD, tCur, z0) - t3.SampleLevel(s0, mad(uvD, tCur, uv0), 0.0f).x;
            if (depthDiff < 0.0f)
                tBehind = tCur;

            if (abs(depthDiff + zTol) < zTol)
            {
                hitF = 1.0f;
                float fracBack = saturate((-depthDiff) * rcp(max(0.0001f, -depthDiff)));
                tHit = mad(fracBack, -invSteps, tCur);
            }
            else
            {
                float prevDiff = depthDiff;
                bool found = false;
                for (int s = 1; s < steps - 1; ++s)
                {
                    tCur += invSteps;
                    float curDiff = mad(zD, tCur, z0) - t3.SampleLevel(s0, mad(uvD, tCur, uv0), 0.0f).x;
                    if (curDiff < 0.0f && tBehind == 0.0f)
                        tBehind = tCur;
                    if (abs(curDiff + zTol) < zTol)
                    {
                        float fracBack = saturate((-curDiff) * rcp(max(0.0001f, prevDiff - curDiff)));
                        tHit = mad(fracBack, -invSteps, tCur);
                        hitF = 1.0f;
                        found = true;
                        break;
                    }
                    prevDiff = curDiff;
                }
                if (!found)
                {
                    tHit = 1.0f;
                    hitF = 0.0f;
                }
            }
        }

        const float  tSat = saturate(tHit);
        const float2 uvHit = mad(uvD, tSat, uv0);
        const float  zHit  = mad(zD,  tSat, z0);

        const float4 gD = t15.GatherRed(s0, uvHit, int2(0, 0));
        const float  minGD = min(min(gD.x, gD.y), min(gD.z, gD.w));
        const float  screenHit = min(hitF, (abs(minGD - zHit) < zTol) ? 1.0f : 0.0f);

        float2 evalUv = uvHit;
        float  evalZ  = minGD;
        if (screenHit <= 0.0f)
        {
            if (tBehind > 0.0f)
            {
                const float tBack = max(0.0f, mad(-2.0f, invSteps, tBehind));
                evalUv = mad(uvD, tBack, uv0);
                evalZ  = mad(zD,  tBack, z0);
            }
            else
            {
                evalZ = zHit;
            }
        }

        const float evalLinD = depthAB.x * rcp(depthBPlus1 - evalZ);
        if (screenHit == 0.0f)
        {
            const float eNdcX = mad(evalUv.x, 2.0f, -1.0f);
            const float eNdcY = mad(1.0f - evalUv.y, 2.0f, -1.0f);
            hitPos = evalLinD * float3(
                mad(camX.x, eNdcX, mad(camX.y, eNdcY, camX.z)),
                mad(camY.x, eNdcX, mad(camY.y, eNdcY, camY.z)),
                mad(camZ.x, eNdcX, mad(camZ.y, eNdcY, camZ.z)));
        }

        const float2 hitMv = t5.SampleLevel(s0, evalUv, 0.0f).xy;
        const float2 prevUv = mad(resInfo.zw, hitMv, evalUv);
        bool prevOk = false;
        if (all(prevUv >= 0.0f) && all(prevUv <= 1.0f))
        {
            const float4 pDg = abs(t12.GatherRed(s0, prevUv, int2(0, 0)));
            const float  pDmax = max(max(pDg.x, pDg.y), max(pDg.z, pDg.w));

            const float pNdcX = mad(prevUv.x,  2.0f, -1.0f);
            const float pNdcY = mad(prevUv.y, -2.0f,  1.0f);
            const float3 pvX = asfloat(cb128[21].xyz);
            const float3 pvY = asfloat(cb128[22].xyz);
            const float3 pvZ = asfloat(cb128[23].xyz);
            const float3 pvO = asfloat(cb128[24].xyz);

            const float3 dPos = float3(
                pvO.x + mad(-pDmax, mad(pvX.x, pNdcX, mad(pvX.y, pNdcY, pvX.z)), pPos.x),
                pvO.y + mad(-pDmax, mad(pvY.x, pNdcX, mad(pvY.y, pNdcY, pvY.z)), pPos.y),
                pvO.z + mad(-pDmax, mad(pvZ.x, pNdcX, mad(pvZ.y, pNdcY, pvZ.z)), pPos.z));
            const float relErr = saturate(8.0f * (abs(pDmax - evalLinD) * rcp(max(0.0001f, pDmax))));
            const float posErr = saturate(length(dPos));
            prevOk = (min(posErr, relErr) < 0.5f);
        }

        bool validHit = (cb2x != 0u) && (screenHit == 1.0f) && prevOk;
        const int2 hitPx = int2(resInfo.xy * evalUv);
        if (validHit)
        {
            const float3 hitN = decodeOct12(t13.Load(int3(hitPx, 0)).xyz);
            validHit = (dot(hitN, rayDir) <= 0.0f);
        }

        if (validHit)
        {
            hitValid = 1u;
            const float scale132 = asfloat(t132.Load(shift_132));
            const float3 rad = scale132 * t14.SampleLevel(s1, prevUv, 0.0f).rgb;

            const bool useAltDepth = ((cb128[20].y & 1u) != 0u);
            const float rawHitD = useAltDepth ? abs(t8.Load(int3(hitPx, 0)).x) : t7.Load(int3(hitPx, 0)).x;
            const uint  flags131 = t131.Load(1804u + shift_131);
            const uint  matWord  = asuint(t4.Load(int3(hitPx, 0)).y);
            const uint  matCat   = matWord & 7u;

            float dynMask = 0.0f;
            if ((flags131 & 2097152u) != 0u)
            {
                if (matCat == 2u)
                {
                    dynMask = float((uint(t6.Load(int3(hitPx, 0)).w * 255.0f) >> 7) & 1u);
                }
                else if (matCat == 0u || (matWord & 3u) == 1u)
                {
                    const float2 g9zw = t9.Load(int3(hitPx, 0)).zw;
                    const uint objId = (uint(g9zw.y * 255.0f) << 8) | uint(g9zw.x * 255.0f);
                    const uint b1Off = min(objId * 48u + 12u + shift_t1, 2147483584u);
                    const uint idx0  = t1.Load(b1Off) >> 16;
                    const uint b0Val = t0.Load((idx0 << 5) + 24u + shift_t0);
                    dynMask = float(b0Val & 255u) * 0.00392156886f;
                }
            }

            const uint effectiveCat = (dynMask > 0.0f) ? 2u : matCat;
            if ((pHdr.z >> 24) != effectiveCat)
            {
                const float hLinD = (depthAB.x == 0.0f) ? 0.0f : (depthAB.x * rcp(depthBPlus1 - rawHitD));
                const float hNdcX = mad((resInfo.z + resInfo.z), float(hitPx.x) + 0.5f, -1.0f);
                const float hNdcY = mad(-(resInfo.w + resInfo.w), float(hitPx.y) + 0.5f, 1.0f);
                const float3 hWorld = hLinD * float3(
                    mad(camX.x, hNdcX, mad(camX.y, hNdcY, camX.z)),
                    mad(camY.x, hNdcX, mad(camY.y, hNdcY, camY.z)),
                    mad(camZ.x, hNdcX, mad(camZ.y, hNdcY, camZ.z)));

                const float4 pm0 = asfloat(cb129[26]);
                const float4 pm1 = asfloat(cb129[27]);
                const float4 pm2 = asfloat(cb129[28]);
                const float4 pm3 = asfloat(cb129[29]);
                const float  pw  = mad(pm0.w, hWorld.x, mad(pm1.w, hWorld.y, mad(pm2.w, hWorld.z, pm3.w)));
                const float  pxp = mad(pm0.x, hWorld.x, mad(pm1.x, hWorld.y, mad(pm2.x, hWorld.z, pm3.x)));
                const float  pyp = mad(pm0.y, hWorld.x, mad(pm1.y, hWorld.y, mad(pm2.y, hWorld.z, pm3.y)));
                const float  invPw = rcp(pw);
                const float  du = mad(-0.5f, (pxp == 0.0f) ? 0.0f : (pxp * invPw), evalUv.x - 0.5f) + resInfo.z * hitMv.x;
                const float  dv = mad( 0.5f, (pyp == 0.0f) ? 0.0f : (pyp * invPw), evalUv.y - 0.5f) + resInfo.w * hitMv.y;
                const float  spd = saturate(16.0f * sqrt(mad(dv, dv, du * du)));
                u1Add = uint(255.0f * spd);
            }

            const float outScale = asfloat(t129.Load(4u + shift_129));
            u4[raySlot] = float4(asfloat(packRGB9E5(rad * outScale)), 0.0f, 0.0f, 0.0f);
        }
    }

    // Coalesce u1 global atomic across all 32 lanes of the probe (up to 32x fewer global atomics!)
    const uint u1Sum = WaveActiveSum(u1Add);
    if (u1Sum != 0u && WaveIsFirstLane())
    {
        u1.InterlockedAdd((probeIdx << 2) + shift_u1, u1Sum);
    }

    const float hitDist = length(hitPos - pPos);
    uint outReq = (dirBin << 26) | (octV_i << 13) | octU_i;
    if (hitValid != 0u) outReq |= 0x40000000u;
    if (skipFlag != 0u) outReq |= 0x80000000u;

    u3[raySlot] = float4(hitDist, hitDist, hitDist, hitDist);
    const float outReqF = asfloat(outReq);
    u2[raySlot] = float4(outReqF, outReqF, outReqF, outReqF);

    if ((hitValid | skipFlag) == 0u)
    {
        // Coalesce u0 ray-bin atomic by dirBin within the wave (tileIdx is 100% wave-uniform!)
        const uint tileDiv = cb128[4].z;
        const uint binStride = cb128[9].x;
        const uint tileIdx = ((pPy / tileDiv) >> 4) * binStride + ((pPx / tileDiv) >> 4);
        const uint4 m = WaveMatch(dirBin);
        if (firstbitlow(m.x) == WaveGetLaneIndex())
        {
            const uint byteOff = min((((tileIdx << 3) | dirBin) << 2) + shift_u0, 2147483584u);
            u0.InterlockedAdd(byteOff, countbits(m.x));
        }
    }
}
