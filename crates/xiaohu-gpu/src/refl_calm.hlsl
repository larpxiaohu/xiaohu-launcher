// refl_calm.hlsl - a longer, steadier history for the title's denoised ray-traced reflections (crate::refl_calm,
// which has the why). Compiled by D3DCompile (cs_5_1).
//
// Colours are blended as p = rgb / sqrt(luma): the luma of p is the square root of the colour's, so a bright sample
// weighs by its root (no exposure is needed) and p * luma(p) is the colour again.

//
// With QUICK defined the same pictures are made with less work (`XIAOHU_REFL_CALM_FAST`): the title's image is kept
// aside first (`keep`) and `calm` and `strong` write into it themselves, so nothing has to read their result again
// (`put`); groups of 16 x 16 share one surround, read four pixels at a time; where there is no surface almost nothing
// is read or written. The histories are the same: either may go on with the other's.

#ifdef QUICK
#define RS "RootConstants(num32BitConstants=24, b0), DescriptorTable(SRV(t0)), DescriptorTable(SRV(t1)), DescriptorTable(SRV(t2)), DescriptorTable(SRV(t4)), DescriptorTable(UAV(u0)), DescriptorTable(SRV(t3)), DescriptorTable(SRV(t5)), DescriptorTable(UAV(u2)), DescriptorTable(UAV(u3)), DescriptorTable(UAV(u4)), DescriptorTable(SRV(t6)), DescriptorTable(UAV(u6)), DescriptorTable(SRV(t7)), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP), StaticSampler(s1, filter=FILTER_MIN_MAG_MIP_POINT, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"
#else
#define RS "RootConstants(num32BitConstants=24, b0), DescriptorTable(SRV(t0)), DescriptorTable(SRV(t1)), DescriptorTable(SRV(t2)), DescriptorTable(SRV(t4)), DescriptorTable(UAV(u0)), DescriptorTable(SRV(t3)), DescriptorTable(UAV(u1)), DescriptorTable(UAV(u2)), DescriptorTable(UAV(u3)), DescriptorTable(UAV(u4)), DescriptorTable(UAV(u5)), DescriptorTable(UAV(u6)), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"
#endif

cbuffer Constants : register(b0)
{
    uint2 size;       // the image, pixels
    uint follows;     // the history holds the frame right before
    uint channel;     // the depth's channel in t0 (0 the scene's, 1 the glass's)
    uint known;       // ROUGHNESS, CAMERA: which of the inputs below are there
    uint mode;        // the switch's value (for trials: `XIAOHU_REFL_CALM_SOURCE`)
    float2 linear_z;  // distance along the view = x / (depth + y)
    // The view ray of ndc (x, y) at distance 1, in the last frame's clip space (its x, y and w), and the camera's
    // way from there to here in w: the last frame's clip position of a point at distance z is z * (row0.xyz +
    // row1.xyz * x + row2.xyz * y) + (row0.w, row1.w, row2.w).
    float4 row0, row1, row2;
    float4 lens;      // the ray's own x and y: ndc * lens.xy + lens.zw
};
static const uint ROUGHNESS = 1, CAMERA = 2;

Texture2D<float4> depths : register(t0);       // reversed: near 1 / distance, 0 for nothing
Texture2D<float4> vectors : register(t1);      // pixels, from this frame's point to the last frame's
Texture2D<float4> surfaces : register(t2);     // the normal, packed (`normal_of`); roughness in w
Texture2D<float4> colour_in : register(t3);    // p; in w 1 where it is no longer the title's own (`strong`: the slow mean)
Texture2D<float4> hits : register(t4);         // how far the reflected rays went, metres (x), at half size in the upper left quarter
SamplerState bilinear : register(s0);
RWTexture2D<uint> image : register(u0);        // R9G9B9E5 in 32 bits, as the title packs it
RWTexture2D<float4> colour_out : register(u2);
RWTexture2D<uint> meta_out : register(u3);
RWTexture2D<uint> kept : register(u4);         // the title's image as it made it
RWTexture2D<uint> noise_out : register(u6);
#ifdef QUICK
Texture2D<uint> meta_in : register(t5);        // as below
Texture2D<uint> noise_in : register(t6);
Texture2D<uint> title : register(t7);          // `kept`, to read
SamplerState nearest : register(s1);
#else
RWTexture2D<uint> meta_in : register(u1);      // depth (16-bit float), frames held << 16
RWTexture2D<uint> noise_in : register(u5);     // `strong`: the noise of the window's mean, the evidence of a change << 16
#endif

static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// Two pixels are of one surface where their depths differ by less than this part.
static const float SURFACE = 0.05;
// The same between the frame before and this one, where the camera may have come nearer.
static const float SURFACE_BEFORE = 0.1;
// Frames of history at most: on a mirror, where what is reflected has edges that move (leaves), and on a rough
// surface, where it is a broad glow and the noise is strongest; between them by the roughness.
static const float LONG_MIRROR = 16.0;
static const float LONG_ROUGH = 40.0;
static const float2 ROUGH = float2(0.12, 0.35);
// The part of the spread the mean of the title's image around a pixel may lie off the history's by chance; what is
// more is a change of what is reflected, and the history goes along with it.
static const float2 CHANCE = float2(0.3, 0.4);
// The history is held within this many deviations of that mean.
static const float HELD = 2.0;
// Frames of history at a motion of m pixels a frame: most / (1 + MOVING * m), for a mirror and for a rough surface:
// what a mirror shows moves otherwise than its surface.
static const float2 MOVING = float2(6.0, 3.0);

float3 unpack(uint v)
{
    return float3(float(v & 511u), float((v >> 9) & 511u), float((v >> 18) & 511u)) * exp2(float(int(v >> 27) - 24));
}

uint pack(float3 c)
{
    c = clamp(c, 0.0, 65408.0);
    const float peak = max(c.r, max(c.g, c.b));
    int exponent = max(-16, int(floor(log2(max(peak, 1e-10))))) + 1;
    float scale = exp2(float(exponent - 9));
    uint3 m = uint3(floor(c / scale + 0.5));
    if (max(m.r, max(m.g, m.b)) > 511u)
    {
        exponent += 1;
        scale *= 2.0;
        m = uint3(floor(c / scale + 0.5));
    }
    exponent = min(exponent, 16);
    m = min(m, 511u);
    return peak > 0.0 ? (uint(exponent + 15) << 27) | m.r | (m.g << 9) | (m.b << 18) : 0u;
}

float3 enter(float3 c) { return c / sqrt(dot(c, LUMA) + 1e-10); }
float3 leave(float3 p) { return p * max(dot(p, LUMA), 0.0); }

// The 20 x 20 around the group's 8 x 8 (QUICK: the 28 x 28 around its 16 x 16): the title's image, the depth (0
// outside), and the history where each pixel was (its frames in w, 0 for none of the same surface).
#define APRON 6
#ifdef QUICK
#define GROUP 16
#define LOOP [unroll]
#else
#define GROUP 8
#define LOOP [loop]
#endif
#define WIDE (GROUP + 2 * APRON)
groupshared float3 tile[WIDE * WIDE];
groupshared float tile_depth[WIDE * WIDE];
groupshared float4 tile_before[WIDE * WIDE];
#ifdef QUICK
groupshared uint found;   // whether the group's own pixels have a surface: few have one of glass
#endif

bool same_before(uint meta, float depth)
{
    const float was = f16tof32(meta & 0xffffu);
    return was != 0.0 && abs(was - depth) <= SURFACE_BEFORE * depth;
}

float depth_at(int2 q)
{
    const int2 last = int2(size) - 1;
    return all(q >= 0) && all(q <= last) ? depths.Load(int3(q, 0))[channel] : 0.0;
}

#ifdef QUICK
// The corner that the pixels q, q + (1, 0), q + (0, 1) and q + (1, 1) share: a gather there reads the four, as wzxy in
// that order. (Outside the image it reads the edge.)
float2 corner(int2 q) { return float2(q + 1) / float2(size); }

// The depths of the four, 0 outside the image.
float4 depths_at(int2 q)
{
    const int2 last = int2(size) - 1;
    const float4 d = channel != 0 ? depths.GatherGreen(nearest, corner(q)) : depths.GatherRed(nearest, corner(q));
    const int4 x = q.x + int4(0, 1, 0, 1), y = q.y + int4(0, 0, 1, 1);
    return (x >= 0 && x <= last.x && y >= 0 && y <= last.y) ? d.wzxy : float4(0.0, 0.0, 0.0, 0.0);
}

// A pixel without a surface has an empty history: all zero, as the textures are made. Where `meta` is zero the colour is
// already (nothing writes the one without the other), and the noise is not read.
void none_at(uint2 p, bool noisy)
{
    if (meta_out[p] == 0u) return;
    colour_out[p] = 0.0;
    meta_out[p] = 0u;
    if (noisy) noise_out[p] = 0u;
}

static const uint WATCHED = 2; // (`WATCH`: the title's image stays.)

// `result` into the title's image, rounded as the history holds it: `put` reads it from there.
void put_at(uint2 p, float3 result)
{
    if (mode != WATCHED) image[p] = pack(leave(f16tof32(f32tof16(result))));
}
#endif

// The history at `at` by Catmull-Rom in five bilinear taps, held to the four pixels around it.
float3 sharp_between(float2 at, float3 c00, float3 c10, float3 c01, float3 c11)
{
    const float2 t1 = floor(at);
    const float2 f = at - t1;
    const float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    const float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    const float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    const float2 w3 = f * f * (-0.5 + 0.5 * f);
    const float2 w12 = w1 + w2;
    const float2 texel = 1.0 / float2(size);
    const float2 p0 = (t1 - 0.5) * texel;
    const float2 p3 = (t1 + 2.5) * texel;
    const float2 p12 = (t1 + 0.5 + w2 / w12) * texel;
    float3 sum = colour_in.SampleLevel(bilinear, float2(p12.x, p0.y), 0).rgb * (w12.x * w0.y);
    sum += colour_in.SampleLevel(bilinear, float2(p0.x, p12.y), 0).rgb * (w0.x * w12.y);
    sum += colour_in.SampleLevel(bilinear, float2(p12.x, p12.y), 0).rgb * (w12.x * w12.y);
    sum += colour_in.SampleLevel(bilinear, float2(p3.x, p12.y), 0).rgb * (w3.x * w12.y);
    sum += colour_in.SampleLevel(bilinear, float2(p12.x, p3.y), 0).rgb * (w12.x * w3.y);
    sum /= w12.x * w0.y + w0.x * w12.y + w12.x * w12.y + w3.x * w12.y + w12.x * w3.y;
    return clamp(sum, min(min(c00, c10), min(c01, c11)), max(max(c00, c10), max(c01, c11)));
}

float3 sharp_before(float2 at)
{
    const int2 b = int2(floor(at));
    const float3 c00 = colour_in.Load(int3(b, 0)).rgb, c10 = colour_in.Load(int3(b + int2(1, 0), 0)).rgb;
    const float3 c01 = colour_in.Load(int3(b + int2(0, 1), 0)).rgb, c11 = colour_in.Load(int3(b + int2(1, 1), 0)).rgb;
    return sharp_between(at, c00, c10, c01, c11);
}

[RootSignature(RS)]
[numthreads(GROUP, GROUP, 1)]
void calm(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID, uint index : SV_GroupIndex)
{
    const int2 last = int2(size) - 1;
    const int2 origin = int2(group.xy) * GROUP - APRON;
#ifdef QUICK
    if (index == 0) found = 0u;
    GroupMemoryBarrierWithGroupSync();
    if (index < GROUP * GROUP / 4)
    {
        const int2 own = int2(index % (GROUP / 2), index / (GROUP / 2)) * 2;
        if (any(depths_at(int2(group.xy) * GROUP + own) > 0.0)) InterlockedOr(found, 1u);
    }
    GroupMemoryBarrierWithGroupSync();
    if (found != 0u && index < WIDE * WIDE / 4)
    {
        const int2 quad = int2(index % (WIDE / 2), index / (WIDE / 2)) * 2;
        const float4 d = depths_at(origin + quad);
        uint4 c = 0;
        if (any(d > 0.0)) c = title.GatherRed(nearest, corner(origin + quad)).wzxy;
        [unroll] for (uint o = 0; o < 4; o++)
        {
            const int2 at = quad + int2(o & 1, o >> 1);
            const int2 q = origin + at;
            float4 b = 0.0;
            if (d[o] > 0.0)
            {
                const int2 was = int2(floor(float2(q) + vectors.Load(int3(q, 0)).xy + 0.5));
                if (follows != 0 && all(was >= 0) && all(was <= last))
                {
                    const uint m = meta_in[uint2(was)];
                    if (same_before(m, d[o])) b = float4(colour_in.Load(int3(was, 0)).rgb, max(float(m >> 16), 1.0));
                }
            }
            const uint i = at.y * WIDE + at.x;
            tile[i] = d[o] > 0.0 ? enter(unpack(c[o])) : float3(0.0, 0.0, 0.0);
            tile_depth[i] = d[o];
            tile_before[i] = b;
        }
    }
#else
    for (uint i = index; i < WIDE * WIDE; i += GROUP * GROUP)
    {
        const int2 q = origin + int2(i % WIDE, i / WIDE);
        const float d = depth_at(q);
        float3 c = 0.0;
        float4 b = 0.0;
        if (d > 0.0)
        {
            c = enter(unpack(image[uint2(q)]));
            const int2 was = int2(floor(float2(q) + vectors.Load(int3(q, 0)).xy + 0.5));
            if (follows != 0 && all(was >= 0) && all(was <= last))
            {
                const uint m = meta_in[uint2(was)];
                if (same_before(m, d)) b = float4(colour_in.Load(int3(was, 0)).rgb, max(float(m >> 16), 1.0));
            }
        }
        tile[i] = c;
        tile_depth[i] = d;
        tile_before[i] = b;
    }
#endif
    GroupMemoryBarrierWithGroupSync();

    const uint2 p = group.xy * GROUP + local.xy;
    if (any(p >= size)) return;
#ifdef QUICK
    if (found == 0u)
    {
        none_at(p, false);
        return;
    }
#endif
    const int centre = int((local.y + APRON) * WIDE + local.x + APRON);
    const float depth = tile_depth[centre];
    if (!(depth > 0.0))
    {
#ifdef QUICK
        none_at(p, false);
#else
        colour_out[p] = 0.0;
        meta_out[p] = 0u;
#endif
        return;
    }
    // A lone dot (one sample, held by the title's resolve until the next) is held to the range of the pixels around it.
    float3 now = tile[centre];
    const float own = dot(now, LUMA);
    float low = 1e9, high = 0.0, around = 0.0;
    LOOP for (int j = -1; j <= 1; j++)
    {
        LOOP for (int k = -1; k <= 1; k++)
        {
            const int n = centre + j * WIDE + k;
            if ((j == 0 && k == 0) || abs(tile_depth[n] - depth) > SURFACE * depth) continue;
            const float l = dot(tile[n], LUMA);
            low = min(low, l);
            high = max(high, l);
            around += 1.0;
        }
    }
    if (around >= 5.0 && own > 0.0) now *= clamp(clamp(own, low, high) / own, 0.0, 8.0);
    const float rough = (known & ROUGHNESS) != 0 ? smoothstep(ROUGH.x, ROUGH.y, surfaces.Load(int3(p, 0)).w) : 0.0;

    // Around the pixel, on its surface, 5 x 5 taps every third pixel (wide enough for several of the noise's
    // blotches): the title's image and its spread, and how far the history's mean lies off it.
    float3 mean = 0.0, square = 0.0, off = 0.0;
    float taps = 0.0, pairs = 0.0;
    [loop] for (int y = -6; y <= 6; y += 3)
    {
        [loop] for (int x = -6; x <= 6; x += 3)
        {
            const int n = centre + y * WIDE + x;
            if (abs(tile_depth[n] - depth) > SURFACE * depth) continue;
            const float3 t = tile[n];
            const float4 b = tile_before[n];
            mean += t;
            square += t * t;
            taps += 1.0;
            if (b.w > 0.0)
            {
                off += t - b.rgb;
                pairs += 1.0;
            }
        }
    }
    mean /= taps;
    const float3 spread = sqrt(max(square / taps - mean * mean, 0.0));

    // The history where the surface was.
    const float2 motion = vectors.Load(int3(p, 0)).xy;
    float4 before = 0.0;
    float weight = 0.0;
    if (follows != 0)
    {
        const float2 at = float2(p) + motion;
        const int2 base = int2(floor(at));
        const float2 part = at - float2(base);
        uint alike = 0;
        [loop] for (int t = 0; t < 4; t++)
        {
            const int2 step = int2(t & 1, t >> 1);
            const int2 q = base + step;
            if (any(q < 0) || any(q > last)) continue;
            const uint m = meta_in[uint2(q)];
            if (!same_before(m, depth)) continue;
            const float2 share = lerp(1.0 - part, part, float2(step));
            const float w = share.x * share.y;
            before += float4(colour_in.Load(int3(q, 0)).rgb, float(m >> 16)) * w;
            weight += w;
            alike += 1;
        }
        // Between its pixels without the blur a plain blend would add every frame.
        if (alike == 4) before.rgb = sharp_before(at) * weight;
    }
    if (weight > 0.05)
    {
        before /= weight;
    }
    else
    {
        // At an outline, which the frame's jitter gives to one surface and the other in turn: the neighbours' of
        // the pixel's own.
        before = 0.0;
        weight = 0.0;
        [loop] for (int v = -1; v <= 1; v++)
        {
            [loop] for (int u = -1; u <= 1; u++)
            {
                const int n = centre + v * WIDE + u;
                if (tile_before[n].w > 0.0 && abs(tile_depth[n] - depth) <= SURFACE * depth)
                {
                    before += tile_before[n];
                    weight += 1.0;
                }
            }
        }
        if (weight > 0.0) before /= weight;
    }

    float3 result = now;
    float frames = 1.0;
    if (weight > 0.0)
    {
        const float3 least = 0.01 * mean;
        // The change that is more than chance: the history is moved along by it, and forgotten by its size.
        float3 change = 0.0;
        if (pairs >= 6.0)
        {
            off /= pairs;
            const float3 chance = lerp(CHANCE.x, CHANCE.y, rough) * spread + least;
            change = off - clamp(off, -chance, chance);
        }
        const float3 reach = HELD * spread + least;
        const float3 kept = clamp(before.rgb + change, mean - reach, mean + reach);
        const float forgotten = saturate(4.0 * abs(dot(change, LUMA)) / (dot(mean, LUMA) + 1e-6));
        const float most = lerp(LONG_MIRROR, LONG_ROUGH, rough) / (1.0 + lerp(MOVING.x, MOVING.y, rough) * length(motion));
        frames = max(1.0, min(before.w + 1.0, most) * (1.0 - forgotten));
        result = lerp(kept, now, 1.0 / frames);
    }
#ifdef QUICK
    if (weight > 0.0) put_at(p, max(result, 0.0));
#endif
    // (Without QUICK the title's image is written by a dispatch of its own: other groups still read it here.)
    colour_out[p] = float4(max(result, 0.0), weight > 0.0 ? 1.0 : 0.0);
    meta_out[p] = f32tof16(depth) | (uint(frames + 0.5) << 16);
}

// ---------------------------------------------------------------------------------------------------------------------
// `strong`, for opaque surfaces. On a rough floor few rays find a bright window: the glow's noise comes in blotches of
// 25 to 50 pixels that last for many frames, wider than any window of `calm`, whose mean, spread and test of a change
// all go along with them. Here a rough surface keeps what it has unless a change lasts:
// - the slow mean of the window's mean is part of the history, with the noise the window's mean has around it, both
//   along the motion; the evidence of a change is their difference in noises, averaged over NEAR frames. Only past SURE
//   is the history cut to FAST frames;
// - what is mirrored stands behind the surface by the reflected ray's length and slides over it when the camera's place
//   changes: the history is read where the glow was, not the floor. Turning alone costs no history.
// - every frame a small part of the history around the pixel goes into it, where the surface goes on as here, which
//   over its length is a wide blur.
// Mirrors (polished paint) keep `calm`'s short history on the surface, and so does what moves by itself (people).

static const float STRONG_ROUGH = 120.0;
static const float STRONG_MIRROR = 16.0;
static const float NEAR = 8.0;
static const float SURE = 0.9;
static const float FAST = 8.0;
static const float NOISE_RATE = 1.0 / 48.0;
static const float SPREADING = 0.04;
static const int SPREADING_REACH = 4;
static const float ALIKE = 0.9;
// A sample counts at most this many noises off the history.
static const float LIMIT = 3.0;
// Below this many frames the window's mean stands in for the pixel's own noise.
static const float YOUNG = 12.0;
// Frames on a rough surface where the glow slides by s pixels a frame: / (1 + SLIDING * s) (its place is an estimate).
static const float SLIDING = 0.15;
static const float MIRROR_MOVING = 4.0;
// A surface that moves by itself (people, cars) by this many pixels a frame is held as a mirror: what shades it, limbs
// and folds, moves otherwise than it does.
static const float2 MOVES = float2(0.5, 2.0);

// The surface's normal: two numbers of 12 bits (octahedral) in three bytes.
float3 normal_of(float3 bytes)
{
    const uint3 b = uint3(bytes * 255.0 + 0.5);
    const float2 o = float2(b.x | ((b.y & 15u) << 8), (b.y >> 4) | (b.z << 4)) / 4095.0 * 2.0 - 1.0;
    float3 n = float3(o, 1.0 - abs(o.x) - abs(o.y));
    const float t = saturate(-n.z);
    n.xy += float2(n.x >= 0.0 ? -t : t, n.y >= 0.0 ? -t : t);
    return normalize(n);
}

// 0 for a mirror, 1 for a rough surface; two pixels less than KIND apart are of one kind. (From 0.25 on a reflected
// edge is wider than the noise's blotches. A varnished floor is about 0.3.)
float rough_of(float roughness) { return smoothstep(0.1, 0.25, roughness); }
static const float KIND = 0.4;
groupshared float tile_rough[WIDE * WIDE];

// `kinds`: the least and the most rough around the pixel (the picture's jitter moves an edge by a pixel every frame).
bool alike_before(uint meta, float depth, float2 kinds)
{
    const float was = float(meta >> 24) / 255.0;
    return same_before(meta, depth) && was > kinds.x - KIND && was < kinds.y + KIND;
}

float distance_of(float depth) { return linear_z.x / (depth + linear_z.y); }

float2 ndc_of(float2 pixel)
{
    const float2 uv = (pixel + 0.5) / float2(size);
    return float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
}

float3 ray_of(float2 pixel) { return float3(ndc_of(pixel) * lens.xy + lens.zw, 1.0); }

// Where the last frame's camera saw what lies at distance `z` through `pixel`, in pixels.
float2 seen_before(float2 pixel, float z)
{
    const float2 ndc = ndc_of(pixel);
    const float3 clip = z * (row0.xyz + row1.xyz * ndc.x + row2.xyz * ndc.y) + float3(row0.w, row1.w, row2.w);
    const float2 at = clip.xy / max(clip.z, 1e-6);
    return float2(at.x * 0.5 + 0.5, 0.5 - at.y * 0.5) * float2(size) - 0.5;
}

#define SIDE 3
// k * cos for a surface that bulges with curvature k, from the depths SIDE pixels to the left, right, up and down: in it
// the mirrored image of a ray of length h stands nearer, at h / (1 + 2 k h cos).
float bulge_of(float2 pixel, float depth, float4 sides)
{
    const float3 centre = ray_of(pixel) * distance_of(depth);
    const float3 l = ray_of(pixel - float2(SIDE, 0)) * distance_of(sides.x);
    const float3 r = ray_of(pixel + float2(SIDE, 0)) * distance_of(sides.y);
    const float3 u = ray_of(pixel - float2(0, SIDE)) * distance_of(sides.z);
    const float3 d = ray_of(pixel + float2(0, SIDE)) * distance_of(sides.w);
    const float3 across = 0.5 * (r - l);
    const float3 down = 0.5 * (d - u);
    float3 normal = cross(across, down);
    normal *= rsqrt(max(dot(normal, normal), 1e-20));
    normal = dot(normal, centre) > 0.0 ? -normal : normal;
    const float kx = max(-2.0 * dot(normal, 0.5 * (l + r) - centre) / max(dot(across, across), 1e-12), 0.0);
    const float ky = max(-2.0 * dot(normal, 0.5 * (u + d) - centre) / max(dot(down, down), 1e-12), 0.0);
    return 0.5 * (kx + ky) * -dot(normal, centre) * rsqrt(max(dot(centre, centre), 1e-20));
}

// How far behind a rough surface what it mirrors stands: the reflected rays' length around the pixel, the near ones
// counting most (a ray out of a window goes to the sky, but the glow has the window's edges).
float behind_of(int2 pixel, float rough)
{
    const int2 half_last = int2(size) / 2 - 1;
    float sum = 0.0, count = 0.0;
    LOOP for (int n = 0; n < 5; n++)
    {
        const int2 step = n == 0 ? int2(0, 0) : n == 1 ? int2(-5, -2) : n == 2 ? int2(2, -5) : n == 3 ? int2(5, 2) : int2(-2, 5);
        const float h = abs(hits.Load(int3(clamp((pixel >> 1) + step, int2(0, 0), half_last), 0)).x);
        if (h > 0.01)
        {
            sum += 1.0 / min(h, 1e4);
            count += 1.0;
        }
    }
    // The rougher, the nearer to the surface the middle of what it mirrors.
    const float smoothness = 1.0 - rough;
    return count > 0.0 ? count / sum * smoothness * (sqrt(smoothness) + rough) : 0.0;
}

[RootSignature(RS)]
[numthreads(GROUP, GROUP, 1)]
void strong(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID, uint index : SV_GroupIndex)
{
    const int2 last = int2(size) - 1;
    const int2 origin = int2(group.xy) * GROUP - APRON;
#ifdef QUICK
    if (index < WIDE * WIDE / 4)
    {
        const int2 quad = int2(index % (WIDE / 2), index / (WIDE / 2)) * 2;
        const float4 d = depths_at(origin + quad);
        uint4 c = 0;
        float4 r = 0.0;
        if (any(d > 0.0))
        {
            c = title.GatherRed(nearest, corner(origin + quad)).wzxy;
            if ((known & ROUGHNESS) != 0) r = surfaces.GatherAlpha(nearest, corner(origin + quad)).wzxy;
        }
        [unroll] for (uint o = 0; o < 4; o++)
        {
            const uint i = (quad.y + (o >> 1)) * WIDE + quad.x + (o & 1);
            tile[i] = d[o] > 0.0 ? enter(unpack(c[o])) : float3(0.0, 0.0, 0.0);
            tile_depth[i] = d[o];
            tile_rough[i] = (known & ROUGHNESS) != 0 && d[o] > 0.0 ? rough_of(r[o]) : 0.0;
        }
    }
#else
    for (uint i = index; i < WIDE * WIDE; i += GROUP * GROUP)
    {
        const int2 q = origin + int2(i % WIDE, i / WIDE);
        const float d = depth_at(q);
        tile[i] = d > 0.0 ? enter(unpack(image[uint2(q)])) : float3(0.0, 0.0, 0.0);
        tile_depth[i] = d;
        tile_rough[i] = (known & ROUGHNESS) != 0 && d > 0.0 ? rough_of(surfaces.Load(int3(q, 0)).w) : 0.0;
    }
#endif
    GroupMemoryBarrierWithGroupSync();

    const uint2 p = group.xy * GROUP + local.xy;
    if (any(p >= size)) return;
    const int centre = int((local.y + APRON) * WIDE + local.x + APRON);
    const float depth = tile_depth[centre];
    if (!(depth > 0.0))
    {
#ifdef QUICK
        none_at(p, true);
#else
        colour_out[p] = 0.0;
        meta_out[p] = 0u;
        noise_out[p] = 0u;
#endif
        return;
    }
    const float4 surface = (known & ROUGHNESS) != 0 ? saturate(surfaces.Load(int3(p, 0))) : float4(0.5, 0.5, 0.5, 0.0);
    const float roughness = surface.w;
    float2 kinds = tile_rough[centre];
    const float kind = tile_rough[centre];
    const float2 motion = vectors.Load(int3(p, 0)).xy;
    const float apart = (known & CAMERA) != 0 ? length(float2(p) + motion - seen_before(float2(p), distance_of(depth))) : 0.0;
    const float rough = kind * (1.0 - smoothstep(MOVES.x, MOVES.y, apart));
    LOOP for (int e = 0; e < 9; e++)
    {
        const int n = centre + (int(uint(e) / 3u) - 1) * WIDE + int(uint(e) % 3u) - 1;
        if (abs(tile_depth[n] - depth) > SURFACE * depth) continue;
        kinds = float2(min(kinds.x, tile_rough[n]), max(kinds.y, tile_rough[n]));
    }

    // The window's mean and spread, and the pixel held to the range of those around it (as in `calm`).
    float3 mean = 0.0, square = 0.0;
    float taps = 0.0;
    LOOP for (int y = -6; y <= 6; y += 3)
    {
        LOOP for (int x = -6; x <= 6; x += 3)
        {
            const int n = centre + y * WIDE + x;
            if (abs(tile_depth[n] - depth) > SURFACE * depth || abs(tile_rough[n] - kind) > KIND) continue;
            mean += tile[n];
            square += tile[n] * tile[n];
            taps += 1.0;
        }
    }
    mean /= taps;
    const float3 spread = sqrt(max(square / taps - mean * mean, 0.0));
    const float level = dot(mean, LUMA);
    float3 now = tile[centre];
    const float own = dot(now, LUMA);
    float low = 1e9, high = 0.0, around = 0.0;
    LOOP for (int j = -1; j <= 1; j++)
    {
        LOOP for (int k = -1; k <= 1; k++)
        {
            const int n = centre + j * WIDE + k;
            if ((j == 0 && k == 0) || abs(tile_depth[n] - depth) > SURFACE * depth || abs(tile_rough[n] - kind) > KIND) continue;
            const float l = dot(tile[n], LUMA);
            low = min(low, l);
            high = max(high, l);
            around += 1.0;
        }
    }
    if (around >= 5.0 && own > 0.0) now *= clamp(clamp(own, low, high) / own, 0.0, 8.0);

    // Where the history is: with the surface, and on a rough one with what it mirrors.
    const float4 sides = float4(tile_depth[centre - SIDE], tile_depth[centre + SIDE], tile_depth[centre - SIDE * WIDE], tile_depth[centre + SIDE * WIDE]);
    const bool even = all(abs(sides - depth) <= SURFACE * depth);
    // (Reversed depth is linear over a plane in the picture.)
    const float2 slope = even ? float2(sides.y - sides.x, sides.w - sides.z) / float(2 * SIDE) : float2(0.0, 0.0);
    float2 slide = 0.0;
    if (rough > 0.0 && even && (known & CAMERA) != 0)
    {
        const float z = distance_of(depth);
        const float3 ray = ray_of(float2(p));
        const float h = behind_of(int2(p), roughness);
        const float behind = h / (1.0 + 2.0 * bulge_of(float2(p), depth, sides) * h) * rsqrt(dot(ray, ray));
        const float2 extra = (seen_before(float2(p), z + behind) - seen_before(float2(p), z)) * rough;
        slide = all(abs(extra) < 256.0) ? extra : slide;
    }
    const float2 at = float2(p) + motion + slide;

    float4 before = 0.0;   // p, and the slow mean of the window's
    float held = 0.0, noise = 0.0, change = 0.0, weight = 0.0;
    if (follows != 0)
    {
        const int2 base = int2(floor(at));
        const float2 part = at - float2(base);
        uint alike = 0;
#ifdef QUICK
        const uint4 metas = meta_in.GatherRed(nearest, corner(base)).wzxy;
        const uint4 noises = noise_in.GatherRed(nearest, corner(base)).wzxy;
        const float4 four[4] = { colour_in.Load(int3(base, 0)), colour_in.Load(int3(base + int2(1, 0), 0)),
            colour_in.Load(int3(base + int2(0, 1), 0)), colour_in.Load(int3(base + int2(1, 1), 0)) };
#endif
        LOOP for (int t = 0; t < 4; t++)
        {
            const int2 step = int2(t & 1, t >> 1);
            const int2 q = base + step;
            if (any(q < 0) || any(q > last)) continue;
#ifdef QUICK
            const uint m = metas[t];
#else
            const uint m = meta_in[uint2(q)];
#endif
            // (The surface's depth there, if it goes on as here.)
            if (!alike_before(m, max(depth + dot(slope, float2(q) - float2(p) - motion), 0.25 * depth), kinds)) continue;
            const float2 share = lerp(1.0 - part, part, float2(step));
            const float w = share.x * share.y;
#ifdef QUICK
            const uint packed = noises[t];
            const float4 had = four[t];
#else
            const uint packed = noise_in[uint2(q)];
            const float4 had = colour_in.Load(int3(q, 0));
#endif
            before += had * w;
            held += float((m >> 16) & 255u) * w;
            noise += f16tof32(packed & 0xffffu) * w;
            change += f16tof32(packed >> 16) * w;
            weight += w;
            alike += 1;
        }
        if (weight > 0.05)
        {
            const float r = 1.0 / weight;
            before *= r;
            held *= r;
            noise *= r;
            change *= r;
#ifdef QUICK
            if (alike == 4) before.rgb = sharp_between(at, four[0].rgb, four[1].rgb, four[2].rgb, four[3].rgb);
#else
            if (alike == 4) before.rgb = sharp_before(at);
#endif
        }
        else
        {
            weight = 0.0;
        }
    }

    // A new pixel starts from the window's mean, with the window's spread for its noise.
    float3 result = lerp(now, mean, rough);
    float slow = level, frames = 1.0, kept_noise = max(dot(spread, LUMA), 0.1 * level), evidence = 0.0;
    if (weight > 0.0)
    {
        const float off = level - before.w;
        const float unit = noise + 0.02 * before.w + 1e-4;
        evidence = change + (clamp(off / unit, -3.0, 3.0) - change) / NEAR;
        const bool cut = abs(evidence) > SURE;
        kept_noise = abs(evidence) > 0.8 * SURE ? noise : sqrt(max(noise * noise + (min(off * off, 4.0 * unit * unit) - noise * noise) * NOISE_RATE, 0.0));
        const float most = lerp(STRONG_MIRROR / (1.0 + MIRROR_MOVING * length(motion)), STRONG_ROUGH / (1.0 + SLIDING * length(slide)), rough);
        frames = clamp((cut ? min(held, FAST) : held) + 1.0, 1.0, max(most, 1.0));
        slow = before.w + off / frames;

        // On a rough surface a sample far off the history counts as one at the limit, and a young history takes the
        // window's mean; on a mirror the history is held to the window's spread, as in `calm`.
        const float young = saturate(1.0 - frames / YOUNG);
        float3 sample_ = lerp(now, mean, young * rough);
        if (!cut && young == 0.0)
        {
            const float limit = LIMIT * unit + 0.05 * before.w;
            const float had = dot(before.rgb, LUMA), has = dot(sample_, LUMA);
            const float held_to = clamp(has, had - limit, had + limit);
            sample_ = lerp(sample_, sample_ * clamp(held_to / max(has, 1e-5), 0.0, 8.0), rough);
        }
        const float3 reach = HELD * spread + 0.01 * mean;
        const float3 base_ = lerp(clamp(before.rgb, mean - reach, mean + reach), before.rgb, rough);
        result = lerp(base_, sample_, 1.0 / frames);
        if (rough > 0.0)
        {
            // The slow wide blur: the history a few pixels to every side, where the surface goes on as here.
            const float3 normal = normal_of(surface.xyz);
            float3 beside = 0.0;
            float beside_weight = 0.0;
#ifdef QUICK
            // (All four are read side by side: one after the other they are waited for four times. Which of them count
            // is asked in a loop as below: unrolled, the card's compiler rounds the test in another way.)
            float3 there[4], bytes[4];
            bool goes_on[4];
            [loop] for (int c = 0; c < 4; c++)
            {
                const int2 step = int2(c == 0 ? -1 : c == 1 ? 1 : 0, c == 2 ? -1 : c == 3 ? 1 : 0) * SPREADING_REACH;
                const int n = centre + step.y * WIDE + step.x;
                goes_on[c] = !(abs(tile_depth[n] - depth - dot(slope, float2(step))) > SURFACE * depth || abs(tile_rough[n] - kind) > KIND);
            }
            [unroll] for (int a = 0; a < 4; a++)
            {
                const int2 step = int2(a == 0 ? -1 : a == 1 ? 1 : 0, a == 2 ? -1 : a == 3 ? 1 : 0) * SPREADING_REACH;
                bytes[a] = saturate(surfaces.Load(int3(int2(p) + step, 0)).xyz);
                there[a] = colour_in.SampleLevel(bilinear, (at + float2(step) + 0.5) / float2(size), 0).rgb;
            }
            [unroll] for (int b = 0; b < 4; b++)
            {
                if (!goes_on[b] || dot(normal_of(bytes[b]), normal) < ALIKE) continue;
                beside += there[b];
                beside_weight += 1.0;
            }
#else
            [loop] for (int b = 0; b < 4; b++)
            {
                const int2 step = int2(b == 0 ? -1 : b == 1 ? 1 : 0, b == 2 ? -1 : b == 3 ? 1 : 0) * SPREADING_REACH;
                const int n = centre + step.y * WIDE + step.x;
                if (abs(tile_depth[n] - depth - dot(slope, float2(step))) > SURFACE * depth || abs(tile_rough[n] - kind) > KIND) continue;
                if (dot(normal_of(saturate(surfaces.Load(int3(int2(p) + step, 0)).xyz)), normal) < ALIKE) continue;
                beside += colour_in.SampleLevel(bilinear, (at + float2(step) + 0.5) / float2(size), 0).rgb;
                beside_weight += 1.0;
            }
#endif
            if (beside_weight > 0.0) result += (beside / beside_weight - before.rgb) * (SPREADING * rough * beside_weight * 0.25);
        }
    }
#ifdef QUICK
    if (f32tof16(depth) != 0u) put_at(p, max(result, 0.0));
#endif
    colour_out[p] = float4(max(result, 0.0), max(slow, 0.0));
    meta_out[p] = f32tof16(depth) | (uint(frames + 0.5) << 16) | (uint(kind * 255.0 + 0.5) << 24);
    noise_out[p] = f32tof16(kept_noise) | (f32tof16(evidence) << 16);
}

#ifdef QUICK
// The title's image aside, ahead of `calm` or `strong`.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void keep(uint3 at : SV_DispatchThreadID)
{
    if (all(at.xy < size)) kept[at.xy] = image[at.xy];
}
#else
// `strong`'s history into the title's image: every pixel with a surface is ours.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void put_strong(uint3 at : SV_DispatchThreadID)
{
    if (any(at.xy >= size)) return;
    kept[at.xy] = image[at.xy];
    if ((meta_out[at.xy] & 0xffffu) != 0u) image[at.xy] = pack(leave(colour_out[at.xy].rgb));
}

// The history into the title's image, which is kept aside first.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void put(uint3 at : SV_DispatchThreadID)
{
    if (any(at.xy >= size)) return;
    kept[at.xy] = image[at.xy];
    const float4 p = colour_out[at.xy];
    if (p.a > 0.0) image[at.xy] = pack(leave(p.rgb));
}

#endif

// The title's image as it made it, ahead of its next resolve.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void back(uint3 at : SV_DispatchThreadID)
{
    if (all(at.xy < size)) image[at.xy] = kept[at.xy];
}
