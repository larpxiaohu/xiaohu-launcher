// Shared native SM 6.6 mesh shader replacement for world/vehicle G-buffer geometry:
//   - fd08d25a8c755b78.mesh.hlsl (WORLD_SKINNED 0, rigid / 1-bone per vertex)
//   - 18bbb989c875c8fb.mesh.hlsl (WORLD_SKINNED 1, 4-bone skinned per vertex)
//
// Paired with world/vehicle deferred G-buffer pixel shader 2af15279e972b948.
//
// Exact interface match to translation:
//   - cb0 space0: uint4 ud[5] (20 dwords; ud[2+z].x/y/z = tables 0/1/2,
//     ud[3+z].y = root constant 0, ud[4].y = Other(266) USER_ZERO)
//   - t252 space1: view table slot lists (SLOT_TABLES)
//   - t253 space1: per-slot raw buffer view shifts (SLOT_SHIFTS)
//   - t3   space1: root geometry vertex buffer (geom_vb)
//   - SM 6.6 ResourceDescriptorHeap (indirect meshlet TypedBuffer<float4> + raw/CBV views)
//   - Vertex output signature matching all paired world/vehicle G-buffer pixel shaders
//     (2af15279e972b948 replacement/translated, 11f05e25425baf60, and sibling variants):
//     exact component masks (xyz on TEXCOORD3/4/13/7/8) with five dummy .w pad scalars
//     (TEXCOORD23..27) so DXC keeps TEXCOORD22 at reg 13.w without widening masks to xyzw;
//     15 output vectors, 0 primitive outputs, NumThreads=(128,1,1), MaxVertexCount=128,
//     MaxPrimitiveCount=128, triangle topology.
//
// Key optimizations vs generic translation:
//   - Dynamic SetMeshOutputCounts(numVerts, numPrims) early (eliminates fixed (128,128)
//     allocation, 128 degenerate primitive writes, and dead invalid-count checks; 0 barriers).
//   - Eliminates all 10 WaveReadLaneFirst ops (including 6x duplicated UV-transform table
//     loads collapsed into 1 branch + 2 Load3s).
//   - Coalesces scalar dword loads into Load2/Load3/Load4 across table_lists (t252),
//     geom_vb headers, 3x4 bone matrices, 4x4 world/prev-world/VP/prev-VP matrices,
//     and meshlet headers.
//   - Deduplicates repeated table_lists/view_shifts/createHandleFromHeap lookups
//     (t1[0xa0] 2->1, t1[0x60] 2->1, t0[0x600] 6->1) and eliminates the duplicate
//     damage-flag load from t1[0x60].
//   - Branchless select() for format unpacks, descriptor shifts, swizzles, and atan2;
//     single-op UMax shift-wrap guards; provably-redundant UMin clamps removed.
//   - Replaces 42x 25-instruction software f32->f16 pack + 42x legacyF16ToF32 unpack
//     chains with direct float32 math + exact NaN/Inf/+-65504 half-range sanitization.
//   - Replaces integer-pipe 0x7f800000 legacy_mul chains with branchless FP-pipe lmul1/lmul2.
//   - In WORLD_SKINNED 1, fuses current/previous bone-weight branches and skips sparse
//     bone-index remapping for zero-weight bones.
//
// No [noinline]: AMD drivers reject leftover DXIL function calls.

#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#include "list_words.hlsli"

// Both of the other builds at once (`short-pair/`).
#ifdef XIAOHU_SHORT_PAIR
#define XIAOHU_SHORT_CHAIN
#define XIAOHU_PAIR_HALVES
#endif

XIAOHU_USER_DATA(ud, 5)

XIAOHU_TABLE_LISTS(table_lists)
ByteAddressBuffer view_shifts : register(t253, space1);
ByteAddressBuffer geom_vb     : register(t3, space1);

static const uint MAX_BYTE    = 2147483584u;
static const uint MAX_ELEMENT = 134217727u;

// ---- Exact IEEE-754 FP-pipe Helpers ----

// Exact RDNA v_mul_legacy_f32 (0/denorm * Inf/NaN = +0.0f) on FP pipe.
float lmul2(float a, float b)
{
    return select(min(abs(a), abs(b)) < asfloat(0x00800000u), 0.0f, a * b);
}

// One-sided exact legacy multiply when the second factor is proven finite.
float lmul1(float guarded, float finite_other)
{
    return select(abs(guarded) < asfloat(0x00800000u), 0.0f, guarded * finite_other);
}

// Exact IEEE-754 f32 -> f16 -> f32 round-to-nearest-even with overflow >= 65520.0f to +-Inf.
// Matches the original translation's 20-op software v_cvt_f16_f32 + LegacyF16ToF32 bit-for-bit.
// Requires -Gis so (ax + magic) - magic is never algebraically cancelled.
float round_f16(float x)
{
    uint ux = asuint(x);
    uint ax = ux & 0x7fffffffu;
    uint s  = ux & 0x80000000u;
    uint e  = max(ax >> 23u, 113u);
    float magic = asfloat((e << 23u) + 0x06800000u);
    float r = (asfloat(ax) + magic) - magic;
    uint ur = select(ax >= 0x477ff000u, select(ax > 0x7f800000u, ux, 0x7f800000u), asuint(r));
    return asfloat(ur | s);
}

float3 round_f16_3(float3 v)
{
    return float3(round_f16(v.x), round_f16(v.y), round_f16(v.z));
}

float4 round_f16_4(float4 v)
{
    return float4(round_f16(v.x), round_f16(v.y), round_f16(v.z), round_f16(v.w));
}

// ---- Descriptor / Raw / CBV Helpers ----

struct RawView
{
    uint slot;
    uint shift;
};

struct CbvView
{
    uint slot;
    uint base;
};

// ((tableBase + byteOff) >> 5) << 2 <= 0x1ffffffc < MAX_BYTE (no UMin needed).
uint table_entry(uint tableBase, uint byteOff)
{
    return table_lists.Load(((tableBase + byteOff) >> 5u) << 2u);
}

// min(slot, 2097151u) << 2 <= 8388604 < MAX_BYTE (no UMin needed).
RawView make_raw(uint e)
{
    RawView r;
    bool placed = (e >> 31u) != 0u;
    r.slot = min(select(placed, HEAP_VIEW_SLOT, e), NULL_SLOT);
    uint tableShift = view_shifts.Load(min(select(placed, 0u, e), 2097151u) << 2u);
    uint placedShift = (e << 4u) | ((e >> 26u) & 12u);
    r.shift = select(placed, placedShift, tableShift);
    return r;
}

CbvView make_cbv(uint e)
{
    CbvView c;
    bool placed = (e >> 31u) != 0u;
    c.slot = min(select(placed, HEAP_VIEW_SLOT, e), NULL_SLOT);
    c.base = select(placed, e << 4u, 0u);
    return c;
}

// Single-op UMax(off + shift, off) is bit-identical to (off + shift < shift ? off : off + shift).
uint raw_addr(RawView r, uint off)
{
    return min(max(off + r.shift, off), MAX_BYTE);
}

uint cbv_addr(CbvView c, uint off)
{
    return min(max(off + c.base, off), MAX_BYTE);
}

uint raw_u1(RawView r, uint off)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[r.slot];
    return b.Load(raw_addr(r, off));
}

uint2 raw_u2(RawView r, uint off)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[r.slot];
    return b.Load2(raw_addr(r, off));
}

float3 raw_f3(RawView r, uint off)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[r.slot];
    return asfloat(b.Load3(raw_addr(r, off)));
}

float4 raw_f4(RawView r, uint off)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[r.slot];
    return asfloat(b.Load4(raw_addr(r, off)));
}

float4 cbv_f4(CbvView c, uint off)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[c.slot];
    return asfloat(b.Load4(cbv_addr(c, off)));
}

// ---- Exact Format Unpacking Helpers (100% branchless via select) ----

// stride <= 60, vertIdx <= 65535, base <= 0x01fffffc -> result <= 37,486,528 < MAX_BYTE.
uint stream_offset(uint desc, uint vertIdx)
{
    uint stride = (desc >> 3u) & 60u;
    uint base   = (desc >> 7u) & 0x01fffffcu;
    return stride * vertIdx + base;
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
    float f = float(s);
    float v = mad(f, asfloat(0x38000000u), f * asfloat(0x30800100u));
    v = select(s >= 32767, 1.0f, v);
    return select(s <= -32767, -1.0f, v);
}

float2 load_uv(uint desc, uint vertIdx, float uvScale)
{
    uint off = stream_offset(desc, vertIdx);
    if ((desc & 15u) == 2u)
    {
        return asfloat(geom_vb.Load2(off));
    }
    uint w = geom_vb.Load(off);
    int lo = int(w << 16u) >> 16;
    int hi = int(w) >> 16;
    return float2(
        lmul1(snorm16_f(lo), uvScale),
        lmul1(snorm16_f(hi), uvScale)
    );
}

float unorm10_f(uint u)
{
    float f = float(u);
    return select(u == 1023u, 1.0f, mad(f, asfloat(0x3a802000u), f * asfloat(0x30802008u)));
}

float4 unpack_2_10_10_10_unorm(uint w)
{
    uint b3 = w >> 30u;
    return float4(
        unorm10_f(w & 0x3ffu),
        unorm10_f((w >> 10u) & 0x3ffu),
        unorm10_f((w >> 20u) & 0x3ffu),
        select(b3 == 3u, 1.0f, float(b3) * (1.0f / 3.0f))
    );
}

// ---- Exact Dual-Format Octahedral TBN Decode ----

float3 oct_decode_unit_unfused(float u, float v, out float rawZ, out float outInvLen)
{
    float z = (1.0f - abs(u)) - abs(v);
    float t = saturate(-z);
    float x = u + select(u >= 0.0f, -t, t);
    float y = v + select(v >= 0.0f, -t, t);
    float invLen = rsqrt((z * z) + ((x * x) + (y * y)));
    rawZ = z;
    outInvLen = invLen;
    return float3(x * invLen, y * invLen, z * invLen);
}

float3 oct_decode_unit_mad(float u, float v)
{
    float z = (1.0f - abs(u)) - abs(v);
    float t = saturate(-z);
    float x = select(u >= 0.0f, -t, t) + u;
    float y = select(v >= 0.0f, -t, t) + v;
    float invLen = rsqrt(mad(z, z, mad(x, x, y * y)));
    return float3(lmul1(x, invLen), lmul1(y, invLen), lmul1(z, invLen));
}

void decode_tbn(uint packedNT, out float3 N, out float3 T, out float bitanSign)
{
    if (int(packedNT) < 0)
    {
        float u = ((float(packedNT & 0x3ffu) * asfloat(0x3a802008u)) * 2.0f) + -1.0f;
        float v = ((float((packedNT >> 10u) & 0x3ffu) * asfloat(0x3a802008u)) * 2.0f) + -1.0f;
        float angle = mad(float((packedNT >> 20u) & 0x3ffu), asfloat(0x3bc9422cu), asfloat(0xc0490fdbu));
        float rawZ, invLen;
        N = oct_decode_unit_unfused(u, v, rawZ, invLen);

        float s = select(N.z >= 0.0f, 1.0f, -1.0f);
        float a = 1.0f / mad(rawZ, invLen, s);
        float nyInv = lmul2(N.y, a);
        float nxInv = lmul2(a, N.x);
        float b = lmul2(nyInv, N.x);
        float sx = lmul2(s, N.x);
        float t1x = mad(nxInv, sx, -1.0f);
        float t1y = lmul2(s, b);
        float t2y = mad(nyInv, N.y, -s);

        float inv2pi = asfloat(0x3e22f983u);
        float cyc = mad(angle, inv2pi, -trunc(inv2pi * angle));
        float red = select(cyc == 0.0f, cyc, cyc - round(cyc));
        float rad = red * asfloat(0x40c90fdbu);
        float sinA = select(abs(red) == 0.5f, 0.0f, sin(rad));
        float cosA = select(abs(red) == 0.25f, 0.0f, cos(rad));
        T = float3(
            mad(t1x, cosA, -lmul1(sinA, b)),
            mad(t1y, cosA, -lmul1(sinA, t2y)),
            mad(sx,  cosA, -lmul1(sinA, N.y))
        );
    }
    else
    {
        float nu = ((float(packedNT & 0xffu) * asfloat(0x3b808081u)) * 2.0f) + -1.0f;
        float nv = ((float((packedNT >> 8u) & 0xffu) * asfloat(0x3b808081u)) * 2.0f) + -1.0f;
        float rawZ, invLen;
        N = oct_decode_unit_unfused(nu, nv, rawZ, invLen);

        float tu = mad(asfloat(0x3c810204u), float((packedNT >> 16u) & 0x7fu), -1.0f);
        float tv = mad(asfloat(0x3c810204u), float((packedNT >> 23u) & 0x7fu), -1.0f);
        T = oct_decode_unit_mad(tu, tv);
    }
    bitanSign = select(((packedNT >> 30u) & 1u) == 1u, -1.0f, 1.0f);
}

// ---- Sparse Bone Palette Bitmap Remap ----

uint remap_bone(uint rawBone, uint boneBias, uint remapBase, uint remapShift, ByteAddressBuffer remapHeapBuf)
{
    uint b = rawBone + boneBias;
    uint wordOff = remapBase + ((b >> 2u) & 0x3fcu);
    uint mask = 1u << (b & 15u);
    uint hiBits = b & 0xfffff000u;
    uint entry = remapHeapBuf.Load(min(max(wordOff + remapShift, wordOff), MAX_BYTE));
    uint loWord = entry & 0xffffu;
    uint idx = (entry >> 16u) + countbits(loWord & (mask - 1u)) + 1u;
    return select((loWord & mask) != 0u, hiBits | idx, hiBits);
}

// ---- Exact Anisotropy atan2(y, x) / pi (100% branchless) ----

float atan2_div_pi(float y, float x)
{
    float q = lmul2(y, rcp(x));
    float aq = abs(q);
    bool gt1 = !(aq <= 1.0f);
    float z = select(gt1, rcp(aq), aq);
    float z2 = z * z;
    float p = mad(z2, asfloat(0x3caaae5fu), asfloat(0xbdae5a36u));
    p = mad(p, z2, asfloat(0x3e3876e2u));
    p = mad(p, z2, asfloat(0xbea91d04u));
    p = mad(p, z2, asfloat(0x3f7ff738u));
    float a = select(gt1, mad(-z, p, asfloat(0x3fc90fdbu)), z * p);
    a = select(!(0.0f <= q), -a, a);
    a = select((x < 0.0f) & (y >= 0.0f), a + asfloat(0x40490fdbu), a);
    a = select((x < 0.0f) & (y < 0.0f),  a + asfloat(0xc0490fdbu), a);
    float ang = a * asfloat(0x3ea2f983u);
    ang = select((x == 0.0f) & (y < 0.0f),  -0.5f, ang);
    ang = select((x == 0.0f) & (y >= 0.0f),  0.5f, ang);
    return ang;
}

// ---- Vertex Output Signature (23 elements, 15 vectors, regs 0..14) ----
// Matches pixel shaders 2af15279e972b948 (replacement & translated), 11f05e25425baf60,
// and all sibling world G-buffer pixel shaders register-for-register and mask-for-mask.
// D3D12 requires exact hardware register component mask equality between MS and PS
// (id=662 rejects MS xyzw vs PS xyz). Declaring five unused scalar pad semantics
// (TEXCOORD23..27) in the free .w lanes of regs 6, 7, 8, 11, 12 keeps TEXCOORD3/4/13/7/8
// at exact xyz masks while preventing DXC from backfilling TEXCOORD22 out of reg 13.w.

// COLOR0 leaves this program rounded to halves either way, so nothing is lost by sending it as halves.
#ifdef XIAOHU_PAIR_HALVES
uint2 colour_out(float4 rounded)
{
    uint4 h = f32tof16(rounded);
    return h.xy | (h.zw << 16u);
}
#else
#define colour_out(rounded) (rounded)
#endif

struct VertexOut
{
    precise float4 pos        : SV_Position; // reg 0.xyzw
#ifdef XIAOHU_PAIR_HALVES
    nointerpolation uint2 col0 : COLOR0;     // four halves in two numbers, mixed by the pixel program
#else
    float4 col0               : COLOR0;      // reg 1.xyzw
#endif
    float4 col1               : COLOR1;      // reg 2.xyzw
    nointerpolation uint col3 : COLOR3;      // reg 3.x
    nointerpolation uint tc20 : TEXCOORD20;  // reg 3.y
#ifdef XIAOHU_PAIR_HALVES
    nointerpolation uint pad3 : TEXCOORD28;  // reg 3.x: the pixel program's SV_IsFrontFace has that row (COLOR3 and TEXCOORD20 are in row 1 here)
#endif
    float4 tc0                : TEXCOORD0;   // reg 4.xyzw
    float2 tc1                : TEXCOORD1;   // reg 5.xy
    float2 tc2                : TEXCOORD2;   // reg 5.zw
    float3 tc3                : TEXCOORD3;   // reg 6.xyz (exact xyz mask)
    float  pad6               : TEXCOORD23;  // reg 6.w (unused pad; pins TEXCOORD22 to 13.w)
    float3 tc4                : TEXCOORD4;   // reg 7.xyz (exact xyz mask)
    float  pad7               : TEXCOORD24;  // reg 7.w (unused pad)
    float3 tc13               : TEXCOORD13;  // reg 8.xyz (exact xyz mask)
    float  pad8               : TEXCOORD25;  // reg 8.w (unused pad)
    float4 tc5                : TEXCOORD5;   // reg 9.xyzw
    float4 tc6                : TEXCOORD6;   // reg 10.xyzw
    float3 tc7                : TEXCOORD7;   // reg 11.xyz (exact xyz mask)
    float  pad11              : TEXCOORD26;  // reg 11.w (unused pad)
    float3 tc8                : TEXCOORD8;   // reg 12.xyz (exact xyz mask)
    float  pad12              : TEXCOORD27;  // reg 12.w (unused pad)
    float3 tc10               : TEXCOORD10;  // reg 13.xyz
    float  tc22               : TEXCOORD22;  // reg 13.w (constant 0.0f)
    float4 tc19               : TEXCOORD19;  // reg 14.xyzw
};

#ifdef XIAOHU_SHORT_CHAIN
#include "world_mesh_short.hlsli"
#else
[numthreads(128, 1, 1)]
[outputtopology("triangle")]
void main(
    uint tid : SV_GroupIndex,
    uint3 groupId : SV_GroupID,
    out vertices VertexOut verts[128],
    out indices uint3 tris[128])
{
    uint z   = XIAOHU_HOST_ZERO(ud[4].y);
    uint4 u2 = ud[2u + z];
    uint t0  = u2.x;
    uint t1  = u2.y;
    uint t2  = u2.z;
    uint rc0 = ud[3u + z].y;
    uint gid = groupId.x;

    // 1. Load meshlet buffer view once and resolve meshlet index.
    RawView meshletsBuf = make_raw(table_entry(t1, 0x00a0u));
    uint2 meshHdr = raw_u2(meshletsBuf, 0u);

    uint meshletIdx;
    if ((rc0 & 0x10000000u) != 0u)
    {
        uint indSlot = min(min(rc0 & 0x3ffu, TITLE_LIMIT), NULL_SLOT);
        uint indElem = min(((rc0 >> 6u) & 0x1ffff0u) + gid, MAX_ELEMENT);
        Buffer<float4> indBuf = ResourceDescriptorHeap[indSlot];
        meshletIdx = asuint(indBuf[indElem].x) & 0xffffu;
    }
    else
    {
        uint meshletCount = meshHdr.x & 0x1ffffu;
        meshletIdx = select(gid < meshletCount, gid, 0u);
    }

    uint2 mhdr = raw_u2(meshletsBuf, (meshletIdx << 4u) | 12u);
    uint numVerts = (mhdr.x & 0x7fu) + 1u;          // always 1..128
    uint numPrims = ((mhdr.x >> 7u) & 0x7fu) + 1u;  // always 1..128

    // Exact dynamic mesh output counts (0 groupshared, 0 barriers).
    SetMeshOutputCounts(numVerts, numPrims);

    uint mletBase = ((meshHdr.x << 4u) & 0x001ffff0u) | 12u;

    // 2. Emit primitives for active primitive lanes.
    if (tid < numPrims)
    {
        uint primBase = ((mhdr.x << 1u) & 0x10000u) | (mhdr.y >> 16u);
        uint rawPrim = raw_u1(meshletsBuf, ((primBase + tid) << 2u) + mletBase);
        uint i0 = rawPrim & 0x7fu;
        uint i1 = (rawPrim >> 7u) & 0x7fu;
        uint i2 = (rawPrim >> 14u) & 0x7fu;
        bool oob = (i0 >= numVerts) | (i1 >= numVerts) | (i2 >= numVerts);
        tris[tid] = select(oob, uint3(0u, 0u, 0u), uint3(i0, i1, i2));
    }

    // 3. Process vertices for active vertex lanes.
    if (tid >= numVerts)
    {
        return;
    }

    // 3a. Resolve per-draw object indices (T1[0x40] -> T0[0xb20]) and coalesce T1[0xc0..0x120].
    uint2 t1_40_60  = table_lists.Load2(((t1 + 0x0040u) >> 5u) << 2u);
    uint4 t1_c0_120 = table_lists.Load4(((t1 + 0x00c0u) >> 5u) << 2u);

    RawView drawInstBuf = make_raw(t1_40_60.x);
    uint drawObjIdx = raw_u1(drawInstBuf, 0x14u);
    RawView objTblBuf = make_raw(table_entry(t0, 0x0b20u));
    uint objOff = drawObjIdx * 48u;
    uint dmgObjIdx = raw_u1(objTblBuf, objOff + 36u) >> 16u;
    uint uvObjIdx  = raw_u1(objTblBuf, objOff | 4u) >> 16u;

    // 3b. Fetch 16-bit mesh vertex index from meshlet buffer.
    uint vlistBase = ((((mhdr.x << 2u) & 0x10000u) | (mhdr.y & 0xffffu)) << 1u)
                   + mletBase + (meshHdr.y << 2u);
    uint vIdxByte = vlistBase + (tid << 1u);
    uint vIdxWord = raw_u1(meshletsBuf, vIdxByte & 0x7ffffffcu);
    uint vertIdx  = select(((vIdxByte >> 1u) & 1u) != 0u, vIdxWord >> 16u, vIdxWord & 0xffffu);

    // 3c. Coalesced geom_vb header loads.
    uint4 vbHdr0  = geom_vb.Load4(0x00u); // pos, col0, tbn, uv0
#if WORLD_SKINNED
    uint3 vbHdr1  = geom_vb.Load3(0x10u); // uv1, _, bw
    uint  uv1Desc = vbHdr1.x;
    uint  bwDesc  = vbHdr1.z;
    uint  biDesc  = geom_vb.Load(0x20u);
#else
    uint  uv1Desc = geom_vb.Load(0x10u);
#endif
    uint4 vbHdr2  = geom_vb.Load4(0x2cu); // secTan, col1, col2, uv2
    uint  uv3Desc = geom_vb.Load(0x3cu);
    float4 posH0  = asfloat(geom_vb.Load4(0x60u)); // origin.xyz, asfloat(swiz)
    float4 posH1  = asfloat(geom_vb.Load4(0x70u)); // scale.xyz, uvScale

    // 3d. Position unpack (24-24-16 quantized + branchless axis swizzle).
    // Marked precise so SV_Position matches the original translation's unfused fmul+fadd bit-for-bit.
    uint2 rawPos = geom_vb.Load2(stream_offset(vbHdr0.x, vertIdx));
    uint qx = rawPos.x >> 8u;
    uint qy = (rawPos.x & 0xffu) | ((rawPos.y << 8u) & 0x00ffff00u);
    uint qz = rawPos.y >> 16u;
    precise float p0 = (posH1.x * float(qx)) + posH0.x;
    precise float p1 = (posH1.y * float(qy)) + posH0.y;
    precise float p2 = (posH1.z * float(qz)) + posH0.z;
    uint posSwiz = asuint(posH0.w);
    precise float3 localPos = select(
        posSwiz == 0u,
        float3(p2, p1, p0),
        select(posSwiz == 1u, float3(p1, p2, p0), float3(p0, p1, p2))
    );

    // 3e. Vertex colors, UVs, TBN, and secondary tangent.
    uint col0Off = stream_offset(vbHdr0.y, vertIdx);
    float4 col0;
    uint col0AlphaByte;
    if ((vbHdr0.y & 15u) == 6u)
    {
        uint w = geom_vb.Load(col0Off);
        col0 = unpack_unorm8x4(w);
        col0AlphaByte = w >> 24u;
    }
    else
    {
        col0 = asfloat(geom_vb.Load4(col0Off));
        col0AlphaByte = uint(lmul1(col0.w, 255.0f));
    }

    uint col1Raw = geom_vb.Load(stream_offset(vbHdr2.y, vertIdx));
    float4 col1 = unpack_unorm8x4(col1Raw);
    uint col1AlphaByte = col1Raw >> 24u;

    uint col2Raw = geom_vb.Load(stream_offset(vbHdr2.z, vertIdx));
    float3 col2 = unpack_unorm8x3(col2Raw);

    float uvScale = posH1.w;
    float2 uv0 = load_uv(vbHdr0.w, vertIdx, uvScale);
    float2 uv1 = load_uv(uv1Desc,  vertIdx, uvScale);
    float2 uv2 = load_uv(vbHdr2.w, vertIdx, uvScale);
    float2 uv3 = load_uv(uv3Desc,  vertIdx, uvScale);

    uint packedNT = geom_vb.Load(stream_offset(vbHdr0.z, vertIdx));
    float3 localN, localT;
    float bitanSign;
    decode_tbn(packedNT, localN, localT, bitanSign);

    uint secRaw = geom_vb.Load(stream_offset(vbHdr2.x, vertIdx));
    float4 secUnorm = unpack_2_10_10_10_unorm(secRaw);
    float3 secLocalT = mad(secUnorm.xyz, 2.0f, -1.0f);
    float  secSign   = mad(secUnorm.w, 2.0f, -1.0f);

    // 3f. Load skinning header (T1[0x00]), world matrices (T1[0xe0]), bone palette (T0[0xa0]).
    RawView skinHdrBuf  = make_raw(table_entry(t1, 0x0000u));
    RawView worldMatBuf = make_raw(t1_c0_120.y);
    RawView boneBuf     = make_raw(table_entry(t0, 0x00a0u));

    uint remapBase = raw_u1(skinHdrBuf, 0x74u);
    uint2 boneBases = raw_u2(skinHdrBuf, 0x30u); // .x = currBoneBase, .y = prevBoneBase

    float4 currW0 = raw_f4(worldMatBuf, 0x00u);
    float4 currW1 = raw_f4(worldMatBuf, 0x10u);
    float4 currW2 = raw_f4(worldMatBuf, 0x20u);
    float4 currW3 = raw_f4(worldMatBuf, 0x30u);

    // 3g. Bone matrix fetch / 4-bone blending (current & previous frame).
    // Current-frame bone matrix cM0..cM2 feeds SV_Position: keep precise unfused fmul+fadd
    // matching the original translation's v_mac_f32 lowering bit-for-bit.
    precise float4 cM0, cM1, cM2;
    float4 pM0, pM1, pM2;

#if WORLD_SKINNED
    float4 bw = unpack_unorm8x4(geom_vb.Load(stream_offset(bwDesc, vertIdx)));
    uint biOff = stream_offset(biDesc, vertIdx);
    uint4 bi;
    if ((biDesc & 15u) == 5u)
    {
        uint w = geom_vb.Load(biOff);
        bi = uint4(w & 0xffu, (w >> 8u) & 0xffu, (w >> 16u) & 0xffu, w >> 24u);
    }
    else
    {
        uint2 w = geom_vb.Load2(biOff);
        bi = uint4(w.x & 0xffffu, w.x >> 16u, w.y & 0xffffu, w.y >> 16u);
    }

    uint2 t0_aa0_ac0 = table_lists.Load2(((t0 + 0x0aa0u) >> 5u) << 2u);
    bool doRemap = (remapBase != 0xffffffffu);
    uint boneBias = 0u;
    RawView remapBuf;
    remapBuf.slot = NULL_SLOT;
    remapBuf.shift = 0u;
    if (doRemap)
    {
        boneBias = raw_u1(skinHdrBuf, 0x54u);
        remapBuf = make_raw(t0_aa0_ac0.y);
    }
    ByteAddressBuffer remapHeapBuf = ResourceDescriptorHeap[remapBuf.slot];
    ByteAddressBuffer boneHeapBuf  = ResourceDescriptorHeap[boneBuf.slot];

    uint b0 = (doRemap ? remap_bone(bi.x, boneBias, remapBase, remapBuf.shift, remapHeapBuf) : bi.x) & 0xfffu;
    uint cOff0 = (boneBases.x + b0) * 48u;
    uint pOff0 = (boneBases.y + b0) * 48u;
    cM0 = bw.x * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff0 + 0u)));
    cM1 = bw.x * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff0 + 16u)));
    cM2 = bw.x * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff0 + 32u)));
    float4 pm00 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff0 + 0u)));
    float4 pm01 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff0 + 16u)));
    float4 pm02 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff0 + 32u)));
    pM0 = float4(lmul1(bw.x, pm00.x), lmul1(bw.x, pm00.y), lmul1(bw.x, pm00.z), lmul1(bw.x, pm00.w));
    pM1 = float4(lmul1(bw.x, pm01.x), lmul1(bw.x, pm01.y), lmul1(bw.x, pm01.z), lmul1(bw.x, pm01.w));
    pM2 = float4(lmul1(bw.x, pm02.x), lmul1(bw.x, pm02.y), lmul1(bw.x, pm02.z), lmul1(bw.x, pm02.w));

    if (bw.y != 0.0f)
    {
        uint b1 = (doRemap ? remap_bone(bi.y, boneBias, remapBase, remapBuf.shift, remapHeapBuf) : bi.y) & 0xfffu;
        uint cOff1 = (boneBases.x + b1) * 48u;
        uint pOff1 = (boneBases.y + b1) * 48u;
        cM0 = (bw.y * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff1 + 0u))))  + cM0;
        cM1 = (bw.y * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff1 + 16u)))) + cM1;
        cM2 = (bw.y * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff1 + 32u)))) + cM2;
        pM0 = mad(asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff1 + 0u))),  bw.y, pM0);
        pM1 = mad(asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff1 + 16u))), bw.y, pM1);
        pM2 = mad(asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff1 + 32u))), bw.y, pM2);

        if (bw.z != 0.0f)
        {
            uint b2 = (doRemap ? remap_bone(bi.z, boneBias, remapBase, remapBuf.shift, remapHeapBuf) : bi.z) & 0xfffu;
            uint cOff2 = (boneBases.x + b2) * 48u;
            uint pOff2 = (boneBases.y + b2) * 48u;
            cM0 = (bw.z * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff2 + 0u))))  + cM0;
            cM1 = (bw.z * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff2 + 16u)))) + cM1;
            cM2 = (bw.z * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff2 + 32u)))) + cM2;
            pM0 = mad(asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff2 + 0u))),  bw.z, pM0);
            pM1 = mad(asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff2 + 16u))), bw.z, pM1);
            pM2 = mad(asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff2 + 32u))), bw.z, pM2);

            if (bw.w != 0.0f)
            {
                uint b3 = (doRemap ? remap_bone(bi.w, boneBias, remapBase, remapBuf.shift, remapHeapBuf) : bi.w) & 0xfffu;
                uint cOff3 = (boneBases.x + b3) * 48u;
                uint pOff3 = (boneBases.y + b3) * 48u;
                cM0 = (bw.w * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff3 + 0u))))  + cM0;
                cM1 = (bw.w * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff3 + 16u)))) + cM1;
                cM2 = (bw.w * asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff3 + 32u)))) + cM2;
                pM0 = mad(asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff3 + 0u))),  bw.w, pM0);
                pM1 = mad(asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff3 + 16u))), bw.w, pM1);
                pM2 = mad(asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff3 + 32u))), bw.w, pM2);
            }
        }
    }
#else
    uint2 t0_aa0_ac0 = table_lists.Load2(((t0 + 0x0aa0u) >> 5u) << 2u);
    uint boneIdx = (meshHdr.x >> 17u) & 0xfffu;
    if ((meshHdr.x & 0x60000000u) != 0x60000000u)
    {
        uint biDesc = geom_vb.Load(0x20u);
        uint shift = (meshHdr.x >> 17u) & 31u;
        uint byteOff = ((biDesc >> 7u) & 0x01fffffcu) + (vertIdx << shift);
        uint mask = select(boneIdx != 0u, 0xffffu, 0xffu);
        uint w = geom_vb.Load(min(byteOff & 0xfffffffcu, MAX_BYTE));
        boneIdx = (w >> ((byteOff & 3u) << 3u)) & mask;
    }
    if (remapBase != 0xffffffffu)
    {
        uint boneBias = raw_u1(skinHdrBuf, 0x54u);
        RawView remapBuf = make_raw(t0_aa0_ac0.y);
        ByteAddressBuffer remapHeapBuf = ResourceDescriptorHeap[remapBuf.slot];
        boneIdx = remap_bone(boneIdx, boneBias, remapBase, remapBuf.shift, remapHeapBuf);
    }
    uint b0 = boneIdx & 0xfffu;
    uint cOff0 = (boneBases.x + b0) * 48u;
    uint pOff0 = (boneBases.y + b0) * 48u;
    cM0 = raw_f4(boneBuf, cOff0 + 0u);
    cM1 = raw_f4(boneBuf, cOff0 + 16u);
    cM2 = raw_f4(boneBuf, cOff0 + 32u);
    pM0 = raw_f4(boneBuf, pOff0 + 0u);
    pM1 = raw_f4(boneBuf, pOff0 + 16u);
    pM2 = raw_f4(boneBuf, pOff0 + 32u);
#endif

    // 3h. Material layer / damage bitmask & COLOR3 packing (deduplicated T1[0x60] load).
    RawView dmgBuf   = make_raw(table_entry(t0, 0x0a00u));
    RawView layerBuf = make_raw(t1_c0_120.z);

    uint dmgWordOff = dmgObjIdx * 1580u + 876u + ((col0AlphaByte >> 3u) & 0x1ffffffcu);
    uint dmgBits    = raw_u1(dmgBuf, dmgWordOff);
    uint rawLayerId = raw_u1(layerBuf, col0AlphaByte * 4u);
    uint layerId    = select(rawLayerId < 256u, rawLayerId, 0u);

    uint dmgHiMid = 0xffff0000u;
    if ((dmgBits & (1u << (col0AlphaByte & 31u))) == 0u)
    {
        RawView matFlagBuf = make_raw(t1_40_60.y);
        uint d = raw_u1(matFlagBuf, col1AlphaByte * 16u + 12u);
        uint hiByte  = (d << 24u) - 0x01000000u;
        uint midByte = (((d << 8u) & 0x00ff0000u) + 0x00ff0000u) & 0x00ff0000u;
        dmgHiMid = hiByte | midByte;
    }
    uint col3Packed = (col1AlphaByte << 8u) | layerId | dmgHiMid;

    // 3i. Transform position, normal, tangent, secondary tangent by bone + world matrices.
    // Position path (lp -> skinPos -> worldPos -> clipPos) uses precise unfused fmul+fadd
    // in the exact operation order of the original translation so SV_Position is 0 ULP
    // bit-identical (including -0.0 sign bit) against depth pre-pass / shadow / twin passes.
    precise float3 lp = (0.0f * localN) + localPos;

    precise float3 skinPos = float3(
        cM0.w + ((cM0.z * lp.z) + ((cM0.y * lp.y) + (lp.x * cM0.x))),
        cM1.w + ((cM1.z * lp.z) + ((cM1.y * lp.y) + (lp.x * cM1.x))),
        cM2.w + ((cM2.z * lp.z) + ((cM2.y * lp.y) + (lp.x * cM2.x)))
    );
    float3 prevSkinPos = float3(
        pM0.w + mad(pM0.z, lp.z, mad(pM0.y, lp.y, lmul2(pM0.x, lp.x))),
        pM1.w + mad(pM1.z, lp.z, mad(pM1.y, lp.y, lmul2(pM1.x, lp.x))),
        pM2.w + mad(pM2.z, lp.z, mad(pM2.y, lp.y, lmul2(pM2.x, lp.x)))
    );

    float3 skinN = float3(
        mad(cM0.z, localN.z, mad(cM0.y, localN.y, lmul2(cM0.x, localN.x))),
        mad(cM1.z, localN.z, mad(cM1.y, localN.y, lmul2(cM1.x, localN.x))),
        mad(cM2.z, localN.z, mad(cM2.y, localN.y, lmul2(cM2.x, localN.x)))
    );
    float3 skinT = float3(
        mad(cM0.z, localT.z, mad(cM0.y, localT.y, lmul2(cM0.x, localT.x))),
        mad(cM1.z, localT.z, mad(cM1.y, localT.y, lmul2(cM1.x, localT.x))),
        mad(cM2.z, localT.z, mad(cM2.y, localT.y, lmul2(cM2.x, localT.x)))
    );
    float3 skinSecT = float3(
        mad(cM0.z, secLocalT.z, mad(cM0.y, secLocalT.y, lmul1(secLocalT.x, cM0.x))),
        mad(cM1.z, secLocalT.z, mad(cM1.y, secLocalT.y, lmul1(secLocalT.x, cM1.x))),
        mad(cM2.z, secLocalT.z, mad(cM2.y, secLocalT.y, lmul1(secLocalT.x, cM2.x)))
    );

    precise float3 worldPos = float3(
        currW3.x + ((currW2.x * skinPos.z) + ((currW1.x * skinPos.y) + (currW0.x * skinPos.x))),
        currW3.y + ((currW2.y * skinPos.z) + ((currW1.y * skinPos.y) + (currW0.y * skinPos.x))),
        currW3.z + ((currW2.z * skinPos.z) + ((currW1.z * skinPos.y) + (currW0.z * skinPos.x)))
    );

    // 3j. Clip-space position (bit-exact precise SV_Position).
    CbvView viewCbv = make_cbv(t1_c0_120.w);
    float4 cVP0 = cbv_f4(viewCbv, 0x160u);
    float4 cVP1 = cbv_f4(viewCbv, 0x170u);
    float4 cVP2 = cbv_f4(viewCbv, 0x180u);
    float4 cVP3 = cbv_f4(viewCbv, 0x190u);

    precise float4 clipPos = float4(
        cVP3.x + ((cVP2.x * worldPos.z) + ((cVP1.x * worldPos.y) + (cVP0.x * worldPos.x))),
        cVP3.y + ((cVP2.y * worldPos.z) + ((cVP1.y * worldPos.y) + (cVP0.y * worldPos.x))),
        cVP3.z + ((cVP2.z * worldPos.z) + ((cVP1.z * worldPos.y) + (cVP0.z * worldPos.x))),
        cVP3.w + ((cVP2.w * worldPos.z) + ((cVP1.w * worldPos.y) + (cVP0.w * worldPos.x)))
    );

    // 3k. UV transform (collapsed from 6x duplicated WaveReadLaneFirst + loads into 1x).
    CbvView uvCbv = make_cbv(table_entry(t2, 0x0000u));
    float4 uvParam = cbv_f4(uvCbv, 0x0b4u);
    float3 uvRow0 = float3(1.0f, 0.0f, 0.0f);
    float3 uvRow1 = float3(0.0f, 1.0f, 0.0f);
    if (!(uvParam.x < 0.0f))
    {
        RawView uvTblBuf = make_raw(table_entry(t0, 0x0600u));
        uint uvIdx = uint(uvParam.x);
        uint uvBase = uvObjIdx * 96u + uvIdx * 12u;
        uvRow0 = raw_f3(uvTblBuf, uvBase);
        uvRow1 = raw_f3(uvTblBuf, uvBase + 48u);
    }

    float2 tUv0 = float2(
        mad(uvParam.y, uvRow0.z, mad(uvRow0.x, uv0.x, lmul2(uvRow0.y, uv0.y))),
        mad(uvParam.z, uvRow1.z, mad(uvRow1.x, uv0.x, lmul2(uvRow1.y, uv0.y)))
    );
    float2 tUv1 = float2(
        mad(uvParam.y, uvRow0.z, mad(uvRow0.x, uv1.x, lmul2(uvRow0.y, uv1.y))),
        mad(uvParam.z, uvRow1.z, mad(uvRow1.x, uv1.x, lmul2(uvRow1.y, uv1.y)))
    );
    float2 tUv2 = float2(
        mad(uvParam.y, uvRow0.z, mad(uvRow0.x, uv2.x, lmul2(uvRow0.y, uv2.y))),
        mad(uvParam.z, uvRow1.z, mad(uvRow1.x, uv2.x, lmul2(uvRow1.y, uv2.y)))
    );

    // 3l. World normal, world tangent, secondary world tangent & bitangents.
    float3 worldN_raw = float3(
        mad(currW2.x, skinN.z, mad(currW1.x, skinN.y, lmul2(currW0.x, skinN.x))),
        mad(currW2.y, skinN.z, mad(currW1.y, skinN.y, lmul2(currW0.y, skinN.x))),
        mad(currW2.z, skinN.z, mad(currW1.z, skinN.y, lmul2(currW0.z, skinN.x)))
    );
    float invWorldN = rsqrt(mad(worldN_raw.z, worldN_raw.z, mad(worldN_raw.x, worldN_raw.x, worldN_raw.y * worldN_raw.y)));
    float3 worldN = round_f16_3(mad(worldN_raw, invWorldN, 0.0f));

    float3 worldT_raw = float3(
        mad(currW2.x, skinT.z, mad(currW1.x, skinT.y, lmul2(currW0.x, skinT.x))),
        mad(currW2.y, skinT.z, mad(currW1.y, skinT.y, lmul2(currW0.y, skinT.x))),
        mad(currW2.z, skinT.z, mad(currW1.z, skinT.y, lmul2(currW0.z, skinT.x)))
    );
    float invWorldT = rsqrt(mad(worldT_raw.z, worldT_raw.z, mad(worldT_raw.x, worldT_raw.x, worldT_raw.y * worldT_raw.y)));
    float3 worldT = round_f16_3(mad(worldT_raw, invWorldT, 0.0f));

    float3 secWorldT_raw = float3(
        mad(currW2.x, skinSecT.z, mad(currW1.x, skinSecT.y, lmul2(currW0.x, skinSecT.x))),
        mad(currW2.y, skinSecT.z, mad(currW1.y, skinSecT.y, lmul2(currW0.y, skinSecT.x))),
        mad(currW2.z, skinSecT.z, mad(currW1.z, skinSecT.y, lmul2(currW0.z, skinSecT.x)))
    );
    float invSecWorldT = rsqrt(mad(secWorldT_raw.z, secWorldT_raw.z, mad(secWorldT_raw.x, secWorldT_raw.x, secWorldT_raw.y * secWorldT_raw.y)));
    float3 secWorldT = round_f16_3(mad(secWorldT_raw, invSecWorldT, 0.0f));

    // Anisotropy angle = atan2(dot(cross(skinT, skinN) * bitanSign, skinSecT), dot(skinT, skinSecT)) / pi.
    float anisoCos = mad(skinSecT.z, skinT.z, mad(skinSecT.x, skinT.x, lmul2(skinSecT.y, skinT.y)));
    float3 skinB_raw = float3(
        lmul2(mad(skinT.y, skinN.z, -lmul2(skinT.z, skinN.y)), bitanSign),
        lmul2(mad(skinT.z, skinN.x, -lmul2(skinT.x, skinN.z)), bitanSign),
        lmul2(mad(skinT.x, skinN.y, -lmul2(skinT.y, skinN.x)), bitanSign)
    );
    float anisoSin = mad(skinSecT.z, skinB_raw.z, mad(skinSecT.x, skinB_raw.x, lmul2(skinSecT.y, skinB_raw.y)));
    float anisoAng = atan2_div_pi(anisoSin, anisoCos);

    // World bitangent and secondary world bitangent: cross(T_f16, N_f16) * sign, normalized.
    float3 worldB_raw = float3(
        mad(worldT.y, worldN.z, -mad(worldT.z, worldN.y, 0.0f)),
        mad(worldT.z, worldN.x, -mad(worldT.x, worldN.z, 0.0f)),
        mad(worldT.x, worldN.y, -mad(worldT.y, worldN.x, 0.0f))
    );
    worldB_raw = float3(
        lmul2(worldB_raw.x, bitanSign),
        lmul2(worldB_raw.y, bitanSign),
        lmul2(worldB_raw.z, bitanSign)
    );
    float invWorldB = rsqrt(mad(worldB_raw.z, worldB_raw.z, mad(worldB_raw.x, worldB_raw.x, worldB_raw.y * worldB_raw.y)));
    float3 worldB = round_f16_3(mad(worldB_raw, invWorldB, 0.0f));

    float3 secWorldB_raw = float3(
        mad(secWorldT.y, worldN.z, -mad(secWorldT.z, worldN.y, 0.0f)),
        mad(secWorldT.z, worldN.x, -mad(secWorldT.x, worldN.z, 0.0f)),
        mad(secWorldT.x, worldN.y, -mad(secWorldT.y, worldN.x, 0.0f))
    );
    secWorldB_raw = float3(
        lmul1(secSign, secWorldB_raw.x),
        lmul1(secSign, secWorldB_raw.y),
        lmul1(secSign, secWorldB_raw.z)
    );
    float invSecWorldB = rsqrt(mad(secWorldB_raw.z, secWorldB_raw.z, mad(secWorldB_raw.x, secWorldB_raw.x, secWorldB_raw.y * secWorldB_raw.y)));
    float3 secWorldB = round_f16_3(mad(secWorldB_raw, invSecWorldB, 0.0f));

    // 3m. Previous-frame clip/NDC motion-vector coordinates (TEXCOORD19).
    float4 prevW0 = raw_f4(worldMatBuf, 0x40u);
    float4 prevW1 = raw_f4(worldMatBuf, 0x50u);
    float4 prevW2 = raw_f4(worldMatBuf, 0x60u);
    float4 prevW3 = raw_f4(worldMatBuf, 0x70u);

    float4 prevWorld = float4(
        prevW3.x + mad(prevW2.x, prevSkinPos.z, mad(prevW1.x, prevSkinPos.y, lmul2(prevW0.x, prevSkinPos.x))),
        prevW3.y + mad(prevW2.y, prevSkinPos.z, mad(prevW1.y, prevSkinPos.y, lmul2(prevW0.y, prevSkinPos.x))),
        prevW3.z + mad(prevW2.z, prevSkinPos.z, mad(prevW1.z, prevSkinPos.y, lmul2(prevW0.z, prevSkinPos.x))),
        prevW3.w + mad(prevW2.w, prevSkinPos.z, mad(prevW1.w, prevSkinPos.y, lmul2(prevW0.w, prevSkinPos.x)))
    );

    float4 pVP0 = cbv_f4(viewCbv, 0x1a0u);
    float4 pVP1 = cbv_f4(viewCbv, 0x1b0u);
    float4 pVP2 = cbv_f4(viewCbv, 0x1c0u);
    float4 pVP3 = cbv_f4(viewCbv, 0x1d0u);

    precise float prevClipX = mad(pVP3.x, prevWorld.w, mad(pVP2.x, prevWorld.z, mad(pVP1.x, prevWorld.y, lmul2(pVP0.x, prevWorld.x)))) * 0.5f;
    precise float prevClipY = -0.5f * mad(pVP3.y, prevWorld.w, mad(pVP2.y, prevWorld.z, mad(pVP1.y, prevWorld.y, lmul2(pVP0.y, prevWorld.x))));
    precise float prevClipZ = mad(pVP3.z, prevWorld.w, mad(pVP2.z, prevWorld.z, mad(pVP1.z, prevWorld.y, lmul2(pVP0.z, prevWorld.x))));
    precise float prevClipW = mad(pVP3.w, prevWorld.w, mad(pVP2.w, prevWorld.z, mad(pVP1.w, prevWorld.y, lmul2(pVP0.w, prevWorld.x))));

    RawView camBuf = make_raw(t1_c0_120.x);
    float2 mvScale = asfloat(raw_u2(camBuf, 0x44u));
    precise float4 tc19 = float4(
        lmul2(mvScale.x, prevClipX),
        lmul2(mvScale.y, prevClipY),
        prevClipZ,
        prevClipW
    );

    // 3n. Vertex color0 mode selection (T0[0xa00]+0x3b0 & T0[0xaa0]+52).
    uint colorMode = raw_u1(dmgBuf, dmgObjIdx * 1580u + 0x3b0u);
    uint matBase   = raw_u1(layerBuf, 0x400u);
    RawView matInfoBuf = make_raw(t0_aa0_ac0.x);
    uint matHalfWord   = raw_u1(matInfoBuf, (matBase + (layerId & 0xffu)) * 100u + 52u);
    float alphaBase    = saturate(f16tof32(matHalfWord >> 16u) + saturate(localN.z));

    float3 outCol0Rgb = select(colorMode == 2u, col2, select(colorMode == 1u, col1.xyz, col0.xyz));
    float  outCol0A   = select(colorMode == 1u, col1.w, select(colorMode == 0u, col0.w, alphaBase));

    // 4. Store vertex outputs (with exact f16 RTE rounding on the 9 half-packed outputs).
    VertexOut o;
    o.pos  = clipPos;
    o.col0 = colour_out(round_f16_4(float4(outCol0Rgb, outCol0A)));
    o.col1 = float4(round_f16_3(col1.xyz), 0.0f);
    o.col3 = col3Packed;
    o.tc20 = 0u;
#ifdef XIAOHU_PAIR_HALVES
    o.pad3 = 0u;
#endif
    o.tc0  = float4(tUv0, tUv1);
    o.tc1  = tUv2;
    o.tc2  = uv3;
    o.tc3   = round_f16_3(worldPos);
    o.pad6  = 0.0f;
    o.tc4   = worldN;
    o.pad7  = 0.0f;
    o.tc13  = round_f16_3(localN);
    o.pad8  = 0.0f;
    o.tc5   = float4(worldT, bitanSign);
    o.tc6   = float4(worldB, round_f16(anisoAng));
    o.tc7   = secWorldT;
    o.pad11 = 0.0f;
    o.tc8   = secWorldB;
    o.pad12 = 0.0f;
    o.tc10 = localPos;
    o.tc22 = 0.0f;
    o.tc19 = tc19;
    verts[tid] = o;
}
#endif
