// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer AirCb : register(b129, space1) { float4 airCb[4096]; };
cbuffer CastCb : register(b130, space1) { float4 castCb[4096]; };
cbuffer OriginCb : register(b131, space1) { float4 originCb[4096]; };
cbuffer SkyCb : register(b128, space1) { float4 skyCb[4096]; };

ByteAddressBuffer exposureBuf : register(t128, space1);
ByteAddressBuffer sceneBuf : register(t129, space1);
ByteAddressBuffer rangeBuf : register(t130, space1);
ByteAddressBuffer lampBuf : register(t131, space1);
ByteAddressBuffer viewBuf : register(t132, space1);

Texture3D<float4> noiseTex : register(t0, space2);
Texture3D<float4> coverTex : register(t1, space2);
Texture2D<float4> bounceTex : register(t2, space2);
Texture2DArray<float4> ambientLowTex : register(t3, space2);
Texture2DArray<float4> ambientHighTex : register(t4, space2);
Texture2D<float4> fadeTex : register(t5, space2);
Texture2D<float4> castTex : register(t6, space2);
Texture3D<float4> cloudGlowTex : register(t7, space2);
Texture1D<float4> sunTex : register(t8, space2);

RWTexture2DArray<float4> packedOut : register(u0, space2);
RWTexture2DArray<float4> lightOut : register(u1, space2);
RWTexture2DArray<float4> fadeOut : register(u2, space2);

SamplerState airSamp : register(s0, space0);
SamplerState layerSamp : register(s1, space0);
SamplerState noiseSamp : register(s2, space0);
SamplerState clampSamp : register(s3, space0);

#define AIR(o) (airCb[(o) >> 4][((o) >> 2) & 3])
#define CAST(o) (castCb[(o) >> 4][((o) >> 2) & 3])
#define SKY(o) (skyCb[(o) >> 4][((o) >> 2) & 3])

uint Nudge(uint i) { return ((ud[1].w >> (i << 1)) & 3) << 2; }

static const float PER_KM = 0.001f;
static const float LOG2_E = asfloat(0x3fb8aa3b);
static const float LEAST = asfloat(0x358637bd);

float MulZero(float a, float b) { precise float r = select(or(a == 0.0f, b == 0.0f), 0.0f, a * b); return r; }
float3 MulZero(float3 a, float3 b) { precise float3 r = select(or(a == 0.0f, b == 0.0f), 0.0f, a * b); return r; }
float3 MulZero(float a, float3 b) { return MulZero(a.xxx, b); }
float Max3(float3 a) { return max(max(a.x, a.y), a.z); }
float Dot3(float3 a, float3 b) { return mad(a.z, b.z, mad(a.x, b.x, a.y * b.y)); }

float2 Roots(float a, float b, float inside, bool miss, float none)
{
    float s = sqrt(inside), i = 1.0f / (a + a);
    return select(miss, none, float2((-b - s) * i, (s - b) * i));
}

struct Fixed
{
    float3 dir, eye;
    float2 centre;
    float exposure, jitter, radius, bottom, top, bottom2, top2, depth, inverseDepth, shell, inverseShell;
    float inverseRay, inverseMie, rayPhase, miePhase, cloudPhase, inverseFade, lamp, limit;
    float3 sun, map;
};

struct Spot
{
    float3 pos, k;
    float2 bounceAt, fadeAt, castAt;
    float bounceU, layer, height, metres, along, castDepth;
    float3 mapAt;
    bool castMiss;
    float castEdge;
};

Spot Place(Fixed f, float t)
{
    Spot s;
    s.along = t;
    s.pos = mad(t, f.dir, f.eye);
    float3 e = float3(s.pos.xy - f.centre, f.radius + s.pos.z);
    s.metres = sqrt(Dot3(e, e));
    s.layer = saturate((s.metres - f.radius - SKY(0x3e0)) * SKY(0x3e8));
    float3 k = float3(PER_KM * s.pos.x, PER_KM * s.pos.y, mad(PER_KM, s.pos.z, f.bottom));
    float rr = Dot3(k, k), r = sqrt(rr);
    float3 up = MulZero(rsqrt(rr), k);
    s.height = clamp(r - f.bottom, asfloat(0x3d4ccccd), f.depth);
    bool low = r <= asfloat(0x3d4ccccd) + f.bottom;
    float lift = f.bottom + s.height;
    k = select(low, lift * up, k);
    r = select(low, sqrt(Dot3(k, k)), r);
    s.k = k;
    float q = mad(k.z, k.z, mad(k.y, k.y, k.x * k.x));
    float share = saturate(max(0.0f, r - f.bottom) * f.inverseDepth);
    float mu = Dot3(f.sun, MulZero(rsqrt(q), k));
    s.bounceU = asfloat(0x3f783e10) * (0.015625f + saturate(mad(Dot3(f.sun, up), 0.5f, 0.5f)));
    s.bounceAt = float2(saturate(s.bounceU), saturate(asfloat(0x3f783e10) * (0.015625f + share)));
    float rad = sqrt(q), rho = sqrt(max(0.0f, q - f.bottom2)), least = f.top - rad;
    float reach = max(0.0f, mad(-mu, rad, sqrt(mad(q, mad(mu, mu, -1.0f), f.top2))));
    s.fadeAt = float2(MulZero(reach - least, 1.0f / ((f.shell - least) + rho)), MulZero(rho, f.inverseShell));
    float3 rel = originCb[12].xyz + s.pos;
    s.castAt = float2(CAST(0x21c) + mad(CAST(0x218), rel.z, mad(CAST(0x214), rel.y, CAST(0x210) * rel.x)),
        CAST(0x22c) + mad(CAST(0x228), rel.z, mad(CAST(0x224), rel.y, CAST(0x220) * rel.x)));
    s.castDepth = CAST(0x23c) + mad(CAST(0x238), rel.z, mad(CAST(0x234), rel.y, CAST(0x230) * rel.x));
    float2 n = abs(mad(s.castAt, 2.0f, -1.0f));
    s.castMiss = or(n.x > 1.0f, n.y > 1.0f);
    s.castEdge = select(s.castMiss, 1.0f, saturate(10.0f * (asfloat(0xbf666666) + max(n.x, n.y))));
    s.mapAt = float3(mad(f.map.z, rel.x, f.map.x), mad(f.map.z, rel.y, f.map.y), 0.0f);
    return s;
}

struct Seen
{
    float3 bounce, bounceMore, fade, cast, low, high, sun, glow;
    float4 cover;
    float2 fine, broad;
};

float2 CoverAt(float2 p) { return mad(SKY(0x3f0), p, 0.5f); }

Seen Look(Spot s)
{
    Seen v;
    v.bounce = bounceTex.SampleLevel(airSamp, s.bounceAt, 0.0f).xyz;
    v.bounceMore = bounceTex.SampleLevel(airSamp, float2(saturate(AIR(0x10) + s.bounceU), s.bounceAt.y), 0.0f).xyz;
    v.fade = fadeTex.SampleLevel(airSamp, s.fadeAt, 0.0f).xyz;
    v.cover = coverTex.SampleLevel(layerSamp, float3(CoverAt(s.pos.xy), s.layer), 0.0f);
    v.glow = cloudGlowTex.SampleLevel(layerSamp, float3(CoverAt(s.pos.xy), s.layer), 0.0f).xyz;
    v.fine = noiseTex.SampleLevel(noiseSamp, mad(SKY(0x960), s.pos, skyCb[0x7b].xyz), 0.0f).xy;
    v.broad = noiseTex.SampleLevel(noiseSamp, mad(SKY(0x964), s.pos, skyCb[0x7c].xyz), 0.0f).xy;
    v.cast = castTex.SampleLevel(clampSamp, s.castAt, 1.0f).xyz;
    v.high = ambientHighTex.SampleLevel(clampSamp, s.mapAt, 0.0f).xyz;
    v.low = ambientLowTex.SampleLevel(clampSamp, s.mapAt, 0.0f).xyz;
    v.sun = sunTex.SampleLevel(clampSamp, exp2(0.25f * log2(asfloat(0x3903126f) * s.pos.z)), 0.0f).xyz;
    return v;
}

struct Kind { float4 r0, r1, r2, r3, r4; float more; };

Kind ReadKind(uint i)
{
    Kind l;
    uint o = 0xba + 7 * i;
    l.r0 = skyCb[o];
    l.r1 = skyCb[o + 1];
    l.r2 = skyCb[o + 2];
    l.r3 = skyCb[o + 3];
    l.r4 = skyCb[o + 4];
    l.more = skyCb[o + 6].x;
    return l;
}

float Body(Kind l, float c, float layer, float2 n0, float2 n1)
{
    float h = saturate(mad(layer, l.r2.w, l.r2.z));
    float b1 = mad(l.r4.y, n1.y, l.r3.y * n1.x);
    float b0 = mad(l.r4.x, n0.y, l.r3.x * n0.x);
    float s = mad(l.r4.w - l.r3.w, c, l.r3.w);
    s = mad(b1, mad(l.r1.y - l.r0.y, h, l.r0.y), s);
    s = mad(b0, mad(l.r1.x - l.r0.x, h, l.r0.x), s);
    return max(0.0f, (mad(l.r1.w - l.r0.w, h, l.r0.w) * saturate(l.r2.x * c)) * s);
}

float Edge(float gap)
{
    return mad(SKY(0x95c) - SKY(0x958), saturate(mad(abs(gap), SKY(0x954), SKY(0x950))), SKY(0x958));
}

bool Within(float layer) { return and(0.0f < layer, 1.0f > layer); }
bool AnyKind(float4 c) { return any(0.0f < c); }

static const uint TAPS = 4;

float3 TowardsSun(Fixed f, float3 p)
{
    static const float AWAY[TAPS] = { 7.8125f, 70.3125f, 195.3125f, 382.8125f };
    static const float LONG[TAPS] = { 7.8125f, 62.5f, 125.0f, 187.5f };
    float4 cover[TAPS];
    float layer[TAPS], thick[TAPS];
    float3 q[TAPS];
    bool some = false;
    uint i, j;
    [unroll] for (i = 0; i < TAPS; ++i)
    {
        q[i] = mad(skyCb[0x4a].xyz, AWAY[i], p);
        float3 e = float3(q[i].xy - f.centre, f.radius + q[i].z);
        layer[i] = saturate((sqrt(Dot3(e, e)) - f.radius - SKY(0x3e0)) * SKY(0x3e8));
    }
    [unroll] for (i = 0; i < TAPS; ++i)
        cover[i] = coverTex.SampleLevel(layerSamp, float3(CoverAt(q[i].xy), layer[i]), 0.0f);
    [unroll] for (i = 0; i < TAPS; ++i)
    {
        cover[i] = select(Within(layer[i]), cover[i], 0.0f);
        some = or(some, AnyKind(cover[i]));
        thick[i] = 0.0f;
    }
    [branch] if (some)
    {
        float2 n0[TAPS], n1[TAPS];
        [unroll] for (i = 0; i < TAPS; ++i)
        {
            n0[i] = noiseTex.SampleLevel(noiseSamp, mad(SKY(0x960), q[i], skyCb[0x7b].xyz), 2.0f).xy;
            n1[i] = noiseTex.SampleLevel(noiseSamp, mad(SKY(0x964), q[i], skyCb[0x7c].xyz), 2.0f).xy;
        }
        [unroll] for (i = 0; i < TAPS; ++i)
        {
            n0[i] = mad(n0[i], 2.0f, -1.0f);
            n1[i] = mad(n1[i], 2.0f, -1.0f);
            cover[i] = saturate(32.0f * layer[i]) * cover[i];
        }
        [unroll] for (j = 0; j < 4; ++j)
        {
            [branch] if (any(0.0f < float4(cover[0][j], cover[1][j], cover[2][j], cover[3][j])))
            {
                Kind l = ReadKind(j);
                [unroll] for (i = 0; i < TAPS; ++i)
                {
                    float c = cover[i][j], d = Body(l, c, layer[i], n0[i], n1[i]);
                    thick[i] = max(thick[i], Edge(mad(-d, l.more, c)) * (l.more * d));
                }
            }
        }
    }
    float3 through = 1.0f;
    bool open = true;
    [unroll] for (i = 0; i < TAPS; ++i)
    {
        float3 part = exp2((-LOG2_E * LONG[i]) * (skyCb[0x3b].xyz * saturate(thick[i])));
        through = select(open, part * through, through);
        open = and(open, all(through != 0.0f));
    }
    return through;
}

void Shade(Fixed f, Spot s, Seen v, float dt, inout float3 light, inout float3 through)
{
    float grain = LOG2_E * s.height;
    float3 ray = airCb[3].yzw * exp2(grain * f.inverseRay);
    float dust = exp2(grain * f.inverseMie);
    float3 mie = airCb[4].yzw * dust;
    float3 scatter = PER_KM * mad(airCb[4].yzw, dust, ray);
    float ozone = saturate(select(AIR(0x70) > s.height,
        mad(AIR(0x78), s.height, AIR(0x74)), mad(AIR(0x80), s.height, AIR(0x7c))));
    float3 stop = PER_KM * mad(airCb[8].yzw, ozone, mad(airCb[6].xyz + airCb[4].yzw, dust, ray));
    float3 bounce = select(SKY(0x45c) > 0.0f, mad(AIR(0x0c), v.bounceMore, v.bounce), v.bounce);

    float axis = Dot3(f.sun, s.k);
    float3 aside = mad(-axis, f.sun, s.k);
    float lit = max(select(0.0f < axis, 1.0f, 0.0f), saturate((1.0f - f.bottom) + sqrt(Dot3(aside, aside))));

    float x = saturate(AIR(0xe0) * s.along), bend = AIR(0xb8), turn = AIR(0xbc) * (bend - x);
    float curve = select(bend > x, MulZero(bend * x, 1.0f / (turn + x)),
        mad((x - 1.0f) * (1.0f - bend), 1.0f / ((asfloat(0x3f800008) - x) - turn), 1.0f));
    float haze = mad(AIR(0xc4) - AIR(0xc0), saturate(mad(s.metres, AIR(0xe4), AIR(0xe8))), AIR(0xc0)) *
        mad(AIR(0xb4) - 1.0f, saturate(curve), 1.0f);

    float3 air = mad(v.fade * (PER_KM * (ray * f.rayPhase + mie * f.miePhase)), lit, AIR(0x04) * (bounce * scatter));
    air = (skyCb[0xa2].xyz * air) * haze;
    stop = stop * haze;
    scatter = haze * scatter;

    float past = select(s.castMiss, 0.0f, mad(v.cast.y, s.castDepth, -v.cast.x));
    float shade = exp2(-LOG2_E * min(select(s.castMiss, 0.0f, v.cast.z), max(0.0f, past)));
    float bias = SKY(0x444) + shade, open = saturate(bias);
    float dark = saturate(1.0f - bias) * s.castEdge, bright = (SKY(0x448) - open) * s.castEdge;

    float dense = 0.0f;
    float4 cover = select(Within(s.layer), v.cover, 0.0f);
    float3 cloud = 0.0f;
    [branch] if (AnyKind(cover))
    {
        float2 n0 = mad(v.fine, 2.0f, -1.0f), n1 = mad(v.broad, 2.0f, -1.0f);
        cover = saturate(32.0f * s.layer) * cover;
        [unroll] for (uint j = 0; j < 4; ++j)
        {
            [branch] if (0.0f < cover[j])
            {
                float d = Body(ReadKind(j), cover[j], s.layer, n0, n1);
                dense = max(dense, Edge(cover[j] - d) * d);
            }
        }
        dense = saturate(dense);
        [branch] if (0.0f < dense)
        {
            float3 through4 = saturate(asfloat(0x3f814afd) * (asfloat(0xbc23d70a) + TowardsSun(f, s.pos)));
            float most = Max3(skyCb[0x35].xyz * dense);
            float cast = saturate(asfloat(0x3f8e38e4) * ((asfloat(0xbdcccccd) + open) + dark));
            float3 beam = (f.lamp * (skyCb[0x45].xyz * v.sun)) * through4;
            float phase = mad(asfloat(0x3ea2f983), saturate(mad(most, SKY(0x824), SKY(0x834))),
                saturate(mad(most, SKY(0x820), SKY(0x830))) * f.cloudPhase);
            float veil = mad(abs(SKY(0x45c)), -1.0f + cast, 1.0f);
            float3 wide = mad(0.75f, mad(-veil, through4, 1.0f), veil * through4);
            float3 glow = saturate(mad(most, SKY(0x828), SKY(0x838))) * (f.exposure * v.glow);
            cloud = mad(glow, wide, (beam * phase) * cast);
        }
    }
    float3 body = skyCb[0x35].xyz * dense;
    stop = mad(skyCb[0x3b].xyz, dense, stop);
    float whole = select(0.0f < dense, Max3(body) + Max3(scatter), Max3(scatter));
    float share = select(0.0f < whole, MulZero(1.0f / whole, whole), 1.0f);

    float3 high = f.exposure * (asfloat(0x3f62dfcf) * v.high);
    float3 sky = mad(f.exposure * (asfloat(0x3f62dfcf) * (v.low - v.high)), saturate(SKY(0x86c) * s.pos.z), high);
    float3 got = SKY(0xa2c) * MulZero(SKY(0xa18) * (share * scatter), sky);
    got = mad(cloud, body, got);
    float day = saturate(asfloat(0x3faaaaab) * ((-0.25f + open) + bright));
    got = mad(select(asuint(CAST(0x3c)) == 0, share, 1.0f), clamp(air * day, 0.0f, f.limit), got);

    float3 pass = exp2((-LOG2_E * dt) * stop);
    got = (got * (1.0f - pass)) * (1.0f / max(LEAST, stop));
    light = mad(got, through, light);
    through = pass * through;
}

float Jitter(uint2 p, uint face)
{
    const uint A = 0xc083c5, B = 0x3c6ef35f, M = 0xffffff;
    uint f = B + (asuint(SKY(0xb0c)) & M) * A, z = B + (face & M) * A;
    uint2 v = A * (p & M) + B;
    v.x += (v.y & M) * (f & M);
    v.y += (v.x & M) * (z & M);
    uint c = (v.x & M) * (v.y & M) + z;
    uint d = (v.y & M) * (c & M) + f;
    v ^= v >> 12;
    d ^= d >> 12;
    return float(((v.y & M) * (d & M) + v.x) & M) * asfloat(0x33800000);
}

float Lobe(float g, float c) { return exp2(1.5f * log2(mad(-(c + c), g, mad(g, g, 1.0f)))); }

void Phases(inout Fixed f)
{
    float3 d = MulZero(rsqrt(Dot3(f.dir, f.dir)), f.dir);
    float c = clamp(Dot3(f.sun, d), -1.0f, 1.0f), wet = SKY(0x7ec), square = mad(c, c, 1.0f), g = AIR(0x6c);
    float g1 = exp2(asfloat(0xbe1256a2) * (1.0f / (asfloat(0xbfd5f506) + wet)));
    float g0 = exp2(mad(1.0f / (asfloat(0x407a4231) + wet), asfloat(0xc04bc226), asfloat(0xbf1e6b0d)));
    float part = exp2(mad(1.0f / (asfloat(0xbf243ec9) + wet), asfloat(0xbf5d4290), asfloat(0xbf75eeb0)));
    float bent = exp2(mad(1.0f / (asfloat(0x40b0e76d) + wet), asfloat(0xc13f6cf1), asfloat(0x40a758f9)));
    float one = (asfloat(0x3da2f983) * mad(-g1, g1, 1.0f)) * (1.0f / Lobe(g1, c));
    float two = ((asfloat(0x3da2f983) * mad(-g0, g0, 1.0f)) * (1.0f / Lobe(g0, c))) * mad(c * c, bent, 1.0f);
    float even = 1.0f / mad(asfloat(0x3eaaaaab) * bent, mad(g0 * g0, 2.0f, 1.0f), 1.0f);
    f.cloudPhase = mad(mad(two, even, -one), part, one);
    f.rayPhase = asfloat(0x3d747645) * square;
    f.miePhase = (((asfloat(0x3df47645) * mad(-g, g, 1.0f)) * (1.0f / mad(g, g, 2.0f))) * square) * (1.0f / Lobe(g, c));
}

float Pack(float3 v)
{
    v = clamp(v, 0.0f, 65408.0f);
    uint e = (asuint(max(max(max(asfloat(0x37800000), v.x), v.y), v.z)) + 0x07804000) & 0x7f800000;
    uint3 m = asuint(asfloat(e) + v);
    return asfloat((m.z << 18) | ((e << 4) + 0x10000000) | (m.y << 9) | (m.x & 0x1ff));
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    Fixed f;
    f.eye = skyCb[0xb0].xyz;
    f.radius = SKY(0x918);
    f.centre = asfloat(sceneBuf.Load2(Nudge(1) + 0x258));
    f.sun = skyCb[0x49].xyz;
    uint2 grid = asuint(skyCb[0xaf].xy), at = asuint(skyCb[0xaf].zw) + grid.y * id.xy;
    float2 ndc = mad((0.5f + float2(at)) * (1.0f / float(grid.x)), float2(2.0f, -2.0f), float2(-1.0f, 1.0f));
    float4 rx = skyCb[3 + id.z], ry = skyCb[9 + id.z], rz = skyCb[15 + id.z];
    float3 d = mad(float3(rx.x, ry.x, rz.x), ndc.x, mad(float3(rx.y, ry.y, rz.y), ndc.y, float3(rx.z, ry.z, rz.z)));
    d = MulZero(rsqrt(Dot3(d, d)), d);
    f.dir = d;

    float3 o = float3(f.eye.xy - f.centre, f.radius + f.eye.z);
    float a = Dot3(d, d), a4 = 4.0f * a, b = Dot3(o, d) * 2.0f, oo = Dot3(o, o);
    float under = SKY(0x3e0) + f.radius, over = SKY(0x3e4) + f.radius;
    bool still = a == 0.0f;
    float inside = mad(b, b, -(a4 * mad(under, -under, oo)));
    float2 r = Roots(a, b, inside, or(still, 0.0f > inside), -1.0f);
    bool above = 0.0f < saturate((sqrt(oo) - f.radius - SKY(0x3e0)) * SKY(0x3e8));
    float nearest = min(r.x, r.y);
    float start = max(SKY(0x870), select(above, 0.0f, max(r.x, r.y)));
    float far = select(and(above, 0.0f < nearest), nearest, SKY(0x91c) + SKY(0x91c));
    float pace = select(grid.y != 1, 150.0f * (2.0f - saturate((-0.25f + d.z) * 2.0f)), 50.0f);
    inside = mad(-a4, mad(-over, over, oo), b * b);
    r = Roots(a, b, inside, or(still, 0.0f > inside), -1.0f);

    f.bottom = AIR(0x20);
    f.bottom2 = f.bottom * f.bottom;
    float3 c = mad(PER_KM, f.eye, -airCb[2].yzw);
    float side = mad(c.x, c.x, c.y * c.y), across = mad(c.x, d.x, c.y * d.y), rise = f.bottom + c.z;
    float bk = mad(d.z, rise, across) * 2.0f;
    inside = mad(bk, bk, -(a4 * mad(-f.bottom, f.bottom, mad(rise, rise, side))));
    float2 g = Roots(a, bk, inside, or(still, 0.0f > inside), -1.0f);
    g = select(or(still, 0.0f > inside), -1000.0f, 1000.0f * g);
    bool ground = and(all(0.0f < g), asfloat(viewBuf.Load(Nudge(4) + 0x38)) < far);
    far = select(ground, min(min(far, g.x), g.y), select(any(0.0f < r), min(far, max(r.x, r.y)), 0.0f));
    far = min(SKY(0x808), far);

    float least = SKY(0x418);
    float3 light = 0.0f, through = 1.0f;
    [branch] if (and(start <= far, least < 1.0f))
    {
        f.top = AIR(0x50);
        f.top2 = f.top * f.top;
        f.depth = f.top - f.bottom;
        f.inverseDepth = 1.0f / f.depth;
        float shell = max(0.0f, mad(f.top, f.top, -f.bottom2));
        f.shell = sqrt(shell);
        f.inverseShell = rsqrt(shell);
        f.inverseRay = 1.0f / -AIR(0x30);
        f.inverseMie = 1.0f / -AIR(0x40);
        f.inverseFade = 1.0f / SKY(0x41c);
        f.exposure = asfloat(exposureBuf.Load(Nudge(0) + 8));
        f.lamp = asfloat(lampBuf.Load(Nudge(3) + 0x9c));
        f.limit = asfloat(rangeBuf.Load(Nudge(2) + 0x4c8));
        f.map = asfloat(sceneBuf.Load3(Nudge(1) + 0x7cc));
        f.jitter = Jitter(at, id.z);
        Phases(f);
        float length = far - start;
        float dt = max(LEAST, length * (1.0f / max(8.0f, round(length * (1.0f / pace)))));
        float t = start;
        [loop] for (uint turn = 0; turn < 10000; ++turn)
        {
            float span = min(dt, max(asfloat(0x3c23d70a), far - t));
            Spot spot = Place(f, min(mad(span, f.jitter, t), far));
            Shade(f, spot, Look(spot), span, light, through);
            t = span + t;
            if (or(t > far, all(least >= through))) break;
            float share = saturate(t * f.inverseFade);
            dt = max(asfloat(0x3dcccccd), select(1.0f > share, mad(3.0f, share, 1.0f) * pace, span));
        }
    }

    precise float share = 1.0f / (1.0f - least);
    share = select(isinf(share), abs(share), share);
    rise = (f.bottom - AIR(0x2c)) + PER_KM * f.eye.z;
    bk = mad(rise, d.z, across) * 2.0f;
    inside = mad(bk, bk, -(a4 * (mad(rise, rise, side) - f.bottom2)));
    g = Roots(a, bk, inside, or(still, 0.0f > inside), -1.0f);
    bool soil = 0.0f < select(any(0.0f > g), max(g.x, g.y), min(g.x, g.y));
    light = asfloat(exposureBuf.Load(Nudge(0) + 12)) * light;
    [branch] if ((asuint(SKY(0x96c)) & 32) == 0) lightOut[id] = float4(light, 0.0f);
    else packedOut[id] = float4(Pack(light), 0.0f, Pack(light), Pack(light));
    fadeOut[id] = float4(saturate(MulZero(share, through - least)), select(soil, 1.0f, 0.0f));
}
