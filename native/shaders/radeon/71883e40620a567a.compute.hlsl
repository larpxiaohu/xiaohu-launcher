// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };
cbuffer PassCb : register(b128, space1) { float4 passCb[4096]; };
cbuffer PastCb : register(b129, space1) { float4 pastCb[4096]; };

ByteAddressBuffer lightBuf : register(t128, space1);
ByteAddressBuffer eyeBuf : register(t129, space1);
ByteAddressBuffer wasLightBuf : register(t130, space1);

Texture2D<float4> colourTex : register(t0, space2);
Texture2D<float4> depthTex : register(t1, space2);
Texture2D<uint4> cellTex : register(t2, space2);
Texture2D<float4> pastDepthTex : register(t3, space2);
Texture2D<float4> pastNormalTex : register(t4, space2);
Texture2D<uint4> flagTex : register(t11, space2);
Texture2D<float4> moveTex : register(t6, space2);
Texture2D<float4> toneTex : register(t7, space2);
Buffer<uint4> tileBuf : register(t8, space2);
Texture2D<float4> hitTex : register(t9, space2);
Texture2D<uint4> classTex : register(t5, space2);
Texture2D<uint4> pastNoteTex : register(t10, space2);
Texture2D<float4> pastColourTex : register(t12, space2);
Texture2D<float4> normalTex : register(t13, space2);

RWByteAddressBuffer countBuf : register(u0, space2);
RWBuffer<uint4> laterBuf : register(u1, space2);
RWTexture2D<uint4> noteOut : register(u2, space2);
RWTexture2D<uint4> packedOut : register(u3, space2);
RWTexture2D<float4> plainOut : register(u4, space2);

groupshared float4 cells[144];
groupshared uint later;

static const float FAR = 3.40282347e+38;
static const uint EMPTY = 0x7c007c00;
static const uint BROKEN = 0xfc007c00;

uint Nudge(uint i) { return ((ud[2].w >> (i << 1)) & 3) << 2; }

#define PASS(o) (passCb[(o) >> 4][((o) >> 2) & 3])
#define PAST(o) (pastCb[(o) >> 4][((o) >> 2) & 3])
#define EYE(o) (Nudge(1) + (o))

float F16(float x) { return f16tof32(f32tof16(x)); }

float3 Open(float3 texel)
{
    uint bits = (uint(255.0 * texel.y) << 8 | uint(255.0 * texel.x)) | uint(255.0 * texel.z) << 16;
    float x = mad(0.000488400517, float(bits & 4095), -1.0);
    float y = mad(0.000488400517, float((bits >> 12) & 4095), -1.0);
    float z = (1.0 - abs(x)) - abs(y);
    float t = saturate(-z);
    return float3((x >= 0.0 ? -t : t) + x, (y >= 0.0 ? -t : t) + y, z);
}

float Per(float3 v) { return rsqrt(mad(v.z, v.z, mad(v.x, v.x, v.y * v.y))); }

float3 Toned(float3 c, float light, float white)
{
    float both = light * (c.z + c.x);
    float gap = light * ((c.x - c.z) * 0.5);
    c = c * light;
    float inverse = 1.0 / mad(mad(asfloat(0x3d93a92a), c.z, mad(asfloat(0x3e59999a), c.x, asfloat(0x3f372474) * c.y)), white, 1.0);
    c = c * inverse;
    float3 t = float3(mad(0.25, inverse * both, 0.5 * c.y), gap * inverse, mad(-0.25, c.z, mad(c.y, 0.5, -(0.25 * c.x))));
    return select(inverse == 0.0, 0.0, t);
}

float Odd(float p, float c)
{
    float s = p + c;
    float t = s - p;
    float e = (p - (s - t)) + (c - t);
    uint bits = asuint(s);
    uint gap = asuint(e);
    bool off = and((gap & 0x7fffffff) - 1 < 0x7f7fffff, (bits & 1) == 0);
    return asfloat(select(off, select(int(bits ^ gap) < 0, bits - 1, bits + 1), bits));
}

int2 Seen(float3 p)
{
    float w = PAST(0x1dc) + mad(PAST(0x1cc), p.z, mad(PAST(0x1bc), p.y, PAST(0x1ac) * p.x));
    float x = PAST(0x1d0) + mad(PAST(0x1c0), p.z, mad(PAST(0x1b0), p.y, PAST(0x1a0) * p.x));
    float y = PAST(0x1d4) + mad(PAST(0x1c4), p.z, mad(PAST(0x1b4), p.y, PAST(0x1a4) * p.x));
    float inverse = 1.0 / w;
    return int2(int(round(mad(PASS(0x30), mad(x * inverse, 0.5, 0.5), -0.5))),
                int(round(mad(mad(y * inverse, -0.5, 0.5), PASS(0x34), -0.5))));
}

struct Past
{
    float4 n;
    float depth;
    float miss;
};

Past Look(int2 at, float3 from)
{
    Past p;
    float4 texel = pastNormalTex.Load(int3(at, 0));
    p.depth = pastDepthTex.Load(int3(at, 0)).x;
    float3 n = Open(texel.xyz);
    n = n * Per(n);
    p.n = float4(n, texel.w);
    float x = mad((float(at.x) + 0.5) * 2.0, PASS(0x38), -1.0);
    float y = mad(-((float(at.y) + 0.5) * 2.0), PASS(0x3c), 1.0);
    float3 d;
    d.x = mad(PASS(0x1b0), x, mad(PASS(0x1b4), y, PASS(0x1b8)));
    d.y = mad(PASS(0x1c0), x, mad(PASS(0x1c4), y, PASS(0x1c8)));
    d.z = mad(PASS(0x1d0), x, mad(PASS(0x1d4), y, PASS(0x1d8)));
    float unit = Per(d);
    float3 to = mad(abs(p.depth), -d, from);
    float twice = mad(unit * d.z, n.z, mad(unit * d.x, n.x, (unit * d.y) * n.y)) * 2.0;
    float3 bounce = mad(unit, d, -(twice * n));
    float square = mad(to.z, to.z, mad(to.x, to.x, to.y * to.y));
    float along = mad(bounce.z, to.z, mad(bounce.x, to.x, bounce.y * to.y));
    p.miss = abs(mad(-sqrt(square), along, square));
    return p;
}

float Length(float3 v) { return sqrt(mad(v.z, v.z, mad(v.y, v.y, v.x * v.x))); }

float Short(float3 dp) { return 1.0 / max(asfloat(0x3951b717), Length(dp)); }

// What is known of the reflection at place `p` of the smaller picture: its colour, and the pixel it was made for.
float4 Cell(int2 p, int2 small, uint ratio, float light, float white)
{
    p = min(max(p, 0), small - 1);
    uint2 spot = uint2(p) * ratio;
    uint word = cellTex.Load(int3(p, 0)).x;
    float deep = depthTex.Load(int3(spot, 0)).x;
    bool plain = word == 0xffffffff;
    spot += select(plain, 0, uint2((word >> 24) & 1, (word >> 25) & 1));
    float3 c = colourTex.Load(int3(spot, 0)).xyz;
    c = Toned(select(and(plain, !(abs(deep) > 0.0)), 0.0, c), light, white);
    bool some = any(abs(c) > 0.0);
    uint place = f32tof16(float(spot.y)) << 16 | f32tof16(float(spot.x));
    place = some ? place : isnan(c.x) ? BROKEN : EMPTY;
    return float4(select(some, c, 0.0), asfloat(place));
}

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    uint2 local = uint2((index & 1) | ((index >> 1) & 6), ((index >> 1) & 1) | ((index >> 3) & 6));
    if (index == 0)
        later = 0;

    uint number = group.x + ud[2].z;
    uint tile = tileBuf[number >> 2].x;
    float tone = toneTex.Load(int3(0, 0, 0)).x;
    float2 light = asfloat(lightBuf.Load2(Nudge(0)));
    uint2 corner = uint2(tile & 0xffff, tile >> 16) + (uint2(number & 1, (number >> 1) & 1) << 3);
    uint2 pixel = corner + local;
    float2 uv = float2(PASS(0x38), PASS(0x3c)) * (float2(int2(pixel)) + 0.5);
    float2 small = float2(PASS(0x0), PASS(0x4));
    int2 low = int2(small * uv);
    float ratio = round(PASS(0x30) * (1.0 / PASS(0x0)));
    int2 origin = int2((float2(corner) + 0.5) * (1.0 / ratio)) - 2;
    float white = PASS(0x90) * tone;

    // (Eight by eight hold what the group's pixels look at while two of them or more share a reflection evenly. Otherwise it is twelve by twelve.)
    uint wide = and(ratio >= 2.0, all(float2(PASS(0x30), PASS(0x34)) == small * ratio)) ? 8 : 12;
    [loop] for (uint cell = index; cell < wide * wide; cell += 64)
        cells[cell] = Cell(origin + int2(cell / wide, cell % wide), int2(small), uint(ratio), light.x, white);
    GroupMemoryBarrierWithGroupSync();

    uint flags = flagTex.Load(int3(pixel, 0)).y;
    uint kind = classTex.Load(int3(pixel, 0)).y & 7;
    float z = depthTex.Load(int3(pixel, 0)).x;
    float4 texel = normalTex.Load(int3(pixel, 0));
    float4 hit = hitTex.Load(int3(low, 0));
    float2 move = moveTex.Load(int3(pixel, 0)).xy;
    float4 eye0 = asfloat(eyeBuf.Load4(EYE(0x8)));
    float4 eye1 = asfloat(eyeBuf.Load4(EYE(0x18)));
    float3 eye2 = asfloat(eyeBuf.Load3(EYE(0x28)));
    float2 eye3 = asfloat(eyeBuf.Load2(EYE(0x4c)));
    float wasLight = asfloat(wasLightBuf.Load(Nudge(2)));

    bool outside = or(int(PASS(0x30)) <= int(pixel.x), int(PASS(0x34)) <= int(pixel.y));
    bool other = (flags & 4) != 0;
    bool ok = !or(or(outside, other), flags == 0);
    uint lane = WaveGetLaneIndex();
    uint3 beside = lane ^ uint3(1, 2, 3);
    uint oks = WaveReadLaneAt(uint(ok), beside.x) & WaveReadLaneAt(uint(ok), beside.y) & WaveReadLaneAt(uint(ok), beside.z);

    float2 screen = float2(mad(uv.x, 2.0, -1.0), mad(1.0 - uv.y, 2.0, -1.0));
    float3 dir;
    dir.x = mad(eye0.z, screen.x, mad(screen.y, eye0.w, eye1.x));
    dir.y = mad(eye1.y, screen.x, mad(screen.y, eye1.z, eye1.w));
    dir.z = mad(eye2.x, screen.x, mad(screen.y, eye2.y, eye2.z));
    float depth = eye0.x * (1.0 / ((eye0.y + 1.0) - z));
    float3 place = dir * depth;
    float3 open = Open(texel.xyz);
    float per = Per(open);
    float3 n = per * open;
    float rough = texel.w;
    float3 nx = WaveReadLaneAt(n, beside.x) - n, px = WaveReadLaneAt(place, beside.x) - place;
    float3 ny = WaveReadLaneAt(n, beside.y) - n, py = WaveReadLaneAt(place, beside.y) - place;
    float3 nd = WaveReadLaneAt(n, beside.z) - n, pd = WaveReadLaneAt(place, beside.z) - place;

    [branch] if (or(index == 0, ok)) {
        float dist = abs(hit.x);
        float3 h = hit.yzw;
        float ahead = mad(PAST(0xa8), h.z, mad(PAST(0xa0), h.x, PAST(0xa4) * h.y));

        uint a = (pixel.y & ~1u) * 0x19660d + 0x3c6ef35f;
        uint b = (a + (pixel.x & ~1u)) * 0x19660d + 0x3c6ef35f;
        a = b * 0x19660d + a;
        a ^= a >> 16;
        b = ((b >> 16) ^ b) + a * 0x19660d;
        a = b * 0x19660d + a;
        b = ((b >> 16) ^ b) + asuint(PASS(0x200));
        a = ((a >> 16) ^ a) + asuint(PASS(0x204));
        bool mine = or((((b ^ pixel.x) | (a ^ pixel.y)) & 1) == 0, PASS(0x30) == PASS(0x0));

        int2 middle = clamp(low - origin, 2, int(wide) - 3);
        int base = middle.x * int(wide) + middle.y;
        float2 here = float2(F16(float(int(pixel.x))), F16(float(int(pixel.y))));
        float3 mean = 0.0, second = 0.0;
        float weight = 0.0;
        float4 own = 0.0;
        [unroll] for (int dx = -2; dx <= 2; ++dx)
            [unroll] for (int dy = -2; dy <= 2; ++dy) {
                float4 cell = cells[base + dx * int(wide) + dy];
                if (dx == 0 && dy == 0)
                    own = cell;
                float2 q = float2(f16tof32(asuint(cell.w)), f16tof32(asuint(cell.w) >> 16)) - here;
                float w = F16(1.0 / mad(mad(q.y, q.y, q.x * q.x), 5.0, 1.0));
                mean = mad(w, cell.xyz, mean);
                second = mad(cell.xyz * cell.xyz, w, second);
                weight = F16(w + weight);
            }

        bool has = and(mine, asuint(own.w) < 0x7c000000);
        float iw = 1.0 / weight;
        float3 M = (weight > 0.0 ? iw : 0.0) * mean;
        float3 S = sqrt(abs(mad(iw, second, -(M * M))));
        float3 cur = select(and(0.0 < weight, !has), M, select(mine, own.xyz, 0.0));
        cur.x = and(mine, and(asuint(own.w) == BROKEN, !(0.0 < weight))) ? asfloat(0x7fc00000) : cur.x;

        float s = n.z >= 0.0 ? 1.0f : -1.0f;
        float iz = 1.0 / mad(per, open.z, s);
        float ay = n.y * iz;
        float e1 = ay * n.x;
        float t28 = n.x * s;
        float t29 = ay * n.y - s;
        float t30 = e1 * s;
        float t36 = mad(n.x * iz, t28, -1.0);

        float bend = mad(Length(nd), Short(pd), mad(Length(ny), Short(py), Length(nx) * Short(px)));
        bend = oks != 0 ? asfloat(0x3eaaaaab) * bend : 0.0;

        float unit = rsqrt(mad(dir.z, dir.z, mad(dir.x, dir.x, dir.y * dir.y)));
        float hn = mad(h.z, n.z, mad(h.x, n.x, h.y * n.y)) * 2.0;
        float3 hr = mad(n, -hn, h);
        float vn = mad(unit * dir.z, n.z, mad(unit * dir.x, n.x, (unit * dir.y) * n.y)) * 2.0;
        float3 R = mad(unit, dir, -(vn * n));
        float3 from = mad(R, dist, float3(PASS(0x1e0), PASS(0x1e4), PASS(0x1e8)) + (place - h));
        float3 D = R * dist;
        float al = mad(n.z, D.z, mad(n.y, D.y, D.x * n.x));
        float tu = mad(t28, D.z, mad(t30, D.y, D.x * t36));
        float tv = mad(n.y, D.z, mad(t29, D.y, D.x * e1));
        float m = 1.0 / mad(2.0 * bend, al, 1.0);
        tu = m * tu;
        tv = m * tv;
        float an = al * m;
        float3 q;
        q.x = (mad(-an, n.x, mad(tv, e1, tu * t36)) + place.x) - hr.x;
        q.y = (mad(-an, n.y, mad(tv, t29, tu * t30)) + place.y) - hr.y;
        q.z = (mad(-an, n.z, mad(tv, n.y, tu * t28)) + place.z) - hr.z;

        int2 one = Seen(q);
        int2 two = int2(int(round(mad(mad(eye3.x, move.x, uv.x), PASS(0x30), -0.5))),
                        int(round(mad(mad(eye3.y, move.y, uv.y), PASS(0x34), -0.5))));
        int2 three = Seen(dir * (dist + depth));
        uint2 size = uint2(PASS(0x30), PASS(0x34));
        Past p1 = Look(one, from);
        Past p2 = Look(two, from);
        Past p3 = Look(three, from);

        bool found = all(uint2(one) < size);
        float best = found ? p1.miss : FAR;
        int2 was = one;
        bool straight = true;
        float4 pastN = p1.n;
        float pastZ = p1.depth;
        bool in2 = all(uint2(two) < size), in3 = all(uint2(three) < size);
        bool take = and(in2, p2.miss < best);
        best = select(in2, min(p2.miss, best), best);
        was = select(take, two, was);
        straight = take ? two.y == 0 : straight;
        pastN = select(take, p2.n, pastN);
        pastZ = take ? p2.depth : pastZ;
        found = or(found, take);
        take = and(in3, p3.miss < best);
        best = select(in3, min(p3.miss, best), best);
        was = select(take, three, was);
        straight = take ? three.y == 0 : straight;
        pastN = select(take, p3.n, pastN);
        pastZ = take ? p3.depth : pastZ;
        found = or(found, take);

        float3 H = pastColourTex.Load(int3(was, 0)).xyz;
        uint note = pastNoteTex.Load(int3(was, 0)).x;
        found = and(found, any(abs(H) > 0.0));
        H = Toned(H, wasLight, white);
        float reach = asfloat(0x3e19999a) * max(asfloat(0x3727c5ac), depth);
        float gap = min(abs(abs(pastZ) - depth), abs(PASS(0x304) + ((-depth - ahead) + abs(pastZ))));
        bool same = and(and(found, asuint(PASS(0x274)) != 0), and(gap < reach, kind == ((note >> 13) & 7)));

        float dn = mad(n.z, pastN.z, mad(n.x, pastN.x, n.y * pastN.y));
        float r1 = saturate(-50.0 * (abs(rough - pastN.w) + asfloat(0xbca3d70a)));
        float r2 = saturate(asfloat(0x42c8000d) * (dn + asfloat(0xbf7d70a4)));
        float conf = F16(r1 * r2);
        float c1 = F16(saturate(((best + asfloat(0xbd4ccccd)) + saturate(5.0 * rough)) * asfloat(0x3f86bca2)));
        conf = dist != 10000.0 ? F16(Odd(c1 * F16(1.0 - conf), conf)) : conf;
        conf = straight ? conf : 1.0;

        float t = white == 0.0 ? 0.0 : white * S.x;
        float t1 = max(PASS(0x194), max(max(t, asfloat(0x3ecccccd)), PASS(0x284)));
        int cap = min(asint(PASS(0x80)), 31);
        bool behind = 0.0 > pastZ;
        uint n0 = (note >> 10) & 7;
        float old = behind ? 0.0 : asfloat(0x3c010204) * float(note & 0x7f);
        int count = min(cap, (or(behind, n0 == 0) ? cap : int(n0)) + 1);
        float k1 = F16(conf + 1.0);
        float k2 = F16(mad(conf, 2.0, 2.0));
        float dv = (k2 - k1) * S.x;
        float ex = mad(-k1, S.x, abs(H.x - M.x));
        float t2 = mad(asfloat(0x3f666666), old - t, t);
        float per1 = 1.0 / dv;
        precise float part = or(ex == 0.0, per1 == 0.0) ? 0.0 : -ex * per1;
        float trust = saturate(part + 1.0);
        float limit = has ? 1.0 - 1.0 / float(min(cap, int(1u << uint(count - 1)))) : asfloat(0x3f7ae148);
        float f = max(0.25, trust * limit);
        float ly = mad(float(was.y) + 0.5, PASS(0x3c), -uv.y);
        float lx = mad(PASS(0x38), float(was.x) + 0.5, -uv.x);
        float len = sqrt(mad(lx, lx, ly * ly));
        float g = mad(PASS(0x8c) - PASS(0x88), saturate(t2 + t2), PASS(0x88));
        float3 lo = mad(-g, S, M), hi = mad(g, S, M);
        float3 held = max(min(max(lo, hi), H), min(lo, hi));
        float3 bound = mad(H - held, saturate(50.0 * -len + 1.0) * trust, held);
        H = select(asuint(PASS(0xa0)) != 0, bound, H);
        float3 result = select(same, mad(H - cur, f, cur), M);
        t = same ? t2 : t1;
        count = same ? count : 1;

        [branch] if (!or(flags == 0, other)) {
            float3 c;
            c.x = (result.y + result.x) - result.z;
            c.y = result.z + result.x;
            c.z = (result.x - result.y) - result.z;
            float inverse = 1.0 / mad(-mad(asfloat(0x3d93a92a), c.z, mad(asfloat(0x3e59999a), c.x, asfloat(0x3f372474) * c.y)), white, 1.0);
            c = light.y * (inverse * c);
            [branch] if (asuint(PASS(0x2a0)) != 0) {
                float3 v = min(max(c, 0.0), 65408.0);
                float top = max(max(max(asfloat(0x37800000), v.x), v.y), v.z);
                uint scale = (asuint(top) + 0x07804000) & 0x7f800000;
                uint3 bits = asuint(asfloat(scale) + v);
                packedOut[pixel] = ((bits.z << 18) | ((scale << 4) + 0x10000000)) | (bits.y << 9) | (bits.x & 0x1ff);
            } else
                plainOut[pixel] = float4(c, 0.0);
            noteOut[pixel] = (min(7u, uint(count)) << 10) | (kind << 13) | uint(127.0 * saturate(t));
        }
        if (and(!other, PASS(0x284) < saturate(200.0 * (rough + asfloat(0xbc23d70a))) * t))
            later = 1;
    }

    GroupMemoryBarrierWithGroupSync();
    if (index == 0) {
        uint more = later;
        if (!and(asuint(PASS(0x288)) != 0, more == 0)) {
            uint slot;
            countBuf.InterlockedAdd((ud[2].w >> 30) << 2, 1, slot);
            laterBuf[slot] = ((pixel.y >> 3) * uint(0.125 * PASS(0x30)) + (pixel.x >> 3)) | (more << 24);
        }
    }
}
