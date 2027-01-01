// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer RuleCb : register(b128, space1) { uint4 ruleCb[4096]; };

ByteAddressBuffer gridBuf : register(t128, space1);
ByteAddressBuffer exposureBuf : register(t129, space1);
ByteAddressBuffer viewBuf : register(t130, space1);
ByteAddressBuffer pastExposureBuf : register(t131, space1);

ByteAddressBuffer headBuf : register(t0, space2);
ByteAddressBuffer pastHeadBuf : register(t1, space2);
Texture2D<float4> lightTex : register(t2, space2);
Texture2D<float4> reachTex : register(t3, space2);
Buffer<uint4> pastGlowBuf : register(t4, space2);
Buffer<uint4> pastAgeBuf : register(t5, space2);
Buffer<uint4> pastMeanBuf : register(t6, space2);
Buffer<uint4> glowBuf : register(t7, space2);
Texture2D<float4> pastLightTex : register(t8, space2);
Texture2D<float4> pastReachTex : register(t9, space2);
Texture2D<float4> toneTex : register(t10, space2);
Texture2D<float4> motionTex : register(t11, space2);

RWBuffer<uint4> noteOut : register(u0, space2);
RWBuffer<uint4> glowOut : register(u1, space2);
RWBuffer<uint4> ageOut : register(u2, space2);
RWTexture2D<float4> lightOut : register(u3, space2);
RWTexture2D<float4> lightPackedOut : register(u4, space2);

SamplerState softSamp : register(s0, space0);

#define LAYERS 8
#define PAST 32
#define SPARE 64
#define BATCH 4
#define LAST_TEXEL 134217727

uint Nudge(uint i) { return ((ud[1].w >> (i << 1)) & 3) << 2; }

#define GRID(o) (Nudge(0) + (o))
#define EXPOSURE(o) (Nudge(1) + (o))
#define VIEW(o) (Nudge(2) + (o))
#define PAST_EXPOSURE(o) (Nudge(3) + (o))
#define HEAD(i) ((i) * 12 + ((ud[1].w >> 28) & 12))
#define PAST_HEAD(i) ((i) * 12 + ((ud[1].w >> 26) & 12))

float4 Rule(uint row) { return asfloat(ruleCb[row]); }

struct Item
{
    float4 a;
    float4 b;
    float4 c;
    float2 weight;
    uint2 corner;
};

struct Turn
{
    float3 a;
    float2 b;
    float3 n;
};

struct Eye
{
    float4 a;
    float4 b;
    float c;
};

groupshared Item items[65];
groupshared float4 glows[32];
groupshared float4 pastGlows[32];
groupshared float4 pastNotes[32];
groupshared float4 around[91];
groupshared float2 sums[4];
groupshared uint useful[2];
groupshared uint valid[2];
groupshared uint further;
groupshared uint lit;
groupshared uint limited;

Turn Turned(uint bits)
{
    float x = mad(0.00784313772, float(bits & 255), -1.0);
    float y = mad(0.00784313772, float((bits >> 8) & 255), -1.0);
    float z = mad(0.00784313772, float((bits >> 16) & 255), -1.0);
    float k = rsqrt(mad(z, z, mad(x, x, y * y)));
    Turn t;
    t.n = float3(k * x, k * y, z * k);
    float s = t.n.z >= 0.0 ? 1.0f : -1.0f;
    float i = 1.0 / mad(z, k, s);
    float f = t.n.y * i;
    t.a.z = t.n.x * s;
    t.a.x = mad(t.n.x * i, t.a.z, -1.0);
    t.b.x = t.n.x * f;
    t.a.y = s * t.b.x;
    t.b.y = mad(f, t.n.y, -s);
    return t;
}

float3 Ray(Eye e, float2 uv)
{
    float x = mad(uv.x, 2.0, -1.0);
    float y = mad(uv.y, -2.0, 1.0);
    return float3(mad(e.a.x, x, mad(e.a.y, y, e.a.z)), mad(e.a.w, x, mad(e.b.x, y, e.b.y)), mad(e.b.z, x, mad(e.b.w, y, e.c)));
}

float3 Direction(uint2 spot, Turn t)
{
    float a = mad(0.25, 0.5 + float(spot.x), -1.0);
    float b = mad(0.25, 0.5 + float(spot.y), -1.0);
    float p = (a + b) * 0.5;
    float q = (a - b) * 0.5;
    float r = 1.0 - abs((1.0 - abs(p)) - abs(q));
    float angle = ((0.785398185 * mad(abs(q) - abs(p), 1.0 / r, 1.0)) * 0.159154937) * 6.28318548;
    float l = sqrt(mad(-r, r, 2.0)) * r;
    float e = (0.0 > p ? -abs(cos(angle)) : abs(cos(angle))) * l;
    float f = (0.0 > q ? -abs(sin(angle)) : abs(sin(angle))) * l;
    float up = abs(mad(-r, r, 1.0));
    return float3(mad(t.n.x, up, mad(f, t.b.x, e * t.a.x)), mad(t.n.y, up, mad(f, t.b.y, t.a.y * e)), mad(t.n.z, up, mad(t.n.y, f, e * t.a.z)));
}

float3 Fold(float4 a, float4 b, float3 d)
{
    float x = mad(a.z, d.z, mad(a.y, d.y, a.x * d.x));
    float y = mad(b.z, d.z, mad(b.y, d.y, b.x * d.x));
    float z = mad(b.w, d.z, mad(b.z, d.y, a.w * d.x));
    float r = min(abs(x), abs(y)) * (1.0 / (5.42101086e-20 + max(abs(x), abs(y))));
    float p = mad(mad(mad(mad(mad(r, -0.0251390971, 0.0419038832), r, 0.08817707), r, -0.247333735), r, 0.00615720171), r, 0.636226535);
    float q = sqrt(1.0 - abs(z));
    float turn = abs(x) < abs(y) ? mad(-p, r, 0.999995947) : mad(p, r, 4.06758545e-06);
    float u = asfloat(asuint(mad(q, -turn, q)) ^ (asuint(x) & 0x80000000));
    float v = asfloat(asuint(turn * q) ^ (asuint(y) & 0x80000000));
    return float3(mad(v + u, 4.0, 4.0), mad(u - v, 4.0, 4.0), z);
}

float Cosine(float3 v, float3 d)
{
    float k = rsqrt(mad(v.z, v.z, mad(v.x, v.x, v.y * v.y)));
    return k == 0.0 ? 0.0 : mad(v.z * k, d.z, mad(v.x * k, d.x, (v.y * k) * d.y));
}

float Luma(float3 c) { return mad(0.0720999986, c.z, mad(0.212500006, c.x, 0.715399981 * c.y)); }

float3 Times(float k, float3 c) { return select(or(k == 0.0, c == 0.0), 0.0, k * c); }

float3 Bend(float3 x) { return select(1.0 < x, sqrt(x), x); }

float Bend(float x) { return 1.0 < x ? sqrt(x) : x; }

float3 Follow(float3 past, float3 now, float amount)
{
    now = Bend(now);
    float3 x = mad(Bend(past) - now, amount, now);
    return select(1.0 < x, x * x, x);
}

float3 Between(float3 x, float3 low, float3 high) { return max(min(x, low), min(max(x, low), high)); }

float Inverse(float x)
{
    uint bits = asuint(x);
    uint power = (bits >> 23) & 255;
    uint base = (252 - power) << 23;
    int m = int((bits & 8388607) | 8388608);
    int q = min(max(int((asuint(1.0 / x) & 2147483647) - base), 8388609), 16777216);
    q -= (((m * q) >> 11) * (q >> 11) + 16777216) >> 25;
    int left = (m * q) << 1;
    return power - 1 <= 250 ? asfloat(base + uint((q - (left > m ? 1 : 0)) + (left < -m ? 1 : 0))) : 1.0 / x;
}

float3 Mantissas(uint bits) { return float3(bits & 511, (bits >> 9) & 511, (bits >> 18) & 511); }

float Scale(uint bits) { return exp2(float(int((bits >> 27) - 24))); }

uint Packed(float3 c)
{
    c = min(max(c, 0.0), 65408.0);
    float e = asfloat(2139095040 & (125845504 + asuint(max(max(max(1.52587891e-05, c.x), c.y), c.z))));
    return (asuint(e + c.z) << 18 | ((asuint(e) << 4) + 268435456)) | asuint(e + c.y) << 9 | (511 & asuint(e + c.x));
}

uint Reached(uint heads, uint more)
{
    uint run = heads & more;
    return heads & ((run + 0x01010101) ^ run);
}

[numthreads(8, 8, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    uint probe = group.x + ud[1].z;
    uint2 spot = uint2(index & 7, index >> 3);
    uint2 texel = uint2((probe << 3) & 2040, (probe >> 5) & 134217720) + spot;
    uint3 head = headBuf.Load3(HEAD(probe));
    uint3 grid = gridBuf.Load3(GRID(1796));
    float2 unit = asfloat(viewBuf.Load2(VIEW(76)));
    Eye eye;
    eye.a = asfloat(viewBuf.Load4(VIEW(16)));
    eye.b = asfloat(viewBuf.Load4(VIEW(32)));
    eye.c = asfloat(viewBuf.Load(VIEW(48)));
    float2 exposure = asfloat(exposureBuf.Load2(EXPOSURE(0)));
    float scale = toneTex.Load(int3(0, 0, 0)).x;
    float3 light = lightTex.Load(int3(texel, 0)).xyz;
    float reach = reachTex.Load(int3(texel, 0)).x;

    float depth = asfloat(head.y);
    if (depth < 0.0)
        return;

    if (index == 0) {
        useful[0] = 0;
        useful[1] = 0;
        valid[0] = 0;
        valid[1] = 0;
        further = 0;
        lit = 0;
        limited = 0;
        items[SPARE] = (Item)0;
    }
    if (index < 27)
        around[index < 9 ? index : index < 19 ? index + 72 : (index - 18) * 9] = 0.0;
    around[spot.y * 9 + spot.x + 10] = index == 0 ? 0.0 : float4(light, 1.0);
    GroupMemoryBarrierWithGroupSync();

    uint2 pixel = uint2(head.x & 8191, (head.x >> 13) & 8191);
    uint flags = head.x >> 26;
    float2 at = 0.5 + float2(pixel);
    float2 uv = unit * at;
    Turn turn = Turned(head.z);
    float3 pos = depth * Ray(eye, uv);
    float per = 1.0 / max(9.99999975e-06, depth);
    float tone = Rule(5).y * scale;
    uint layers = min(ruleCb[31].y, LAYERS);
    bool deep = grid.y * grid.x <= probe;
    uint own = deep ? 4 : 12;
    uint extra = and((flags & 32) != 0, layers != 0) ? layers - 1 : 0;

    if (index < PAST) {
        uint shift = uint(clamp(int(index) - int(own), 0, int(extra)));
        uint cell = index - shift;
        uint layer = cell == own ? shift : 0;
        uint x = deep ? (cell * 11) >> 5 : (cell * 13) >> 6;
        uint y = cell - x * (deep ? 3 : 5);
        uint2 place = pixel / grid.z + uint2(x, y) - (deep ? 1 : 2);
        if (cell <= 2 * own && layers != 0 && place.x < grid.x && place.y < grid.y) {
            uint i = grid.x * place.y + place.x + grid.x * layer * grid.y;
            uint3 h = headBuf.Load3(HEAD(i));
            uint glow = glowBuf[min(i, LAST_TEXEL)].x;
            float far = asfloat(h.y);
            if (!(far < 0.0)) {
                float2 there = 0.5 + float2(h.x & 8191, (h.x >> 13) & 8191);
                Turn t = Turned(h.z);
                float close = saturate(mad(-(abs(far - depth) * per), 4.0, 1.0));
                float3 gap = far * Ray(eye, unit * there) - pos;
                float2 off = mad(there, unit, -uv);
                float2 wide = (0.0625 * float2(grid.xy)) * off;
                float2 tight = (0.5 * float2(grid.xy)) * off;
                Item o;
                o.a = float4(t.a, t.n.x);
                o.b = float4(t.b, t.n.y, t.n.z);
                o.c = float4(gap, close);
                o.weight = close * float2(1.0 / mad(wide.x, wide.x, mad(wide.y, wide.y, 1.0)), 1.0 / mad(tight.x, tight.x, mad(tight.y, tight.y, 1.0)));
                o.corner = uint2((i << 3) & 2040, (i >> 5) & 134217720);
                items[index] = o;
                InterlockedOr(valid[0], 1u << index);
                if (close != 0.0) {
                    if (i != probe)
                        InterlockedOr(useful[0], 1u << index);
                    if (layer == 0 && ((h.x >> 26) & flags & 1) != 0) {
                        float3 c = exposure.x * (Mantissas(glow) * Scale(glow));
                        glows[index] = float4(c * (1.0 / mad(Luma(c), tone, 1.0)), saturate(mad(turn.n.z, t.n.z, mad(t.n.x, turn.n.x, t.n.y * turn.n.y))));
                        InterlockedOr(lit, 1u << index);
                    }
                }
            }
        }
    } else {
        float2 motion = motionTex.Load(int3(pixel, 0)).xy;
        uint layer = index & 7;
        int2 place = int2(mad(float2(grid.xy), unit * (motion + at), -0.5)) + int2((index >> 4) & 1, (index >> 3) & 1);
        if (layer < layers && uint(place.x) < grid.x && uint(place.y) < grid.y) {
            uint i = grid.x * place.y + place.x + grid.x * layer * grid.y;
            uint3 h = pastHeadBuf.Load3(PAST_HEAD(i));
            float mean = float(pastMeanBuf[min(i, LAST_TEXEL)].x);
            float age = float(pastAgeBuf[min(i, LAST_TEXEL)].x);
            uint glow = pastGlowBuf[min(i, LAST_TEXEL)].x;
            float far = asfloat(h.y);
            if (!(far < 0.0)) {
                uint bit = index - PAST;
                float2 there = 0.5 + float2(h.x & 8191, (h.x >> 13) & 8191);
                Turn t = Turned(h.z);
                float other = Rule(16).w + far;
                float close = saturate(mad(-min(abs(far - depth) * per, abs(other - depth) * per), 4.0, 1.0));
                float2 off = float2(grid.xy) * mad(unit, -there, uv);
                float2 clip = unit * there;
                clip = float2(mad(clip.x, 2.0, -1.0), mad(clip.y, -2.0, 1.0));
                float3 ray = float3(mad(Rule(21).x, clip.x, mad(Rule(21).y, clip.y, Rule(21).z)), mad(Rule(22).x, clip.x, mad(Rule(22).y, clip.y, Rule(22).z)), mad(Rule(23).x, clip.x, mad(Rule(23).y, clip.y, Rule(23).z)));
                float facing = max(0.0, mad(turn.n.z, t.n.z, mad(turn.n.x, t.n.x, turn.n.y * t.n.y)));
                Item o;
                o.a = float4(t.a, t.n.x);
                o.b = float4(t.b, t.n.y, t.n.z);
                o.c = float4(mad(ray, other, -pos), close);
                o.weight = ((1.0 / mad(0.25, mad(off.x, off.x, off.y * off.y), 1.0)) * close).xx;
                o.corner = uint2((i << 3) & 2040, (i >> 5) & 134217720);
                items[index] = o;
                bool shines = layer == 0 && ((h.x >> 26) & 1) != 0;
                pastNotes[bit] = float4(facing, age, mean, shines ? 1.0f : 0.0f);
                pastGlows[bit] = shines ? float4(Mantissas(glow), Scale(glow) * (o.weight.x * facing)) : 0.0;
                InterlockedOr(valid[1], 1u << bit);
                if (((h.x >> 26) & 32) != 0 && layer + 1 < layers)
                    InterlockedOr(further, 1u << bit);
                if (close != 0.0)
                    InterlockedOr(useful[1], 1u << bit);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    float3 d = Direction(spot, turn);
    uint now = useful[0];
    uint past = useful[1];
    if (layers > 1) {
        past &= Reached(valid[1], further);
        if (extra != 0) {
            uint run = valid[0] >> own;
            now &= ~(((2u << extra) - 1) << own) | (((run ^ (run + 1)) >> 1) << own);
        }
    }

    float bent = 0.0;
    float years = 0.0;
    for (uint left = past; left != 0; left &= left - 1) {
        uint k = firstbitlow(left);
        float2 note = pastNotes[k].xy;
        float close = items[PAST + k].c.w;
        years = mad(note.y, note.x * close, years);
        bent = mad(note.x, close, bent);
    }
    uint age = 0.0 < bent ? uint(mad(years, Inverse(bent), 0.5)) : 0;
    uint young = age == 0 ? 0 : 1;

    float3 before = 0.0;
    float known = 0.0;
    float narrow = Rule(7).x;
    float slope = 1.0 / (1.0 - narrow);
    slope = isinf(slope) ? abs(slope) : slope;
    for (uint todo = past; todo != 0;) {
        uint which[BATCH];
        float3 got[BATCH];
        float far[BATCH];
        float up[BATCH];
        [unroll] for (uint k = 0; k < BATCH; k++) {
            which[k] = min(PAST + min(firstbitlow(todo), PAST), SPARE);
            todo &= todo - 1;
            float3 f = Fold(items[which[k]].a, items[which[k]].b, d);
            uint2 from = items[which[k]].corner | min(uint2(f.xy), 7);
            far[k] = pastReachTex.Load(int3(from, 0)).x;
            got[k] = pastLightTex.Load(int3(from, 0)).xyz;
            up[k] = f.z;
        }
        [unroll] for (uint j = 0; j < BATCH; j++) {
            float wider = Cosine(mad(min(reach, far[j]), d, items[which[j]].c.xyz), d) - narrow;
            float w = items[which[j]].weight.x * saturate(or(slope == 0.0, wider == 0.0) ? 0.0 : slope * wider);
            w = 0.0 < up[j] ? w : 0.0;
            before = mad(w, got[j], before);
            known = w + known;
        }
    }
    if (0.0 < known)
        before = asfloat(pastExposureBuf.Load(PAST_EXPOSURE(0))) * (before * (1.0 / known));

    if (index < 4) {
        float2 sum = 0.0;
        for (uint left = lit; left != 0; left &= left - 1) {
            uint k = firstbitlow(left);
            float4 glow = glows[k];
            float weight = items[k].weight[young];
            float w = index == 3 ? weight : weight * glow.w;
            float v = index == 0 ? glow.x : index == 1 ? glow.y : index == 2 ? glow.z : glow.w;
            sum.x = mad(v, w, sum.x);
            sum.y = mad(w, v * v, sum.y);
        }
        sums[index] = sum;
    }

    light = exposure.x * light;
    float weight = 1.0 / mad(Luma(light), tone, 1.0);
    float3 soft = light * weight;
    float3 total = light;
    float3 square = light * light;
    float count = 1.0;
    float2 size = asfloat(gridBuf.Load2(GRID(1812)));
    for (uint rest = now; rest != 0;) {
        uint which[BATCH];
        float3 got[BATCH];
        float far[BATCH];
        float up[BATCH];
        [unroll] for (uint k = 0; k < BATCH; k++) {
            which[k] = firstbitlow(rest);
            which[k] = min(which[k], SPARE);
            rest &= rest - 1;
            float3 f = Fold(items[which[k]].a, items[which[k]].b, d);
            uint2 corner = items[which[k]].corner;
            far[k] = reachTex.Load(int3(corner + uint2(min(7.0, f.xy)), 0)).x;
            got[k] = lightTex.SampleLevel(softSamp, size * (min(max(f.xy, 0.5), 7.5) + float2(corner)), 0.0).xyz;
            up[k] = f.z;
        }
        [unroll] for (uint j = 0; j < BATCH; j++) {
            float3 c = exposure.x * got[j];
            float4 gap = items[which[j]].c;
            float near = saturate(19.9999962 * (-0.949999988 + Cosine(mad(min(reach, far[j]), d, gap.xyz), d)));
            float close = 0.0 < up[j] ? gap.w : 0.0;
            float w = 0.0 < up[j] ? items[which[j]].weight[young] * near : 0.0;
            float k = 1.0 / mad(Luma(c), tone, 1.0);
            count = close + count;
            total = mad(close, c, total);
            square = mad(c * c, close, square);
            soft = mad(w * k, c, soft);
            weight = mad(w, k, weight);
        }
    }

    [unroll] for (int x = 0; x < 3; x++) {
        [unroll] for (int y = 0; y < 3; y++) {
            float4 near = around[(spot.y + y) * 9 + spot.x + x];
            float3 c = exposure.x * near.xyz;
            count = near.w + count;
            total = mad(exposure.x, near.xyz, total);
            square = mad(c, c, square);
        }
    }

    soft = 0.0 < weight ? soft * (1.0 / weight) : soft;
    uint turns = 1;
    float part = 0.0;
    bool held = false;
    if (ruleCb[2].x != 0) {
        turns = min(ruleCb[28].z, age + 1);
        part = min(Rule(3).z, 1.0 - 1.0 / float(int(turns)));
        if (0.0 < known) {
            float each = 1.0 / count;
            float3 mean = total * each;
            float3 spread = sqrt(abs(mad(-mean, mean, square * each)));
            float3 rule = Rule(33).xyz;
            float f = mad(rule.x, scale, rule.y);
            held = 0.0 < mad(-rule.z, Bend(max(0.00999999978, Luma(f * spread))), abs(Bend(Luma(f * before)) - Bend(Luma(f * mean))));
            float3 kept = Between(before, mad(total, each, -spread), mad(total, each, spread));
            before = mad(held ? 1.0f : 0.0f, kept - before, before);
            soft = Follow(before, soft, part);
        }
    }
    uint most = WaveActiveCountBits(held);
    if (WaveIsFirstLane())
        InterlockedAdd(limited, most);
    if (ruleCb[2].w == 0)
        lightOut[texel] = float4(exposure.y * soft, 0.0);
    else
        lightPackedOut[texel] = asfloat(Packed(exposure.y * soft)).xxxx;
    GroupMemoryBarrierWithGroupSync();

    if (index != 0)
        return;

    float3 oldGlow = 0.0;
    float oldWeight = 0.0;
    float nearby = 0.0;
    float oldMean = 0.0;
    for (uint more = past; more != 0; more &= more - 1) {
        uint k = firstbitlow(more);
        float4 note = pastNotes[k];
        float4 glow = pastGlows[k];
        float close = items[PAST + k].c.w;
        oldGlow = mad(glow.w, glow.xyz, oldGlow);
        oldWeight = note.w != 0.0 ? mad(items[PAST + k].weight.x, note.x, oldWeight) : oldWeight;
        nearby = close + nearby;
        oldMean = mad(note.z, close, oldMean);
    }
    float moved = 0.0;
    if (limited != 0)
        moved = exp2(0.150000006 * log2(saturate(1.11111116 * (-0.100000001 + saturate(Rule(29).y * ((0.000488519785 * float(2047 * limited)) * 0.015625))))));
    uint4 old = noteOut[min(probe, LAST_TEXEL)];
    uint kind = (head.z >> 24) & 7;
    float changed = 0.0;
    if (kind != 2 && (kind & 3) != 1 && 0.0 < nearby)
        changed = saturate(Rule(30).y * (0.00392156886 * abs(float(old.x) - oldMean * (1.0 / nearby))));

    float3 glow = float3(sums[0].x, sums[1].x, sums[2].x);
    float shone = sums[3].x;
    float3 result = 0.0 < shone ? glow * (1.0 / shone) : glow;
    if (0.0 < oldWeight) {
        float each = 1.0 / count;
        float3 mean = glow * each;
        float3 spread = float3(sums[0].y, sums[1].y, sums[2].y);
        spread = sqrt(abs(mad(-mean, mean, 0.0 < shone ? spread * (1.0 / shone) : 0.0)));
        oldGlow = asfloat(pastExposureBuf.Load(PAST_EXPOSURE(0))) * (oldGlow * (1.0 / oldWeight));
        oldGlow = (1.0 / mad(Luma(oldGlow), tone, 1.0)) * oldGlow;
        float less = log2(1.0 - moved);
        float amount = exp2(or(Rule(8).x == 0.0, less == 0.0) ? 0.0 : Rule(8).x * less);
        amount = amount == 0.0 ? 0.0 : amount * part;
        result = mad(amount, Between(oldGlow, mad(glow, each, -spread), mad(glow, each, spread)) - result, result);
        result = Times(1.0 / mad(-Luma(result), tone, 1.0), result);
    }
    noteOut[min(probe, LAST_TEXEL)] = uint4(old.x, uint(15.0 * changed) << 4 | uint(15.0 * moved), old.zw);
    glowOut[min(probe, LAST_TEXEL)] = uint4(Packed(exposure.y * result), 0, 0, 0);
    ageOut[min(probe, LAST_TEXEL)] = uint(max(int((1.0 - max(moved, changed)) * float(int(turns))), 1)).xxxx;
}
