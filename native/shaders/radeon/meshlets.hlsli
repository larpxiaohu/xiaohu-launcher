// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

#define LAST_SLOT 606782
#define LAST_BYTE 0x7fffffc0
#define LAST_ENTRY 134217727
#define TILE 32.0
#define PER_AXIS 0.0317460336
#define PER_STEP 0.000488400517

ByteAddressBuffer shiftBuf : register(t253, space1);
#ifndef FAR_AT
#define FAR_AT t0
#endif
Texture2D<float4> farTex : register(FAR_AT, space2);
RWByteAddressBuffer countBuf : register(u0, space2);
RWBuffer<float4> listBuf : register(u1, space2);

struct Place
{
    float3 x;
    float3 y;
    float3 z;
    float3 at;
};

struct Piece
{
    float3 middle;
    float reach;
    float3 way;
    float spread;
    bool faces;
};

struct Square
{
    int2 from;
    int2 count;
    int finer;
    float per;
    float2 size;
};

struct Block
{
    ByteAddressBuffer bytes;
    uint shift;
};

Block Opened(uint slot)
{
    Block block;
    slot = min(slot, LAST_SLOT);
    block.bytes = ResourceDescriptorHeap[slot];
    block.shift = shiftBuf.Load(slot << 2);
    return block;
}

uint In(uint at, uint shift) { return min(max(at, at + shift), LAST_BYTE); }

float3 Turned(Place place, float3 v) { return mad(v.z, place.z, mad(v.y, place.y, v.x * place.x)); }

Place PlaceAt(Block block, uint at)
{
    at = In(at, block.shift);
    float4 a = asfloat(block.bytes.Load4(at));
    float4 b = asfloat(block.bytes.Load4(at + 16));
    float4 c = asfloat(block.bytes.Load4(at + 32));
    Place place;
    place.x = a.xyz;
    place.y = b.xyz;
    place.z = c.xyz;
    place.at = float3(a.w, b.w, c.w);
    return place;
}

float2 Tile(uint packed) { return float2(int(packed << 16) >> 16, int(packed) >> 16); }

float3 FromCamera(float3 at, float4 camera)
{
    float2 tile = trunc(at.xy / TILE);
    return float3(mad(TILE, tile - Tile(asuint(camera.w)), mad(-TILE, tile, at.xy - camera.xy)), at.z - camera.z);
}

float Squared(float3 v) { return mad(v.z, v.z, mad(v.y, v.y, v.x * v.x)); }

Piece Read(Place place, uint4 words)
{
    Piece piece;
    float step = float(1u << ((words.z >> 28) + 7));
    float3 cell = float3(words.z & 4095, (words.z >> 12) & 4095, words.w & 4095);
    piece.middle = Turned(place, mad(step * PER_STEP, cell, -step)) + place.at;
    piece.reach = sqrt(max(max(Squared(place.x), Squared(place.y)), Squared(place.z))) * f16tof32(words.x >> 16);

    uint turn = words.w >> 14;
    piece.faces = turn != 0;
    float2 a = mad(PER_AXIS, float2(turn & 63, (turn >> 6) & 63), -1.0);
    float up = (1.0 - abs(a.x)) - abs(a.y);
    float fold = saturate(-up);
    a += select(a >= 0.0, -fold, fold);
    float3 way = float3(a, up) * rsqrt(mad(up, up, mad(a.x, a.x, a.y * a.y)));
    way = Turned(place, way);
    piece.way = way * rsqrt(mad(way.z, way.z, mad(way.x, way.x, way.y * way.y)));
    piece.spread = mad(PER_AXIS, float(turn >> 12), -1.0);
    return piece;
}

bool FacesUs(Piece piece, float3 eye, float3 sun, bool toSun)
{
    float3 to = toSun ? sun : piece.middle - eye;
    float along = mad(to.z, piece.way.z, mad(to.x, piece.way.x, to.y * piece.way.y));
    return !piece.faces || (toSun ? along > piece.spread : along < mad(piece.spread, -sqrt(Squared(to)), piece.reach));
}

float Past(float4 plane, float3 at)
{
    float per = rsqrt(mad(plane.z, plane.z, mad(plane.w, plane.w, mad(plane.x, plane.x, plane.y * plane.y))));
    return mad(at.z, per * plane.z, mad(per, plane.w, mad(at.x, per * plane.x, at.y * (per * plane.y))));
}

bool InView(Piece piece, float4 view[4], float4 lens[4])
{
    float3 at = mad(piece.middle.z, view[2].xyz, mad(piece.middle.y, view[1].xyz, piece.middle.x * view[0].xyz)) + view[3].xyz;
    float4 depth = float4(lens[0].w, lens[1].w, lens[2].w, lens[3].w);
    float4 across = float4(lens[0].x, lens[1].x, lens[2].x, lens[3].x);
    float4 up = float4(lens[0].y, lens[1].y, lens[2].y, lens[3].y);
    float least = min(min(Past(depth + across, at), Past(depth - across, at)), min(Past(depth - up, at), Past(depth + up, at)));
    return piece.reach > 0.0 && least >= -piece.reach;
}

float Whole(float x) { return asfloat(asuint(x) & 0x7f800000); }

int Doublings(float x) { return int((asuint(x) + 0x7fffff) >> 23) - 127; }

float Halved(int times) { return asfloat(uint(max(127 - times, 0)) << 23); }

Square Covered(float2 least, float2 most, float2 screen)
{
    Square square;
    square.size = float2(Whole(screen.x * 0.5), Whole(screen.y * 0.5));
    float2 first = floor(square.size * float2(mad(least.x, 0.5, 0.5), mad(most.y, -0.5, 0.5)));
    float2 last = ceil(square.size * float2(mad(most.x, 0.5, 0.5), mad(least.y, -0.5, 0.5)));
    int level = max(Doublings(max(last.x - first.x, last.y - first.y)) - 1, 0);
    square.finer = max(level - 1, 0);
    square.per = Halved(square.finer);
    square.from = int2(floor(square.per * first));
    square.count = int2(ceil(square.per * last)) - square.from;
    if (any(square.count > 4))
    {
        square.finer = level;
        square.per = Halved(level);
        square.from = int2(floor(square.per * first));
        square.count = int2(ceil(square.per * last)) - square.from;
    }
    return square;
}

struct Texels
{
    float2 first;
    float2 last;
    uint level;
};

// A level the picture doesn't have is nought wide: `last` is -1 then, and every load gives nought (nothing is hidden).
Texels FirstTexel(Square square)
{
    Texels texels;
    texels.level = uint(square.finer);
    uint2 held;
    uint levels;
    farTex.GetDimensions(texels.level, held.x, held.y, levels);
    texels.first = floor(mad((float2(square.from) + 0.5) * rcp(floor(square.per * square.size)), float2(held), -0.5));
    texels.last = float2(held) - 1.0;
    return texels;
}

bool Uncovered(Piece piece, float4 sight[4], float2 screen)
{
    float3 low = piece.middle - piece.reach;
    float3 high = piece.middle + piece.reach;
    float4 xs[2] = {sight[0] * low.x, sight[0] * high.x};
    float nearest = -1.0;
    float2 least = 1.0;
    float2 most = -1.0;
    [unroll] for (uint i = 0; i < 8; ++i)
    {
        float4 at = mad(sight[2], i & 4 ? high.z : low.z, mad(sight[1], i & 2 ? high.y : low.y, xs[i & 1])) + sight[3];
        float per = rcp(at.w);
        nearest = max(nearest, at.z <= at.w ? at.z * per : 1.0);
        least = min(least, at.xy * per);
        most = max(most, at.xy * per);
    }
    if (!(nearest < 1.0))
        return true;

    Square square = Covered(least, most, screen);
    Texels texels = FirstTexel(square);
    int4 x = int4(min(max(texels.first.x + float4(min(int4(0, 1, 2, 3), square.count.x - 1)), 0.0), texels.last.x));
    int4 y = int4(min(max(texels.first.y + float4(min(int4(0, 1, 2, 3), square.count.y - 1)), 0.0), texels.last.y));
    float shut = 1.0;
    [unroll] for (uint j = 0; j < 16; ++j)
        shut = min(shut, farTex.Load(int3(x[j & 3], y[j >> 2], texels.level)).x);
    return nearest >= (all(square.count > 0) ? shut : 1.0);
}

uint Counted(bool kept, uint at)
{
    uint count = WaveActiveCountBits(kept);
    uint first = 0;
    if (count != 0 && WaveIsFirstLane())
        countBuf.InterlockedAdd(at, count, first);
    return WaveReadLaneFirst(first) + WavePrefixCountBits(kept);
}

void List(bool kept, uint counter, uint start, uint name)
{
    uint at = start + Counted(kept, counter);
    if (kept)
        listBuf[min(at, LAST_ENTRY)] = asfloat(name).xxxx;
}

bool Kept(Piece piece, uint tests, float3 eye, float3 sun, bool toSun, float4 view[4], float4 lens[4], float4 sight[4], float2 screen)
{
    bool kept = (!(tests & 1) || FacesUs(piece, eye, sun, toSun)) && (!(tests & 2) || InView(piece, view, lens));
    if (kept && (tests & 4))
        kept = Uncovered(piece, sight, screen);
    return kept;
}
