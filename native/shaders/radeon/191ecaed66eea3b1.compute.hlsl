// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };
cbuffer RuleCb : register(b128, space1) { uint4 ruleCb[4096]; };
cbuffer MapCb : register(b129, space1) { uint4 mapCb[4096]; };
cbuffer SceneCb : register(b130, space1) { uint4 sceneCb[4096]; };
cbuffer WaterCb : register(b131, space1) { uint4 waterCb[4096]; };
cbuffer SkinCb : register(b132, space1) { uint4 skinCb[4096]; };
cbuffer PlaceCb : register(b133, space1) { uint4 placeCb[4096]; };
cbuffer BasinCb : register(b134, space1) { uint4 basinCb[4096]; };
cbuffer ListCb : register(b135, space1) { uint4 listCb[4096]; };

ByteAddressBuffer frameBuf : register(t128, space1);
ByteAddressBuffer sunBuf : register(t129, space1);
ByteAddressBuffer viewBuf : register(t130, space1);
ByteAddressBuffer skyBuf : register(t131, space1);

ByteAddressBuffer lookBuf : register(t0, space2);
ByteAddressBuffer axisBuf : register(t1, space2);
ByteAddressBuffer ditherBuf : register(t2, space2);
ByteAddressBuffer pieceBuf : register(t3, space2);
ByteAddressBuffer listBuf : register(t4, space2);
Texture2D<float4> mapTex : register(t5, space2);
Texture2D<uint4> markTex : register(t22, space2);
Texture2D<float4> halfDepthTex : register(t7, space2);
Texture2D<float4> depthTex : register(t8, space2);
Texture2D<float4> farFogTex : register(t9, space2);
Texture2D<float4> farTintTex : register(t10, space2);
Texture2D<float4> stainTex : register(t11, space2);
Texture2D<float4> nearestTex : register(t12, space2);
Texture2D<float4> hairDepthTex : register(t13, space2);
Texture2D<float4> nearTintTex : register(t14, space2);
Texture2D<float4> cloudTex : register(t15, space2);
Texture2D<float4> boundsTex : register(t16, space2);
Texture2DArray<float4> noiseTex : register(t17, space2);
Texture2D<float4> nearFogTex : register(t18, space2);
Texture2D<float4> softTex : register(t19, space2);
Buffer<uint> wetBuf : register(t20, space2);
Texture2D<float4> grainTex : register(t21, space2);
Texture2D<uint4> openTex : register(t6, space2);
Texture2D<float4> kindTex : register(t23, space2);
Texture2D<float4> thinTex : register(t24, space2);
Texture2D<float4> coatTex : register(t25, space2);
Texture2D<float4> pieceTex : register(t26, space2);
Texture2D<float4> normalTex : register(t27, space2);
Texture2D<float4> strandTex : register(t28, space2);

RWBuffer<uint> tileBuf : register(u0, space2);
RWTexture2D<float4> tintOut : register(u1, space2);
RWTexture2D<float4> shadeOut : register(u2, space2);

SamplerState wrapSamp : register(s0, space0);
SamplerState softSamp : register(s1, space0);
SamplerState nearSamp : register(s2, space0);
SamplerComparisonState mapSamp : register(s3, space0);
SamplerState edgeSamp : register(s4, space0);

#define LAST_TEXEL 134217727
#define LAST_VIEW 606782
#define LEAST 9.99999975e-05
#define VAGUE 16384

#define FRAME(o) (((ud[2].x << 2) & 12) + (o))
#define SUN(o) ((ud[2].x & 12) + (o))
#define VIEW(o) (((ud[2].x >> 2) & 12) + (o))
#define SKY(o) (((ud[2].x >> 4) & 12) + (o))
#define LOOK(o) (((ud[2].x >> 28) & 12) + (o))
#define AXIS(o) (((ud[2].x >> 26) & 12) + (o))
#define DITHER(o) (((ud[2].x >> 24) & 12) + (o))
#define PIECE(o) (((ud[2].x >> 22) & 12) + (o))
#define LIST(o) (((ud[2].x >> 20) & 12) + (o))

static const float REACH[12] = { 0.0441941731, 0.0950907245, 0.157517999, 0.229639664, 0.310293138, 0.398655891, 0.494105875, 0.596151292, 0.704390585, 0.818487585, 0.938155591, 1.06314647 };
static const float SHARE[12] = { 0.955805838, 0.904909253, 0.842481971, 0.770360351, 0.689706862, 0.601344109, 0.505894125, 0.403848708, 0.295609415, 0.181512415, 0.0618444085, -0.063146472 };
static const float EDGE[13] = { 0.0009765625, 0.00195312488, 0.00904224627, 0.0248119198, 0.052734375, 0.0962818339, 0.158926517, 0.24414061, 0.35539636, 0.49616611, 0.669921935, 0.880135894, 1.13028038 };
static const float2 TURN[12] = {
    float2(0.258819073, 0.965925813), float2(0.707106888, 0.70710665), float2(0.965925813, 0.258819163), float2(-0.258819431, 0.965925694),
    float2(0.707106829, -0.707106769), float2(-0.965925694, 0.258819491), float2(0.96592629, 0.258817255), float2(0.707106531, 0.707107067),
    float2(0.258819818, 0.965925634), float2(0.965926647, -0.258816004), float2(-0.707105637, 0.707107961), float2(0.258819222, -0.965925753)
};
static const bool ACROSS[12] = { false, true, false, true, false, true, true, false, true, false, true, false };

static const uint SHINES = 0x28600060;
static const uint THIN = 0x101C189C;
static const uint HAIR = 0x01800010;
static const uint COATED = 0x20600000;
static const uint FLAT = 0x20680000;

groupshared uint behind[4];

bool Among(uint kinds, uint kind) { return ((kinds >> kind) & 1) != 0; }

float4 Rule(uint row) { return asfloat(ruleCb[row]); }
float4 Map(uint row) { return asfloat(mapCb[row]); }
float Pick(float4 v, uint i) { return select(i == 3, v.w, select(i == 2, v.z, select(i == 1, v.y, v.x))); }

float MulZero(float a, float b)
{
    precise float r = select(or(a == 0.0, b == 0.0), 0.0, a * b);
    return r;
}

float3 MulZero(float3 a, float3 b)
{
    precise float3 r = select(or(a == 0.0, b == 0.0), 0.0, a * b);
    return r;
}

float3 MulZero(float a, float3 b) { return MulZero(a.xxx, b); }

float3 Unit(float3 v)
{
    precise float k = rsqrt(mad(v.z, v.z, mad(v.x, v.x, v.y * v.y)));
    return MulZero(k, v);
}

float3 Normal(float3 p)
{
    uint low = uint(255.0 * p.y) << 8 | uint(255.0 * p.x);
    float a = mad(0.000488400517, float(4095 & low), -1.0);
    float b = mad(0.000488400517, float((((uint(255.0 * p.z) << 16) | low) >> 12) & 4095), -1.0);
    float3 n = float3(a, b, (1.0 - abs(a)) - abs(b));
    float fold = saturate(-n.z);
    n.x = select(0.0 <= a, -fold, fold) + a;
    n.y = select(0.0 <= b, -fold, fold) + b;
    return n * rsqrt(mad(n.z, n.z, mad(n.x, n.x, n.y * n.y)));
}

float3 Coat(float3 n, int3 at, uint cell, bool fur, float2 lie, bool mixed, out float through)
{
    float4 strand = strandTex.Load(at);
    float4 coat = coatTex.Load(at);
    float3 top = n;
    through = fur ? 0.0 : strand.w;
    [branch]
    if (fur) {
        uint high = uint(255.0 * strand.y);
        uint entry = ((high << 8) & 1792) | uint(255.0 * strand.x);
        [branch]
        if (entry != 2047) {
            float3 a = asfloat(axisBuf.Load3(AXIS(entry * 32)));
            float3 b = asfloat(axisBuf.Load3(AXIS(entry * 32 + 12)));
            float3 along = Unit(mad(b, -mad(a.z, b.z, mad(a.x, b.x, a.y * b.y)), a));
            float3 beside = Unit(float3(mad(b.z, a.y, -(b.y * a.z)), mad(b.x, a.z, -(b.z * a.x)), mad(b.y, a.x, -(b.x * a.y))));
            float4 grain = asfloat(skinCb[3]);
            float strength = (high & 8) == 0 ? strand.z : 0.0;
            [branch]
            if (0.0196078438 < strength) {
                float2 lean = mad(lie, 2.0, -1.0);
                float3 curl = asfloat(skinCb[5].xyz);
                float3 h = mad(beside, lean.y, along * lean.x);
                float3 to = mad(-h, rsqrt(mad(h.z, h.z, mad(h.x, h.x, h.y * h.y))), -b);
                float power = log2(saturate(curl.x * sqrt(mad(lean.x, lean.x, lean.y * lean.y))));
                float share = exp2(MulZero(curl.z, power));
                float3 m = mad(-share, curl.y * to, mad(curl.y, to, b));
                top = Unit(mad(mad(m, rsqrt(mad(m.z, m.z, mad(m.x, m.x, m.y * m.y))), -n), strength, n));
            }
            [branch]
            if (1.0 > strand.z) {
                float2 d = grain.z * mad(grainTex.SampleLevel(wrapSamp, grain.w * lie, 0.0).xy, 2.0, -1.0);
                n = Unit(mad(mad(d.x, along, d.y * beside), 1.0 - strand.z, n));
            }
        }
    } else {
        mixed = mixed && ((wetBuf[min(cell >> 5, LAST_TEXEL)] >> (cell & 31)) & 1) != 0;
    }
    float share = 1.0 - coat.w;
    return mixed ? Unit(mad(share, Unit(mad(Normal(coat.xyz) - n, share, n)) - top, top)) : top;
}

float2 Nudge(Texture2D<float4> t)
{
    uint w, h;
    t.GetDimensions(w, h);
    return float2(0.001953125 / float(max(w, 1)), 0.001953125 / float(max(h, 1)));
}

struct Walk
{
    float3 at;
    float3 step;
    float2 nudge;
    float grain;
    float grow;
    float stride;
    float radius;
    float limit;
    float thick;
    float back;
    float backOpen;
    float front;
    float later;
    float far;
    uint view;
    bool ball;
};

float Slab(Walk w, float s, float z, float frontOpen)
{
    bool leaf = 0.0 > s;
    s = abs(s);
    bool hit = and(w.limit - z < select(leaf, w.back, w.thick) * (w.limit - s), !(s < z));
    return select(hit, select(leaf, w.backOpen, frontOpen), 1.0);
}

float Ball(Walk w, float s, float z, float stride, float frontOpen)
{
    bool leaf = 0.0 > s;
    bool hit = abs(mad(w.radius, stride, z) - abs(s)) < w.radius * stride;
    return select(hit, select(leaf, w.backOpen, frontOpen), 1.0);
}

float Seen(Walk w, float s, float z, float stride, float frontOpen)
{
    [branch]
    if (w.ball)
        return Ball(w, s, z, stride, frontOpen);
    return Slab(w, s, z, frontOpen);
}

float Look(Walk w, float2 at)
{
    Texture2D<float4> t = ResourceDescriptorHeap[w.view];
    return t.SampleLevel(edgeSamp, at + w.nudge, 0.0).x;
}

void Next(inout Walk w)
{
    w.at = w.at + w.step;
    w.step = w.step * w.grow;
    w.stride = w.stride * w.grow;
}

[numthreads(256, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    uint word = tileBuf[min(listBuf.Load(LIST((listCb[0].x & 31) << 3)) + group.x + ud[1].w, LAST_TEXEL)];
    uint2 tile = uint2(word & 511, (word >> 9) & 255);
    uint flags = word >> 16;
    uint2 pixel = (tile << 4) + uint2((index & 7) | ((index >> 2) & 8), ((index >> 3) & 3) | ((index >> 6) << 2));
    int3 at = int3(pixel, 0);

    float4 size = asfloat(viewBuf.Load4(VIEW(68)));
    float4 lens = asfloat(viewBuf.Load4(VIEW(8)));
    float3 sun = asfloat(sunBuf.Load3(SUN(272)));
    uint mark = markTex.Load(at).y;
    float kindRaw = kindTex.Load(at).w;
    float4 packed = normalTex.Load(at);
    float4 piece = pieceTex.Load(at);
    float depth = depthTex.Load(at).x;
    float noise = noiseTex.Load(int4(pixel & 63, 0, 0)).x;
    float4 thin = thinTex.Load(at);
    float soft = softTex.Load(at).x;
    uint cell = uint(size.x) * pixel.y + pixel.x;
    uint dither = ditherBuf.Load(DITHER((cell >> 5) << 2));

    uint kind = uint(255.0 * kindRaw) & 31;
    float3 n = Normal(packed.yzw);

    bool inside = and(size.x > float(pixel.x), size.y > float(pixel.y));
    bool coated = Among(COATED, kind);
    float through = select(kind == 27, 0.0666666701 * float((uint(255.0 * thin.w) >> 4) & 15), select(Among(THIN | 0x60, kind), thin.w, 0.0));
    [branch]
    if (coated)
        n = Coat(n, at, cell, kind != 29, thin.yz, (uint(255.0 * piece.x) & 64) != 0, through);
    bool leafy = 0.0 < through;
    bool shines = or(Among(SHINES, kind), and(leafy, Among(THIN, kind)));
    bool lit = and(inside, and((mark & 7) != 7, or(shines, 0.0 <= 0.00999999978 + mad(-n.z, sun.z, mad(n.x, -sun.x, -(sun.y * n.y))))));
    bool wide = (ruleCb[15].w & 32) != 0;
    bool vague = false;
    bool go = false;
    float shade = 0.0;
    float facing = 0.0;
    float z = 0.0;
    float2 aim = 0.0;
    float3 tint = 0.0;
    Walk w = (Walk)0;

    [branch]
    if (lit) {
        uint tick = frameBuf.Load(FRAME(1520));
        uint2 shift = frameBuf.Load2(FRAME(1532));
        float unit = asfloat(frameBuf.Load(FRAME(308)));
        bool whole = asfloat(frameBuf.Load(FRAME(1324))) == 1.0;
        float3 m0 = Map(0).xyz;
        float3 m1 = Map(1).xyz;
        float4 m2 = Map(2);
        bool mapped = mapCb[3].w != 0;
        float dimness = Map(4).w;
        float3 soften = Map(5).xyz;
        float4 radii = Map(6);
        float4 slacks = Map(7);
        uint2 border = mapCb[8].zw;
        float3 s0 = Map(9).xyz;
        float3 s1 = Map(10).xyz;
        float3 s2 = Map(11).xyz;
        float3 s3 = Map(12).xyz;
        float3 o0 = Map(13).xyz;
        float3 o1 = Map(14).xyz;
        float3 o2 = Map(15).xyz;
        float3 o3 = Map(16).xyz;
        float4 grids = Map(17);
        float4 slopes = Map(18);
        float4 tops = Map(19);
        float4 texel = Map(21);
        bool tall = mapCb[28].y != 0;
        float2 nudgeNear = Nudge(nearestTex);
        float2 nudgeBounds = Nudge(boundsTex);

        float2 uv = size.zw * (0.5 + float2(pixel));
        float p = Rule(0).w * (Rule(4).x + mad(uv.x, 2.0, -1.0));
        float q = Rule(1).w * (Rule(4).y + mad(uv.y, -2.0, 1.0));
        float3 ray = mad(Rule(1).xyz, q, Rule(0).xyz * p) - Rule(2).xyz;
        z = MulZero(lens.x, 1.0 / ((lens.y + 1.0) - abs(depth)));
        float3 toward = MulZero(z, ray);
        float zMap = z;
        [branch]
        if (and(Among(HAIR, kind), 1.0 - packed.x == 0.0))
            zMap = MulZero(lens.x, 1.0 / ((lens.y + 1.0) - hairDepthTex.Load(at).x));
        float3 pos = mad(zMap, ray, Rule(3).xyz);

        float grain = frac(mad(0.618034005, float(tick & 63), noise));
        float angle = (grain - round(grain)) * 6.28318548;
        float sine = sin(angle);
        float cosine = cos(angle);

        bool cloudy = (flags & 8) != 0;
        bool over = false;
        float2 rim = 0.0;
        float3 veil = 0.0;
        float4 r2 = 0.0;
        float2 range = 0.0;
        [branch]
        if (cloudy) {
            float4 r0 = Map(33);
            float4 r1 = Map(34);
            r2 = Map(35);
            range = asfloat(skyBuf.Load2(SKY(580)));
            float2 sky = float2(r0.w + mad(r0.z, pos.z, mad(r0.y, pos.y, r0.x * pos.x)), r1.w + mad(r1.z, pos.z, mad(r1.y, pos.y, r1.x * pos.x)));
            rim = abs(mad(sky, 2.0, -1.0));
            over = and(rim.x <= 1.0, rim.y <= 1.0);
            veil = select(over, cloudTex.SampleLevel(softSamp, sky, 1.0).xyz, 0.0);
        }

        uint look = 0;
        [branch]
        if (and(leafy, (mark & 7) == 0)) {
            uint id = uint(255.0 * piece.w) << 8 | uint(255.0 * piece.z);
            look = lookBuf.Load(LOOK((pieceBuf.Load(PIECE(id * 48 + 12)) >> 16) * 32 + 24));
        }

        facing = mad(sun.z, n.z, mad(sun.x, n.x, sun.y * n.y));
        bool away = 0.0 < facing;
        float fade = 1.0;
        tint = 1.0;

        [branch]
        if (mapped) {
            float3 here = zMap * mad(m2.xyz, ray.z, mad(m1, ray.y, m0 * ray.x));
            float lean = select(coated, 0.0, unit * (mad(piece.x, 5.75904179, -2.87952089) * abs(mad(piece.x, 2.0, -1.0))));
            float tilt = mad(-n.z, ray.z, mad(n.x, -ray.x, -(n.y * ray.y))) * lean;
            float spread = mad(1.5, abs(max(min(tilt, unit * -0.5), min(max(tilt, unit * -0.5), unit * 0.5))), select(kind != 6, min(abs(lean), unit * 0.5) * 0.5, 0.0));

            float margin = mad(-m2.w, grain, 0.5);
            float3 p0 = mad(s0, here, o0);
            float3 p1 = mad(s1, here, o1);
            float3 p2 = mad(s2, here, o2);
            float3 p3 = mad(s3, here, o3);
            float4 rims = max(abs(float4(p0.x, p1.x, p2.x, p3.x)), abs(float4(p0.y, p1.y, p2.y, p3.y)));
            [branch]
            if (tall)
                rims = max(5.00000048 * max(0.0, -0.400000006 + abs(-0.5 + float4(p0.z, p1.z, p2.z, p3.z))), rims);
            bool in0 = and(rims.x < mad(radii.x, -texel.z, margin), or(whole, ((dither >> (cell & 31)) & 1) != 0));
            bool in1 = rims.y < mad(radii.y, -texel.z, margin);
            bool in2 = rims.z < mad(radii.z, -texel.z, margin);
            uint c = select(in0, 0u, select(in1, 1u, select(in2, 2u, 3u)));
            float3 spot = select(c == 3, p3, select(c == 2, p2, select(c == 1, p1, p0)));
            float2 place = float2(0.5 + spot.x, 0.25 * ((0.5 + float(c)) + spot.y));
            float grid = Pick(grids, c);
            float push = min(mad(saturate(facing + 1.0) * (1.0 / texel.x), Pick(slopes, c), grid), Pick(tops, c));
            bool grows = and(away, and(c == 0, (look & 0x300000) == 0x200000));
            float extra = mad(7.0, 1.0 - abs(facing), 2.0);
            float ref = mad(-push, select(grows, extra + grain, grain), mad(-((1.0 / mad(float(c) + float(c), saturate(-0.0500000007 * (-35.0 + zMap)), 1.0)) * spread), Pick(float4(s0.z, s1.z, s2.z, s3.z), c), spot.z) - select(grows, extra * grid, grid));

            float3 open;
            open.x = mapTex.SampleCmpLevelZero(mapSamp, float2(mad(texel.z, sine + sine, place.x), mad(texel.w, 0.5 * cosine, place.y)), ref);
            open.y = mapTex.SampleCmpLevelZero(mapSamp, float2(mad(texel.z, -cosine, place.x), mad(texel.w, 0.25 * sine, place.y)), ref);
            open.z = mapTex.SampleCmpLevelZero(mapSamp, float2(mad(texel.z, 0.5 * sine, place.x), mad(texel.w, -0.125 * cosine, place.y)), ref);
            bool covered = nearestTex.SampleLevel(nearSamp, place + nudgeNear, 0.0).x < ref;
            float3 stain = stainTex.SampleLevel(softSamp, place, 0.0).xyz;
            float2 bounds = boundsTex.SampleLevel(nearSamp, place + nudgeBounds, 0.0).xy;

            [branch]
            if (cloudy) {
                float thick = -1.44269502 * min(veil.z, max(0.0, mad(veil.y, r2.w + mad(r2.z, pos.z, mad(r2.y, pos.y, r2.x * pos.x)), -veil.x)));
                float clear = saturate(exp2(thick) + range.y);
                p = mad(range.x - clear, select(over, saturate(10.0 * (-0.899999976 + max(rim.x, rim.y))), 1.0), clear);
            } else {
                p = 1.0;
            }

            float haze = saturate(1.33333337 * (1.0 - p));
            uint mode = waterCb[115].w;
            float deep = asfloat(waterCb[116].w) - (pos.z - asfloat(sceneCb[12].z));
            [branch]
            if (and((mode & 3) != 0, asfloat(waterCb[116].w) > pos.z - asfloat(sceneCb[12].z))) {
                float3 dim = asfloat(waterCb[115].xyz);
                float3 fog = asfloat(waterCb[116].xyz);
                [branch]
                if ((mode & 8) != 0) {
                    float4 far = asfloat(basinCb[0]);
                    float4 near = asfloat(basinCb[1]);
                    float2 flat = pos.xy - asfloat(sceneCb[12].xy);
                    float2 edge = saturate(abs(mad(-0.5, near.zw, flat) - near.xy) * (1.0 / (near.zw * 0.5)));
                    float t = saturate(5.00000048 * (-0.800000012 + max(edge.x, edge.y)));
                    t = (t * t) * (-2.0 * t + 3.0);
                    float2 nearAt = float2(MulZero(flat.x - near.x, 1.0 / near.z), mad(-(flat.y - near.y), 1.0 / near.w, 1.0));
                    float2 farAt = float2(MulZero(flat.x - far.x, 1.0 / far.z), mad(-(flat.y - far.y), 1.0 / far.w, 1.0));
                    float4 dimNear = nearTintTex.SampleLevel(softSamp, nearAt, 0.0);
                    float4 dimFar = farTintTex.SampleLevel(softSamp, farAt, 0.0);
                    float4 fogNear = nearFogTex.SampleLevel(softSamp, nearAt, 0.0);
                    float4 fogFar = farFogTex.SampleLevel(softSamp, farAt, 0.0);
                    dimNear = mad(t, dimFar - dimNear, dimNear);
                    fogNear = mad(t, fogFar - fogNear, fogNear);
                    float3 dimmed = MulZero(dimNear.w, dimNear.xyz);
                    float3 fogged = fogNear.xyz * fogNear.w;
                    dim = select((mode & 32) != 0, dim * dimmed, dimmed);
                    fog = select((mode & 32) != 0, fog * fogged, fogged);
                }
                [branch]
                if ((mode & 16) != 0) {
                    float4 dimTo = asfloat(waterCb[112]);
                    float3 fogTo = asfloat(waterCb[113].xyz);
                    dim = mad(dimTo.w, dimTo.xyz - dim, dim);
                    fog = mad(dimTo.w, fogTo - fog, fog);
                }
                float3 most = max(fog, dim);
                float loss = -1.44269502 * ((most.y + most.x) + most.z);
                haze = max(haze, 1.0 - exp2(dimness * (loss * max(0.0, deep * (1.0 / max(LEAST, -m2.z))))));
            }
            float slack = mad(soften.y, saturate(haze), soften.x) * Pick(slacks, c);
            precise float ease = select((mark & 8) == 0, soft, 1.0);
            bool softOn = 0.0 < ease;
            ease = select(softOn, ease, 0.0);
            float ring = select(softOn, mad(soften.z + -1.0, ease, 1.0) * Pick(radii, c), Pick(radii, c));

            float sum = (open.x + open.y) + open.z;
            float third = 0.333333343 * sum;
            bool apart = or(!(2.0 < (ref - bounds.x) * slack), ref > mad(0.5, Pick(float4(s0.z, s1.z, s2.z, s3.z), c), bounds.y));
            vague = !or(or(2.0 > ring, c == 3), and(ruleCb[18].y != 0, apart));
            shade = select(vague, 0.0, third);

            [branch]
            if (and(vague, or(LEAST <= third, !away))) {
                float2 ringAt = float2(ring * cosine, ring * sine);
                float2 along = float2(texel.z * ringAt.x, ringAt.x * (0.25 * texel.w));
                float2 beside = float2(texel.z * ringAt.y, ringAt.y * (0.25 * texel.w));
                float drop = (ring * (mad(ease, 0.5, 0.5) * 2.0)) * grid;
                float2 nudge = Nudge(mapTex);
                float found[12];
                [unroll]
                for (uint i = 0; i < 12; i++) {
                    float2 way = ACROSS[i] ? float2(mad(TURN[i].x, beside.x, -(TURN[i].y * along.x)), mad(-TURN[i].x, along.y, -(TURN[i].y * beside.y)))
                                           : float2(mad(TURN[i].x, along.x, -(TURN[i].y * beside.x)), mad(TURN[i].x, beside.y, TURN[i].y * along.y));
                    found[i] = mapTex.SampleLevel(nearSamp, mad(REACH[i], way, place) + nudge, 0.0).x;
                }
                bool shut[12];
                float total = 0.0;
                float depths = 0.0;
                [unroll]
                for (uint j = 0; j < 12; j++) {
                    shut[j] = mad(-REACH[j], drop, ref) > found[j];
                    float share = select(shut[j], SHARE[j], 0.0);
                    total = share + total;
                    depths = mad(share, found[j], depths);
                }
                float gap = select(or(0.0 < total, 0.0 > total), mad(1.0 / max(9.99999975e-06, total), -depths, ref) * slack, 0.0);
                gap = max(0.03125, saturate(gap * (1.0 / ring)));
                float area = gap * gap;
                float free = select(away, EDGE[0], 0.000325520843 * sum);
                [unroll]
                for (uint k = 0; k < 12; k++)
                    free = select(shut[k], 0.0, saturate(-EDGE[k] + min(EDGE[k + 1], area))) + free;
                free = free * (1.0 / area);
                free = select(away, free * third, free);
                float squared = free * free;
                shade = mad(saturate(3.0 * gap) * ease, mad(squared, mad(free, -2.0, 3.0), -squared), squared);
            }

            float most = min(1.0, min(min(rims.x, rims.y), rims.z));
            most = select(int(asfloat(border.y)) == 3, most, min(most, rims.w));
            float blend = saturate(mad(most, 16.6666679, -7.0));
            blend = select(border.x != 0, blend * blend, 0.0);
            fade = select(border.x != 0, 1.0 - saturate(mad(most, 16.6666679, -6.0)), 0.0);
            tint = saturate(blend + select(covered, stain, 1.0));
            shade = saturate(blend + shade);
            float turned = saturate(5.0 * facing);
            shade = select((look & 0x100000) != 0, saturate(mad(-(turned * turned), -2.0 * turned + 3.0, 1.0)) * shade, shade);
            shade = select(LEAST < shade, shade * p, shade);
        }

        [branch]
        if (and(LEAST < shade, (flags & 8196) != 0)) {
            float hold;
            [branch]
            if ((ruleCb[17].z & 2) != 0) {
                hold = 0.00392156886 * float(openTex.Load(at).x & 255);
                hold = saturate(hold * hold);
            } else {
                float2 third = 0.333333343 * float2(shift + pixel);
                third = frac(third);
                uint turn = (tick + uint(int(mad(9.0, third.y, 3.0 * third.x)))) % 9;
                float around = select(turn != 0, 0.100000001 * float((0x18476352u >> (28 & ((turn << 2) + 28))) & 15), 0.9);
                around = mad(around, 0.5, -trunc(0.5 * around));
                around = (around - round(around)) * 6.28318548;
                float s = sin(around);
                float k = cos(around);
                float2 here = float2(pixel);
                uint x0 = uint(mad(-1.04999995, k, here.x)) >> 1;
                uint x1 = uint(mad(1.04999995, s, here.x)) >> 1;
                uint x2 = uint(mad(1.04999995, k, here.x)) >> 1;
                uint y0 = uint(mad(1.04999995, s, here.y)) >> 1;
                uint y1 = uint(mad(1.04999995, k, here.y)) >> 1;
                uint y2 = uint(mad(-1.04999995, s, here.y)) >> 1;
                float4 near = float4(halfDepthTex.Load(int3(x0, y0, 0)).x, halfDepthTex.Load(int3(x1, y1, 0)).x, halfDepthTex.Load(int3(x2, y2, 0)).x, halfDepthTex.Load(int3(x0, y2, 0)).x);
                uint4 seen = uint4(openTex.Load(int3(x0, y0, 0)).x, openTex.Load(int3(x1, y1, 0)).x, openTex.Load(int3(x2, y2, 0)).x, openTex.Load(int3(x0, y2, 0)).x);
                uint own = openTex.Load(int3(pixel >> 1, 0)).x;
                float4 counts = select(0.075000003 > abs(mad(-abs(zMap), 1.0 / abs(near), 1.0)), 1.0, 0.0);
                float4 value = 0.00392156886 * float4(seen & 255);
                float total = ((counts.x + counts.y) + counts.z) + counts.w;
                float sum = mad(value.w * value.w, counts.w, mad(value.z * value.z, counts.z, mad(value.x * value.x, counts.x, (value.y * value.y) * counts.y)));
                bool still = (((seen.x | seen.y) | (seen.z | seen.w) | own) & 8192) != 0;
                float mine = 0.00392156886 * float(own & 255);
                hold = select(total == 0.0, select(still, 0.0, mine * mine), sum * (1.0 / total));
                hold = select(still, hold, saturate(hold + fade));
            }
            shade = hold * shade;
        }

        tint = mad(Rule(5).z, 1.0 - tint, tint);
        go = LEAST < shade;

        [branch]
        if (go) {
            float blend = saturate(fade * -2.0 + 1.0);
            bool faded = blend != 0.0;
            bool held = (mark & 8) != 0;
            bool plain = or(faded, and(!held, (mark & 3) != 1));
            float4 r6 = Rule(6);
            float4 r7 = Rule(7);
            float4 r15 = Rule(15);
            float4 r16 = Rule(16);
            float4 r17 = Rule(17);
            float ramp = saturate((z - r16.x) * (1.0 / (r16.y - r16.x)));
            ramp = (ramp * ramp) * (-2.0 * ramp + 3.0);
            float reach = mad(r7.x, blend, r6.x);
            float dark = mad(r7.z, blend, r6.z);
            float back = mad(r15.y, blend, r15.x);
            reach = max(z, select(plain, 2.5, 0.4)) * select(faded, mad(r16.w - reach, ramp, reach), select(plain, reach, Rule(11).y));
            reach = select(faded, mad(mad(reach, mad(0.649999976, blend, 1.0), -8.0), blend, 8.0), min(select(plain, 8.0, 0.2), reach));
            dark = sqrt(select(faded, mad(r17.x - dark, ramp, dark), select(plain, dark, Rule(9).z)));
            back = select(faded, mad(ramp, r16.z - back, back), select(plain, back, r15.z));
            uint bits = select(and(faded, blend > grain), ruleCb[15].w & 0xffffffef, ruleCb[15].w);
            w.thick = select(plain, mad(r7.y, blend, r6.y), Rule(11).z);
            w.back = select((bits & 4) != 0, back, w.thick);
            w.backOpen = 1.0 - dark;
            w.front = select((bits & 4) != 0, select(held, 0.9, r17.y), dark);
            w.later = select((bits & 16) == 0, 1.0, 0.0) * w.front;
            w.far = select(and(plain, and((mark & 7) != 3, (mark & 7) != 4)), Rule(9).w, 0.0125);
            w.stride = 1.0 / select(plain, 32.0, 6.0);
            w.grow = select(plain, 1.25, 1.15);
            w.grain = grain;
            w.limit = Rule(3).w + 1.0;
            w.ball = (bits & 512) != 0;

            float3 start = mad(r6.w, n * z, toward);
            [branch]
            if (or(or((mark & 64) != 0, !plain), and(leafy, and(!Among(FLAT, kind), (mark & 7) != 5)))) {
                float2 last = size.xy + -1.0;
                int dx = float(pixel.x) == last.x ? -1 : 1;
                int dy = float(pixel.y) == last.y ? -1 : 1;
                int2 most = int2(last);
                float right = depthTex.Load(int3(clamp(int(pixel.x) + dx, 0, most.x), clamp(int(pixel.y), 0, most.y), 0)).x;
                float below = depthTex.Load(int3(clamp(int(pixel.x), 0, most.x), clamp(int(pixel.y) + dy, 0, most.y), 0)).x;
                float4 l1 = asfloat(viewBuf.Load4(VIEW(24)));
                float3 l2 = asfloat(viewBuf.Load3(VIEW(40)));
                float x = mad((float(pixel.x) + 0.5) * 2.0, size.z, -1.0);
                float y = mad(-((float(pixel.y) + 0.5) * 2.0), size.w, 1.0);
                float x1 = mad(float(dx) * 2.0, size.z, x);
                float y1 = mad(-(float(dy) * 2.0), size.w, y);
                float zx = MulZero(lens.x, 1.0 / ((lens.y + 1.0) - abs(right)));
                float zy = MulZero(lens.x, 1.0 / ((lens.y + 1.0) - abs(below)));
                float3 u = float3(mad(mad(lens.z, x1, mad(lens.w, y, l1.x)), zx, -toward.x), mad(mad(l1.y, x1, mad(l1.z, y, l1.w)), zx, -toward.y), mad(mad(l2.x, x1, mad(y, l2.y, l2.z)), zx, -toward.z));
                float3 v = float3(mad(mad(lens.z, x, mad(lens.w, y1, l1.x)), zy, -toward.x), mad(mad(l1.y, x, mad(l1.z, y1, l1.w)), zy, -toward.y), mad(mad(l2.x, x, mad(y1, l2.y, l2.z)), zy, -toward.z));
                float3 g = float3(mad(v.y, u.z, -(v.z * u.y)), mad(v.z, u.x, -(v.x * u.z)), mad(v.x, u.y, -(v.y * u.x)));
                precise float k = rsqrt(mad(g.z, g.z, mad(g.x, g.x, g.y * g.y)));
                k = select(k == 0.0, 0.0, k * select(dx != dy, -1.0, 1.0));
                g = Unit(MulZero(k, g));
                float bend = mad(g.z, n.z, mad(g.x, n.x, g.y * n.y));
                bend = bend * bend;
                start = mad(saturate(mad(-bend, bend, 1.0)) * mad(0.00499999989, grain, 0.00499999989), g, start);
            }

            float3 end = start - sun * reach;
            float4 clip = Rule(34) + mad(Rule(33), end.z, mad(Rule(32), end.y, Rule(31) * end.x));
            float per = 1.0 / clip.w;
            aim = (float2(clip.x, -clip.y) + clip.w) * 0.5;
            float2 row = asfloat(sceneCb[25].zw) + mad(asfloat(sceneCb[24].zw), start.z, mad(asfloat(sceneCb[23].zw), start.y, asfloat(sceneCb[22].zw) * start.x));
            float perStart = 1.0 / row.y;
            float last = clip.z * per;
            w.step.xy = mad(aim, per, -uv) * w.stride;
            w.step.z = mad(perStart, -row.x, last) * w.stride;
            aim = aim * per;
            float2 wideStep = size.xy * w.step.xy;
            float inv = rsqrt(mad(wideStep.x, wideStep.x, wideStep.y * wideStep.y));
            float head = ruleCb[18].z != 0 ? 2.0 : 1.0;
            w.at = mad(w.step * head, inv, float3(uv, row.x * perStart));
            float left = last - w.at.z;
            w.radius = max(abs(left), w.at.z - left);
            w.view = min((placeCb[33].z << 5) >> 5, LAST_VIEW);
            Texture2D<float4> screenTex = ResourceDescriptorHeap[w.view];
            w.nudge = Nudge(screenTex);
        }
    }

    float open = 1.0;
    [branch]
    if (wide) {
        if (index < 4)
            behind[index] = 0;
        GroupMemoryBarrierWithGroupSync();
        uint side = shines ? 2 : 1;
        [branch]
        if (go) {
            for (uint i = 0; i < 4; i++) {
                open = Seen(w, Look(w, mad(w.step.xy, w.grain, w.at.xy)), mad(w.step.z, w.grain, w.at.z), w.stride, 1.0 - w.front) * open;
                Next(w);
            }
            if (0.0 > depthTex.SampleLevel(edgeSamp, mad(aim - w.at.xy, w.grain, w.at.xy) + Nudge(depthTex), 0.0).x)
                InterlockedOr(behind[index >> 6], side);
        }
        GroupMemoryBarrierWithGroupSync();
        [branch]
        if (go && (behind[index >> 6] & side) != 0) {
            for (uint i = 0; i < 8; i++) {
                open = Seen(w, Look(w, mad(w.step.xy, w.grain, w.at.xy)), mad(w.step.z, w.grain, w.at.z), w.stride, 1.0 - 0.0 * w.front) * open;
                Next(w);
            }
        }
    } else if (go) {
        float found[12];
        float z[12];
        float wide[12];
        [unroll]
        for (uint i = 0; i < 12; i++) {
            float3 at = i == 11 ? mad(w.grow * w.grain, w.step, w.step) + w.at : mad(w.step, w.grain, w.at);
            found[i] = Look(w, at.xy);
            z[i] = at.z;
            wide[i] = w.stride;
            if (i < 10)
                Next(w);
            else
                w.stride = w.stride * w.grow;
        }
        [branch]
        if (w.ball) {
            [unroll]
            for (uint j = 0; j < 12; j++)
                open = Ball(w, found[j], z[j], wide[j], 1.0 - (j < 4 ? w.front : w.later)) * open;
        } else {
            [unroll]
            for (uint j = 0; j < 12; j++)
                open = Slab(w, found[j], z[j], 1.0 - (j < 4 ? w.front : w.later)) * open;
        }
    }

    [branch]
    if (go) {
        float kept = mad(-1.0 + open, select(-0.0 > facing, 1.0, 0.0), 1.0);
        open = mad(open - kept, saturate(w.far * z), kept);
        shade = saturate(open) * shade;
    }
    shade = select(lit, mad(Rule(5).z, 1.0 - shade, shade), shade);
    if (inside) {
        shadeOut[pixel] = sqrt(shade);
        tintOut[pixel] = tint.xyzx;
    }
    if (WaveActiveAnyTrue(vague) && WaveIsFirstLane()) {
        uint2 tiles = (uint2(size.xy) + 15) >> 4;
        InterlockedOr(tileBuf[min((tiles.x * tile.y + tile.x) + ((tiles.y * tiles.x) << 1), LAST_TEXEL)], VAGUE);
    }
}
