// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

#define FAR_AT t1
#include "meshlets.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };
cbuffer SightCb : register(b128, space1) { float4 sightCb[4096]; };
ByteAddressBuffer frameBuf : register(t128, space1);
ByteAddressBuffer batchBuf : register(t0, space2);
Buffer<float4> startBuf : register(t2, space2);

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint thread : SV_GroupIndex)
{
    uint4 batch = batchBuf.Load4(In((ud[1].y + group.x + ud[2].y) << 4, (ud[2].z >> 28) & 12));
    uint bucket = (batch.z >> 24) << 10 | batch.y >> 22;
    uint counter = In(bucket * (ud[1].z & 0x3ffffff), (ud[2].z >> 26) & 12);
    uint start = asuint(startBuf.Load(bucket).x);
    if (start == 0xffffffff)
    {
        Counted(true, counter);
        return;
    }
    Block things = Opened(batch.y & 0x1fffff);
    Block mesh = Opened(batch.x & 0x1fffff);
    uint index = (batch.w & 0xffff) + thread;
    uint count = mesh.bytes.Load(In(0, mesh.shift)) & 0x1ffff;
    uint4 words = mesh.bytes.Load4(In(12 + (index << 4), mesh.shift));
    if (count <= index)
        return;

    uint tests = batch.x >> 21;
    bool kept = !(tests & 7);
    if (!kept)
    {
        Place place = PlaceAt(things, (batch.z & 0xffffff) << (batch.y & 0x200000 ? 6 : 4));
        place.at = FromCamera(place.at, sightCb[13]);
        float4 view[4] = {sightCb[0], sightCb[1], sightCb[2], sightCb[3]};
        float4 lens[4] = {sightCb[4], sightCb[5], sightCb[6], sightCb[7]};
        float4 sight[4] = {sightCb[22], sightCb[23], sightCb[24], sightCb[25]};
        float2 screen = asfloat(frameBuf.Load2(((ud[2].z & 3) << 2) + 0x44));
        bool toSun = (tests | ud[1].z >> 23) & 8;
        kept = Kept(Read(place, words), tests, 0.0, sightCb[10].xyz, toSun, view, lens, sight, screen);
    }
    List(kept, counter, (start << 4) & 0x7fff0, (batch.w & 0xffff0000) | index);
}
