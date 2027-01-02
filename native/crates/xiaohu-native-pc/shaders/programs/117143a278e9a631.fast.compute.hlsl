// Lean native compute stand-in for CS_ScreenSpaceBentConesCheckerboard (117143a278e9a631).
//
// Exact bindings from 117143a278e9a631.3.0.bind (render.pack, USUAL):
//   cb0 (space0):          uint4 ud[2] (ud[1].y = table_1, ud[1].z = raw shifts)
//   cb128..cb130 (space1): (1,9), (1,8), (0,123)
//   t128 (space1):         ByteAddressBuffer (1,1), shift = (ud[1].z << 2) & 12
//   t0..t7 (space2):       halfDepth, fullDepth, blueNoise(Buffer), tileMask(uint4),
//                          motionVec, prevDepth, gbufNormal, prevFlags(uint4)
//   u0..u1 (space2):       bentCones(RWTexture2D<float4>), disoccMask(RWTexture2D<float4>)
//   s0, s1 (space0):       static samplers
//
// Compile:
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 117143a278e9a631.fast.dxil 117143a278e9a631.fast.compute.hlsl
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 117143a278e9a631.rested.dxil 117143a278e9a631.rested.compute.hlsl
//
// Licensed under GPL-3.0-or-later.

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer Cb128 : register(b128, space1) { uint4 cb128[4096]; };
cbuffer Cb129 : register(b129, space1) { uint4 cb129[4096]; };
cbuffer Cb130 : register(b130, space1) { uint4 cb130[4096]; };

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

ByteAddressBuffer t128 : register(t128, space1);

Texture2D<float4> t0 : register(t0, space2); // half/pyramid depth
Texture2D<float4> t1 : register(t1, space2); // full-res depth
Buffer<float4>    t2 : register(t2, space2); // blue noise
Texture2D<uint4>  t3 : register(t3, space2); // tile skip mask
Texture2D<float4> t4 : register(t4, space2); // motion vectors
Texture2D<float4> t5 : register(t5, space2); // previous-frame depth
Texture2D<float4> t6 : register(t6, space2); // GBuffer oct normal
Texture2D<uint4>  t7 : register(t7, space2); // previous-frame flags

RWTexture2D<float4> u0 : register(u0, space2); // bent normal (rgb*0.5+0.5, 0)
RWTexture2D<float4> u1 : register(u1, space2); // 1/8-res disocclusion confidence

groupshared float4 g_bn[64];
#ifndef BENT_CONES_RESTED
groupshared uint   g_disocc[2][2];
#endif

static const float PI_HALF = 1.57079637f;
static const float INV_12  = 0.0833333358f;

float fastRsqrtBit(float x)
{
    return asfloat(0x5f3759df - (asint(x) >> 1));
}

float fastAcosPos(float x)
{
    float p = mad(x, mad(x, mad(x, -0.0187293f, 0.0742610f), -0.2121144f), 1.5707288f);
    return sqrt(1.0f - x) * p;
}

float fastAsinNeg(float c)
{
    return mad(-0.6981317f, c * c, -0.8726646f) * c;
}

float evalHorizonTap(
    float2 uv, float depthA, float depthBPlus1, float negLinDepth,
    float3 negViewPos, float3 viewDir, float invFalloff,
    float2 projScale2, float2 projNegInv, float fallbackCos)
{
    float rawD = t0.SampleLevel(s0, uv, 0.0f).x;
    float invD = rcp(depthBPlus1 - rawD);
    float d    = depthA * invD;
    float3 delta;
    delta.x = mad(mad(projScale2.x, uv.x, projNegInv.x), d, negViewPos.x);
    delta.y = mad(mad(projScale2.y, uv.y, projNegInv.y), d, negViewPos.y);
    delta.z = mad(depthA, invD, negLinDepth);

    float lenSq = dot(delta, delta);
    float invL  = fastRsqrtBit(lenSq);
    float cosH  = dot(delta, viewDir) * invL;
    float fall  = saturate((abs(delta.z) * invFalloff) * (abs(delta.z) * invFalloff));
    return mad(fallbackCos - cosH, fall, cosH);
}

[WaveSize(32)]
[numthreads(8, 8, 1)]
void main(uint3 gid : SV_GroupID, uint3 tid : SV_GroupThreadID)
{
    const uint rawShift = (ud[1].z << 2) & 12u;

    const uint gx = (gid.x << 3) + tid.x;
    const uint gy = (gid.y << 3) + tid.y;
    const uint px = (gx << 1) | (tid.y & 1u);
    const uint pxOther = px ^ 1u;

    const float4 c128_1 = asfloat(cb128[1]);
    const float2 invRes = c128_1.zw;
    const float2 depthAB = asfloat(t128.Load2(8u + rawShift));
    const float4 resInfo = asfloat(t128.Load4(68u + rawShift));
    const float  maxDist = asfloat(t128.Load(56u + rawShift));
    const float  depthBPlus1 = depthAB.y + 1.0f;

    const uint fullX = uint(resInfo.x * (invRes.x * float(px)));
    const uint fullY = uint(resInfo.y * (invRes.y * float(gy)));

    const float rawDepth = abs(t1.Load(int3(fullX, fullY, 0)).x);
    const float linDepth = (depthAB.x == 0.0f) ? 0.0f : (depthAB.x * rcp(depthBPlus1 - rawDepth));

    bool skip = (rawDepth == 0.0f);
    if (!skip)
    {
        uint2 maskFlags = cb130[157].zw;
        if (maskFlags.x != 0u && maskFlags.y != 0u)
        {
            skip = (t3.Load(int3(fullX >> 4, fullY >> 4, 0)).x != 0u);
        }
    }

    float3 bn = float3(0.0f, 0.0f, 0.0f);

    if (!skip)
    {
        const float pxC = float(px) + 0.5f;
        const float pyC = float(gy) + 0.5f;

        // Distance-based radius blend: saturate(tanh(min(linDepth * 0.02, 10.0)))^2
        const float dClamped = min(linDepth * 0.02f, 10.0f);
        const float ePos = exp2(dClamped * 1.44269502f);
        const float eNeg = exp2(-dClamped * 1.44269502f);
        const float th   = saturate((ePos - eNeg) * rcp(ePos + eNeg));
        const float th2  = th * th;

        const uint frameSeed = cb128[2].z;
        const float4 c128_12 = asfloat(cb128[12]);
        const float  c128_13x = asfloat(cb128[13].x);
        const float  c128_15w = asfloat(cb128[15].w);

        const uint bnIdx = ((frameSeed << 14) & 114688u) | ((gy << 7) & 16256u) | (px & 127u);
        const uint bnBits = asuint(t2[bnIdx].x);

        // Decode 12-bit octahedral GBuffer normal + material flag bit
        const float4 gnRaw = t6.Load(int3(px, gy, 0));
        const uint r8 = uint(gnRaw.x * 255.0f);
        const uint g8 = uint(gnRaw.y * 255.0f);
        const uint b8 = uint(gnRaw.z * 255.0f);
        const uint a8 = uint(gnRaw.w * 255.0f);
        const uint packed24 = (b8 << 16) | (g8 << 8) | r8;
        const bool isMatFlag = ((a8 >> 7) & 1u) != 0u;

        float ox = mad(0.0004884005f, float(packed24 & 4095u), -1.0f);
        float oy = mad(0.0004884005f, float((packed24 >> 12) & 4095u), -1.0f);
        float oz = 1.0f - abs(ox) - abs(oy);
        float fold = saturate(-oz);
        ox += (ox >= 0.0f) ? -fold : fold;
        oy += (oy >= 0.0f) ? -fold : fold;
        float3 worldN = float3(ox, oy, oz) * rsqrt(max(dot(float3(ox, oy, oz), float3(ox, oy, oz)), 1.17549435e-38f));

        // View-space normal from cb129[8..10]
        const float3 vxRow = asfloat(cb129[8].xyz);
        const float3 vyRow = asfloat(cb129[9].xyz);
        const float3 vzRow = asfloat(cb129[10].xyz);
        const float  nViewX = dot(vxRow, worldN);
        const float  nViewY = dot(vyRow, worldN);
        const float  nViewZ = dot(vzRow, worldN);

        // Projection parameters from cb129[4].x, cb129[5].y
        const float invProjX = rcp(asfloat(cb129[4].x));
        const float invProjY = rcp(asfloat(cb129[5].y));
        const float2 projScale2 = float2(invProjX + invProjX, invProjY + invProjY);
        const float2 projNegInv = float2(-invProjX, -invProjY);

        const float uvX = invRes.x * pxC;
        const float uvY = invRes.y * pyC;
        const float viewPosX = mad(uvX, projScale2.x, projNegInv.x) * linDepth;
        const float viewPosY = mad(uvY, projScale2.y, projNegInv.y) * linDepth;
        const float negLinDepth = -linDepth;

        // Normalized view direction V = normalize(-viewPos) (note: -viewPosX, -viewPosY, -linDepth)
        const float3 negViewPos = float3(-viewPosX, -viewPosY, negLinDepth);
        const float  vInvLen = rsqrt(max(dot(negViewPos, negViewPos), 1.17549435e-38f));
        const float3 V = negViewPos * vInvLen;

        // Screen-space march radius
        const float radMul = c128_12.y * (isMatFlag ? c128_12.w : c128_12.z);
        const float radClamped = clamp(radMul, 1.0f, c128_13x);
        const float radius = mad(th2, radMul - radClamped, radClamped);
        const float invFalloff = (c128_15w == 0.0f) ? 0.0f : (c128_15w * rcp(linDepth));

        // 2 slice directions (angle0 and angle1 = angle0 + PI/2) + 4 stratified step jitter radii
        const float jitR = float((bnBits >> 8) & 255u) + 0.5f;
        const float jitA = float(bnBits & 255u) + 0.5f;

        float f0 = frac(jitR * 0.00390625f);        f0 = min(f0, 0.99999994f) * 0.5f;
        float f1 = frac(mad(jitR, 0.00390625f, 2.0f)); f1 = (min(f1, 0.99999994f) + 1.0f) * 0.5f;
        float f2 = frac(mad(jitR, 0.00390625f, 1.0f)); f2 = min(f2, 0.99999994f) * 0.5f;
        float f3 = frac(mad(jitR, 0.00390625f, 3.0f)); f3 = (min(f3, 0.99999994f) + 1.0f) * 0.5f;

        const float r0 = mad(f0 * f0, radius, 1.3f);
        const float r1 = mad(f1 * f1, radius, 1.3f);
        const float r2 = mad(f2 * f2, radius, 1.3f);
        const float r3 = mad(f3 * f3, radius, 1.3f);

        float sA0, cA0, sA1, cA1;
        sincos(jitA * 0.0061359233f, sA0, cA0);                 // jitA * (PI / 512)
        sincos(mad(jitA, 0.0061359233f, PI_HALF), sA1, cA1);    // + PI / 2

        // Rounded pixel offsets for the 4 paired taps (8 taps total)
        const float2 off0 = float2(round(r0 * cA0), round(r0 * sA0));
        const float2 off1 = float2(round(r1 * cA0), round(r1 * sA0));
        const float2 off2 = float2(round(r2 * cA1), round(r2 * sA1));
        const float2 off3 = float2(round(r3 * cA1), round(r3 * sA1));

        // ---- Slice 1 (angle1: cA1, sA1; normal projection) ----
        // Note: in the pack IR, view space uses (x = viewY, y = viewX, z = linDepth):
        //   V_ir = (V.y, V.x, V.z) = (%384, %377, %332)
        //   N_ir = (-nViewY, nViewX, -nViewZ) = (%437, %270, %397)
        const float3 V_ir = float3(V.y, V.x, V.z);
        const float3 N_ir = float3(-nViewY, nViewX, -nViewZ);

        // Slice 1 plane normal: cross((sA1, cA1, 0), V_ir) = (cA1*V.z, -sA1*V.z, sA1*V.x - cA1*V.y)?
        // Exact match to %389, %395, %407:
        //   pn1 = (cA1*V.z, sA1*V.z, cA1*V.y - sA1*V.x)
        const float3 pn1 = float3(cA1 * V.z, sA1 * V.z, mad(cA1, V.y, -(sA1 * V.x)));
        const float  invPn1 = fastRsqrtBit(dot(pn1, pn1));
        const float  ndot1 = dot(float3(nViewY, nViewX, -nViewZ), pn1);
        const float3 projN1 = N_ir + float3(pn1.x * ndot1 * invPn1, -pn1.y * ndot1 * invPn1, -pn1.z * ndot1 * invPn1);

        const float  projN1Sq = dot(projN1, projN1);
        const float  projN1Len = sqrt(projN1Sq);
        const float  cosG1 = saturate(dot(projN1, V_ir) * rsqrt(projN1Sq));
        const float  gamma1Raw = fastAcosPos(cosG1);
        const float  t1_dot = mad(cA1, V.x, sA1 * V.y);
        const float3 ortho1 = float3(mad(-t1_dot, V.y, sA1), mad(-t1_dot, V.x, cA1), -(t1_dot * V.z));
        const float  sign1Raw = dot(ortho1, projN1);
        const float  sign1 = (sign1Raw > 0.0f) ? 1.0f : ((sign1Raw < 0.0f) ? -1.0f : 0.0f);
        const float  nAngle1 = sign1 * gamma1Raw;

        const float  fb1Pos = cos(nAngle1 + PI_HALF);
        const float  fb1Neg = cos(nAngle1 - PI_HALF);

        float c1p0 = evalHorizonTap(invRes * float2(pxC + off2.x, pyC + off2.y), depthAB.x, depthBPlus1, negLinDepth, negViewPos, V, invFalloff, projScale2, projNegInv, fb1Pos);
        float c1p1 = evalHorizonTap(invRes * float2(pxC + off3.x, pyC + off3.y), depthAB.x, depthBPlus1, negLinDepth, negViewPos, V, invFalloff, projScale2, projNegInv, fb1Pos);
        float h1PosCos = max(-1.0f, max(c1p0, c1p1));

        float c1n0 = evalHorizonTap(invRes * float2(pxC - off2.x, pyC - off2.y), depthAB.x, depthBPlus1, negLinDepth, negViewPos, V, invFalloff, projScale2, projNegInv, fb1Neg);
        float c1n1 = evalHorizonTap(invRes * float2(pxC - off3.x, pyC - off3.y), depthAB.x, depthBPlus1, negLinDepth, negViewPos, V, invFalloff, projScale2, projNegInv, fb1Neg);
        float h1NegCos = max(-1.0f, max(c1n0, c1n1));

        const float h1Neg = max(-PI_HALF, -fastAsinNeg(h1NegCos) - nAngle1 - PI_HALF);
        const float h1Pos = min( PI_HALF,  fastAsinNeg(h1PosCos) - nAngle1 + PI_HALF);
        const float a1Neg = h1Neg + nAngle1;
        const float a1Pos = h1Pos + nAngle1;

        // ---- Slice 0 (angle0: cA0, sA0) ----
        const float3 pn0 = float3(cA0 * V.z, sA0 * V.z, mad(cA0, V.y, -(sA0 * V.x)));
        const float  invPn0 = fastRsqrtBit(dot(pn0, pn0));
        const float  ndot0 = dot(float3(nViewY, nViewX, -nViewZ), pn0);
        const float3 projN0 = N_ir + float3(pn0.x * ndot0 * invPn0, -pn0.y * ndot0 * invPn0, -pn0.z * ndot0 * invPn0);

        const float  projN0Sq = dot(projN0, projN0);
        const float  projN0Len = sqrt(projN0Sq);
        const float  cosG0 = saturate(dot(projN0, V_ir) * rsqrt(projN0Sq));
        const float  gamma0Raw = fastAcosPos(cosG0);
        const float  t0_dot = mad(cA0, V.x, sA0 * V.y);
        const float3 ortho0 = float3(mad(-t0_dot, V.y, sA0), mad(-t0_dot, V.x, cA0), -(t0_dot * V.z));
        const float  sign0Raw = dot(ortho0, projN0);
        const float  sign0 = (sign0Raw > 0.0f) ? 1.0f : ((sign0Raw < 0.0f) ? -1.0f : 0.0f);
        const float  nAngle0 = sign0 * gamma0Raw;

        const float  fb0Neg = cos(nAngle0 - PI_HALF);
        const float  fb0Pos = cos(nAngle0 + PI_HALF);

        float c0n0 = evalHorizonTap(invRes * float2(pxC - off0.x, pyC - off0.y), depthAB.x, depthBPlus1, negLinDepth, negViewPos, V, invFalloff, projScale2, projNegInv, fb0Neg);
        float c0n1 = evalHorizonTap(invRes * float2(pxC - off1.x, pyC - off1.y), depthAB.x, depthBPlus1, negLinDepth, negViewPos, V, invFalloff, projScale2, projNegInv, fb0Neg);
        float h0NegCos = max(-1.0f, max(c0n0, c0n1));

        float c0p0 = evalHorizonTap(invRes * float2(pxC + off0.x, pyC + off0.y), depthAB.x, depthBPlus1, negLinDepth, negViewPos, V, invFalloff, projScale2, projNegInv, fb0Pos);
        float c0p1 = evalHorizonTap(invRes * float2(pxC + off1.x, pyC + off1.y), depthAB.x, depthBPlus1, negLinDepth, negViewPos, V, invFalloff, projScale2, projNegInv, fb0Pos);
        float h0PosCos = max(-1.0f, max(c0p0, c0p1));

        const float h0Neg = max(-PI_HALF, -fastAsinNeg(h0NegCos) - nAngle0 - PI_HALF);
        const float h0Pos = min( PI_HALF,  fastAsinNeg(h0PosCos) - nAngle0 + PI_HALF);
        const float a0Neg = h0Neg + nAngle0;
        const float a0Pos = h0Pos + nAngle0;

        // ---- Closed-form bent-normal & AO integration for both slices ----
        float s3n1, c3n1, s3p1, c3p1, sn1, cn1, sp1, cp1;
        sincos(mad(3.0f, a1Neg, -nAngle1), s3n1, c3n1);
        sincos(mad(3.0f, a1Pos, -nAngle1), s3p1, c3p1);
        sincos(a1Neg + nAngle1, sn1, cn1);
        sincos(a1Pos + nAngle1, sp1, cp1);
        float sinN1 = sin(nAngle1);
        float sinH1 = sin(h1Neg) + sin(h1Pos);
        float bnZ1 = -INV_12 * mad(-3.0f, cn1 + cp1, mad(8.0f, cosG1, -c3n1) - c3p1);
        float bnT1 =  INV_12 * mad( 6.0f, sinH1, mad(-3.0f, sn1 + sp1, mad(16.0f, sinN1, -s3n1) - s3p1));
        float ao1  = mad(2.0f * (a1Neg + a1Pos), sinN1, mad(2.0f, cosG1, -cos(mad(2.0f, a1Neg, -nAngle1)) - cos(mad(2.0f, a1Pos, -nAngle1))));

        float s3n0, c3n0, s3p0, c3p0, sn0, cn0, sp0, cp0;
        sincos(mad(3.0f, a0Neg, -nAngle0), s3n0, c3n0);
        sincos(mad(3.0f, a0Pos, -nAngle0), s3p0, c3p0);
        sincos(a0Neg + nAngle0, sn0, cn0);
        sincos(a0Pos + nAngle0, sp0, cp0);
        float sinN0 = sin(nAngle0);
        float sinH0 = sin(h0Neg) + sin(h0Pos);
        float bnZ0 = -INV_12 * mad(-3.0f, cn0 + cp0, mad(8.0f, cosG0, -c3n0) - c3p0);
        float bnT0 =  INV_12 * mad( 6.0f, sinH0, mad(-3.0f, sn0 + sp0, mad(16.0f, sinN0, -s3n0) - s3p0));
        float ao0  = mad(2.0f * (a0Neg + a0Pos), sinN0, mad(2.0f, cosG0, -cos(mad(2.0f, a0Neg, -nAngle0)) - cos(mad(2.0f, a0Pos, -nAngle0))));

        // Reconstruct view-space bent normal using orthonormal basis around V
        const float vxySq = mad(V.y, V.y, V.x * V.x);
        const float vxyInv = rsqrt(max(vxySq, 1.17549435e-38f));
        const float vxyLen = sqrt(vxySq);
        const float bx = V.y * vxyInv;
        const float by = -V.x * vxyInv;
        const float vzP1 = V.z + 1.0f;
        const bool  validV = (V.z > -1.0f);

        const float m00 = validV ? mad(by * by, vzP1, -V.z) : 1.0f;
        const float m11 = validV ? mad(bx * bx, vzP1, -V.z) : 1.0f;
        const float m01 = validV ? (bx * vzP1 * by) : 0.0f;
        const float m02 = validV ? (bx * vxyLen) : 0.0f;
        const float m12 = validV ? (by * vxyLen) : 0.0f;
        const float m22 = min(-V.z, 1.0f);

        const float w1 = mad(0.15f, 1.0f - projN1Len, projN1Len);
        const float w0 = mad(0.15f, 1.0f - projN0Len, projN0Len);

        const float t1x = bnT1 * sA1, t1y = bnT1 * cA1;
        const float t0x = bnT0 * sA0, t0y = bnT0 * cA0;

        float3 bView;
        bView.x = mad(mad(bnZ0, -m02, mad(t0x, m00, t0y * m01)), w0,
                      mad(bnZ1, -m02, mad(t1x, m00, t1y * m01)) * w1);
        bView.y = mad(mad(bnZ0,  m12, mad(t0x, m01, t0y * m11)), w0,
                      mad(bnZ1,  m12, mad(t1x, m01, t1y * m11)) * w1);
        bView.z = mad(mad(bnZ0,  m22, mad(t0x, m02, t0y * -m12)), w0,
                      mad(bnZ1,  m22, mad(t1x, m02, t1y * -m12)) * w1);

        // Transform bent normal back to world space via cb129[0..2] and scale by AO
        const float3 invVx = asfloat(cb129[0].xyz);
        const float3 invVy = asfloat(cb129[1].xyz);
        const float3 invVz = asfloat(cb129[2].xyz);
        float3 bWorld;
        bWorld.x = mad(-invVx.z, bView.z, mad(invVx.x, bView.y, -(invVx.y * bView.x)));
        bWorld.y = mad(-invVy.z, bView.z, mad(invVy.x, bView.y, -(invVy.y * bView.x)));
        bWorld.z = mad(-invVz.z, bView.z, mad(invVz.x, bView.y, -(invVz.y * bView.x)));

        const float ao = max(0.01f, 0.125f * mad(ao1, w1, ao0 * w0));
        bn = bWorld * (ao * rsqrt(dot(bWorld, bWorld)));
    }

    // Store computed checkerboard pixel into LDS for 4-neighbor reconstruction
    const uint ldsIdx = (tid.x << 3) + tid.y;
    g_bn[ldsIdx] = float4(bn, linDepth);
    GroupMemoryBarrierWithGroupSync();

    // Reconstruct the checkerboard-paired pixel (pxOther, gy) from 4 LDS neighbors
    const float selfAo = length(bn);
    float3 otherBn = bn;
    float  aoMin = selfAo;
    float  aoMax = selfAo;

    if (!skip)
    {
        const uint otherFullX = uint(resInfo.x * (invRes.x * float(pxOther)));
        const float otherRawD = abs(t1.Load(int3(otherFullX, fullY, 0)).x);
        const float otherLinD = (depthAB.x == 0.0f) ? 0.0f : (depthAB.x * rcp(depthBPlus1 - otherRawD));

        const int ix = int(tid.x);
        const int iy = int(tid.y);
        const int dxHoriz = ((~((int(gy) << 1))) & 2) - 1; // +1 on even y, -1 on odd y

        const uint2 nbCoords[4] = {
            uint2(uint(ix), uint(iy)),
            uint2(uint(clamp(ix + dxHoriz, 0, 7)), uint(iy)),
            uint2(uint(ix), uint(min(iy + 1, 7))),
            uint2(uint(ix), uint(max(iy - 1, 0)))
        };

        float  wSum = 0.0f;
        float3 nSum = float3(0.0f, 0.0f, 0.0f);
        float  aSum = 0.0f;

        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            const float4 nb = g_bn[(nbCoords[k].x << 3) + nbCoords[k].y];
            if (maxDist > nb.w)
            {
                const float relD = abs(nb.w - otherLinD) * rcp(max(0.0001f, nb.w));
                const float w = saturate(mad(-6.6666665f, relD, 1.0f));
                const float nbSq = dot(nb.xyz, nb.xyz);
                const float nbInvL = rsqrt(nbSq);
                const float nbLen = nbSq * nbInvL;
                nSum = mad(nb.xyz * w, nbInvL, nSum);
                aSum = mad(nbLen, w, aSum);
                wSum += w;
                aoMin = min(aoMin, nbLen);
                aoMax = max(aoMax, nbLen);
            }
        }

        if (wSum > 0.0f)
        {
            const float invW = rcp(wSum);
            const float3 avgN = nSum * invW;
            const float  avgA = aSum * invW;
            otherBn = avgN * (avgA * rsqrt(dot(avgN, avgN)));
        }
    }

    // Write both full-res pixels of u0 (read by PS_PBR_MATERIAL_* tiled lighting every frame)
    u0[uint2(px, gy)]      = float4(mad(bn, 0.5f, 0.5f), 0.0f);
    u0[uint2(pxOther, gy)] = float4(mad(otherBn, 0.5f, 0.5f), 0.0f);

#ifdef BENT_CONES_RESTED
    // On rested RT frames, u1 (disocclusion mask) has zero live readers:
    // CS_ScreenSpaceBentCones_DisocclusionDilate and active TemporalResolve are skipped.
    return;
#else
    // Compute 1/8-res disocclusion confidence for u1
    float disocc = 1.0f;
    const uint enableDisocc = cb128[2].x;
    if (enableDisocc != 0u)
    {
        const float2 mv = t4.Load(int3(px, gy, 0)).xy;
        const float2 prevF = float2(float(px) + 0.5f + mv.x, float(gy) + 0.5f + mv.y);
        const int2   prevI = int2(prevF);
        if ((prevI.x | prevI.y) >= 0 && !skip && float(prevI.x) < c128_1.x && float(prevI.y) < c128_1.y)
        {
            const float4 prevD = abs(t5.GatherRed(s1, resInfo.zw * prevF, int2(0, 0)));
            const float  camDz = asfloat(cb128[16].w);
            const float4 d0 = abs(prevD - linDepth);
            const float4 d1 = abs((prevD - linDepth) + camDz);
            const float  m0 = max(max(d0.x, d0.y), max(d0.z, d0.w));
            const float  m1 = max(max(d1.x, d1.y), max(d1.z, d1.w));
            const float  relDiff = min(m0, m1) * rcp(max(0.0001f, linDepth));
            if (relDiff < 0.125f)
            {
                if (all(prevD < maxDist))
                {
                    const uint pf = t7.Load(int3(prevI.x, prevI.y, 0)).x;
                    const float prevAo = float((pf >> 4) & 3u) * 0.333333343f;
                    const float2 c11zw = asfloat(cb128[11].zw);
                    const float clampedAo = clamp(prevAo, aoMin, aoMax);
                    const float diff = abs(prevAo - clampedAo) - c11zw.y;
                    disocc = saturate(diff * rcp(c11zw.x - c11zw.y));
                }
            }
        }
    }

    // Wave32 reduction for the two 4x8 halves (half 0: tid.x < 4, half 1: tid.x >= 4) — zero atomics, 1 barrier
    const uint halfId = tid.x >> 2;
    const uint waveId = tid.y >> 2;
    const bool validContrib = (!skip && disocc >= 0.0f);
    const uint contrib = validContrib ? (0x00FF0000u | uint(255.0f * disocc)) : 0u;

    const uint sum0 = WaveActiveSum((halfId == 0u) ? contrib : 0u);
    const uint sum1 = WaveActiveSum((halfId == 1u) ? contrib : 0u);
    if (WaveIsFirstLane())
    {
        g_disocc[waveId][0] = sum0;
        g_disocc[waveId][1] = sum1;
    }
    GroupMemoryBarrierWithGroupSync();

    if (((tid.x & 3u) | tid.y) == 0u)
    {
        const uint total = g_disocc[0][halfId] + g_disocc[1][halfId];
        const float denom = float(total >> 16) * 0.00392156886f;
        const float numer = float(total & 65535u) * 0.00392156886f;
        const float outConf = (denom > 0.0f) ? (numer * rcp(denom)) : 1.0f;
        u1[uint2((gx >> 2) & 536870911u, gy >> 3)] = float4(saturate(outConf), linDepth, 0.0f, 0.0f);
    }
#endif
}
