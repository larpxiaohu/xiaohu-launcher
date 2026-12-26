// The same program as `main` in world_mesh_common.hlsli in another order (build `short-chain/`,
// XIAOHU_REPLACE_SHORT_CHAIN=1): a group is 32 threads, each of which makes four vertices and four triangles,
// and every read is sent as soon as its address is known, the four vertices' side by side.
//
// Why: an NVIDIA card runs a group of 128 threads as ONE wave of 32 that takes the four quarters one after the
// other, and the group holds the room for its 128 vertices (15 KB of the 48 KB of a core) all that time. The
// reads of a quarter stand 30 deep behind one another in the old order; here the whole group needs about 10.
// The sums are line for line those of the other file: the picture is the same to the bit.
//
// Rules kept: a vertex past the count is never fetched (its index is not in the list, and geom_vb is a root view
// without an end); reads made without asking first go through heap views, which answer 0 past their end.

#if WORLD_SKINNED
#define WORLD_AT_ONCE 1u
#else
#define WORLD_AT_ONCE 2u
#endif

struct WorldRaw
{
    uint2 pos;
    uint4 col0;
    uint  col1;
    uint  col2;
    uint  nt;
    uint  sec;
    uint4 uvA;      // uv0 (2 dwords), uv1
    uint4 uvB;      // uv2, uv3
    uint  bone;     // rigid: the bone of this vertex
    uint4 bi;       // skinned: its four bones
    uint  bw;       // and their weights
};

float2 uv_from(uint desc, uint2 w, float uvScale)
{
    int lo = int(w.x << 16u) >> 16;
    int hi = int(w.x) >> 16;
    float2 packedUv = float2(lmul1(snorm16_f(lo), uvScale), lmul1(snorm16_f(hi), uvScale));
    return select((desc & 15u) == 2u, asfloat(w), packedUv);
}

// The two dwords of a UV; the packed form has one, which is then read twice.
uint2 uv_words(uint desc, uint vertIdx)
{
    uint off = stream_offset(desc, vertIdx);
    return uint2(geom_vb.Load(off), geom_vb.Load(off + select((desc & 15u) == 2u, 4u, 0u)));
}

uint3 raw_u3(RawView r, uint off)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[r.slot];
    return b.Load3(raw_addr(r, off));
}

uint4 raw_u4(RawView r, uint off)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[r.slot];
    return b.Load4(raw_addr(r, off));
}

// remap_bone in two halves: the read, and what is made of it.
uint remap_word(uint rawBone, uint boneBias, uint remapBase, uint remapShift, ByteAddressBuffer remapHeapBuf)
{
    uint b = rawBone + boneBias;
    uint wordOff = remapBase + ((b >> 2u) & 0x3fcu);
    return remapHeapBuf.Load(min(max(wordOff + remapShift, wordOff), MAX_BYTE));
}

uint remap_from(uint entry, uint rawBone, uint boneBias)
{
    uint b = rawBone + boneBias;
    uint mask = 1u << (b & 15u);
    uint hiBits = b & 0xfffff000u;
    uint loWord = entry & 0xffffu;
    uint idx = (entry >> 16u) + countbits(loWord & (mask - 1u)) + 1u;
    return select((loWord & mask) != 0u, hiBits | idx, hiBits);
}

[numthreads(32, 1, 1)]
[outputtopology("triangle")]
void main(
    uint lane : SV_GroupIndex,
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
    uint tid = lane * 4u;

    // Read 1: the tables, the vertex buffer's head, the list of visible meshlets.
    uint  t1_00     = table_entry(t1, 0x0000u);
    uint2 t1_40_60  = table_lists.Load2(((t1 + 0x0040u) >> 5u) << 2u);
    uint  t1_a0     = table_entry(t1, 0x00a0u);
    uint4 t1_c0_120 = table_lists.Load4(((t1 + 0x00c0u) >> 5u) << 2u);
    uint  t0_a0     = table_entry(t0, 0x00a0u);
    uint  t0_600    = table_entry(t0, 0x0600u);
    uint  t0_a00    = table_entry(t0, 0x0a00u);
    uint2 t0_aa0_ac0 = table_lists.Load2(((t0 + 0x0aa0u) >> 5u) << 2u);
    uint  t0_b20    = table_entry(t0, 0x0b20u);
    uint  t2_00     = table_entry(t2, 0x0000u);
    uint4 vbHdr0  = geom_vb.Load4(0x00u); // pos, col0, tbn, uv0
    uint3 vbHdr1  = geom_vb.Load3(0x10u); // uv1, _, bw
    uint  biDesc  = geom_vb.Load(0x20u);
    uint4 vbHdr2  = geom_vb.Load4(0x2cu); // secTan, col1, col2, uv2
    uint  uv3Desc = geom_vb.Load(0x3cu);
    float4 posH0  = asfloat(geom_vb.Load4(0x60u)); // origin.xyz, asfloat(swiz)
    float4 posH1  = asfloat(geom_vb.Load4(0x70u)); // scale.xyz, uvScale
    uint  uv1Desc = vbHdr1.x;
    bool indirectList = (rc0 & 0x10000000u) != 0u;
    uint listed = 0u;
    [branch]
    if (indirectList)
    {
        uint indSlot = min(min(rc0 & 0x3ffu, TITLE_LIMIT), NULL_SLOT);
        uint indElem = min(((rc0 >> 6u) & 0x1ffff0u) + gid, MAX_ELEMENT);
        Buffer<float4> indBuf = ResourceDescriptorHeap[indSlot];
        listed = asuint(indBuf[indElem].x) & 0xffffu;
    }

    // Read 2: where each view begins.
    RawView meshletsBuf = make_raw(t1_a0);
    RawView skinHdrBuf  = make_raw(t1_00);
    RawView drawInstBuf = make_raw(t1_40_60.x);
    RawView matFlagBuf  = make_raw(t1_40_60.y);
    RawView camBuf      = make_raw(t1_c0_120.x);
    RawView worldMatBuf = make_raw(t1_c0_120.y);
    RawView layerBuf    = make_raw(t1_c0_120.z);
    CbvView viewCbv     = make_cbv(t1_c0_120.w);
    RawView boneBuf     = make_raw(t0_a0);
    RawView uvTblBuf    = make_raw(t0_600);
    RawView dmgBuf      = make_raw(t0_a00);
    RawView matInfoBuf  = make_raw(t0_aa0_ac0.x);
    RawView remapBuf    = make_raw(t0_aa0_ac0.y);
    RawView objTblBuf   = make_raw(t0_b20);
    CbvView uvCbv       = make_cbv(t2_00);
    float4 uvParam      = cbv_f4(uvCbv, 0x0b4u);

    // Read 3: the views' heads.
    uint2 meshHdr    = raw_u2(meshletsBuf, 0u);
    uint  drawObjIdx = raw_u1(drawInstBuf, 0x14u);
    uint  remapBase  = raw_u1(skinHdrBuf, 0x74u);
    uint  boneBias   = raw_u1(skinHdrBuf, 0x54u);
    uint2 boneBases  = raw_u2(skinHdrBuf, 0x30u); // .x = currBoneBase, .y = prevBoneBase
    uint  matBase    = raw_u1(layerBuf, 0x400u);
    float2 mvScale   = asfloat(raw_u2(camBuf, 0x44u));

    uint2 mhdr;
    [branch]
    if (indirectList)
    {
        mhdr = raw_u2(meshletsBuf, (listed << 4u) | 12u);
    }
    else
    {
        uint meshletCount = meshHdr.x & 0x1ffffu;
        uint meshletIdx = select(gid < meshletCount, gid, 0u);
        mhdr = raw_u2(meshletsBuf, (meshletIdx << 4u) | 12u);
    }

    // Read 4: the object's row.
    uint objOff    = drawObjIdx * 48u;
    uint objWord36 = raw_u1(objTblBuf, objOff + 36u);
    uint objWord4  = raw_u1(objTblBuf, objOff | 4u);

    uint numVerts = (mhdr.x & 0x7fu) + 1u;          // always 1..128
    uint numPrims = ((mhdr.x >> 7u) & 0x7fu) + 1u;  // always 1..128
    SetMeshOutputCounts(numVerts, numPrims);

    // Read 5: four triangles and four 16-bit vertex numbers of this thread; the object's UV rows.
    uint mletBase = ((meshHdr.x << 4u) & 0x001ffff0u) | 12u;
    uint primBase = ((mhdr.x << 1u) & 0x10000u) | (mhdr.y >> 16u);
    uint4 rawPrims = raw_u4(meshletsBuf, ((primBase + tid) << 2u) + mletBase);
    uint vlistBase = ((((mhdr.x << 2u) & 0x10000u) | (mhdr.y & 0xffffu)) << 1u)
                   + mletBase + (meshHdr.y << 2u);
    uint vIdxByte = vlistBase + (tid << 1u);
    uint3 vIdxWords = raw_u3(meshletsBuf, vIdxByte & 0x7ffffffcu);

    uint dmgObjIdx = objWord36 >> 16u;
    uint uvObjIdx  = objWord4 >> 16u;
    uint colorMode = raw_u1(dmgBuf, dmgObjIdx * 1580u + 0x3b0u);
    float3 uvRow0 = float3(1.0f, 0.0f, 0.0f);
    float3 uvRow1 = float3(0.0f, 1.0f, 0.0f);
    [branch]
    if (!(uvParam.x < 0.0f))
    {
        uint uvIdx = uint(uvParam.x);
        uint uvBase = uvObjIdx * 96u + uvIdx * 12u;
        uvRow0 = raw_f3(uvTblBuf, uvBase);
        uvRow1 = raw_f3(uvTblBuf, uvBase + 48u);
    }

    // Read 6: the four vertices' streams.
    WorldRaw v[4];
    [unroll]
    for (uint k = 0u; k < 4u; ++k)
    {
        v[k] = (WorldRaw)0;
    }
    if (tid < numVerts)
    {
        uint vi[4];
        bool upper = (vIdxByte & 2u) != 0u;
        vi[0] = select(upper, vIdxWords.x >> 16u, vIdxWords.x & 0xffffu);
        vi[1] = select(upper, vIdxWords.y & 0xffffu, vIdxWords.x >> 16u);
        vi[2] = select(upper, vIdxWords.y >> 16u, vIdxWords.y & 0xffffu);
        vi[3] = select(upper, vIdxWords.z & 0xffffu, vIdxWords.y >> 16u);
        [unroll]
        for (uint k = 1u; k < 4u; ++k)
        {
            vi[k] = select(tid + k < numVerts, vi[k], vi[0]);
        }
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            v[k].pos  = geom_vb.Load2(stream_offset(vbHdr0.x, vi[k]));
            v[k].col0.x = geom_vb.Load(stream_offset(vbHdr0.y, vi[k]));
            v[k].col1 = geom_vb.Load(stream_offset(vbHdr2.y, vi[k]));
            v[k].col2 = geom_vb.Load(stream_offset(vbHdr2.z, vi[k]));
            v[k].uvA  = uint4(uv_words(vbHdr0.w, vi[k]), uv_words(uv1Desc, vi[k]));
            v[k].uvB  = uint4(uv_words(vbHdr2.w, vi[k]), uv_words(uv3Desc, vi[k]));
            v[k].nt   = geom_vb.Load(stream_offset(vbHdr0.z, vi[k]));
            v[k].sec  = geom_vb.Load(stream_offset(vbHdr2.x, vi[k]));
#if WORLD_SKINNED
            v[k].bw   = geom_vb.Load(stream_offset(vbHdr1.z, vi[k]));
            uint biOff = stream_offset(biDesc, vi[k]);
            v[k].bi.x = geom_vb.Load(biOff);
            v[k].bi.y = geom_vb.Load(biOff + select((biDesc & 15u) == 5u, 0u, 4u));
#endif
        }
        [branch]
        if ((vbHdr0.y & 15u) != 6u)
        {
            [unroll]
            for (uint k = 0u; k < 4u; ++k)
            {
                v[k].col0.yzw = geom_vb.Load3(stream_offset(vbHdr0.y, vi[k]) + 4u);
            }
        }
#if !WORLD_SKINNED
        uint oneBone = (meshHdr.x >> 17u) & 0xfffu;
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            v[k].bone = oneBone;
        }
        [branch]
        if ((meshHdr.x & 0x60000000u) != 0x60000000u)
        {
            uint shift = (meshHdr.x >> 17u) & 31u;
            uint mask = select(oneBone != 0u, 0xffffu, 0xffu);
            uint w[4];
            [unroll]
            for (uint k = 0u; k < 4u; ++k)
            {
                uint byteOff = ((biDesc >> 7u) & 0x01fffffcu) + (vi[k] << shift);
                w[k] = geom_vb.Load(min(byteOff & 0xfffffffcu, MAX_BYTE));
            }
            [unroll]
            for (uint k = 0u; k < 4u; ++k)
            {
                uint byteOff = ((biDesc >> 7u) & 0x01fffffcu) + (vi[k] << shift);
                v[k].bone = (w[k] >> ((byteOff & 3u) << 3u)) & mask;
            }
        }
#endif
    }

    // The triangles: their words came with read 5.
    [unroll]
    for (uint p = 0u; p < 4u; ++p)
    {
        if (tid + p < numPrims)
        {
            uint rawPrim = rawPrims[p];
            uint i0 = rawPrim & 0x7fu;
            uint i1 = (rawPrim >> 7u) & 0x7fu;
            uint i2 = (rawPrim >> 14u) & 0x7fu;
            bool oob = (i0 >= numVerts) | (i1 >= numVerts) | (i2 >= numVerts);
            tris[tid + p] = select(oob, uint3(0u, 0u, 0u), uint3(i0, i1, i2));
        }
    }
    if (tid >= numVerts)
    {
        return;
    }

    // Read 7: what hangs on a vertex's colours and bones.
    float4 col0Of[4];
    uint col0Alpha[4];
    uint dmgBitsOf[4];
    uint rawLayerOf[4];
    uint matFlagOf[4];
    [unroll]
    for (uint k = 0u; k < 4u; ++k)
    {
        bool packedCol = (vbHdr0.y & 15u) == 6u;
        col0Of[k] = select(packedCol, unpack_unorm8x4(v[k].col0.x), asfloat(v[k].col0));
        col0Alpha[k] = select(packedCol, v[k].col0.x >> 24u, uint(lmul1(asfloat(v[k].col0.w), 255.0f)));
        uint dmgWordOff = dmgObjIdx * 1580u + 876u + ((col0Alpha[k] >> 3u) & 0x1ffffffcu);
        dmgBitsOf[k]  = raw_u1(dmgBuf, dmgWordOff);
        rawLayerOf[k] = raw_u1(layerBuf, col0Alpha[k] * 4u);
        matFlagOf[k]  = raw_u1(matFlagBuf, (v[k].col1 >> 24u) * 16u + 12u);
#if WORLD_SKINNED
        uint2 w = v[k].bi.xy;
        v[k].bi = select((biDesc & 15u) == 5u,
            uint4(w.x & 0xffu, (w.x >> 8u) & 0xffu, (w.x >> 16u) & 0xffu, w.x >> 24u),
            uint4(w.x & 0xffffu, w.x >> 16u, w.y & 0xffffu, w.y >> 16u));
#endif
    }
    [branch]
    if (remapBase != 0xffffffffu)
    {
        ByteAddressBuffer remapHeapBuf = ResourceDescriptorHeap[remapBuf.slot];
#if WORLD_SKINNED
        uint4 entry[4];
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            entry[k] = uint4(
                remap_word(v[k].bi.x, boneBias, remapBase, remapBuf.shift, remapHeapBuf),
                remap_word(v[k].bi.y, boneBias, remapBase, remapBuf.shift, remapHeapBuf),
                remap_word(v[k].bi.z, boneBias, remapBase, remapBuf.shift, remapHeapBuf),
                remap_word(v[k].bi.w, boneBias, remapBase, remapBuf.shift, remapHeapBuf));
        }
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            v[k].bi = uint4(
                remap_from(entry[k].x, v[k].bi.x, boneBias),
                remap_from(entry[k].y, v[k].bi.y, boneBias),
                remap_from(entry[k].z, v[k].bi.z, boneBias),
                remap_from(entry[k].w, v[k].bi.w, boneBias));
        }
#else
        uint entry[4];
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            entry[k] = remap_word(v[k].bone, boneBias, remapBase, remapBuf.shift, remapHeapBuf);
        }
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            v[k].bone = remap_from(entry[k], v[k].bone, boneBias);
        }
#endif
    }

    // Read 8: the matrices, and the layer's half word.
    uint layerOf[4];
    uint matHalfOf[4];
    [unroll]
    for (uint k = 0u; k < 4u; ++k)
    {
        layerOf[k] = select(rawLayerOf[k] < 256u, rawLayerOf[k], 0u);
        matHalfOf[k] = raw_u1(matInfoBuf, (matBase + (layerOf[k] & 0xffu)) * 100u + 52u);
    }
    float4 currW0 = raw_f4(worldMatBuf, 0x00u);
    float4 currW1 = raw_f4(worldMatBuf, 0x10u);
    float4 currW2 = raw_f4(worldMatBuf, 0x20u);
    float4 currW3 = raw_f4(worldMatBuf, 0x30u);
    float4 prevW0 = raw_f4(worldMatBuf, 0x40u);
    float4 prevW1 = raw_f4(worldMatBuf, 0x50u);
    float4 prevW2 = raw_f4(worldMatBuf, 0x60u);
    float4 prevW3 = raw_f4(worldMatBuf, 0x70u);
    float4 cVP0 = cbv_f4(viewCbv, 0x160u);
    float4 cVP1 = cbv_f4(viewCbv, 0x170u);
    float4 cVP2 = cbv_f4(viewCbv, 0x180u);
    float4 cVP3 = cbv_f4(viewCbv, 0x190u);
    float4 pVP0 = cbv_f4(viewCbv, 0x1a0u);
    float4 pVP1 = cbv_f4(viewCbv, 0x1b0u);
    float4 pVP2 = cbv_f4(viewCbv, 0x1c0u);
    float4 pVP3 = cbv_f4(viewCbv, 0x1d0u);

    // The vertices in turns of WORLD_AT_ONCE, whose matrices are read together: four at once would hold 96
    // registers of matrices beside all the rest.
    [unroll]
    for (uint turn = 0u; turn < 4u; turn += WORLD_AT_ONCE)
    {
        if (tid + turn >= numVerts)
        {
            break;
        }
        precise float4 bC0[WORLD_AT_ONCE];
        precise float4 bC1[WORLD_AT_ONCE];
        precise float4 bC2[WORLD_AT_ONCE];
        float4 bP0[WORLD_AT_ONCE];
        float4 bP1[WORLD_AT_ONCE];
        float4 bP2[WORLD_AT_ONCE];
#if WORLD_SKINNED
        ByteAddressBuffer boneHeapBuf = ResourceDescriptorHeap[boneBuf.slot];
        float4 bw = unpack_unorm8x4(v[turn].bw);
        // A bone counts only if every one before it has a weight.
        bool two   = bw.y != 0.0f;
        bool three = two && (bw.z != 0.0f);
        bool four  = three && (bw.w != 0.0f);
        uint b0 = v[turn].bi.x & 0xfffu;
        uint cOff0 = (boneBases.x + b0) * 48u;
        uint pOff0 = (boneBases.y + b0) * 48u;
        uint b1 = v[turn].bi.y & 0xfffu;
        uint cOff1 = (boneBases.x + b1) * 48u;
        uint pOff1 = (boneBases.y + b1) * 48u;
        uint b2 = v[turn].bi.z & 0xfffu;
        uint cOff2 = (boneBases.x + b2) * 48u;
        uint pOff2 = (boneBases.y + b2) * 48u;
        uint b3 = v[turn].bi.w & 0xfffu;
        uint cOff3 = (boneBases.x + b3) * 48u;
        uint pOff3 = (boneBases.y + b3) * 48u;
        float4 c00 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c01 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c02 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p00 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p01 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p02 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c10 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c11 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c12 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p10 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p11 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p12 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c20 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c21 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c22 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p20 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p21 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p22 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c30 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c31 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 c32 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p30 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p31 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        float4 p32 = float4(0.0f, 0.0f, 0.0f, 0.0f);
        c00 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff0 + 0u)));
        c01 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff0 + 16u)));
        c02 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff0 + 32u)));
        p00 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff0 + 0u)));
        p01 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff0 + 16u)));
        p02 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff0 + 32u)));
        [branch]
        if (two)
        {
            c10 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff1 + 0u)));
            c11 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff1 + 16u)));
            c12 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff1 + 32u)));
            p10 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff1 + 0u)));
            p11 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff1 + 16u)));
            p12 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff1 + 32u)));
        }
        [branch]
        if (three)
        {
            c20 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff2 + 0u)));
            c21 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff2 + 16u)));
            c22 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff2 + 32u)));
            p20 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff2 + 0u)));
            p21 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff2 + 16u)));
            p22 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff2 + 32u)));
            c30 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff3 + 0u)));
            c31 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff3 + 16u)));
            c32 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, cOff3 + 32u)));
            p30 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff3 + 0u)));
            p31 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff3 + 16u)));
            p32 = asfloat(boneHeapBuf.Load4(raw_addr(boneBuf, pOff3 + 32u)));
        }
        bC0[0] = bw.x * c00;
        bC1[0] = bw.x * c01;
        bC2[0] = bw.x * c02;
        bP0[0] = float4(lmul1(bw.x, p00.x), lmul1(bw.x, p00.y), lmul1(bw.x, p00.z), lmul1(bw.x, p00.w));
        bP1[0] = float4(lmul1(bw.x, p01.x), lmul1(bw.x, p01.y), lmul1(bw.x, p01.z), lmul1(bw.x, p01.w));
        bP2[0] = float4(lmul1(bw.x, p02.x), lmul1(bw.x, p02.y), lmul1(bw.x, p02.z), lmul1(bw.x, p02.w));
        if (two)
        {
            bC0[0] = (bw.y * c10) + bC0[0];
            bC1[0] = (bw.y * c11) + bC1[0];
            bC2[0] = (bw.y * c12) + bC2[0];
            bP0[0] = mad(p10, bw.y, bP0[0]);
            bP1[0] = mad(p11, bw.y, bP1[0]);
            bP2[0] = mad(p12, bw.y, bP2[0]);
        }
        if (three)
        {
            bC0[0] = (bw.z * c20) + bC0[0];
            bC1[0] = (bw.z * c21) + bC1[0];
            bC2[0] = (bw.z * c22) + bC2[0];
            bP0[0] = mad(p20, bw.z, bP0[0]);
            bP1[0] = mad(p21, bw.z, bP1[0]);
            bP2[0] = mad(p22, bw.z, bP2[0]);
        }
        if (four)
        {
            bC0[0] = (bw.w * c30) + bC0[0];
            bC1[0] = (bw.w * c31) + bC1[0];
            bC2[0] = (bw.w * c32) + bC2[0];
            bP0[0] = mad(p30, bw.w, bP0[0]);
            bP1[0] = mad(p31, bw.w, bP1[0]);
            bP2[0] = mad(p32, bw.w, bP2[0]);
        }
#else
        [unroll]
        for (uint j = 0u; j < WORLD_AT_ONCE; ++j)
        {
            uint b0 = v[turn + j].bone & 0xfffu;
            uint cOff0 = (boneBases.x + b0) * 48u;
            uint pOff0 = (boneBases.y + b0) * 48u;
            bC0[j] = raw_f4(boneBuf, cOff0 + 0u);
            bC1[j] = raw_f4(boneBuf, cOff0 + 16u);
            bC2[j] = raw_f4(boneBuf, cOff0 + 32u);
            bP0[j] = raw_f4(boneBuf, pOff0 + 0u);
            bP1[j] = raw_f4(boneBuf, pOff0 + 16u);
            bP2[j] = raw_f4(boneBuf, pOff0 + 32u);
        }
#endif
        [unroll]
        for (uint j = 0u; j < WORLD_AT_ONCE; ++j)
        {
            uint k = turn + j;
            if (tid + k >= numVerts)
            {
                break;
            }
            precise float4 cM0 = bC0[j];
            precise float4 cM1 = bC1[j];
            precise float4 cM2 = bC2[j];
            float4 pM0 = bP0[j];
            float4 pM1 = bP1[j];
            float4 pM2 = bP2[j];
            float4 col0 = col0Of[k];
            uint col0AlphaByte = col0Alpha[k];
            uint layerId = layerOf[k];
            uint matHalfWord = matHalfOf[k];

            uint2 rawPos = v[k].pos;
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

            uint col1Raw = v[k].col1;
            float4 col1 = unpack_unorm8x4(col1Raw);
            uint col1AlphaByte = col1Raw >> 24u;
            float3 col2 = unpack_unorm8x3(v[k].col2);
            float uvScale = posH1.w;
            float2 uv0 = uv_from(vbHdr0.w, v[k].uvA.xy, uvScale);
            float2 uv1 = uv_from(uv1Desc,  v[k].uvA.zw, uvScale);
            float2 uv2 = uv_from(vbHdr2.w, v[k].uvB.xy, uvScale);
            float2 uv3 = uv_from(uv3Desc,  v[k].uvB.zw, uvScale);
            uint packedNT = v[k].nt;
            float3 localN, localT;
            float bitanSign;
            decode_tbn(packedNT, localN, localT, bitanSign);
            uint secRaw = v[k].sec;
            float4 secUnorm = unpack_2_10_10_10_unorm(secRaw);
            float3 secLocalT = mad(secUnorm.xyz, 2.0f, -1.0f);
            float  secSign   = mad(secUnorm.w, 2.0f, -1.0f);

            uint d = matFlagOf[k];
                uint hiByte  = (d << 24u) - 0x01000000u;
                uint midByte = (((d << 8u) & 0x00ff0000u) + 0x00ff0000u) & 0x00ff0000u;
            bool whole = (dmgBitsOf[k] & (1u << (col0AlphaByte & 31u))) == 0u;
            uint dmgHiMid = select(whole, hiByte | midByte, 0xffff0000u);
            uint col3Packed = (col1AlphaByte << 8u) | layerId | dmgHiMid;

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

            precise float4 clipPos = float4(
                cVP3.x + ((cVP2.x * worldPos.z) + ((cVP1.x * worldPos.y) + (cVP0.x * worldPos.x))),
                cVP3.y + ((cVP2.y * worldPos.z) + ((cVP1.y * worldPos.y) + (cVP0.y * worldPos.x))),
                cVP3.z + ((cVP2.z * worldPos.z) + ((cVP1.z * worldPos.y) + (cVP0.z * worldPos.x))),
                cVP3.w + ((cVP2.w * worldPos.z) + ((cVP1.w * worldPos.y) + (cVP0.w * worldPos.x)))
            );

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

            float4 prevWorld = float4(
                prevW3.x + mad(prevW2.x, prevSkinPos.z, mad(prevW1.x, prevSkinPos.y, lmul2(prevW0.x, prevSkinPos.x))),
                prevW3.y + mad(prevW2.y, prevSkinPos.z, mad(prevW1.y, prevSkinPos.y, lmul2(prevW0.y, prevSkinPos.x))),
                prevW3.z + mad(prevW2.z, prevSkinPos.z, mad(prevW1.z, prevSkinPos.y, lmul2(prevW0.z, prevSkinPos.x))),
                prevW3.w + mad(prevW2.w, prevSkinPos.z, mad(prevW1.w, prevSkinPos.y, lmul2(prevW0.w, prevSkinPos.x)))
            );

            precise float prevClipX = mad(pVP3.x, prevWorld.w, mad(pVP2.x, prevWorld.z, mad(pVP1.x, prevWorld.y, lmul2(pVP0.x, prevWorld.x)))) * 0.5f;
            precise float prevClipY = -0.5f * mad(pVP3.y, prevWorld.w, mad(pVP2.y, prevWorld.z, mad(pVP1.y, prevWorld.y, lmul2(pVP0.y, prevWorld.x))));
            precise float prevClipZ = mad(pVP3.z, prevWorld.w, mad(pVP2.z, prevWorld.z, mad(pVP1.z, prevWorld.y, lmul2(pVP0.z, prevWorld.x))));
            precise float prevClipW = mad(pVP3.w, prevWorld.w, mad(pVP2.w, prevWorld.z, mad(pVP1.w, prevWorld.y, lmul2(pVP0.w, prevWorld.x))));

            precise float4 tc19 = float4(
                lmul2(mvScale.x, prevClipX),
                lmul2(mvScale.y, prevClipY),
                prevClipZ,
                prevClipW
            );

            float alphaBase    = saturate(f16tof32(matHalfWord >> 16u) + saturate(localN.z));

            float3 outCol0Rgb = select(colorMode == 2u, col2, select(colorMode == 1u, col1.xyz, col0.xyz));
            float  outCol0A   = select(colorMode == 1u, col1.w, select(colorMode == 0u, col0.w, alphaBase));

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
            verts[tid + k] = o;
        }
    }
}
