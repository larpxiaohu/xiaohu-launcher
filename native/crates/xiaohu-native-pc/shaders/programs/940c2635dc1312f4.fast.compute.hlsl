// 940c2635dc1312f4, compute: stock-resolution [WaveSize(32)] CS_FinalGather_1_1_1_0 (SSS/translucent tile pass)
// at all drawn widths with rays ON (`XIAOHU_NATIVE_PC_GATHER_ACTIVE_FAST`, `render/gather_fast.rs`).
// Same root-signature bindings as the lean NVIDIA pack's translation (`GATHER1_WANTS` + `t_tables` slot `(1, 10)` for
// `gbufSpecNormTex`), exact `Source::Halves` (`ud[2].x`) checkerboard parity (`half_light.rs`) with immediate 4/8 idle-group
// exit, and collapsed 27-branch matId switch + 3x probe/SH loops replacing the 38 KB translated DXIL.
//
// Based on `native/shaders/replace/940c2635dc1312f4.compute.hlsl` (NOTICE#04 skuza, GPL-3.0-or-later; bindings nerofrizzy NOTICE#18).
//
// Made with:
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug 940c2635dc1312f4.fast.compute.hlsl -Fo 940c2635dc1312f4.fast.dxil

cbuffer UserData : register(b0, space0) { uint4 ud[3]; }; // [1].y table 1 (packed), [1].z FirstGroupX, [1].w RawShifts, [2].x Halves

cbuffer CbMain : register(b128, space1) { uint4 cbMain[32]; };  // (1, 18) +576
cbuffer CbTile : register(b129, space1) { uint4 cbTile[181]; }; // (0, 123) +3936
cbuffer CbCam  : register(b130, space1) { uint4 cbCam[13]; };   // (1, 17) +544

ByteAddressBuffer giBuf    : register(t128, space1); // (0, 28) shift 0
ByteAddressBuffer envBuf   : register(t129, space1); // (0, 31) shift 1
ByteAddressBuffer expBuf   : register(t130, space1); // (0, 23) shift 2
ByteAddressBuffer camBuf   : register(t131, space1); // (1, 3)  shift 3
ByteAddressBuffer t_tables : register(t252, space1); // system view heap table list (entry (1, 10) = gbufSpecNormTex)

ByteAddressBuffer probeBuf         : register(t0, space2);  // (0, 35)  shift 15
ByteAddressBuffer shBuf            : register(t1, space2);  // (0, 33)  shift 14
ByteAddressBuffer sssBuf           : register(t2, space2);  // (0, 51)  shift 13
Texture2D<float4> bentNormTex      : register(t3, space2);  // (0, 100)
Buffer<float4>    transProbeBuf    : register(t4, space2);  // (1, 4)
Texture2D<float4> probeAtlasTex    : register(t5, space2);  // (0, 79)
Texture2D<float4> depthTex         : register(t6, space2);  // (0, 86)
Texture2D<float4> altDepthTex      : register(t7, space2);  // (0, 94)
// t8, space2: (0, 12) unused (dead matId 21/22/29 bitmask buffer)
Buffer<float4>    probeAgeBuf      : register(t9, space2);  // (0, 46)
Buffer<float4>    noiseBuf         : register(t10, space2); // (0, 48)
Texture2D<float4> hfTexA           : register(t11, space2); // (0, 52)
Texture2D<uint4>  tileMaskTex      : register(t12, space2); // (0, 56)
Texture2D<uint4>  gbufMatTex       : register(t13, space2); // (0, 58)
Texture2D<float4> gbufCTex         : register(t14, space2); // (0, 70)
Texture2D<float4> gbufDTex         : register(t15, space2); // (0, 78)
Texture2D<float4> skyMapTex        : register(t16, space2); // (0, 92)
Texture2D<float4> gbufETex         : register(t17, space2); // (0, 95)
Texture2D<float4> hfTexB           : register(t18, space2); // (0, 107)
Texture2D<float4> gbufExtraTex     : register(t19, space2); // (0, 113)
Buffer<float4>    probeColorBuf    : register(t20, space2); // (1, 0)
Buffer<float4>    tileListBuf      : register(t21, space2); // (1, 1)
Texture2D<float4> gbufNormRoughTex : register(t22, space2); // (1, 5)
Texture2D<uint4>  giFlagsTex       : register(t23, space2); // (1, 8)

RWTexture2D<float4> outDiffUTex : register(u0, space2); // (1, 14) +448 unpacked diffuse
RWTexture2D<float4> outDiffPTex : register(u1, space2); // (1, 15) +480 packed RGB9E5 diffuse
RWTexture2D<float4> outSpec1Tex : register(u2, space2); // (1, 12) +384 specular 1
RWTexture2D<float4> outMetaTex  : register(u3, space2); // (1, 11) +352 probe metadata
RWTexture2D<float4> outSpec2Tex : register(u4, space2); // (1, 13) +416 specular 2
RWTexture2D<float4> outHalfTex  : register(u5, space2); // (1, 16) +512 half-res probe distance

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

static const uint RAW_MAX_OFFSET = 2147483584u;
static const uint BUF_MAX_INDEX  = 134217727u;
static const uint GBUF_SPEC_NORM = 320u; // table 1 entry 10 (10 * 32)

static const float INV_PI      = 0.318309873f;
static const float THREE_BY_PI = 0.954929531f;

uint raw_shift(uint k) { return ((ud[1].w >> (2u * k)) & 3u) << 2u; }

uint Slot(uint entry)
{
    return WaveReadLaneFirst(t_tables.Load(((ud[1].y + entry) >> 5u) << 2u) & 0x0fffffffu);
}

uint raw_off(uint base_off, uint off)
{
    uint sum = base_off + off;
    return min(select(sum < base_off, off, sum), RAW_MAX_OFFSET);
}

float pow_or_one(float x, float p) { return p == 0.0f ? 1.0f : exp2(p * log2(x)); }

float3 normalize_or_zero(float3 v) { float3 n = normalize(v); return select(dot(v, v) == 0.0f, float3(0.0f, 0.0f, 0.0f), n); }

float3 decode_oct24(float3 rgb)
{
    uint3 n8 = uint3(255.0f * rgb);
    uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
    float2 e = mad(0.000488400517f, float2(n24 & 4095u, (n24 >> 12u) & 4095u), -1.0f);
    float nz = 1.0f - abs(e.x) - abs(e.y);
    float t  = saturate(-nz);
    float2 xy = e + select(e >= 0.0f, -t, t);
    return normalize(float3(xy, nz));
}

float3 decode_norm8x3(uint w)
{
    float3 n = mad(0.00784313772f, float3(w & 255u, (w >> 8u) & 255u, (w >> 16u) & 255u), -1.0f);
    return normalize(n);
}

float3 reconstruct_ray(float2 ndc, float4 cam8, float4 cam24, float3 cam40)
{
    return float3(
        mad(cam8.z,  ndc.x, mad(cam8.w,  ndc.y, cam24.x)),
        mad(cam24.y, ndc.x, mad(cam24.z, ndc.y, cam24.w)),
        mad(cam40.x, ndc.x, mad(cam40.y, ndc.y, cam40.z)));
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

float3 unpack_rgb9e5(uint w)
{
    float scale = exp2((float)((int)(w >> 27u) - 24));
    return float3(w & 511u, (w >> 9u) & 511u, (w >> 18u) & 511u) * scale;
}

float hash24_to_unit(uint seed)
{
    uint h = seed & 16777215u;
    h = h * 12616645u + 1013904223u;
    h ^= (h >> 12u);
    h = (h & 16777215u) * 12616645u + 1289706101u;
    h ^= (h >> 12u);
    h = (h & 16777215u) * 12616645u + 1640531513u;
    h = (h & 16777215u) ^ (h >> 12u);
    return (float)h * 5.96046448e-08f;
}

struct SHBasis
{
    float b0, b1, b2, b3, b4, b5, b6, b7, b8;
};

float3 eval_probe_sh(uint shBase, int probeIdx, SHBasis b)
{
    uint elemOff = asuint(probeIdx) * 56u;
    uint4 u0 = shBuf.Load4(raw_off(shBase, elemOff));
    uint4 u1 = shBuf.Load4(raw_off(shBase, elemOff + 16u));
    uint4 u2 = shBuf.Load4(raw_off(shBase, elemOff + 32u));
    uint2 u3 = shBuf.Load2(raw_off(shBase, elemOff + 48u));

    float3 r0 = float3(f16tof32(u0.x),        f16tof32(u0.x >> 16u), f16tof32(u0.y));
    float3 r1 = float3(f16tof32(u0.y >> 16u), f16tof32(u0.w >> 16u), f16tof32(u1.y >> 16u));
    float3 r2 = float3(f16tof32(u0.z),        f16tof32(u0.z >> 16u), f16tof32(u0.w));
    float3 r3 = float3(f16tof32(u1.x),        f16tof32(u1.x >> 16u), f16tof32(u1.y));
    float3 r4 = float3(f16tof32(u1.z),        f16tof32(u1.z >> 16u), f16tof32(u1.w));
    float3 r5 = float3(f16tof32(u2.x),        f16tof32(u2.x >> 16u), f16tof32(u2.y));
    float3 r6 = float3(f16tof32(u2.z),        f16tof32(u2.z >> 16u), f16tof32(u2.w));
    float3 r7 = float3(f16tof32(u1.w >> 16u), f16tof32(u2.y >> 16u), f16tof32(u2.w >> 16u));
    float3 r8 = float3(f16tof32(u3.x),        f16tof32(u3.x >> 16u), f16tof32(u3.y));

    float3 acc = r0 * b.b0;
    acc = mad(r1, b.b1, acc);
    acc = mad(r2, b.b2, acc);
    acc = mad(r3, b.b3, acc);
    acc = mad(r4, b.b4, acc);
    acc = mad(r5, b.b5, acc);
    acc = mad(r6, b.b6, acc);
    acc = mad(r7, b.b7, acc);
    acc = mad(r8, b.b8, acc);
    return max(0.0f, acc);
}

[WaveSize(32)]
[numthreads(8, 4, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID)
{
    const uint groupId = gid.x + ud[1].z;

    // 1. Stock pixel addressing with exact `Source::Halves` (`ud[2].x`, `lower/half_light.rs`) parity.
    // When `HALVES != 0` and title dispatched all 8 groups/tile (`checkerboardMode == 0`), exit the 4 idle groups immediately.
    const uint4 cbMain496        = cbMain[31];
    const uint  checkerboardMode = cbMain496.z;
    const bool  halveNow         = (checkerboardMode == 0u) && (ud[2].x != 0u);
    if (halveNow && ((groupId & 4u) != 0u))
    {
        return;
    }
    const uint effGroup = halveNow ? (((groupId >> 3u) << 2u) | (groupId & 3u)) : groupId;
    const bool effCheck = halveNow || (checkerboardMode != 0u);
    const uint shiftAmt = effCheck ? 2u : 3u;
    const uint maskAmt  = effCheck ? 2u : 6u;

    const int   maxLayers      = asint(cbMain496.y);
    const float bentPowDefault = asfloat(cbMain496.w);

    const uint   camBias = raw_shift(3u);
    const float4 cam68   = asfloat(WaveReadLaneFirst(camBuf.Load4(camBias + 68u)));

    const uint tilesW   = ((uint)cam68.x + 15u) >> 4u;
    const uint tilesH   = ((uint)cam68.y + 15u) >> 4u;
    const uint tileIdx  = tilesW * tilesH + (effGroup >> shiftAmt);
    const uint tileWord = WaveReadLaneFirst(asuint(tileListBuf[min(tileIdx, BUF_MAX_INDEX)].x));

    const uint  localX = ((effGroup << 3u) & 8u) + gtid.x;
    const uint  localY = ((effGroup & maskAmt) << 1u) + gtid.y;
    const uint  pixX   = (tileWord & 65535u) + localX;
    const uint  pixY   = (tileWord >> 16u) + (effCheck ? (((tileWord + localX) & 1u) + (localY << 1u)) : localY);
    const uint2 pix    = uint2(pixX, pixY);

    const float4 screenParams = asfloat(cbMain[1]);
    if (((float)pixX > screenParams.x - 1.0f) | ((float)pixY > screenParams.y - 1.0f))
    {
        return;
    }

    const uint2 cbMain32zw = cbMain[2].zw;
    const uint  frameIndex = cbMain32zw.x;
    const uint  packFlag   = cbMain32zw.y;

    // 2. Depth == 0 or optional 16x16 tile skip mask -> unified early clear.
    const float depth = depthTex.Load(int3(pix, 0)).x;

    bool doClear = (depth == 0.0f);
    if (!doClear)
    {
        uint2 tileEnable = cbTile[157].zw;
        if ((tileEnable.x != 0u) & (tileEnable.y != 0u))
        {
            doClear = (WaveReadLaneFirst(tileMaskTex.Load(int3(pix >> 4u, 0)).x) != 0u);
        }
    }

    if (doClear)
    {
        if (packFlag != 0u)
        {
            outDiffPTex[pix] = 0.0f;
        }
        else
        {
            outDiffUTex[pix] = 0.0f;
        }
        return;
    }

    // 3. Reconstruct camera ray, full-res depth, world position, and G-buffer flags.
    const float2 uv = saturate((float2(pix) + 0.5f) * screenParams.zw);

    const float4 cam8  = asfloat(WaveReadLaneFirst(camBuf.Load4(camBias + 8u)));
    const float4 cam24 = asfloat(WaveReadLaneFirst(camBuf.Load4(camBias + 24u)));
    const float3 cam40 = asfloat(WaveReadLaneFirst(camBuf.Load3(camBias + 40u)));

    const float2 fullPixF = cam68.xy * uv;
    const uint2  fullPix  = uint2(fullPixF);
    const float2 fullNdc  = float2(
        mad(cam68.z + cam68.z, (float)fullPix.x + 0.5f, -1.0f),
        mad(-(cam68.w + cam68.w), (float)fullPix.y + 0.5f, 1.0f));
    const float3 rayDir  = reconstruct_ray(fullNdc, cam8, cam24, cam40);
    const float3 viewDir = normalize(rayDir);

    const bool  useAltDepth = (cbMain[20].y & 1u) != 0u;
    const float fullDepth   = useAltDepth
        ? abs(altDepthTex.Load(int3(fullPix, 0)).x)
        : depthTex.Load(int3(fullPix, 0)).x;

    const float  linearZ    = cam8.x / ((cam8.y + 1.0f) - fullDepth);
    const float  invLinearZ = 1.0f / linearZ;
    const float3 posRel     = rayDir * linearZ;

    const float3 camNegPos = asfloat(cbCam[12].xyz);
    const float3 worldPos  = posRel - camNegPos;

    // 4. Compact material/SSS translucency decode (verified bit-exact across all 32 matIds).
    const uint giBias  = raw_shift(0u);
    const uint envBias = raw_shift(1u);

    const uint  gbufMatY    = gbufMatTex.Load(int3(fullPix, 0)).y;
    const bool  isFoliage   = ((gbufMatY >> 3u) & 1u) != 0u;
    const float foliageMask = select(isFoliage, 1.0f, 0.0f);

    bool   hasTrans  = false;
    bool   isSub3    = false;
    float  sssThick  = 0.0f;
    float3 transTint = 0.0f;

    if (((gbufMatY & 3u) != 1u) & ((gbufMatY & 7u) != 4u))
    {
        uint  matId  = ((uint)(255.0f * gbufCTex.Load(int3(fullPix, 0)).w)) & 31u;
        float gbufDw = gbufDTex.Load(int3(fullPix, 0)).w;

        [branch]
        if (matId == 19u)
        {
            hasTrans = true;
            sssThick = gbufDw;
            float2 extraZW = gbufExtraTex.Load(int3(fullPix, 0)).zw;
            uint   val16   = ((uint)(255.0f * extraZW.y) << 8u) + (uint)(255.0f * extraZW.x);
            uint   profIdx = envBuf.Load(envBias + select(val16 > 32767u, 1504u, 1508u));

            uint   sssBase = raw_shift(13u);
            uint   profOff = profIdx * 48u;
            float3 sssRGB  = asfloat(sssBuf.Load3(raw_off(sssBase, profOff + 16u))) * 0.00100000005f;
            if (any(sssRGB > 0.0f))
            {
                float3 p36 = asfloat(sssBuf.Load3(raw_off(sssBase, profOff + 36u)));
                float  d   = lerp(p36.y, p36.z, pow_or_one(1.0f - sssThick, p36.x));
                float3 e   = exp2((-0.48089835f * d) / max(9.99999975e-05f, sssRGB));
                transTint  = (0.25f * e * mad(e, e, 3.0f)) * THREE_BY_PI;
            }
        }
        else
        {
            uint matBit      = 1u << matId;
            bool alwaysTrans = (matBit & 0x181400A0u) != 0u;
            bool condTrans   = ((matBit & 0x0000181Cu) != 0u) & (gbufDw > 0.0f);
            hasTrans = alwaysTrans | condTrans;
            if (hasTrans)
            {
                bool doScalar = (matId == 5u) | (matId == 27u) | (gbufDw > 0.0f);
                if (doScalar)
                {
                    float oneMinusEy = 1.0f - gbufETex.Load(int3(fullPix, 0)).y;
                    float thickIn    = select(
                        matId == 27u,
                        (float)(((uint)(255.0f * gbufDw) >> 4u) & 15u) * 0.0666666701f,
                        gbufDw);
                    sssThick = saturate(oneMinusEy * thickIn);
                    float s = 0.200000003f * sssThick;
                    if (s > 0.0f)
                    {
                        float a = saturate(sssThick + sssThick);
                        float e = exp2(mad(a * a, 0.0913706869f, -0.0961796716f) / max(9.99999975e-05f, s));
                        float v = (0.25f * e * mad(e, e, 3.0f)) * THREE_BY_PI;
                        transTint = v.xxx;
                    }
                }
            }
        }
        isSub3 = hasTrans & ((gbufMatY & 7u) == 3u);
    }

    // 5. Decode G-buffer normal/roughness, heightfield tint, blue noise, and jittered probe grid pos.
    const float4 normRough = gbufNormRoughTex.Load(int3(pix, 0));
    const float3 N         = decode_oct24(normRough.xyz);
    const float  roughLin  = (float)(((uint)(255.0f * normRough.w)) & 127u) * 0.00787401572f;
    const float  roughSq   = max(0.00100000005f, roughLin * roughLin);

    const float  hfMinZ = asfloat(WaveReadLaneFirst(envBuf.Load(envBias + 1744u)));
    const float3 hfP0   = asfloat(WaveReadLaneFirst(envBuf.Load3(envBias + 1756u)));
    const float2 hfBias = asfloat(WaveReadLaneFirst(envBuf.Load2(envBias + 1772u)));

    const uint3 gridMeta  = WaveReadLaneFirst(giBuf.Load3(giBias + 1796u));
    const uint  gridW     = gridMeta.x;
    const uint  gridH     = gridMeta.y;
    const float cellSizeF = (float)gridMeta.z;

    const float4 gi1944 = asfloat(WaveReadLaneFirst(giBuf.Load4(giBias + 1944u)));
    const float4 gi1960 = asfloat(WaveReadLaneFirst(giBuf.Load4(giBias + 1960u)));
    const float4 gi1976 = asfloat(WaveReadLaneFirst(giBuf.Load4(giBias + 1976u)));

    const float2 hfUV   = mad(hfP0.yz, worldPos.xy, hfBias);
    const float  hfTex0 = hfTexA.SampleLevel(s0, hfUV, 0.0f).x;
    const float  hfTex1 = hfTexB.SampleLevel(s0, hfUV, 0.0f).x;

    float invHfRange = 1.0f / gi1944.z;
    invHfRange = select(isinf(invHfRange), abs(invHfRange), invHfRange);
    const float  hfDelta = mad(-(hfP0.x - hfMinZ), hfTex0, worldPos.z - hfMinZ) - gi1976.w;
    const float  tHeight = saturate(mad(-gi1944.z, hfTex1, hfDelta) * invHfRange);
    const float  tDist   = max(0.0f, (1.0f - foliageMask) - saturate(mad(linearZ, gi1944.x, gi1944.y)));
    const float3 tintC   = lerp(gi1960.xyz, float3(gi1960.w, gi1976.xy), tDist);
    const float  tMask   = saturate(hfTex1 * gi1944.w);
    const float3 hfTint  = lerp(1.0f, tintC, tMask * (1.0f - tHeight));

    const uint   noiseIdx  = (pixX & 127u) | ((pixY << 7u) & 16256u) | ((frameIndex << 14u) & 114688u);
    const uint   noiseWord = asuint(noiseBuf[noiseIdx].x);
    const float2 bnXY      = ((float2(noiseWord & 255u, (noiseWord >> 8u) & 255u) + 0.5f) * 0.00390625f) * 2.0f - 1.0f;
    const uint   bnZBits   = asuint(((float)((noiseWord >> 16u) & 255u) + 0.5f) * 0.00390625f);

    const float  jitterScale = asfloat(cbMain[6].z);
    const float2 jitterDir   = bnXY * jitterScale;
    const uint2  jitPix      = uint2(mad(cellSizeF, jitterDir, fullPixF));
    const float2 jitNdc      = float2(
        mad(cam68.z + cam68.z, (float)jitPix.x + 0.5f, -1.0f),
        mad(-(cam68.w + cam68.w), (float)jitPix.y + 0.5f, 1.0f));
    const float3 jitRay   = reconstruct_ray(jitNdc, cam8, cam24, cam40);
    const float  jitDepth = useAltDepth
        ? abs(altDepthTex.Load(int3(jitPix, 0)).x)
        : depthTex.Load(int3(jitPix, 0)).x;
    const float  jitZ     = cam8.x / ((cam8.y + 1.0f) - jitDepth);
    const float3 jitPos   = jitRay * jitZ;

    const float  negPlaneD = -dot(posRel, N);
    const float  relPlaneD = abs(dot(jitPos, N) + negPlaneD) * invLinearZ;
    const float  jitAtten  = mad(exp2(-10000.0f * (relPlaneD * relPlaneD)), 0.75f, 0.25f);
    const float2 gridPos   = mad(jitAtten, jitterDir, fullPixF / cellSizeF);

    // 6. Unified 6-pass probe-grid reservoir sampling (2x2 footprint + 2 fallback neighbors).
    const uint probeBase = raw_shift(15u);

    int4   topIdx            = int4(-1, -1, -1, -1);
    float4 topWeight         = 0.0f;
    int    bestFallbackIdx   = -1;
    float  bestFallbackScore = 0.0f;
    int    risIdx            = -1;
    float  risWeightSum      = 0.0f;

    if (maxLayers > 0)
    {
        const int    maxGridX   = (int)gridW - 1;
        const int    maxGridY   = (int)gridH - 1;
        const uint   gridStride = gridW * gridH;
        const float2 gridSizeF  = float2((float)gridW, (float)gridH);
        const float  invSafeZ   = 1.0f / max(9.99999975e-06f, linearZ);
        const int    layerCap   = min(maxLayers, 4096);

        const int2   baseCell = int2(gridPos - 0.5f);
        const int2   curCell  = int2(gridPos);
        const float2 cellDiff = (0.5f - gridPos) + floor(gridPos);
        const int    stepX    = select(cellDiff.x < 0.0f, -1, select(cellDiff.x > 0.0f, 1, 0));
        const int    stepY    = select(cellDiff.y < 0.0f, -1, select(cellDiff.y > 0.0f, 1, 0));

        [loop]
        for (uint pass = 0u; pass < 6u; ++pass)
        {
            if ((pass >= 4u) & (risWeightSum != 0.0f))
            {
                break;
            }

            int cx = select(pass < 4u, baseCell.x + (int)(pass >> 1u), select(pass == 4u, curCell.x + stepX, curCell.x));
            int cy = select(pass < 4u, baseCell.y + (int)(pass & 1u),  select(pass == 4u, curCell.y,         curCell.y + stepY));
            uint cellIdx = (uint)clamp(cy, 0, maxGridY) * gridW + (uint)clamp(cx, 0, maxGridX);

            [loop]
            for (int layer = 0; layer < layerCap; ++layer)
            {
                uint  probeIdx = (uint)layer * gridStride + cellIdx;
                uint3 pRaw     = probeBuf.Load3(raw_off(probeBase, probeIdx * 12u));
                float pZ       = asfloat(pRaw.y);
                if (pZ < 0.0f)
                {
                    break;
                }

                uint   pWord0   = pRaw.x;
                float2 pUV      = (float2(pWord0 & 8191u, (pWord0 >> 13u) & 8191u) + 0.5f) * cam68.zw;
                float2 pNdc     = float2(mad(pUV.x, 2.0f, -1.0f), mad(pUV.y, -2.0f, 1.0f));
                float3 pPos     = reconstruct_ray(pNdc, cam8, cam24, cam40) * pZ;
                float3 pN       = decode_norm8x3(pRaw.z);

                float2 dGrid    = mad(gridSizeF, pUV, -gridPos);
                float  wSpatial = exp2(-2.88539004f * dot(dGrid, dGrid));
                float  ndot     = max(0.0f, dot(pN, N));
                float  pPlaneD  = abs(dot(pPos, N) + negPlaneD) * invLinearZ;
                float  wPlane   = exp2(-500000.0f * (pPlaneD * pPlaneD));
                float  absDz    = abs(pZ - linearZ);
                float  wDepth   = saturate(mad(-1.33333337f, absDz * invSafeZ, 1.0f));
                float  w        = ((ndot * ndot) * wSpatial) * wPlane * wDepth;

                float fbScore = max(0.5f, ndot) / (absDz + 1.0f);
                if (fbScore > bestFallbackScore)
                {
                    bestFallbackScore = fbScore;
                    bestFallbackIdx   = (int)probeIdx;
                }

                if (w > 0.0f)
                {
                    risWeightSum += w;
                    float u = hash24_to_unit(probeIdx + bnZBits);
                    if (u < (w / risWeightSum))
                    {
                        risIdx = (int)probeIdx;
                    }

                    uint  minSlot = 0u;
                    float minW    = topWeight.x;
                    if (topWeight.y < minW) { minSlot = 1u; minW = topWeight.y; }
                    if (topWeight.z < minW) { minSlot = 2u; minW = topWeight.z; }
                    if (topWeight.w < minW) { minSlot = 3u; minW = topWeight.w; }

                    float key = exp2(log2(u) / w);
                    if (key > minW)
                    {
                        topIdx    = select(uint4(0u, 1u, 2u, 3u) == minSlot, (int)probeIdx, topIdx);
                        topWeight = select(uint4(0u, 1u, 2u, 3u) == minSlot, w,             topWeight);
                    }
                }

                if ((pWord0 & 0x80000000u) == 0u)
                {
                    break;
                }
            }
        }
    }

    const bool noProbeFound  = (risWeightSum == 0.0f);
    const int  selectedProbe = select(risIdx != -1, risIdx, bestFallbackIdx);

    // 7. 5-tap bent-normal cross filter and cone-clamped L2 SH basis.
    const float3 bnR = mad(bentNormTex.Load(int3(pixX + 1u, pixY,      0)).xyz, 2.0f, -1.0f);
    const float3 bnL = mad(bentNormTex.Load(int3(pixX - 1u, pixY,      0)).xyz, 2.0f, -1.0f);
    const float3 bnD = mad(bentNormTex.Load(int3(pixX,      pixY + 1u, 0)).xyz, 2.0f, -1.0f);
    const float3 bnU = mad(bentNormTex.Load(int3(pixX,      pixY - 1u, 0)).xyz, 2.0f, -1.0f);
    const float3 bnC = mad(bentNormTex.Load(int3(pixX,      pixY,      0)).xyz, 2.0f, -1.0f);

    const float wR = select(dot(bnR, N) > 0.0f, 0.800000012f, 0.0f);
    const float wL = select(dot(bnL, N) > 0.0f, 0.800000012f, 0.0f);
    const float wD = select(dot(bnD, N) > 0.0f, 0.800000012f, 0.0f);
    const float wU = select(dot(bnU, N) > 0.0f, 0.800000012f, 0.0f);

    const float  invBnW   = 1.0f / (1.0f + wR + wL + wD + wU);
    const float3 bnAvg    = (bnC + wR * bnR + wL * bnL + wD * bnD + wU * bnU) * invBnW;
    const float  bnLenAvg = (length(bnC) + wR * length(bnR) + wL * length(bnL) + wD * length(bnD) + wU * length(bnU)) * invBnW;
    const float3 bentVec  = normalize_or_zero(bnAvg) * bnLenAvg;
    const float  bentLen  = length(bentVec);

    const float4 cbMain224 = asfloat(cbMain[14]);
    float3 shDir   = N;
    float  aoFinal = bentLen;
    float  coneCos = -1.0f;
    if (bentLen < 1.0f)
    {
        float camScale = asfloat(cbCam[5].y);
        float distT    = saturate(0.0500000007f * camScale * cam68.y * invLinearZ);
        float pExp     = lerp(cbMain224.x, select(isFoliage, cbMain224.y, bentPowDefault), distT);
        aoFinal        = pow_or_one(bentLen, pExp);

        float aoWeight = asfloat(cbMain[13].w);
        if (hasTrans)
        {
            float aoWeightTrans = asfloat(cbMain[15].z);
            aoWeight = lerp(aoWeight, aoWeightTrans, saturate(sssThick + sssThick));
        }
        float aoBlend = mad(aoWeight, aoFinal - 1.0f, 1.0f);
        coneCos       = saturate(1.0f - aoBlend);
        if (aoBlend > 0.0f)
        {
            float3 bentUnit = bentVec / aoFinal;
            shDir = normalize(lerp(bentUnit, N, aoBlend));
        }
    }

    const float c2         = coneCos * coneCos;
    const float oneMinusC2 = 1.0f - c2;
    const float z1         = 0.488602519f * mad(-c2, coneCos, 1.0f);
    const float z2         = mad(3.0f, mad(-c2, c2, 1.0f), -2.0f * oneMinusC2);

    SHBasis shB;
    shB.b0 = 0.886227012f * oneMinusC2;
    shB.b1 = (2.09439516f * shDir.x) * z1;
    shB.b2 = (2.09439516f * shDir.y) * z1;
    shB.b3 = (2.09439516f * shDir.z) * z1;
    shB.b4 = (0.858085513f * shDir.x * shDir.z) * z2;
    shB.b5 = (0.858085513f * shDir.y * shDir.z) * z2;
    shB.b6 = (0.858085513f * shDir.x * shDir.y) * z2;
    shB.b7 = (0.429042757f * (shDir.x * shDir.x - shDir.y * shDir.y)) * z2;
    shB.b8 = mad(shDir.z * shDir.z, 0.743123889f, -0.247707963f) * z2;

    // 8. Unified L2 SH evaluation across top-4 probes (plus single-probe fallback if sum == 0).
    const uint shBase = raw_shift(14u);

    float3 shAcc      = 0.0f;
    float  shWSum     = 0.0f;
    float3 fallbackSh = 0.0f;

    [loop]
    for (uint k = 0u; k < 5u; ++k)
    {
        bool isFallback = (k == 4u);
        int pid = select(k == 0u, topIdx.x,
                  select(k == 1u, topIdx.y,
                  select(k == 2u, topIdx.z,
                  select(k == 3u, topIdx.w, selectedProbe))));
        float pw = select(k == 0u, topWeight.x,
                   select(k == 1u, topWeight.y,
                   select(k == 2u, topWeight.z,
                   select(k == 3u, topWeight.w, 0.0f))));
        bool active = select(isFallback, shWSum == 0.0f, (pw > 0.0f) & (pid != -1));
        if (active)
        {
            float3 rgb = eval_probe_sh(shBase, pid, shB);
            if (isFallback)
            {
                fallbackSh = rgb;
            }
            else
            {
                float3 comp = select(rgb > 1.0f, sqrt(rgb), rgb);
                shAcc  = mad(comp, pw, shAcc);
                shWSum += pw;
            }
        }
    }

    const float2 expCur = asfloat(WaveReadLaneFirst(expBuf.Load2(raw_shift(2u))));

    float3 diffIrr;
    if (shWSum > 0.0f)
    {
        float3 avg      = shAcc / shWSum;
        float3 expanded = select(avg > 1.0f, avg * avg, avg);
        diffIrr = (expanded * INV_PI) * expCur.x;
    }
    else
    {
        diffIrr = (fallbackSh * INV_PI) * expCur.x;
    }

    // 9. Translucent back-lit RGB9E5 probe radiance (only when hasTrans && non-zero transTint).
    [branch]
    if (hasTrans & any(transTint > 0.0f))
    {
        float3 transAcc  = 0.0f;
        float  transWSum = 0.0f;
        float3 transFb   = 0.0f;

        [loop]
        for (uint k = 0u; k < 5u; ++k)
        {
            bool isFb = (k == 4u);
            int pid = select(k == 0u, topIdx.x,
                      select(k == 1u, topIdx.y,
                      select(k == 2u, topIdx.z,
                      select(k == 3u, topIdx.w, selectedProbe))));
            float pw = select(k == 0u, topWeight.x,
                       select(k == 1u, topWeight.y,
                       select(k == 2u, topWeight.z,
                       select(k == 3u, topWeight.w, 0.0f))));
            bool active = select(isFb, transWSum == 0.0f, pw > 0.0f);
            if (active)
            {
                float3 rgb = unpack_rgb9e5(asuint(transProbeBuf[min(asuint(pid), BUF_MAX_INDEX)].x));
                if (isFb)
                {
                    transFb = rgb;
                }
                else
                {
                    transAcc  = mad(rgb, pw, transAcc);
                    transWSum += pw;
                }
            }
        }

        float3 transIrr = (transWSum > 0.0f) ? (transAcc / transWSum) : transFb;
        diffIrr = mad(transIrr * transTint, expCur.x, diffIrr);
    }

    // 10. Distant ambient tint and sky fallback.
    const float4 cbMain416  = asfloat(cbMain[26]);
    const float  cbMain464z = asfloat(cbMain[29].z);
    const float  distFade   = lerp(
        saturate(mad(linearZ, cbMain416.x, cbMain416.y)),
        saturate(mad(linearZ, cbMain416.z, cbMain416.w)),
        cbMain464z);

    const float3 ambientTint = asfloat(WaveReadLaneFirst(giBuf.Load3(giBias + 2016u)));
    diffIrr = mad(ambientTint, distFade * foliageMask, diffIrr);

    const float skyWeight = asfloat(WaveReadLaneFirst(giBuf.Load(giBias + 1860u)));
    if (skyWeight > 0.0f)
    {
        const float2 cbMain432  = asfloat(cbMain[27].xy);
        const float  skyExp     = asfloat(WaveReadLaneFirst(giBuf.Load(giBias + 1868u)));
        const float  skyLodMax  = asfloat(cbTile[138].w);
        const float4 skyUVXform = asfloat(cbTile[139]);
        const float3 envSkyTint = asfloat(WaveReadLaneFirst(envBuf.Load3(envBias + 1276u)));

        const float  hTerm     = pow_or_one(saturate(mad(worldPos.z, cbMain432.x, cbMain432.y)), skyExp);
        const float  skyLod    = skyLodMax * saturate(1.0f - hTerm);
        const float2 skyUV     = mad(skyUVXform.zw, worldPos.xy, skyUVXform.xy);
        const float3 skySample = skyMapTex.SampleLevel(s1, skyUV, skyLod).xyz;

        const float4 skyCircle  = asfloat(cbTile[141]);
        const float3 skyAdd     = asfloat(cbTile[180].yzw);
        const float  skyGain    = skyWeight * (distFade * aoFinal);
        const float  nzBias     = 0.100000001f - N.z;
        const float  nzWeight   = mad(saturate(1.0f - nzBias), hTerm, saturate(nzBias));
        const float3 skyContrib = (mad(skySample, skyGain, skyAdd) * envSkyTint) * nzWeight;

        float radialFade = 1.0f;
        if (skyCircle.z != -1.0f)
        {
            float dist2D = length(worldPos.xy - skyCircle.xy);
            float t      = saturate(mad(skyCircle.z, dist2D, -skyCircle.w) / (1.0f - skyCircle.w));
            radialFade   = mad(t * t, mad(-2.0f, t, 3.0f), 9.99999975e-05f);
        }
        diffIrr = mad(skyContrib, radialFade, diffIrr);
    }

    const float3 diffFinal = (diffIrr * hfTint) * expCur.y;
    if (packFlag != 0u)
    {
        outDiffPTex[pix] = asfloat(pack_rgb9e5(diffFinal)).xxxx;
    }
    else
    {
        outDiffUTex[pix] = float4(diffFinal, 0.0f);
    }

    // 11. Store GI roughness/probe-age metadata.
    const uint  probeMetaIdx = min(asuint(selectedProbe), BUF_MAX_INDEX);
    const uint  ageByte      = asuint(probeAgeBuf[probeMetaIdx].y);
    const float agePow       = asfloat(cbMain[8].x);
    const float ageVal       = exp2(agePow * log2(mad(-0.00392156886f, (float)ageByte, 1.0f)));

    const float bentDotN = saturate(1.17647052f * dot(shDir * bentLen, N));
    const uint  metaWord = select(noProbeFound, 128u, 0u) | ((uint)(7.0f * bentDotN) << 4u) | (uint)(15.0f * ageVal);
    outMetaTex[pix] = float4(asfloat(metaWord), 0.0f, 0.0f, 0.0f);

    // 12. Specular octahedral probe atlas lookups (unified [loop]).
    const uint giFlags = giFlagsTex.Load(int3(pix, 0)).y;
    const bool doSpec1 = (giFlags & 4u) != 0u;
    const bool doSpec2 = ((giFlags >> 3u) & 1u) != 0u;

    if (!doSpec1)
    {
        outSpec1Tex[pix] = 0.0f;
    }

    // Every active lane in quarter-rate mode is `(even, even)`, so `outHalfTex` always needs `selProbeRaw`.
    const uint3 selProbeRaw = probeBuf.Load3(raw_off(probeBase, asuint(selectedProbe) * 12u));

    if (doSpec1 | doSpec2)
    {
        const float2 invAtlasSize = asfloat(WaveReadLaneFirst(giBuf.Load2(giBias + 1812u)));
        const float  mipScale     = asfloat(cbMain[16].y);
        const float3 pN           = decode_norm8x3(selProbeRaw.z);

        const float  s        = select(pN.z >= 0.0f, 1.0f, -1.0f);
        const float  invDenom = 1.0f / (pN.z + s);
        const float  a        = pN.y * invDenom;
        const float  b        = pN.x * invDenom;
        const float  ab       = a * pN.x;
        const float3 basisX   = float3(mad(b, s * pN.x, -1.0f), s * ab, s * pN.x);
        const float3 basisY   = float3(ab, mad(a, pN.y, -s), pN.y);
        const float2 tileXY   = float2((float)((asuint(selectedProbe) << 3u) & 2040u), (float)((asuint(selectedProbe) >> 5u) & 134217720u));

        [loop]
        for (uint sp = 0u; sp < 2u; ++sp)
        {
            if (select(sp == 0u, !doSpec1, !doSpec2))
            {
                continue;
            }

            float3 surfN = N;
            float  rSq   = roughSq;
            if (sp == 0u)
            {
                Texture2D<float4> gbufSpecNormTex = ResourceDescriptorHeap[Slot(GBUF_SPEC_NORM)];
                float4 specNR = gbufSpecNormTex.Load(int3(pix, 0));
                surfN = decode_oct24(specNR.xyz);
                rSq   = max(0.00100000005f, specNR.w * specNR.w);
            }

            float3 R  = mad(surfN, -2.0f * dot(viewDir, surfN), viewDir);
            float  lx = dot(R, basisX);
            float  ly = dot(R, basisY);
            float  lz = dot(R, pN);

            float ax   = abs(lx);
            float ay   = abs(ly);
            float t    = min(ax, ay) / (max(ax, ay) + 5.42101086e-20f);
            float poly = mad(t, -0.0251390971f, 0.0419038832f);
            poly = mad(poly, t, 0.08817707f);
            poly = mad(poly, t, -0.247333735f);
            poly = mad(poly, t, 0.00615720171f);
            poly = mad(poly, t, 0.636226535f);
            float phi = select(ax < ay, mad(-poly, t, 0.999995947f), mad(poly, t, 4.06758545e-06f));

            float  r     = sqrt(1.0f - abs(lz));
            float  v     = r * phi;
            float  u     = mad(r, -phi, r);
            float  eu    = asfloat(asuint(select(lz < 0.0f, 1.0f - v, u)) ^ (asuint(lx) & 0x80000000u));
            float  ev    = asfloat(asuint(select(lz < 0.0f, 1.0f - u, v)) ^ (asuint(ly) & 0x80000000u));
            float2 octUV = mad(float2(eu + ev, eu - ev), 0.5f, 0.5f);

            float mipF    = min(2.0f, log2(mad(8.0f, max(0.0f, mad(mipScale, rSq, -0.125f)), 1.0f)));
            float mip0    = min(3.0f, floor(mipF));
            float mip1    = min(3.0f, mip0 + 1.0f);
            float mipFrac = frac(mipF);

            float  res0  = (float)(8u >> ((uint)mip0 & 31u));
            float2 uv0   = mad(8.0f * clamp(octUV * res0, 0.5f, res0 - 0.5f), 1.0f / res0, tileXY) * invAtlasSize;
            float3 s0rgb = probeAtlasTex.SampleLevel(s0, uv0, mip0).xyz;

            float  res1  = (float)(8u >> ((uint)mip1 & 31u));
            float2 uv1   = mad(8.0f * clamp(octUV * res1, 0.5f, res1 - 0.5f), 1.0f / res1, tileXY) * invAtlasSize;
            float3 s1rgb = probeAtlasTex.SampleLevel(s0, uv1, mip1).xyz;

            float3 specRGB = lerp(s0rgb, s1rgb, mipFrac);
            if (sp == 0u)
            {
                float  x       = min(10.0f, 0.0199999996f * linearZ);
                float  exP     = exp2(1.44269502f * x);
                float  exN     = exp2(-1.44269502f * x);
                float  th      = saturate((exP - exN) / (exP + exN));
                float2 specAo  = isSub3 ? asfloat(cbMain[15].xy) : cbMain224.zw;
                float  aoExp   = max(specAo.x, specAo.y * (th * th));
                float  aoScale = pow_or_one(saturate(bentDotN), aoExp);
                outSpec1Tex[pix] = float4(specRGB * aoScale, 0.0f);
            }
            else
            {
                outSpec2Tex[pix] = float4(specRGB, 0.0f);
            }
        }
    }

    // 13. Half-resolution 6-5-5 probe depth-offset output (`(even, even)` pixels only).
    if (((pixX | pixY) & 1u) == 0u)
    {
        const float2 pNdc = float2(
            mad(cam68.z + cam68.z, (float)(selProbeRaw.x & 8191u) + 0.5f, -1.0f),
            mad(-(cam68.w + cam68.w), (float)((selProbeRaw.x >> 13u) & 8191u) + 0.5f, 1.0f));
        const float pRayZ = mad(cam40.x, pNdc.x, mad(cam40.y, pNdc.y, cam40.z));
        const float dz    = mad(-pRayZ, asfloat(selProbeRaw.y), posRel.z);

        const float invRange = asfloat(cbTile[172].w);
        const uint  p16      = asuint(probeColorBuf[probeMetaIdx].x);

        float c0 = saturate((float)(p16 & 63u) * 0.0158730168f);
        float c1 = saturate((float)((p16 >> 6u) & 31u) * 0.0322580636f);
        float c2 = saturate((float)((p16 >> 11u) & 31u) * 0.0322580636f);
        c0 = saturate(mad(invRange, c0, dz) / invRange);

        const uint packed16 = (uint)(63.0f * c0) | ((uint)(31.0f * c1) << 6u) | ((uint)(31.0f * c2) << 11u);
        outHalfTex[pix >> 1u] = asfloat(packed16).xxxx;
    }
}
