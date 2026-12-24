// xiaohu-dxc: -Gis
// da22b2adfd4f76d3, mesh: multi-layer terrain/ground G-buffer mesh shader replacement (SM 6.6).
// Paired with pixel shader d4f7cbbbf181e452.
//
// Written directly from the console NGG mesh program, preserving:
//   - Exact binding interface (user data b0 space0, t252/t253/t3 space1, SM 6.6 resource heap)
//   - Exact 19-element / 16-register vertex output signature (0 primitive outputs) matching d4f7cbbbf181e452
//   - Dynamic SetMeshOutputCounts(vertCount, primCount) instead of fixed (128, 128) + degenerate init
//   - Coalesced vector loads for geom_vb headers, meshlet header/desc, curr/prev 4x3 world matrices,
//     curr/prev 4x4 VP matrices, clip plane, and motion-vector scale
//   - Single open of table-1 meshlet buffer (vs twice in baseline), zero WaveReadLaneFirst ops
//   - Exact quantized 24-24-16 position unpack + axis swizzle, dual-format octahedral TBN decode,
//     UNORM8 / float4 colors, SNORM16 / float2 UVs, 2_10_10_10_UNORM secondary tangent, and legacy-mul semantics
//
// No [noinline]: AMD drivers reject leftover DXIL function calls.

#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[5];
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
ByteAddressBuffer geom_vb     : register(t3, space1);

static const uint MAX_BYTE    = 2147483584u;
static const uint MAX_ELEMENT = 134217727u;

static const uint T1_MESHLETS = 0x0060u;
static const uint T1_MV_SCALE = 0x00a0u;
static const uint T1_WORLD    = 0x00c0u;
static const uint T1_VIEW_CB  = 0x0100u;
static const uint T1_CLIP_CB  = 0x0120u;

// ---- Descriptor & Raw/CBV helpers ----

uint table_entry(uint tableBase, uint byteOff)
{
    return table_lists.Load(((tableBase + byteOff) >> 5u) << 2u);
}

struct RawView
{
    uint slot;
    uint shift;
};

RawView make_raw(uint e)
{
    RawView r;
    bool placed = (e >> 31u) != 0u;
    r.slot = min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT);
    r.shift = placed
        ? ((e << 4u) | ((e >> 26u) & 12u))
        : view_shifts.Load(min(min(e, 2097151u) << 2u, MAX_BYTE));
    return r;
}

uint raw_addr(RawView r, uint off)
{
    uint a = off + r.shift;
    uint b = (a < r.shift) ? off : a;
    return min(b, MAX_BYTE);
}

struct CbvView
{
    uint slot;
    uint base;
};

CbvView make_cbv(uint e)
{
    CbvView c;
    bool placed = (e >> 31u) != 0u;
    c.slot = min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT);
    c.base = placed ? (e << 4u) : 0u;
    return c;
}

uint cbv_addr(CbvView c, uint off)
{
    return min(c.base + off, MAX_BYTE);
}

// ---- Math & Unpacking helpers ----

// Branchless FP v_mul_legacy_f32: returns +0.0f if either operand is zero/subnormal (0 * Inf/NaN = 0).
float lmul(float a, float b)
{
    return select(min(abs(a), abs(b)) < asfloat(0x00800000u), 0.0f, a * b);
}

// Single-sided v_mul_legacy_f32 when `b` is known non-zero normal.
float lmul1(float a, float b)
{
    return select(abs(a) < asfloat(0x00800000u), 0.0f, a * b);
}

// Compute byte address into geom_vb from packed stream descriptor.
// stride <= 60, vtxIdx <= 65535, base <= 0x01fffffc => stride * vtxIdx + base <= 0x023c0000 < MAX_BYTE.
uint stream_addr(uint desc, uint vtxIdx)
{
    uint stride = (desc >> 3u) & 60u;
    uint base   = (desc >> 7u) & 0x01fffffcu;
    return stride * vtxIdx + base;
}

float unorm8_f(uint b)
{
    float f = float(b);
    return select(b == 255u, 1.0f, mad(f, asfloat(0x3b808000u), f * asfloat(0x33808081u)));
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

float snorm16_f(int s)
{
    float f = float(s);
    float v = mad(f, asfloat(0x38000000u), f * asfloat(0x30800100u));
    v = select(s >= 32767, 1.0f, v);
    v = select(s <= -32767, -1.0f, v);
    return v;
}

float2 load_uv(uint desc, uint vtxIdx, float uvScale)
{
    uint addr = stream_addr(desc, vtxIdx);
    if ((desc & 15u) == 2u)
    {
        return asfloat(geom_vb.Load2(addr));
    }
    uint w = geom_vb.Load(addr);
    int lo = int(w << 16u) >> 16;
    int hi = int(w) >> 16;
    float s0 = snorm16_f(lo);
    float s1 = snorm16_f(hi);
    return float2(lmul1(s0, uvScale), lmul1(s1, uvScale));
}

float unorm10_f(uint u)
{
    float f = float(u);
    return select(u == 1023u, 1.0f, mad(f, asfloat(0x3a802000u), f * asfloat(0x30802008u)));
}

float unorm2_f(uint u)
{
    return float(u) * asfloat(0x3eaaaaabu);
}

float3 oct_decode_unit(float u, float v, out float rawZ, out float outInvLen)
{
    float z = (1.0f - abs(u)) - abs(v);
    float t = saturate(-z);
    float x = select(u >= 0.0f, -t, t) + u;
    float y = select(v >= 0.0f, -t, t) + v;
    float lenSq = mad(z, z, mad(x, x, y * y));
    float invLen = rsqrt(lenSq);
    rawZ = z;
    outInvLen = invLen;
    return float3(lmul1(x, invLen), lmul1(y, invLen), lmul1(z, invLen));
}

// ---- Vertex Output Signature (19 elements, 16 registers, exact match to d4f7cbbbf181e452) ----

struct VertOut
{
    precise float4 pos      : SV_Position;     // reg 0  (xyzw)
    float4         clipDist : SV_ClipDistance0;// reg 1  (xyzw)
    float4         col0     : COLOR0;          // reg 2  (xyzw)
    float4         col1     : COLOR1;          // reg 3  (xyzw)
    float4         col2     : COLOR2;          // reg 4  (xyzw)
    float          col3     : COLOR3;          // reg 5  (x)
    float2         uv2      : TEXCOORD1;       // reg 5  (yz)
    float          tc15     : TEXCOORD15;      // reg 5  (w)
    float4         uv01     : TEXCOORD0;       // reg 6  (xyzw)
    float3         worldNrm : TEXCOORD2;       // reg 7  (xyz)
    float          tc16     : TEXCOORD16;      // reg 7  (w)
    float3         worldPos : TEXCOORD3;       // reg 8  (xyz)
    float3         tan1     : TEXCOORD4;       // reg 9  (xyz)
    float3         bitan1   : TEXCOORD5;       // reg 10 (xyz)
    float3         tan2     : TEXCOORD6;       // reg 11 (xyz)
    float3         bitan2   : TEXCOORD7;       // reg 12 (xyz)
    float3         tsView1  : TEXCOORD8;       // reg 13 (xyz)
    float2         tsView2  : TEXCOORD10;      // reg 14 (xy)
    float4         prevClip : TEXCOORD14;      // reg 15 (xyzw)
};

[numthreads(128, 1, 1)]
[outputtopology("triangle")]
void main(
    uint tid : SV_GroupIndex,
    uint gid : SV_GroupID,
    out vertices VertOut verts[128],
    out indices uint3 tris[128])
{
    uint z = XIAOHU_HOST_ZERO(ud[4].y); // USER_ZERO runtime constant (always 0, prevents constant-folding ud index)
    uint t1 = ud[2u + z].y;
    uint c4 = ud[3u + z].y;

    // Open Table 1 meshlet buffer once and read its 2-dword header.
    RawView meshlets = make_raw(table_entry(t1, T1_MESHLETS));
    ByteAddressBuffer meshBuf = ResourceDescriptorHeap[meshlets.slot];
    uint2 meshHdr = meshBuf.Load2(raw_addr(meshlets, 0u));

    uint meshletIdx;
    if ((c4 & 0x10000000u) == 0u)
    {
        uint totalMeshlets = meshHdr.x & 0x1ffffu;
        meshletIdx = (totalMeshlets > gid) ? (gid & 0x1ffffu) : 0u;
    }
    else
    {
        uint indSlot = min(c4 & 0x3ffu, TITLE_LIMIT);
        uint indIdx = min(((c4 >> 6u) & 0x1ffff0u) + gid, MAX_ELEMENT);
        Buffer<float4> indBuf = ResourceDescriptorHeap[indSlot];
        meshletIdx = asuint(indBuf[indIdx].x) & 0xffffu;
    }

    uint2 meshDesc = meshBuf.Load2(raw_addr(meshlets, (meshletIdx << 4u) | 12u));
    uint vertCount = (meshDesc.x & 0x7fu) + 1u;          // Guaranteed in [1, 128]
    uint primCount = ((meshDesc.x >> 7u) & 0x7fu) + 1u;  // Guaranteed in [1, 128]

    SetMeshOutputCounts(vertCount, primCount);

    uint vertDataBase = ((meshHdr.x << 4u) & 0x1ffff0u) | 12u;

    // ---- Primitive export (tid < primCount) ----
    if (tid < primCount)
    {
        uint primIdxBase = ((meshDesc.x << 1u) & 0x10000u) | (meshDesc.y >> 16u);
        uint packedTri = meshBuf.Load(raw_addr(meshlets, vertDataBase + ((primIdxBase + tid) << 2u)));
        uint i0 = packedTri & 0x7fu;
        uint i1 = (packedTri >> 7u) & 0x7fu;
        uint i2 = (packedTri >> 14u) & 0x7fu;
        bool oob = (i0 >= vertCount) || (i1 >= vertCount) || (i2 >= vertCount);
        tris[tid] = oob ? uint3(0u, 0u, 0u) : uint3(i0, i1, i2);
    }

    // ---- Vertex transform & export (tid < vertCount) ----
    if (tid < vertCount)
    {
        uint vIdxBase = ((meshDesc.x << 2u) & 0x10000u) | (meshDesc.y & 0xffffu);
        uint vIdxByteOff = vertDataBase + (meshHdr.y << 2u) + (vIdxBase << 1u) + (tid << 1u);
        uint vIdxWord = meshBuf.Load(raw_addr(meshlets, vIdxByteOff & 0x7ffffffcu));
        uint vtxIdx = ((vIdxByteOff & 2u) != 0u) ? (vIdxWord >> 16u) : (vIdxWord & 0xffffu);

        // Coalesced geom_vb stream header loads (5 loads instead of 17 scalar loads)
        uint4 hdr0 = geom_vb.Load4(0u);
        uint  uv1Desc = geom_vb.Load(16u);
        uint4 hdr2 = geom_vb.Load4(44u);
        uint4 biasAxisRaw = geom_vb.Load4(96u);
        float4 scaleUv = asfloat(geom_vb.Load4(112u));
        float3 posBias = asfloat(biasAxisRaw.xyz);
        uint   axisSwizzle = biasAxisRaw.w;
        float3 posScale = scaleUv.xyz;
        float  uvScale = scaleUv.w;

        // Quantized 24-24-16 position unpack
        uint2 posRaw = geom_vb.Load2(stream_addr(hdr0.x, vtxIdx));
        float px = mad(float(posRaw.x >> 8u), posScale.x, posBias.x);
        float py = mad(float((posRaw.x & 0xffu) | ((posRaw.y << 8u) & 0x00ffff00u)), posScale.y, posBias.y);
        float pz = mad(float(posRaw.y >> 16u), posScale.z, posBias.z);

        // Axis swizzle: 0 -> (pz, py, px), 1 -> (py, pz, px), else -> (px, py, pz)
        // Stored as (l0, l1, l2) matching matrix rows (row0, row1, row2)
        bool sw0 = (axisSwizzle == 0u);
        bool sw1 = (axisSwizzle == 1u);
        float l0 = select(sw0, pz, select(sw1, py, px));
        float l1 = select(sw0, py, select(sw1, pz, py));
        float l2 = select(sw0, px, select(sw1, px, pz));

        // Packed TBN decode (2 formats based on sign bit)
        uint tbnWord = geom_vb.Load(stream_addr(hdr0.z, vtxIdx));
        float3 localNrm;
        float3 localTan1;
        if (int(tbnWord) < 0)
        {
            // Octahedral 10-bit normal + 10-bit tangent angle
            float ou = mad(asfloat(0x3b002008u), float(tbnWord & 0x3ffu), -1.0f);
            float ov = mad(asfloat(0x3b002008u), float((tbnWord >> 10u) & 0x3ffu), -1.0f);
            float rawZ, invLen;
            localNrm = oct_decode_unit(ou, ov, rawZ, invLen);

            float angle = mad(float((tbnWord >> 20u) & 0x3ffu), asfloat(0x3bc9422cu), asfloat(0xc0490fdbu));
            float inv2pi = asfloat(0x3e22f983u);
            float cyc = mad(angle, inv2pi, -trunc(inv2pi * angle));
            float red = select(cyc == 0.0f, cyc, cyc - round(cyc));
            float rad = red * asfloat(0x40c90fdbu);
            float sinA = select(abs(red) == 0.5f, 0.0f, sin(rad));
            float cosA = select(abs(red) == 0.25f, 0.0f, cos(rad));

            float sgn = select(localNrm.z >= 0.0f, 1.0f, -1.0f);
            float invDen = 1.0f / mad(invLen, rawZ, sgn);
            float snx = lmul(sgn, localNrm.x);
            float nyInv = lmul(localNrm.y, invDen);
            float nxInv = lmul(invDen, localNrm.x);
            float b1y = mad(nyInv, localNrm.y, -sgn);
            float bxy = lmul(nyInv, localNrm.x);
            float b2x = mad(nxInv, snx, -1.0f);
            float sbxy = lmul(sgn, bxy);

            // localTan1 = (v39, v38, v37)
            localTan1.x = mad(b2x, cosA, -lmul1(sinA, bxy));
            localTan1.y = mad(sbxy, cosA, -lmul1(sinA, b1y));
            localTan1.z = mad(snx, cosA, -lmul1(sinA, localNrm.y));
        }
        else
        {
            // Octahedral 8-bit normal + 7-bit tangent
            float nu = mad(asfloat(0x3c008081u), float(tbnWord & 0xffu), -1.0f);
            float nv = mad(asfloat(0x3c008081u), float((tbnWord >> 8u) & 0xffu), -1.0f);
            float tu = mad(asfloat(0x3c810204u), float((tbnWord >> 16u) & 0x7fu), -1.0f);
            float tv = mad(asfloat(0x3c810204u), float((tbnWord >> 23u) & 0x7fu), -1.0f);
            float rz0, il0, rz1, il1;
            localNrm = oct_decode_unit(nu, nv, rz0, il0);
            localTan1 = oct_decode_unit(tu, tv, rz1, il1);
        }
        float tbnSign = select((tbnWord & 0x40000000u) != 0u, -1.0f, 1.0f);

        // Vertex colors (COLOR0: UNORM8 or float4; COLOR1 & COLOR2: UNORM8)
        uint col0Addr = stream_addr(hdr0.y, vtxIdx);
        float4 col0;
        if ((hdr0.y & 15u) == 6u)
        {
            col0 = unpack_unorm8x4(geom_vb.Load(col0Addr));
        }
        else
        {
            col0 = asfloat(geom_vb.Load4(col0Addr));
        }
        float4 col1 = unpack_unorm8x4(geom_vb.Load(stream_addr(hdr2.y, vtxIdx)));
        uint col2Word = geom_vb.Load(stream_addr(hdr2.z, vtxIdx));
        float col2x = unorm8_f(col2Word & 0xffu);
        float col2y = unorm8_f((col2Word >> 8u) & 0xffu);
        float col2w = unorm8_f(col2Word >> 24u);

        // Split col2Word byte 2 into two 4-bit nibbles (hi -> COLOR3.x, lo -> COLOR2.z)
        // Exact equivalent of round(255 * unorm8(b)) / 16 floor/mod for all 256 byte values.
        uint c2zByte = (col2Word >> 16u) & 0xffu;
        float inv15 = asfloat(0x3d888889u);
        float4 col2 = float4(col2x, col2y, inv15 * float(c2zByte & 0xfu), col2w);
        float  col3 = inv15 * float(c2zByte >> 4u);

        // 3 UV sets (float2 or scaled SNORM16x2)
        float2 uv0 = load_uv(hdr0.w, vtxIdx, uvScale);
        float2 uv1 = load_uv(uv1Desc, vtxIdx, uvScale);
        float2 uv2 = load_uv(hdr2.w, vtxIdx, uvScale);

        // Secondary tangent (2_10_10_10_UNORM -> [-1, 1])
        uint tan2Raw = geom_vb.Load(stream_addr(hdr2.x, vtxIdx));
        float t2x = mad(unorm10_f(tan2Raw & 0x3ffu), 2.0f, -1.0f);
        float t2y = mad(unorm10_f((tan2Raw >> 10u) & 0x3ffu), 2.0f, -1.0f);
        float t2z = mad(unorm10_f((tan2Raw >> 20u) & 0x3ffu), 2.0f, -1.0f);
        float t2Sign = mad(unorm2_f(tan2Raw >> 30u), 2.0f, -1.0f);

        // Table 1 transforms & constants (coalesced vector loads)
        RawView mvView = make_raw(table_entry(t1, T1_MV_SCALE));
        ByteAddressBuffer mvBuf = ResourceDescriptorHeap[mvView.slot];
        float2 mvScale = asfloat(mvBuf.Load2(raw_addr(mvView, 68u)));

        RawView worldView = make_raw(table_entry(t1, T1_WORLD));
        ByteAddressBuffer worldBuf = ResourceDescriptorHeap[worldView.slot];
        float3 wRow0 = asfloat(worldBuf.Load3(raw_addr(worldView, 0u)));
        float3 wRow1 = asfloat(worldBuf.Load3(raw_addr(worldView, 16u)));
        float3 wRow2 = asfloat(worldBuf.Load3(raw_addr(worldView, 32u)));
        float3 wRow3 = asfloat(worldBuf.Load3(raw_addr(worldView, 48u)));
        float3 pRow0 = asfloat(worldBuf.Load3(raw_addr(worldView, 64u)));
        float3 pRow1 = asfloat(worldBuf.Load3(raw_addr(worldView, 80u)));
        float3 pRow2 = asfloat(worldBuf.Load3(raw_addr(worldView, 96u)));
        float3 pRow3 = asfloat(worldBuf.Load3(raw_addr(worldView, 112u)));

        CbvView viewCb = make_cbv(table_entry(t1, T1_VIEW_CB));
        ByteAddressBuffer viewBuf = ResourceDescriptorHeap[viewCb.slot];
        float4 vp0  = asfloat(viewBuf.Load4(cbv_addr(viewCb, 352u)));
        float4 vp1  = asfloat(viewBuf.Load4(cbv_addr(viewCb, 368u)));
        float4 vp2  = asfloat(viewBuf.Load4(cbv_addr(viewCb, 384u)));
        float4 vp3  = asfloat(viewBuf.Load4(cbv_addr(viewCb, 400u)));
        float4 pvp0 = asfloat(viewBuf.Load4(cbv_addr(viewCb, 416u)));
        float4 pvp1 = asfloat(viewBuf.Load4(cbv_addr(viewCb, 432u)));
        float4 pvp2 = asfloat(viewBuf.Load4(cbv_addr(viewCb, 448u)));
        float4 pvp3 = asfloat(viewBuf.Load4(cbv_addr(viewCb, 464u)));

        CbvView clipCb = make_cbv(table_entry(t1, T1_CLIP_CB));
        ByteAddressBuffer clipBuf = ResourceDescriptorHeap[clipCb.slot];
        float4 clipPlane = asfloat(clipBuf.Load4(cbv_addr(clipCb, 0u)));

        // Current & previous world positions
        float wx = wRow3.x + mad(wRow2.x, l2, mad(wRow1.x, l1, lmul(wRow0.x, l0)));
        float wy = wRow3.y + mad(wRow2.y, l2, mad(wRow1.y, l1, lmul(wRow0.y, l0)));
        float wz = wRow3.z + mad(wRow2.z, l2, mad(wRow1.z, l1, lmul(wRow0.z, l0)));

        float pwx = mad(pRow2.x, l2, mad(pRow1.x, l1, mad(pRow0.x, l0, pRow3.x)));
        float pwy = mad(pRow2.y, l2, mad(pRow1.y, l1, mad(pRow0.y, l0, pRow3.y)));
        float pwz = mad(pRow2.z, l2, mad(pRow1.z, l1, mad(pRow0.z, l0, pRow3.z)));

        // Current clip position (SV_Position) & clip distance (SV_ClipDistance0.x)
        precise float4 clipPos;
        clipPos.x = vp3.x + mad(vp2.x, wz, mad(vp1.x, wy, lmul(vp0.x, wx)));
        clipPos.y = vp3.y + mad(vp2.y, wz, mad(vp1.y, wy, lmul(vp0.y, wx)));
        clipPos.z = vp3.z + mad(vp2.z, wz, mad(vp1.z, wy, lmul(vp0.z, wx)));
        clipPos.w = vp3.w + mad(vp2.w, wz, mad(vp1.w, wy, lmul(vp0.w, wx)));

        float clip0 = mad(clipPlane.z, clipPos.z,
                      mad(clipPlane.w, clipPos.w,
                      mad(clipPlane.x, clipPos.x, lmul(clipPlane.y, clipPos.y))));

        // Previous clip position & motion-vector pre-scale (TEXCOORD14)
        float pcx = mad(pvp2.x, pwz, mad(pvp1.x, pwy, lmul(pvp0.x, pwx))) + pvp3.x;
        float pcy = pvp3.y + mad(pvp2.y, pwz, mad(pvp1.y, pwy, lmul(pvp0.y, pwx)));
        float pcz = pvp3.z + mad(pvp2.z, pwz, mad(pvp1.z, pwy, lmul(pvp0.z, pwx)));
        float pcw = pvp3.w + mad(pvp2.w, pwz, mad(pvp1.w, pwy, lmul(pvp0.w, pwx)));
        float4 prevClip = float4(
            lmul(mvScale.x, pcx * 0.5f),
            lmul(mvScale.y, -0.5f * pcy),
            pcz,
            pcw
        );

        // World-space primary TBN frame
        float3 worldNrm = float3(
            mad(wRow2.x, localNrm.z, mad(wRow1.x, localNrm.y, lmul(wRow0.x, localNrm.x))),
            mad(wRow2.y, localNrm.z, mad(wRow1.y, localNrm.y, lmul(wRow0.y, localNrm.x))),
            mad(wRow2.z, localNrm.z, mad(wRow1.z, localNrm.y, lmul(wRow0.z, localNrm.x)))
        );
        float3 worldTan1 = float3(
            mad(wRow2.x, localTan1.z, mad(wRow1.x, localTan1.y, lmul(wRow0.x, localTan1.x))),
            mad(wRow2.y, localTan1.z, mad(wRow1.y, localTan1.y, lmul(wRow0.y, localTan1.x))),
            mad(wRow2.z, localTan1.z, mad(wRow1.z, localTan1.y, lmul(wRow0.z, localTan1.x)))
        );
        float3 worldBitan1 = float3(
            lmul(mad(worldTan1.y, worldNrm.z, -lmul(worldTan1.z, worldNrm.y)), tbnSign),
            lmul(mad(worldTan1.z, worldNrm.x, -lmul(worldTan1.x, worldNrm.z)), tbnSign),
            lmul(mad(worldTan1.x, worldNrm.y, -lmul(worldTan1.y, worldNrm.x)), tbnSign)
        );

        // World-space secondary tangent/bitangent frame
        float3 worldTan2 = float3(
            mad(wRow2.x, t2z, mad(wRow1.x, t2y, lmul1(t2x, wRow0.x))),
            mad(wRow2.y, t2z, mad(wRow1.y, t2y, lmul1(t2x, wRow0.y))),
            mad(wRow2.z, t2z, mad(wRow1.z, t2y, lmul1(t2x, wRow0.z)))
        );
        float3 worldBitan2 = float3(
            lmul1(t2Sign, mad(worldTan2.y, worldNrm.z, -lmul(worldTan2.z, worldNrm.y))),
            lmul1(t2Sign, mad(worldTan2.z, worldNrm.x, -lmul(worldTan2.x, worldNrm.z))),
            lmul1(t2Sign, mad(worldTan2.x, worldNrm.y, -lmul(worldTan2.y, worldNrm.x)))
        );

        // Distance fade & normalized view-length metrics (TEXCOORD15.w, TEXCOORD16.w)
        float distSq = mad(wz, wz, mad(wy, wy, wx * wx));
        float invDist = rsqrt(distSq);
        float distMinus3 = -3.0f + sqrt(distSq);
        float dFactor = saturate(inv15 * distMinus3);
        float fade0 = saturate(((-distMinus3) * inv15) + 1.0f);
        float tc15 = fade0 * (1.0f - col2x);

        float vdx = lmul(wx, invDist);
        float vdy = lmul(wy, invDist);
        float vdz = lmul(wz, invDist);
        float vdLenSq = mad(vdz, vdz, mad(vdx, vdx, vdy * vdy));
        float tc16 = mad(asfloat(0x3e4ccccdu), abs(vdLenSq), asfloat(0x3f4ccccdu) * dFactor);

        // Tangent-space view/world-pos projections (TEXCOORD8, TEXCOORD10)
        float3 tsView1 = float3(
            mad(worldTan1.z, wz, mad(worldTan1.x, wx, lmul(worldTan1.y, wy))),
            mad(worldBitan1.z, wz, mad(worldBitan1.x, wx, lmul(worldBitan1.y, wy))),
            mad(worldNrm.z, wz, mad(worldNrm.x, wx, lmul(worldNrm.y, wy)))
        );
        float2 tsView2 = float2(
            mad(worldTan2.z, wz, mad(worldTan2.x, wx, lmul(worldTan2.y, wy))),
            mad(worldBitan2.z, wz, mad(worldBitan2.x, wx, lmul(worldBitan2.y, wy)))
        );

        VertOut v;
        v.pos      = clipPos;
        v.clipDist = float4(clip0, 0.0f, 0.0f, 0.0f);
        v.col0     = col0;
        v.col1     = col1;
        v.col2     = col2;
        v.col3     = col3;
        v.uv2      = uv2;
        v.tc15     = tc15;
        v.uv01     = float4(uv0, uv1);
        v.worldNrm = worldNrm;
        v.tc16     = tc16;
        v.worldPos = float3(wx, wy, wz);
        v.tan1     = worldTan1;
        v.bitan1   = worldBitan1;
        v.tan2     = worldTan2;
        v.bitan2   = worldBitan2;
        v.tsView1  = tsView1;
        v.tsView2  = tsView2;
        v.prevClip = prevClip;
        verts[tid] = v;
    }
}
