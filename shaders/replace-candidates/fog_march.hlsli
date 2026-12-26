// The march through fog, air and clouds of CS_Gather_Classified_2 (8bbcbda6008eaa37, LOCAL_FOG 0) and
// CS_Gather_Classified_3 (915ed81ea580a276, LOCAL_FOG 1: the same and the fog volumes of the scene).
// SPDX-License-Identifier: GPL-3.0-or-later
//
// Taken over from another project under the same licence and changed on 24 December 2026: see CREDITS.md.
// The arithmetic of the march is theirs. Changed here: every view comes from the view heap through the title's
// table lists (theirs were bound at the root), the four constant blocks the loop reads are copied once into group
// memory, the point samples take the coordinate our translation gives them, and loops whose number of turns
// comes from title memory have an end.
//
// What it does otherwise than the title's program: the textures of one step are asked for together and not one after
// the other, a step's eight shadow comparisons are asked for together, the next fog volume is read while the
// present one is worked on, and the light of mist and clouds is worked out only where there is any.
//
// Opt-in (XIAOHU_REPLACE_CANDIDATES=1). Run on an RTX 4070 against shaders/replace/ of the same names in 14 made-up
// scenes (26 Dec 2026: fog, fog volumes, mist, drops, the second image, no shadow): 28 to 41 % less time, each value of
// every image equal to under 1e-6 of itself (the motion to under 5e-3 where it is next to nothing). Not bit for bit: sums
// are fused elsewhere. Six reads (sky, clouds, mist, step length) are held to 65,504 here and not there. Where two pixels
// of a 3 x 3 cell have the same depth both write the cell's slices, in either program: which one stays is chance.

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
ByteAddressBuffer tables : register(t252, space1);
ByteAddressBuffer viewShifts : register(t253, space1);

uint TableWord(uint table, uint entry) { return tables.Load(((table + entry) >> 5) << 2); }
uint ViewSlot(uint table, uint entry) { return min(TableWord(table, entry), NULL_SLOT); }

// A constant block: bit 31 set, it lies in the copies of title memory, at the low bits times 16.
uint BlockSlot(uint table, uint entry, out uint at)
{
    uint w = TableWord(table, entry);
    bool inner = (w >> 31) != 0u;
    at = inner ? (w << 4) : 0u;
    return min(inner ? HEAP_VIEW_SLOT : w, NULL_SLOT);
}

// A raw buffer: as a constant block, with the bytes its view begins before the title's address.
uint RawSlot(uint table, uint entry, out uint at)
{
    uint w = TableWord(table, entry);
    bool inner = (w >> 31) != 0u;
    at = inner ? ((w << 4) | ((w >> 26) & 12u)) : viewShifts.Load(min(w, 2097151u) << 2);
    return min(inner ? HEAP_VIEW_SLOT : w, NULL_SLOT);
}

static ByteAddressBuffer sceneBuf;
static uint sceneAt;
static ByteAddressBuffer frameBuf;
static uint frameAt;
static ByteAddressBuffer expoBuf;
static uint expoAt;
static ByteAddressBuffer lightBuf;
static uint lightAt;
static ByteAddressBuffer sunBuf;
static uint sunAt;
static ByteAddressBuffer passBuf;
static uint passAt;
static Texture3D<float4> detailTex;
static Texture3D<float4> noiseTex;
static Texture2D<float4> shadowTex;
static Texture3D<float4> cloudTex;
static Texture2D<float4> smokeColorTex;
static Texture2D<float4> smokeDepthTex;
static Texture2D<float4> classTex;
static Texture2D<float4> phaseTex;
static Texture2D<float4> mistTex;
static Texture2DArray<float4> ambientHighTex;
static Texture3D<float4> skipTex;
static Texture2DArray<float4> ambientLowTex;
static Texture3D<float4> mieTex;
static Texture3D<float4> strideTex;
static Texture2D<float4> cloudShadowTex;
static Texture2D<float4> groundTex;
static Texture2D<float4> shadowRangeTex;
static Texture3D<float4> skyTex;
static Texture3D<float4> extinctTex;
static Texture3D<float4> glowTex;
static Texture3D<float4> rayleighTex;
static Texture1D<float4> sunTex;
static Texture3D<float4> absorbTex;
static Texture3D<float4> cloudGlowTex;
static Texture2D<float4> surfaceTex;
static Texture2DArray<float4> blueTex;
static Buffer<float4> tileBuf;
static Texture2D<float4> nearTex;
static Texture2D<float4> coarseDepthTex;
static Texture2D<float4> captureTex;
static RWTexture3D<float4> fadeSlices;
static RWTexture3D<float4> lightSlices;
static RWTexture2D<float4> tempOut;
static RWTexture2D<float4> densityOut;
static RWTexture2D<float4> captureFadeOut;
static RWTexture2D<float4> fadeOut;
static RWTexture2D<float4> captureLightOut;
static RWTexture2D<float4> motionOut;
#if LOCAL_FOG
static Buffer<float4> volumeBuf;
static Texture2D<float4> sliceTex;
#endif

SamplerState clampSamp : register(s0, space0);
SamplerState volumeSamp : register(s1, space0);
SamplerState layerSamp : register(s2, space0);
SamplerState warpSamp : register(s3, space0);
SamplerState noiseSamp : register(s4, space0);
SamplerState groundSamp : register(s5, space0);
SamplerState pointSamp : register(s6, space0);
SamplerComparisonState shadowSamp : register(s7, space0);

// The rows (16 bytes) of the constant blocks that the program reads, one block after the other: read once by the
// group's 32 lanes together. The loads in the march would otherwise go to a buffer at every step.
#define FOG_FIRST 0x1bu
#define FOG_ROWS 187u
#define SHD_AT FOG_ROWS
#define SHD_ROWS 36u
#define AIR_FIRST 2u
#define AIR_AT (SHD_AT + SHD_ROWS)
#define AIR_ROWS 13u
#define VIEW_FIRST 12u
#define VIEW_AT (AIR_AT + AIR_ROWS)
#define VIEW_ROWS 18u
groupshared uint4 blockRows[VIEW_AT + VIEW_ROWS];

float4 FogRow(uint row) { return asfloat(blockRows[row - FOG_FIRST]); }
float4 ShadowRow(uint row) { return asfloat(blockRows[SHD_AT + row]); }
float Fog(uint o) { return asfloat(blockRows[(o >> 4) - FOG_FIRST][(o >> 2) & 3u]); }
float Shd(uint o) { return asfloat(blockRows[SHD_AT + (o >> 4)][(o >> 2) & 3u]); }
float Air(uint o) { return asfloat(blockRows[AIR_AT + (o >> 4) - AIR_FIRST][(o >> 2) & 3u]); }
float View(uint o) { return asfloat(blockRows[VIEW_AT + (o >> 4) - VIEW_FIRST][(o >> 2) & 3u]); }
#define FOG(o) Fog(o)
#define SHD(o) Shd(o)
#define AIR(o) Air(o)
#define VIEW(o) View(o)

#define SCENE(o) asfloat(sceneBuf.Load(sceneAt + (o)))
#define FRAME(o) asfloat(frameBuf.Load(frameAt + (o)))
#define EXPO(o) asfloat(expoBuf.Load(expoAt + (o)))
#define LIGHT(o) asfloat(lightBuf.Load(lightAt + (o)))
#define SUN(o) asfloat(sunBuf.Load(sunAt + (o)))
#define PASS(o) asfloat(passBuf.Load(passAt + (o)))

void CopyBlocks(uint table0, uint table1, uint lane)
{
    uint fogAt, shdAt, airAt, viewAt;
    ByteAddressBuffer fogBlock = ResourceDescriptorHeap[BlockSlot(table0, 0xca0u, fogAt)];
    ByteAddressBuffer shdBlock = ResourceDescriptorHeap[BlockSlot(table1, 0x260u, shdAt)];
    ByteAddressBuffer airBlock = ResourceDescriptorHeap[BlockSlot(table0, 0xc60u, airAt)];
    ByteAddressBuffer viewBlock = ResourceDescriptorHeap[BlockSlot(table1, 0x280u, viewAt)];
    uint i;
    [loop] for (i = lane; i < FOG_ROWS; i += 32u)
        blockRows[i] = fogBlock.Load4(fogAt + ((FOG_FIRST + i) << 4));
    [loop] for (i = lane; i < SHD_ROWS; i += 32u)
        blockRows[SHD_AT + i] = shdBlock.Load4(shdAt + (i << 4));
    if (lane < AIR_ROWS)
        blockRows[AIR_AT + lane] = airBlock.Load4(airAt + ((AIR_FIRST + lane) << 4));
    if (lane < VIEW_ROWS)
        blockRows[VIEW_AT + lane] = viewBlock.Load4(viewAt + ((VIEW_FIRST + lane) << 4));
    GroupMemoryBarrierWithGroupSync();
}

void BindViews(uint table0, uint table1)
{
    sceneBuf = ResourceDescriptorHeap[RawSlot(table0, 0x120u, sceneAt)];
    frameBuf = ResourceDescriptorHeap[RawSlot(table0, 0x100u, frameAt)];
    expoBuf = ResourceDescriptorHeap[RawSlot(table0, 0xc0u, expoAt)];
    lightBuf = ResourceDescriptorHeap[RawSlot(table0, 0x160u, lightAt)];
    sunBuf = ResourceDescriptorHeap[RawSlot(table1, 0x0u, sunAt)];
    passBuf = ResourceDescriptorHeap[RawSlot(table1, 0x40u, passAt)];
    detailTex = ResourceDescriptorHeap[ViewSlot(table0, 0x560u)];
    noiseTex = ResourceDescriptorHeap[ViewSlot(table0, 0x300u)];
    shadowTex = ResourceDescriptorHeap[ViewSlot(table0, 0x280u)];
    cloudTex = ResourceDescriptorHeap[ViewSlot(table0, 0x340u)];
    smokeColorTex = ResourceDescriptorHeap[ViewSlot(table0, 0x540u)];
    smokeDepthTex = ResourceDescriptorHeap[ViewSlot(table0, 0x640u)];
    classTex = ResourceDescriptorHeap[ViewSlot(table1, 0xa0u)];
    phaseTex = ResourceDescriptorHeap[ViewSlot(table0, 0x440u)];
    mistTex = ResourceDescriptorHeap[ViewSlot(table0, 0x320u)];
    ambientHighTex = ResourceDescriptorHeap[ViewSlot(table0, 0x3e0u)];
    skipTex = ResourceDescriptorHeap[ViewSlot(table0, 0x460u)];
    ambientLowTex = ResourceDescriptorHeap[ViewSlot(table0, 0x480u)];
    mieTex = ResourceDescriptorHeap[ViewSlot(table0, 0x500u)];
    strideTex = ResourceDescriptorHeap[ViewSlot(table0, 0x6a0u)];
    cloudShadowTex = ResourceDescriptorHeap[ViewSlot(table0, 0x800u)];
    groundTex = ResourceDescriptorHeap[ViewSlot(table0, 0x840u)];
    shadowRangeTex = ResourceDescriptorHeap[ViewSlot(table0, 0x860u)];
    skyTex = ResourceDescriptorHeap[ViewSlot(table0, 0x9e0u)];
    extinctTex = ResourceDescriptorHeap[ViewSlot(table0, 0xa00u)];
    glowTex = ResourceDescriptorHeap[ViewSlot(table0, 0xa60u)];
    rayleighTex = ResourceDescriptorHeap[ViewSlot(table0, 0xae0u)];
    sunTex = ResourceDescriptorHeap[ViewSlot(table0, 0xb20u)];
    absorbTex = ResourceDescriptorHeap[ViewSlot(table0, 0xb80u)];
    cloudGlowTex = ResourceDescriptorHeap[ViewSlot(table0, 0xc20u)];
    surfaceTex = ResourceDescriptorHeap[ViewSlot(table0, 0x260u)];
    blueTex = ResourceDescriptorHeap[ViewSlot(table0, 0x960u)];
    tileBuf = ResourceDescriptorHeap[ViewSlot(table1, 0x20u)];
    nearTex = ResourceDescriptorHeap[ViewSlot(table1, 0x80u)];
    coarseDepthTex = ResourceDescriptorHeap[ViewSlot(table1, 0xc0u)];
    captureTex = ResourceDescriptorHeap[ViewSlot(table1, 0x100u)];
    fadeSlices = ResourceDescriptorHeap[ViewSlot(table1, 0x160u)];
    lightSlices = ResourceDescriptorHeap[ViewSlot(table1, 0x180u)];
    tempOut = ResourceDescriptorHeap[ViewSlot(table1, 0x1a0u)];
    densityOut = ResourceDescriptorHeap[ViewSlot(table1, 0x240u)];
    captureFadeOut = ResourceDescriptorHeap[ViewSlot(table1, 0x120u)];
    fadeOut = ResourceDescriptorHeap[ViewSlot(table1, 0x140u)];
    captureLightOut = ResourceDescriptorHeap[ViewSlot(table1, 0x1c0u)];
    motionOut = ResourceDescriptorHeap[ViewSlot(table1, 0x1e0u)];
#if LOCAL_FOG
    volumeBuf = ResourceDescriptorHeap[ViewSlot(table0, 0xa0u)];
    sliceTex = ResourceDescriptorHeap[ViewSlot(table0, 0x6c0u)];
#endif
}

#if LOCAL_FOG
#define STEPS(x) WaveReadLaneFirst(x)
#else
#define STEPS(x) (x)
#endif

float MulZero(float a, float b)
{
    float p = a * b;
    return (a == 0.0f || b == 0.0f) ? 0.0f : p;
}
float3 MulZero(float a, float3 b) { return float3(MulZero(a, b.x), MulZero(a, b.y), MulZero(a, b.z)); }
float3 MulZero(float3 a, float b) { return float3(MulZero(a.x, b), MulZero(a.y, b), MulZero(a.z, b)); }
float3 MulZero(float3 a, float3 b) { return float3(MulZero(a.x, b.x), MulZero(a.y, b.y), MulZero(a.z, b.z)); }
float Max3(float a, float b, float c) { return max(max(a, b), c); }
float Max3(float3 a) { return max(max(a.x, a.y), a.z); }

static const uint OFFS_BLUE[4] = { 0, 2, 1, 3 };
static const float3 CORNERS[9] = {
    float3(0, 0, 0), float3(0.5f, 0, 0), float3(0, 0.5f, 0), float3(0, 0, 0.5f), float3(0.5f, 0.5f, 0),
    float3(0.5f, 0, 0.5f), float3(0, 0.5f, 0.5f), float3(0.5f, 0.5f, 0.5f), float3(0, 0, 0)
};

float Mul(float a, float b) { return mad(a, b, 0.0f); }
float3 Mul(float a, float3 b) { return float3(Mul(a, b.x), Mul(a, b.y), Mul(a, b.z)); }
float3 Mul(float3 a, float b) { return float3(Mul(a.x, b), Mul(a.y, b), Mul(a.z, b)); }
float3 Mul(float3 a, float3 b) { return float3(Mul(a.x, b.x), Mul(a.y, b.y), Mul(a.z, b.z)); }
float3 Bounded(float3 x) { return min(x, 65504.0f); }
float3 BoundedBoth(float3 x) { return max(min(x, 65504.0f), -65504.0f); }

struct Layer { float4 r0, r1, r2, r3, r4; };

Layer ReadLayer(uint o)
{
    Layer l;
    l.r0 = FogRow(o >> 4);
    l.r1 = FogRow((o >> 4) + 1);
    l.r2 = FogRow((o >> 4) + 2);
    l.r3 = FogRow((o >> 4) + 3);
    l.r4 = FogRow((o >> 4) + 4);
    return l;
}

float LayerDensity(uint o, float c, float h, float2 n0, float2 n1, float2 n2)
{
    Layer l = ReadLayer(o);
    float hz = saturate(mad(h, l.r2.w, l.r2.z));
    float b1 = mad(l.r4.y, n1.y, Mul(l.r3.y, n1.x));
    float b0 = mad(l.r4.x, n0.y, Mul(l.r3.x, n0.x));
    float b2 = mad(l.r4.z, n2.y, Mul(l.r3.z, n2.x));
    float k1 = mad(l.r1.y - l.r0.y, hz, l.r0.y);
    float k0 = mad(l.r1.x - l.r0.x, hz, l.r0.x);
    float k2 = mad(l.r1.z - l.r0.z, hz, l.r0.z);
    float k3 = mad(l.r1.w - l.r0.w, hz, l.r0.w);
    float s = Mul(b1, k1);
    s = mad(b0, k0, s);
    s = mad(b2, k2, s);
    float base = mad(l.r4.w - l.r3.w, c, l.r3.w);
    float amt = saturate(Mul(l.r2.x, c));
    float d = max(0.0f, Mul(Mul(k3, amt), base + s));
    float x = saturate(mad(abs(c - d), FOG(0x954), FOG(0x950)));
    return Mul(mad(FOG(0x95c) - FOG(0x958), x, FOG(0x958)), d);
}

float LayerDensityFar(uint o, float c, float h, float2 n0, float2 n1)
{
    Layer l = ReadLayer(o);
    float f = FOG(o + 0x60);
    float b1 = mad(l.r4.y, n1.y, Mul(l.r3.y, n1.x));
    float hz = saturate(mad(h, l.r2.w, l.r2.z));
    float b0 = mad(l.r4.x, n0.y, Mul(l.r3.x, n0.x));
    float s = mad(l.r4.w - l.r3.w, c, l.r3.w);
    s = mad(b1, mad(l.r1.y - l.r0.y, hz, l.r0.y), s);
    s = mad(b0, mad(l.r1.x - l.r0.x, hz, l.r0.x), s);
    float d = Mul(mad(l.r1.w - l.r0.w, hz, l.r0.w), saturate(Mul(l.r2.x, c)));
    d = max(0.0f, Mul(d, s));
    float cc = mad(-d, f, c);
    d = Mul(f, d);
    float x = saturate(mad(abs(cc), FOG(0x954), FOG(0x950)));
    return Mul(mad(FOG(0x95c) - FOG(0x958), x, FOG(0x958)), d);
}

float CascadeEdge(float3 q)
{
    float m = max(abs(q.x), abs(q.y));
    if (asuint(SHD(0x1c4)) != 0)
        m = max(Mul(5.0000005f, max(0.0f, -0.4f + abs(-0.5f + q.z))), m);
    return m;
}

struct Cascade { float3 p; float edge; float slot; uint index; };

float3 ToCascade(uint i, float3 p)
{
    return float3(mad(ShadowRow(9 + i).x, p.x, ShadowRow(13 + i).x), mad(ShadowRow(9 + i).y, p.y, ShadowRow(13 + i).y), mad(ShadowRow(9 + i).z, p.z, ShadowRow(13 + i).z));
}

Cascade PickCascade(float3 p, bool first)
{
    float limit = 0.5f - (SHD(0x178) + SHD(0x178));
    float3 q0 = ToCascade(0, p), q1 = ToCascade(1, p), q2 = ToCascade(2, p), q3 = ToCascade(3, p);
    float m0 = CascadeEdge(q0), m1 = CascadeEdge(q1), m2 = CascadeEdge(q2), m3 = CascadeEdge(q3);
    Cascade c;
    c.p = q3;
    c.edge = m3;
    c.index = 3;
    if (limit > m2) { c.p = q2; c.edge = m2; c.index = 2; }
    if (limit > m1) { c.p = q1; c.edge = m1; c.index = 1; }
    if (first && limit > m0) { c.p = q0; c.edge = m0; c.index = 0; }
    c.slot = 0.5f + float(int(c.index));
    return c;
}

float Lit(float x, float y, float z) { return shadowTex.SampleCmpLevelZero(shadowSamp, float2(x, y), z); }

float3 ToShadow(float3 r)
{
    float3 p;
    p.x = mad(SHD(0x20), r.z, mad(SHD(0x10), r.y, Mul(SHD(0x00), r.x)));
    p.y = mad(SHD(0x24), r.z, mad(SHD(0x14), r.y, Mul(SHD(0x04), r.x)));
    p.z = mad(SHD(0x28), r.z, mad(SHD(0x18), r.y, Mul(SHD(0x08), r.x)));
    return p;
}

float Middle(float x, float a, float b) { return min(max(x, min(a, b)), max(a, b)); }

float InvPow15(float x) { return rcp(exp2(Mul(1.5f, log2(x)))); }

#if LOCAL_FOG
static ByteAddressBuffer gridBuf;
static uint gridAt;
static Texture3D<uint4> cellTex;
float4 Grid(uint o) { return asfloat(gridBuf.Load4(gridAt + o)); }

struct Volume
{
    float4 centre, look, detail, alongX, alongY, alongZ, taper;
    uint band, dimmer;
    float3 glow, fog;
};

Volume ReadVolume(uint n)
{
    uint row = n * 144u + 32u;
    Volume v;
    v.centre = Grid(row);
    v.look = Grid(row + 16u);
    v.detail = Grid(row + 32u);
    v.band = asuint(Grid(row + 48u).w);
    v.dimmer = asuint(Grid(row + 64u).w) & 255u;
    v.alongX = Grid(row + 80u);
    v.alongY = Grid(row + 96u);
    v.alongZ = Grid(row + 112u);
    v.taper = Grid(row + 128u);
    v.glow = volumeBuf.Load(n * 2u).xyz;
    v.fog = volumeBuf.Load(n * 2u + 1u).xyz;
    return v;
}

struct Walk
{
    int3 at;
    uint4 words;
    uint fifth, word, last, bits;
};

uint Bits(Walk w)
{
    uint x = w.word == 0u ? w.words.x : w.word == 1u ? w.words.y : w.word == 2u ? w.words.z : w.word == 3u ? w.words.w : w.fifth;
    if (w.word > 4u)
        x = cellTex.Load(int4(w.at.xy, uint(w.at.z) + w.word, 0)).x;
    return WaveActiveBitOr(x);
}

bool Next(inout Walk w, inout uint n)
{
    [loop]
    while (w.bits == 0u && w.word < w.last)
    {
        ++w.word;
        w.bits = Bits(w);
    }
    if (w.bits == 0u)
        return false;
    uint bit = firstbitlow(w.bits);
    w.bits ^= 1u << bit;
    n = w.word * 32u + bit;
    return true;
}
#endif

[numthreads(8, 4, 1)]
#if LOCAL_FOG
[WaveSize(32)]
#endif
void main(uint3 group : SV_GroupID, uint3 tid : SV_GroupThreadID)
{
    uint table0 = ud[1].x;
    uint table1 = ud[1].y;
    CopyBlocks(table0, table1, tid.y * 8u + tid.x);
    BindViews(table0, table1);
#if LOCAL_FOG
    uint first = asuint(FOG(0x970)) * asuint(FOG(0x974)) * 3;
#else
    uint first = asuint(FOG(0x970)) * asuint(FOG(0x974)) * 2;
#endif
    uint tile = asuint(tileBuf.Load(first + ud[1].w + group.x).x);
    uint2 pixel = uint2(((tile << 3) & 0x7f8) + tid.x, (((tile >> 8) & 255) << 2) + tid.y);
    uint2 cell = pixel / 3;
    float2 rayEnd = classTex.Load(int3(pixel, 0)).xy;
    float farEnd = rayEnd.y;
    float cellEnd = max(0.0f, classTex.Load(int3(cell * 3, 0)).y);
    {
        uint2 c = cell * 3;
        cellEnd = Max3(cellEnd, classTex.Load(int3(c + uint2(1, 0), 0)).y, classTex.Load(int3(c + uint2(2, 0), 0)).y);
        cellEnd = Max3(cellEnd, classTex.Load(int3(c + uint2(0, 1), 0)).y, classTex.Load(int3(c + uint2(1, 1), 0)).y);
        cellEnd = Max3(cellEnd, classTex.Load(int3(c + uint2(2, 1), 0)).y, classTex.Load(int3(c + uint2(0, 2), 0)).y);
        cellEnd = Max3(cellEnd, classTex.Load(int3(c + uint2(1, 2), 0)).y, classTex.Load(int3(c + uint2(2, 2), 0)).y);
    }
    bool writesCell = farEnd == cellEnd;

    uint corner = uint(rayEnd.x);
    uint fullX = (corner == 1 || corner == 2) ? ((pixel.x << 1) | 1) : (pixel.x << 1);
    uint fullY = (corner == 2 || corner == 3) ? ((pixel.y << 1) | 1) : (pixel.y << 1);
    float u = FOG(0x1b0) * (0.5f + float(fullX));
    float v = FOG(0x1b4) * (0.5f + float(fullY));
    float2 uv = float2(u, v);
    float clipX = mad(u, 2.0f, -1.0f);
    float clipY = mad(v, -2.0f, 1.0f);
    float3 ray;
    ray.x = mad(PASS(0x10), clipX, mad(clipY, PASS(0x14), PASS(0x18)));
    ray.y = mad(PASS(0x1c), clipX, mad(clipY, PASS(0x20), PASS(0x24)));
    ray.z = mad(PASS(0x28), clipX, mad(clipY, PASS(0x2c), PASS(0x30)));

    float start = 0.0f;
    {
        uint ix = uint(PASS(0x44) * u);
        uint iy = uint(PASS(0x48) * v);
        Texture2D<uint4> maskTex = ResourceDescriptorHeap[ViewSlot(table0, 0x8e0u)];
        uint m = maskTex.Load(int3(min(asuint(SCENE(0x384)) - 1, ix), min(asuint(SCENE(0x388)) - 1, iy >> 4), 0)).x;
        if ((m & (1u << (iy & 15))) != 0)
        {
            float4 g = nearTex.GatherRed(clampSamp, uv);
            float n = min(min(min(g.x, g.y), g.z), g.w);
            if (0.0f < n)
                start = max(0.0f, MulZero(PASS(0x08), rcp((PASS(0x0c) + 1.0f) - n)));
        }
    }

    float3 eye = float3(0.0f - VIEW(0xc0), 0.0f - VIEW(0xc4), 0.0f - VIEW(0xc8));
    float a = mad(ray.z, ray.z, mad(ray.x, ray.x, MulZero(ray.y, ray.y)));
    float fourSquares = MulZero(4.0f, a);
    float shellNear = -1.0f, shellFar = -1.0f;
    {
        float ey = -VIEW(0xc4) - FRAME(0x25c);
        float ex = -VIEW(0xc0) - FRAME(0x258);
        float ez = FOG(0x918) + -VIEW(0xc8);
        float R = FOG(0x3e4) + FOG(0x918);
        float c = (MulZero(ez, ez) + (MulZero(ey, ey) + MulZero(ex, ex))) - MulZero(R, R);
        float b = mad(ez, ray.z, mad(ex, ray.x, MulZero(ey, ray.y))) * 2.0f;
        float disc = mad(b, b, -MulZero(c, fourSquares));
        if (!(a == 0.0f || 0.0f > disc))
        {
            float q = sqrt(disc);
            float r = rcp(a + a);
            shellNear = MulZero(-b - q, r);
            shellFar = MulZero(q - b, r);
        }
    }
    float airNear = -1000.0f, airFar = -1000.0f;
    {
        float kz = AIR(0x20) + (MulZero(0.001f, eye.z) - AIR(0x2c));
        float kx = MulZero(0.001f, eye.x) - AIR(0x24);
        float ky = MulZero(0.001f, eye.y) - AIR(0x28);
        float c = (MulZero(kz, kz) + (MulZero(ky, ky) + MulZero(kx, kx))) - MulZero(AIR(0x20), AIR(0x20));
        float b = mad(kz, ray.z, mad(kx, ray.x, MulZero(ky, ray.y))) * 2.0f;
        float disc = mad(b, b, -MulZero(c, fourSquares));
        if (!(a == 0.0f || 0.0f > disc))
        {
            float q = sqrt(disc);
            float r = rcp(a + a);
            airNear = 1000.0f * MulZero(-b - q, r);
            airFar = 1000.0f * MulZero(q - b, r);
        }
    }
    float reach;
    if (0.0f < airNear && 0.0f < airFar && PASS(0x38) < farEnd)
        reach = min(min(farEnd, airNear), airFar);
    else
        reach = (0.0f < shellNear || 0.0f < shellFar) ? min(farEnd, max(shellNear, shellFar)) : 0.0f;
    float end = min(FOG(0x808), reach);

    float jitter = frac(MulZero(0.25f, float(OFFS_BLUE[uint(int(FOG(0x4b0))) & 3])) + blueTex.Load(int4(fullX & 63, fullY & 63, 0, 0)).x);
#if LOCAL_FOG
    {
        gridBuf = ResourceDescriptorHeap[BlockSlot(table0, 0xc80u, gridAt)];
    }
    float4 gridHead = Grid(0);
    uint2 low = uint2(uint(MulZero(gridHead.z, u)), uint(MulZero(gridHead.w, v)));
#else
    uint gridAt;
    ByteAddressBuffer gridBlock = ResourceDescriptorHeap[BlockSlot(table0, 0xc80u, gridAt)];
    float2 gridSize = asfloat(gridBlock.Load2(gridAt + 8u));
    uint2 low = uint2(uint(MulZero(gridSize.x, u)), uint(MulZero(gridSize.y, v)));
#endif
    float coarse = coarseDepthTex.Load(int3(low, 0)).x;
    uint flags = asuint(FOG(0x96c));
    float capture = asfloat(0xffffffffu);
    bool wantCapture = (flags & 0x200) != 0;
    if (wantCapture)
    {
        capture = captureTex.Load(int3(pixel, 0)).x;
        wantCapture = asuint(capture) != 0xffffffffu;
    }

    float3 light = 0, fade = 1, capLight = 0, capFade = 1;
    bool captured = false;
    float next = 0.0f, last = start, centre = start, top = 0.0f, hit = 0.0f, from = 0.0f;
    float weight = 0.0f, weightDist = 0.0f, weight2 = 0.0f, turns = 0.0f;
    float3 motion = 0;

    if (start <= end && FOG(0x418) < 1.0f)
    {
        float rayInverse = rsqrt(a);
        float3 view = float3(MulZero(rayInverse, ray.x), MulZero(rayInverse, ray.y), MulZero(rayInverse, ray.z));
        float cosSun = mad(FOG(0x498), view.z, mad(FOG(0x490), view.x, MulZero(FOG(0x494), view.y)));
        cosSun = min(max(cosSun, -1.0f), 1.0f);
        float dropSize = FOG(0x7ec);
        float airG = AIR(0x6c);
        float cloudG = FOG(0xa00);
        float dropG = exp2(MulZero(-0.1429086f, rcp(-1.67154f + dropSize)));
        float dropAlpha = exp2(5.229611f - MulZero(11.964097f, rcp(5.52825f + dropSize)));
        float dropBlend = exp2(-0.96067333f - MulZero(0.8642969f, rcp(-0.641583f + dropSize)));
        float dropDraine = exp2(-0.61882097f - MulZero(3.1837249f, rcp(3.91029f + dropSize)));
        float absCos = abs(cosSun);
        float q = mad(absCos, mad(absCos, mad(absCos, -0.0187293f, 0.074261f), -0.2121144f), 1.5707288f);
        float root = sqrt(1.0f - absCos);
        float angleNear = root * q;
        float angleFar = mad(-root, q, 3.1415927f);
        bool lit = 0.0f < cosSun;
        float lutV = saturate(MulZero(2.864789f, !(absCos >= 0.0f) ? angleFar : angleNear));
        float3 cloudPhase = phaseTex.SampleLevel(clampSamp, float2(lit ? 0.4375f : 0.5625f, lutV), 0).xyz;
        cloudPhase = MulZero(lit ? FOG(0x470) : FOG(0x474), cloudPhase);
        float phaseV = saturate(MulZero(1.9098593f, -0.5235988f + (!(-0.0f >= cosSun) ? angleFar : angleNear)));
        float m1 = mad(cosSun, cosSun, 1.0f);
        float m2 = cosSun + cosSun;
        float phaseR = MulZero(0.059683103f, m1);
        float airG2 = MulZero(airG, airG), cloudG2 = MulZero(cloudG, cloudG);
        float phaseM = MulZero(MulZero(MulZero(MulZero(0.119366206f, 1.0f - airG2), rcp(2.0f + airG2)), m1), InvPow15(mad(airG, -m2, 1.0f + airG2)));
        float phaseC = MulZero(FOG(0xa04), MulZero(0.07957747f, MulZero(1.0f - cloudG2, InvPow15(mad(cloudG, -m2, 1.0f + cloudG2)))));
        float s1 = MulZero(dropG, dropG);
        float hg1 = MulZero(MulZero(0.07957747f, 1.0f - s1), InvPow15(mad(-m2, dropG, 1.0f + s1)));
        float s4 = MulZero(dropDraine, dropDraine);
        float d1 = MulZero(MulZero(MulZero(0.07957747f, 1.0f - s4), InvPow15(mad(-m2, dropDraine, 1.0f + s4))), mad(MulZero(cosSun, cosSun), dropAlpha, 1.0f));
        float d2 = rcp(1.0f + MulZero(1.0f + (s4 + s4), MulZero(0.33333334f, dropAlpha)));
        float phaseD = mad(dropBlend, mad(d1, d2, -hg1), hg1);

#if LOCAL_FOG
        float2 gridSpan = Grid(16).xy;
        float gridStart = gridSpan.x;
        float gridInv = rcp(Middle(sliceTex.Load(int3(low, 0)).y, PASS(0x34), gridSpan.y) - gridStart);
        cellTex = ResourceDescriptorHeap[ViewSlot(table0, 0x740u)];
        float3 sunTint = float3(SUN(0x148), SUN(0x14c), SUN(0x150)) + -1.0f;
#endif
        float2 globe = float2(FRAME(0x258), FRAME(0x25c));
        float3 ambientMap = float3(FRAME(0x7cc), FRAME(0x7d0), FRAME(0x7d4));
        float2 skyCurve = float2(FRAME(0x400), FRAME(0x404));
        float skyNudge = rcp(float(asuint(FRAME(0x3f4))));
        float2 exposure = float2(EXPO(0x00), EXPO(0x08));
        float3 moon = float3(LIGHT(0x90), LIGHT(0x94), LIGHT(0x98));
        float2 lampK = float2(LIGHT(0x9c), LIGHT(0xf0));
        float3 sceneK = float3(SCENE(0x6dc), SCENE(0x4c8), PASS(0x38));
        float3 sliceK = float3(Mul(68.0f, FRAME(0x250)), rcp(FRAME(0x240)), FRAME(0x254));
        bool innerCascade = asuint(SCENE(0x52c)) == 0x3f800000;
        bool noShadow = asuint(SHD(0x3c)) == 0;
        float2 shell = float2(min(0.05f, AIR(0x50) - AIR(0x20)), max(0.05f, AIR(0x50) - AIR(0x20)));
        float4 airK = float4(0.05f + AIR(0x20), 1.0f - AIR(0x20), AIR(0xb4) + -1.0f, AIR(0xc4) - AIR(0xc0));
        float4 stepK = float4(FOG(0x994) + -1.0f, FOG(0x998) + -1.0f, FOG(0x8cc) - FOG(0x8c8), 1.0f - FOG(0x224));
        float4 inverse = float4(rcp(FOG(0x41c)), rcp(FOG(0x8a8)), rcp(1.0f - FOG(0x8dc)), rcp(1.0e-7f + FOG(0xa7c)));
        float2 glowRange = float2(min(0.0f, sceneK.y), max(0.0f, sceneK.y));
        float countSlope, countBase;
        {
            float more = FOG(0xb24) + -2.0f;
            float cs = mad(view.z, -SUN(0x118), mad(view.x, -SUN(0x110), Mul(view.y, -SUN(0x114))));
            float an = mad(mad(Mul(cs, cs), -0.698131f, -0.872664f), cs, 1.5707964f);
            an = saturate(Mul(0.31830987f, -an) + 1.0f);
            countSlope = mad(-an, more, -1.0f);
            countBase = mad(an, more, 2.0f);
        }
        float3 dim = float3(float(asuint(FOG(0x9b0))), float(asuint(FOG(0x9b4))), float(asuint(FOG(0x9b8))));
        int2 strideAt = int2(int(min(dim.x - 1.0f, floor(Mul(dim.x, u)))), int(min(dim.y - 1.0f, floor(Mul(dim.y, v)))));

        float t = start;
        float step = 0.1f;
        float bank = FOG(0x914);
        int turn = 0;
        int slicesDone = int(Mul(sliceK.x, log2(mad(saturate(Mul(0.0f, sliceK.y)), sliceK.z, 1.0f))));
        [loop]
        while (true)
        {
            step = min(step, max(0.01f, end - t));
            next = step + t;
            float stepAt = mad(step, jitter, t);
            float stepIn = min(stepAt, end);
            float3 pos = float3(mad(stepIn, ray.x, eye.x), mad(stepIn, ray.y, eye.y), mad(stepIn, ray.z, eye.z));
            float3 rel = float3(VIEW(0xc0) + pos.x, VIEW(0xc4) + pos.y, VIEW(0xc8) + pos.z);
            float dy = pos.y - globe.y, dx = pos.x - globe.x, dz = FOG(0x918) + pos.z;
            float dist = sqrt(mad(dz, dz, mad(dx, dx, Mul(dy, dy))));
            float h = saturate(Mul((dist - FOG(0x918)) - FOG(0x3e0), FOG(0x3e8)));
            float w = sqrt(Mul(FOG(0x80c), stepIn));
            float along2 = saturate(Mul(next, inverse.x));
            float cloudU = SHD(0x21c) + mad(SHD(0x218), rel.z, mad(SHD(0x214), rel.y, Mul(SHD(0x210), rel.x)));
            float cloudV = SHD(0x22c) + mad(SHD(0x228), rel.z, mad(SHD(0x224), rel.y, Mul(SHD(0x220), rel.x)));
            float2 m = float2(mad(ambientMap.z, rel.x, ambientMap.x), mad(ambientMap.z, rel.y, ambientMap.y));
            float skyAt = Mul(skyCurve.x, log2(mad(skyCurve.y, stepAt, 1.0f)));
            float strideZ = Mul(FOG(0x9ac), log2(mad(FOG(0x9a8), next, 1.0f)));
            int strideSlice = int(min(dim.z - 1.0f, floor(Mul(dim.z, strideZ))));
            float3 spot = float3(mad(FOG(0x3f0), pos.x, 0.5f), mad(FOG(0x3f0), pos.y, 0.5f), h);

            float3 airSmall = rayleighTex.SampleLevel(volumeSamp, float3(uv, w), 0).xyz;
            float3 airLarge = mieTex.SampleLevel(volumeSamp, float3(uv, w), 0).xyz;
            float3 airScatter = extinctTex.SampleLevel(volumeSamp, float3(uv, w), 0).xyz;
            float3 airExtinct = absorbTex.SampleLevel(volumeSamp, float3(uv, w), 0).xyz;
            float3 airGlow = glowTex.SampleLevel(volumeSamp, float3(uv, w), 0).xyz;
            float2 warpM = noiseTex.SampleLevel(warpSamp, float3(mad(FOG(0xa58), pos.x, FOG(0x7f0)), mad(FOG(0xa58), pos.y, FOG(0x7f4)), mad(FOG(0xa58), pos.z, FOG(0x7f8))), 0).xy;
            float2 warpC = noiseTex.SampleLevel(warpSamp, float3(mad(FOG(0xa48), pos.x, FOG(0x7e0)), mad(FOG(0xa48), pos.y, FOG(0x7e4)), mad(FOG(0xa48), pos.z, FOG(0x7e8))), 0).xy;
            float4 cloudMap = cloudTex.SampleLevel(layerSamp, spot, 0);
            float3 cloudDepth = cloudShadowTex.SampleLevel(clampSamp, float2(cloudU, cloudV), 1.0f).xyz;
            float3 skyAbove = ambientHighTex.SampleLevel(clampSamp, float3(m, 0), 0).xyz;
            float3 skyBelow = ambientLowTex.SampleLevel(clampSamp, float3(m, 0), 0).xyz;
            float3 sun = sunTex.SampleLevel(clampSamp, exp2(Mul(0.25f, log2(Mul(0.000125f, pos.z)))), 0).xyz;
            float3 skyVolume = skyTex.SampleLevel(clampSamp, float3(uv, max(0.0f, skyAt - skyNudge)), 0).xyz;
            float3 groundMap = groundTex.SampleLevel(groundSamp, float2(mad(FOG(0x8b8), pos.x, FOG(0x8b0)), mad(FOG(0x8bc), pos.y, FOG(0x8b4))), max(0.0f, FOG(0x94c) + (1.0f + log2(Mul(pos.z, inverse.y))))).xyz;
            float skip = skipTex.SampleLevel(clampSamp, float3(uv, strideZ), 0).x;
            float stride = strideTex.Load(int4(strideAt, strideSlice, 0)).x;
#if LOCAL_FOG
            float slice = saturate(Mul(stepIn - gridStart, gridInv));
            uint layer = uint(Mul(32.0f, slice)) * 6u;
            uint words = cellTex.Load(int4(low, layer + 5u, 0)).x;
#endif

            bool cast = false;
            bool read = false;
            float3 tint = 1.0f;
            if (!noShadow && FOG(0xa08) > stepAt)
            {
                float along = saturate(Mul(0.071428575f, -16.0f + t));
                float count = min(4096.0f, max(1.0f, round(mad(countSlope, along, countBase))));
                Cascade here = PickCascade(ToShadow(rel), innerCascade);
                float2 atlas = float2(0.5f + here.p.x, Mul(0.25f, here.slot + here.p.y));
                float smoke = smokeDepthTex.SampleLevel(pointSamp, atlas, 0).x;
                float3 smokeColor = smokeColorTex.SampleLevel(clampSamp, atlas, 0).xyz;
                cast = true;
                if (1.0f < count)
                {
                    float3 ra = float3(VIEW(0xc0) + mad(t, ray.x, eye.x), VIEW(0xc4) + mad(t, ray.y, eye.y), VIEW(0xc8) + mad(t, ray.z, eye.z));
                    float3 rb = float3(VIEW(0xc0) + mad(next, ray.x, eye.x), VIEW(0xc4) + mad(next, ray.y, eye.y), VIEW(0xc8) + mad(next, ray.z, eye.z));
                    float inv = rcp(count);
                    float ea = Mul(jitter, inv);
                    float3 pa = ToShadow(ra);
                    float3 span = ToShadow(rb) - pa;
                    float jn = (-1.0f + jitter) + count;
                    float eb = Mul(jn, inv);
                    float3 q0 = float3(mad(ea, span.x, pa.x), mad(ea, span.y, pa.y), mad(ea, span.z, pa.z));
                    float3 q1 = float3(mad(eb, span.x, pa.x), mad(eb, span.y, pa.y), mad(eb, span.z, pa.z));
                    Cascade c0 = PickCascade(q0, innerCascade);
                    Cascade c1 = PickCascade(q1, innerCascade);
                    float y0 = c0.slot + c0.p.y, x0 = 0.5f + c0.p.x, z0 = c0.p.z;
                    float y1 = c1.slot + c1.p.y, x1 = 0.5f + c1.p.x, z1 = c1.p.z;
                    bool ok = false;
                    if (!(0.0f > z0 || 1.0f < z0)) ok = abs(c0.edge) <= 0.5f;
                    if (ok)
                    {
                        read = true;
                        float n1 = -1.0f + count;
                        float inv1 = rcp(n1);
                        float mid[6];
                        float litA = Lit(x0, Mul(0.25f, y0), z0);
                        float litB = Lit(x1, Mul(0.25f, y1), z1);
                        if (c0.index == c1.index)
                        {
                            [unroll] for (uint k = 0; k < 6; ++k)
                            {
                                float e = Mul(float(k + 1), inv1);
                                mid[k] = Lit(mad(e, x1 - x0, x0), mad(Mul(0.25f, y1 - y0), e, Mul(0.25f, y0)), mad(e, z1 - z0, z0));
                            }
                        }
                        else
                        {
                            float3 s = Mul(span, Mul(jn - jitter, inv));
                            [unroll] for (uint k = 0; k < 6; ++k)
                            {
                                float e = Mul(float(k + 1), inv1);
                                Cascade ci = PickCascade(float3(mad(e, s.x, q0.x), mad(e, s.y, q0.y), mad(e, s.z, q0.z)), innerCascade);
                                mid[k] = Lit(0.5f + ci.p.x, Mul(0.25f, ci.slot + ci.p.y), ci.p.z);
                            }
                        }
                        float sum = litA;
                        [unroll] for (uint k = 0; k < 6; ++k)
                            sum = float(k + 1) < n1 ? mid[k] + sum : sum;
                        [loop] for (float i = 7.0f; i < n1; i = 1.0f + i)
                        {
                            float e = Mul(i, inv1);
                            float g = Mul(jn - jitter, inv);
                            float3 s = Mul(span, g);
                            Cascade ci = PickCascade(float3(mad(e, s.x, q0.x), mad(e, s.y, q0.y), mad(e, s.z, q0.z)), innerCascade);
                            float3 at = float3(0.5f + ci.p.x, Mul(0.25f, ci.slot + ci.p.y), ci.p.z);
                            if (c0.index == c1.index) at = float3(mad(e, x1 - x0, x0), mad(Mul(0.25f, y1 - y0), e, Mul(0.25f, y0)), mad(e, z1 - z0, z0));
                            sum = Lit(at.x, at.y, at.z) + sum;
                        }
                        sum = litB + sum;
                        if (smoke < here.p.z) tint = smokeColor;
                        tint = Mul(Mul(sum, inv), tint);
                    }
                }
                else
                {
                    bool ok = false;
                    if (!(0.0f > here.p.z || 1.0f < here.p.z)) ok = abs(here.edge) <= 0.5f;
                    if (ok)
                    {
                        read = true;
                        float2 range = shadowRangeTex.SampleLevel(pointSamp, atlas, 0).xy;
                        float lit = Lit(atlas.x, atlas.y, here.p.z);
                        if (smoke < here.p.z) tint = smokeColor;
                        if (here.p.z >= range.x) tint = Mul(lit, tint);
                        if (!(here.p.z <= range.y)) tint = 0.0f;
                    }
                }
            }

            float3 glow, scatA, ext;
            {
                float kx = Mul(0.001f, pos.x), ky = Mul(0.001f, pos.y), kz = mad(0.001f, pos.z, AIR(0x20));
                float r = sqrt(mad(kz, kz, mad(kx, kx, Mul(ky, ky))));
                if (airK.x >= r)
                {
                    float inv = rcp(r);
                    float c = AIR(0x20) + min(max(r - AIR(0x20), shell.x), shell.y);
                    kx = Mul(c, Mul(kx, inv));
                    ky = Mul(c, Mul(ky, inv));
                    kz = Mul(c, Mul(kz, inv));
                }
                float dt = mad(FOG(0x498), kz, mad(FOG(0x490), kx, Mul(FOG(0x494), ky)));
                ky = mad(-dt, FOG(0x494), ky);
                kx = mad(-dt, FOG(0x490), kx);
                kz = mad(-dt, FOG(0x498), kz);
                float es = saturate(airK.y + sqrt(mad(kz, kz, mad(kx, kx, Mul(ky, ky)))));
                es = max(0.0f < dt ? 1.0f : 0.0f, es);
                float f = saturate(Mul(AIR(0xe0), stepIn));
                {
                    float g = Mul(AIR(0xbc), AIR(0xb8) - f);
                    bool low = AIR(0xb8) > f;
                    f = saturate(mad(low ? Mul(AIR(0xb8), f) : Mul(1.0f - AIR(0xb8), -1.0f + f), rcp(low ? g + f : (1.000001f - f) - g), low ? 0.0f : 1.0f));
                }
                float3 air = Mul(airLarge, phaseM) + Mul(airSmall, phaseR);
                air = float3(mad(air.x, es, airGlow.x), mad(air.y, es, airGlow.y), mad(air.z, es, airGlow.z));
                float dens = Mul(Mul(0.0001f, mad(airK.z, f, 1.0f)), mad(airK.w, saturate(mad(dist, AIR(0xe4), AIR(0xe8))), AIR(0xc0)));
                glow = Mul(Mul(FogRow(0xa2).xyz, air), dens);
                scatA = Mul(dens, airScatter);
                ext = Mul(dens, airExtinct);
            }
            float strength = Max3(scatA);
            float gsum = Mul(FOG(0x480), strength);

            float cam = sqrt(mad(rel.z, rel.z, mad(rel.x, rel.x, Mul(rel.y, rel.y))));
            float nextGate = 0.0f, nextRoom = 0.0f;
            if (1.0f > along2)
            {
                float grow = mad(mad(along2, stepK.x, 1.0f), FOG(0x990), -0.1f);
                grow = mad(saturate(Mul(FOG(0x9a4), -1.0f + exp2(Mul(FOG(0x9a0), next)))), grow, 0.1f);
                float floorAt = max(0.0f, mad(-1.0f + exp2(Mul(FOG(0x9bc), Mul(FOG(0x9c8), float(strideSlice)))), -FOG(0x9d0), next));
                float sk = saturate(mad(-saturate(1.0f - bank), along2, skip));
                bank = max(0.0f, bank - sk);
                nextGate = Mul(mad(stepK.y, sk, 1.0f), grow);
                nextRoom = BoundedBoth(stride).x - floorAt;
            }
            float transIn, transEdge, cloudLit;
            {
                float side = SHD(0x23c) + mad(SHD(0x238), rel.z, mad(SHD(0x234), rel.y, Mul(SHD(0x230), rel.x)));
                float ku = abs(mad(cloudU, 2.0f, -1.0f)), kv = abs(mad(cloudV, 2.0f, -1.0f));
                bool mapped = !(ku > 1.0f || kv > 1.0f);
                float keep = mapped ? saturate(Mul(10.0f, -0.9f + max(ku, kv))) : 1.0f;
                float3 depth = mapped ? BoundedBoth(cloudDepth) : 0.0f;
                float trans = exp2(Mul(-1.442695f, min(depth.z, max(0.0f, mad(depth.y, side, -depth.x)))));
                trans = FOG(0x444) + trans;
                transIn = saturate(trans);
                transEdge = Mul(saturate(1.0f - trans), keep);
                cloudLit = mad(FOG(0x448) - transIn, keep, transIn);
            }
            float3 skyNear, skyFar;
            {
                float x = saturate(Mul(FOG(0x86c), pos.z));
                skyAbove = BoundedBoth(skyAbove);
                skyBelow = BoundedBoth(skyBelow);
                float3 dl = Mul(exposure.y, Mul(0.88622755f, skyAbove - skyBelow));
                float3 bl = Mul(exposure.y, Mul(0.88622755f, skyBelow));
                skyNear = float3(mad(dl.x, x, bl.x), mad(dl.y, x, bl.y), mad(dl.z, x, bl.z));
                skyFar = skyNear;
                if (1.0f > skyAt)
                {
                    float b = saturate(Mul(19.999996f, -0.95f + skyAt));
                    float3 g = Mul(0.88622755f, Bounded(skyVolume));
                    g = float3(max(0.0f, g.x), max(0.0f, g.y), max(0.0f, g.z));
                    float3 s = float3(mad(-exposure.x, g.x, skyNear.x), mad(-exposure.x, g.y, skyNear.y), mad(-exposure.x, g.z, skyNear.z));
                    float3 kg = Mul(exposure.x, g);
                    skyFar = float3(mad(s.x, b, kg.x), mad(s.y, b, kg.y), mad(s.z, b, kg.z));
                }
            }
            float3 bounce;
            {
                float away = saturate(mad(cam, FOG(0x8c0), FOG(0x8c4)));
                float hk = exp2(MulZero(FOG(0x89c), log2(saturate(1.0f - mad(FOG(0x898), pos.z, FOG(0x894))))));
                float ak = mad(stepK.z, away, FOG(0x8c8));
                float3 g = float3(mad(FOG(0x880), groundMap.x, FOG(0xb44)), mad(FOG(0x884), groundMap.y, FOG(0xb48)), mad(FOG(0x888), groundMap.z, FOG(0xb4c)));
                float ring = 1.0f;
                if (!(FOG(0x8d8) == -1.0f))
                {
                    float gy = pos.y - FOG(0x8d4), gx = pos.x - FOG(0x8d0);
                    float x = saturate(Mul(mad(FOG(0x8d8), sqrt(mad(gx, gx, Mul(gy, gy))), -FOG(0x8dc)), inverse.z));
                    ring = mad(Mul(x, x), mad(-2.0f, x, 3.0f), 0.0001f);
                }
                bounce = Mul(Mul(Mul(hk, g), ak), ring);
            }

            bool misty = sceneK.x > pos.z;
            float2 bendM = 0;
            {
                float qd = Mul(FOG(0x7bc), saturate(mad(stepIn, FOG(0xa40), FOG(0xa44))));
                if (0.0f < qd) bendM = float2(Mul(-0.5f + warpM.x, qd), Mul(-0.5f + warpM.y, qd));
            }
#if LOCAL_FOG
            Walk walk = (Walk)0;
            words = WaveActiveBitOr(words);
            if (words != 0u)
            {
                walk.at = int3(low, layer);
                walk.words = uint4(cellTex.Load(int4(low, layer, 0)).x, cellTex.Load(int4(low, layer + 1u, 0)).x, cellTex.Load(int4(low, layer + 2u, 0)).x, cellTex.Load(int4(low, layer + 3u, 0)).x);
                walk.fifth = cellTex.Load(int4(low, layer + 4u, 0)).x;
                walk.word = firstbitlow(words);
                walk.last = firstbithigh(words);
            }
#endif
            float3 mistMap = mistTex.SampleLevel(groundSamp, float2(mad(FOG(0x210), bendM.x + pos.x, FOG(0x220)), mad(bendM.y + pos.y, -FOG(0x214), stepK.w)), 0).xyz;

            float3 phase = 0;
            float3 cloud = 0;
            float cover = 0.0f;
            float3 drift = 0;
            float speed = 0.0f;
            float3 inner = 0;
            if (0.0f < h && FOG(0xb20) > h)
            {
                float densest = 0.0f;
                if (any(cloudMap > 0.0f))
                {
                    float e = saturate(Mul(32.0f, h));
                    float4 c = float4(Mul(e, cloudMap.x), Mul(e, cloudMap.y), Mul(e, cloudMap.z), Mul(e, cloudMap.w));
                    float qd = saturate(mad(cam, FOG(0xa40), FOG(0xa44)));
                    float2 bend = 0;
                    if (0.0f < qd)
                    {
                        float s = mad(FOG(0xa38), c.z, mad(FOG(0xa3c), c.w, mad(FOG(0xa30), c.x, Mul(FOG(0xa34), c.y))));
                        s = Mul(MulZero(s, rcp((c.x + c.y) + (c.z + c.w))), qd);
                        bend = float2(Mul(-0.5f + warpC.x, s), Mul(-0.5f + warpC.y, s));
                    }
                    float3 b = float3(bend.x + pos.x, bend.y + pos.y, bend.x + pos.z);
                    float2 n1 = noiseTex.SampleLevel(noiseSamp, float3(mad(FOG(0x964), b.x, FOG(0x7c0)), mad(FOG(0x964), b.y, FOG(0x7c4)), mad(FOG(0x964), b.z, FOG(0x7c8))), 0).xy;
                    float2 n0 = noiseTex.SampleLevel(noiseSamp, float3(mad(FOG(0x960), b.x, FOG(0x7b0)), mad(FOG(0x960), b.y, FOG(0x7b4)), mad(FOG(0x960), b.z, FOG(0x7b8))), 0).xy;
                    float2 n2 = noiseTex.SampleLevel(noiseSamp, float3(mad(FOG(0x968), b.x, FOG(0x7d0)), mad(FOG(0x968), b.y, FOG(0x7d4)), mad(FOG(0x968), b.z, FOG(0x7d8))), 0).xy;
                    inner = cloudGlowTex.SampleLevel(layerSamp, spot, 0).xyz;
                    if (!(cam < abs(FOG(0x804)))) n2 = 0.5f;
                    n0 = float2(mad(n0.x, 2.0f, -1.0f), mad(n0.y, 2.0f, -1.0f));
                    n1 = float2(mad(n1.x, 2.0f, -1.0f), mad(n1.y, 2.0f, -1.0f));
                    n2 = float2(mad(n2.x, 2.0f, -1.0f), mad(n2.y, 2.0f, -1.0f));
                    if (0.0f < c.x) densest = max(0.0f, LayerDensity(0xba0, c.x, h, n0, n1, n2));
                    if (0.0f < c.y) densest = max(densest, LayerDensity(0xc10, c.y, h, n0, n1, n2));
                    if (0.0f < c.z) densest = max(densest, LayerDensity(0xc80, c.z, h, n0, n1, n2));
                    if (0.0f < c.w) densest = max(densest, LayerDensity(0xcf0, c.w, h, n0, n1, n2));
                }
                cover = saturate(densest);
            }
            bool clouded = 0.0f < cover;
            if (clouded)
            {
                cloud = Mul(FogRow(0x35).xyz, cover);
                ext = float3(mad(FOG(0x3b0), cover, ext.x), mad(FOG(0x3b4), cover, ext.y), mad(FOG(0x3b8), cover, ext.z));
                float mc = Max3(cloud);
                float3 k = Mul(FogRow(0x3b).xyz, mc);
                phase = Mul(FogRow(0x29).xyz, mc);
                strength = mc + strength;
                speed = sqrt(mad(k.z, k.z, mad(k.x, k.x, Mul(k.y, k.y))));
                drift = Mul(speed, -FogRow(0x7a).xyz);
            }

            float3 mist = 0;
            float mistMax = 0.0f;
            float2 band = 0;
            float seen = 1.0f;
            if (misty)
            {
                float bz = bendM.x + pos.z;
                mistMap = Bounded(mistMap);
                bool inside = 0.0f < mistMap.y && bz < mistMap.y;
                seen = pos.z < mistMap.y - FOG(0xb30) ? 0.0f : 1.0f;
                float amount = Mul(saturate(Mul(mistMap.x - bz, inverse.w)), mistMap.z);
                hit = sceneK.z < t ? (inside ? 1.0f : 0.0f) : hit;
                if (0.0f < amount)
                {
                    mist = Mul(FogRow(0x33).xyz, amount);
                    ext = float3(mad(FOG(0x390), amount, ext.x), mad(FOG(0x394), amount, ext.y), mad(FOG(0x398), amount, ext.z));
                    mistMax = Max3(mist);
                    phase = float3(mad(FOG(0x270), mistMax, phase.x), mad(FOG(0x274), mistMax, phase.y), mad(FOG(0x278), mistMax, phase.z));
                    band = float2(Mul(FOG(0x2d0), mistMax), Mul(FOG(0x2d4), mistMax));
                }
            }

            float total = mistMax + strength;
            float share = 1.0f;
            gsum = mad(FOG(0x484), mistMax, gsum);
            float swirl = Mul(FOG(0x20c), mistMax);
            float sum = total;
#if LOCAL_FOG
            float warm = 0.0f;
            if (words != 0u)
            {
                uint n = 0u;
                walk.bits = Bits(walk);
                bool more = Next(walk, n);
                Volume v = ReadVolume(n);
                [loop]
                while (more)
                {
                    uint after = n;
                    bool still = Next(walk, after);
                    Volume ahead = ReadVolume(after);
                    float3 d = rel - v.centre.xyz;
                    float c = v.taper.z != 0.0f ? v.taper.z : 0.0001f;
                    float az = mad(v.alongZ.z, d.z, mad(v.alongY.z, d.y, Mul(v.alongX.z, d.x)));
                    float ay = mad(v.alongZ.y, d.z, mad(v.alongY.y, d.y, Mul(v.alongX.y, d.x)));
                    float ax = mad(v.alongZ.x, d.z, mad(v.alongY.x, d.y, Mul(v.alongX.x, d.x)));
                    float b = mad(-v.taper.z, ay, mad(v.taper.y, az, 1.0f));
                    float y = Mul(sqrt(mad(c, Mul(4.0f, ay), Mul(b, b))) - b, rcp(c + c));
                    float z = MulZero(az, rcp(mad(y, v.taper.z, 1.0f)));
                    float x = MulZero(ax, rcp(mad(v.taper.x, z, mad(y, v.taper.w, 1.0f))));
                    uint kind = asuint(v.look.w);
                    float3 e = float3(abs(x), abs(y), abs(z));
                    if (((kind >> 2) & 1u) != 1u)
                        e = sqrt(mad(x, x, mad(z, z, Mul(y, y))));
                    e = float3(saturate(mad(v.alongX.w, -e.x, v.alongX.w)), saturate(mad(v.alongY.w, -e.y, v.alongY.w)), saturate(mad(v.alongZ.w, -e.z, v.alongZ.w)));
                    uint pw = asuint(v.centre.w);
                    float powerX = f16tof32(pw >> 16), powerY = f16tof32(pw & 0xffffu), powerZ = f16tof32(kind >> 16);
                    bool outside = (e.x == 0.0f && powerX > 0.0f) || (e.y == 0.0f && powerY > 0.0f) || (e.z == 0.0f && powerZ > 0.0f);
                    if (!outside)
                    {
                        float ex = saturate(exp2(MulZero(powerX, log2(e.x))));
                        float ey = saturate(exp2(MulZero(powerY, log2(e.y))));
                        float ez = saturate(exp2(MulZero(powerZ, log2(e.z))));
                        uint bend = asuint(v.look.y);
                        float lowEnd = f16tof32(bend & 0xffffu), highEnd = f16tof32(bend >> 16);
                        float amount = Mul(float(v.dimmer), Mul(Mul(Mul(0.003921569f, ex), ey), ez));
                        if (amount != 0.0f)
                        {
                            float body = amount;
                            if (!(10000.0f <= highEnd || lowEnd == 0.0f))
                            {
                                uint4 m = asuint(v.detail);
                                float3 p = float3(mad(f16tof32(m.x >> 16), x, f16tof32(m.x & 0xffffu)), mad(f16tof32(m.w >> 16), y, f16tof32(m.y >> 16)), mad(f16tof32(m.w & 0xffffu), z, f16tof32(m.y & 0xffffu)));
                                float g = saturate(mad(detailTex.SampleLevel(noiseSamp, p, 0).x, highEnd, lowEnd));
                                float inv = rcp(g);
                                g = (-1.0f + amount) + g;
                                if (isinf(inv)) inv = abs(inv);
                                body = saturate(Mul(inv, g));
                            }
                            float3 g3 = Mul(v.glow, body);
                            float3 f3 = Mul(v.fog, body);
                            float top3 = Max3(g3);
                            uint mixA = asuint(v.look.z), mixB = v.band, mixC = asuint(v.detail.z);
                            float hue = Mul(0.032258064f, float((kind >> 3) & 31u)), hueMix = Mul(0.032258064f, float((kind >> 8) & 31u));
                            float gShare = Mul(f16tof32(asuint(v.look.x) & 0xffffu), top3), gSum = Mul(f16tof32(mixA >> 16), top3);
                            float gPhaseY = Mul(Mul(0.003921569f, float((mixA >> 8) & 255u)), top3), gPhaseX = Mul(Mul(0.003921569f, float(mixA & 255u)), top3);
                            float gBandY = Mul(f16tof32(mixB & 0xffffu), top3), gBandX = Mul(f16tof32(mixB >> 16), top3), gSwirl = Mul(f16tof32(mixC & 0xffffu), top3);
                            float gTotal = top3;
                            if ((kind & 3u) != 0u)
                            {
                                float rest = 1.0f - amount;
                                g3 = Mul(g3 - mist, amount);
                                f3 = Mul(f3 - ext, amount);
                                gShare = Mul(gShare - sum, amount);
                                gSum = Mul(gSum - gsum, amount);
                                gPhaseY = Mul(gPhaseY - phase.y, amount);
                                gPhaseX = Mul(gPhaseX - phase.x, amount);
                                gBandX = Mul(gBandX - band.x, amount);
                                gBandY = Mul(gBandY - band.y, amount);
                                gSwirl = Mul(gSwirl - swirl, amount);
                                gTotal = Mul(gTotal - total, amount);
                                cloud = Mul(rest, cloud);
                                scatA = Mul(rest, scatA);
                                phase.z = Mul(rest, phase.z);
                            }
                            mist = mist + g3;
                            ext = ext + f3;
                            band.y = band.y + gBandY;
                            band.x = band.x + gBandX;
                            swirl = swirl + gSwirl;
                            phase.y = phase.y + gPhaseY;
                            phase.x = phase.x + gPhaseX;
                            sum = sum + gShare;
                            gsum = gsum + gSum;
                            total = gTotal + total;
                            warm = mad(mad(hueMix, warm - hue, hue - warm), amount, warm);
                        }
                    }
                    v = ahead;
                    n = after;
                    more = still;
                }
            }
            float3 hueK = float3(mad(sunTint.x, warm, 1.0f), mad(sunTint.y, warm, 1.0f), mad(sunTint.z, warm, 1.0f));
#endif
            bool full = 0.0f < total;
            float scale = full ? rcp(total) : 1.0f;
            share = full ? Mul(scale, sum) : 1.0f;
            band = float2(Mul(scale, band.x), Mul(scale, band.y));
            {
                float near = saturate(mad(FOG(0x1f0), t, FOG(0x1f4)));
                if (1.0f > near && band.x != 0.0f && band.y != 0.0f)
                {
                    float inv = rcp(band.y);
                    float mixK = FOG(0x1fc);
                    float3 at = float3(Mul(FOG(0x1e8), pos.x), Mul(FOG(0x1e8), pos.y), Mul(FOG(0x1ec), pos.z));
                    swirl = Mul(scale, swirl);
                    float3 wind = Mul(FogRow(0x20).xyz, swirl);
                    uint k = min(asuint(FOG(0x1f8)), 7u);
                    float3 p = float3(mad(at.x, 4.0f, -Mul(mixK, wind.x)), mad(at.y, 4.0f, -Mul(mixK, wind.y)), mad(at.z, 4.0f, -Mul(mixK, wind.z)));
                    float3 pq = float3(mad(at.x, 4.0f, -Mul(mixK + -1.0f, wind.x)), mad(at.y, 4.0f, -Mul(mixK + -1.0f, wind.y)), mad(at.z, 4.0f, -Mul(mixK + -1.0f, wind.z)));
                    p = float3(mad(CORNERS[k].x, swirl, p.x), mad(CORNERS[k].y, swirl, p.y), mad(CORNERS[k].z, swirl, p.z));
                    pq = float3(mad(CORNERS[k + 1].x, swirl, pq.x), mad(CORNERS[k + 1].y, swirl, pq.y), mad(CORNERS[k + 1].z, swirl, pq.z));
                    float da = detailTex.SampleLevel(noiseSamp, p, 0).x;
                    float db = detailTex.SampleLevel(noiseSamp, pq, 0).x;
                    float x = saturate(Mul(mad(mixK, db - da, da - band.x), inv));
                    float x2 = Mul(x, x);
                    float s = mad(-2.0f, x, 3.0f);
                    s = mad(mad(-x2, s, 1.0f), near, Mul(x2, s));
                    mist = Mul(s, mist);
                    ext = Mul(s, ext);
                }
            }

            float3 through = 1.0f;
            if (clouded)
            {
                float n = Mul(Mul(8.0f, saturate(Mul(0.0002f, -stepAt) + 1.0f)), sqrt(Max3(fade)));
                int count = int(max(4.0f, n));
                float inv = rcp(float(count));
                float before = 0.0f;
                bool dark = false;
                [loop]
                for (int j0 = 0; j0 < count; j0 += 4)
                {
                    float d[4], hh[4];
                    float4 far4[4];
                    float2 fine0[4], fine1[4];
                    [unroll] for (int a0 = 0; a0 < 4; ++a0)
                    {
                        float x = Mul(0.5f + float(j0 + a0), inv);
                        d[a0] = Mul(500.0f, Mul(x, x));
                        float3 q = float3(mad(FOG(0x4a0), d[a0], pos.x), mad(FOG(0x4a4), d[a0], pos.y), mad(FOG(0x4a8), d[a0], pos.z));
                        float ly = q.y - globe.y, lx = q.x - globe.x, lz = FOG(0x918) + q.z;
                        hh[a0] = saturate(Mul((sqrt(mad(lz, lz, mad(lx, lx, Mul(ly, ly)))) - FOG(0x918)) - FOG(0x3e0), FOG(0x3e8)));
                        far4[a0] = cloudTex.SampleLevel(layerSamp, float3(mad(FOG(0x3f0), q.x, 0.5f), mad(FOG(0x3f0), q.y, 0.5f), hh[a0]), 0);
                        fine0[a0] = noiseTex.SampleLevel(noiseSamp, float3(mad(FOG(0x960), q.x, FOG(0x7b0)), mad(FOG(0x960), q.y, FOG(0x7b4)), mad(FOG(0x960), q.z, FOG(0x7b8))), 2.0f).xy;
                        fine1[a0] = noiseTex.SampleLevel(noiseSamp, float3(mad(FOG(0x964), q.x, FOG(0x7c0)), mad(FOG(0x964), q.y, FOG(0x7c4)), mad(FOG(0x964), q.z, FOG(0x7c8))), 2.0f).xy;
                    }
                    [unroll] for (int a1 = 0; a1 < 4; ++a1)
                    {
                        if (j0 + a1 < count && !dark)
                        {
                            float3 e = 0;
                            if (0.0f < hh[a1] && 1.0f > hh[a1])
                            {
                                float densest = 0.0f;
                                float s = saturate(Mul(32.0f, hh[a1]));
                                float4 c = float4(Mul(s, far4[a1].x), Mul(s, far4[a1].y), Mul(s, far4[a1].z), Mul(s, far4[a1].w));
                                float2 n0 = float2(mad(fine0[a1].x, 2.0f, -1.0f), mad(fine0[a1].y, 2.0f, -1.0f));
                                float2 n1 = float2(mad(fine1[a1].x, 2.0f, -1.0f), mad(fine1[a1].y, 2.0f, -1.0f));
                                if (any(far4[a1] > 0.0f))
                                {
                                    if (0.0f < c.x) densest = max(0.0f, LayerDensityFar(0xba0, c.x, hh[a1], n0, n1));
                                    if (0.0f < c.y) densest = max(densest, LayerDensityFar(0xc10, c.y, hh[a1], n0, n1));
                                    if (0.0f < c.z) densest = max(densest, LayerDensityFar(0xc80, c.z, hh[a1], n0, n1));
                                    if (0.0f < c.w) densest = max(densest, LayerDensityFar(0xcf0, c.w, hh[a1], n0, n1));
                                }
                                e = Mul(FogRow(0x3b).xyz, saturate(densest));
                            }
                            float g = Mul(-1.442695f, d[a1] - before);
                            before = d[a1];
                            float3 z = Mul(g, e);
                            through = Mul(float3(exp2(z.x), exp2(z.y), exp2(z.z)), through);
                            dark = any(through == 0.0f);
                        }
                    }
                    if (dark) break;
                }
            }

            float base = Mul(saturate(mad(t, FOG(0xb98), FOG(0xb9c))), share);
            if (cast && !read) tint = share;
            float3 shade = noShadow ? base : cast ? tint : share;
            shade = shade - base;
            shade = float3(mad(FOG(0xa0c), shade.x, base), mad(FOG(0xa0c), shade.y, base), mad(FOG(0xa0c), shade.z, base));
            float3 sky = Mul(Mul(FOG(0xa18), seen), Mul(skyFar, share));
            float3 direct = Mul(FOG(0xa2c), sky);
            float vis = noShadow ? share : 1.0f;
            float3 scatter = 0;
            float3 gain = 0;
            [branch]
            if (clouded || any(mist != 0.0f))
            {
                float3 lobe = phaseTex.SampleLevel(clampSamp, float2(Mul(0.3125f, Mul(scale, phase.y)), phaseV), 0).xyz;
                phase.x = Mul(scale, phase.x);
                phase.z = Mul(scale, phase.z);
                float3 round0 = Mul(skyNear, share);
                float bright = sqrt(mad(round0.z, round0.z, mad(round0.x, round0.x, Mul(round0.y, round0.y))));
#if LOCAL_FOG
                float3 lamp = Mul(Mul(FogRow(0x45).xyz, hueK), sun);
#else
                float3 lamp = Mul(FogRow(0x45).xyz, sun);
#endif
                float3 lampFar = Mul(lampK.x, lamp);
                float phaseHaze;
                {
                    float g = Mul(saturate(Mul(mad(FOG(0x948), Max3(mist), -1.0f), -2.0f)), Mul(scale, gsum));
                    phaseHaze = Mul(0.07957747f, MulZero(mad(-g, g, 1.0f), InvPow15(mad(-m2, g, mad(g, g, 1.0f)))));
                }
                if (0.0f < phase.x) lobe = Mul(lobe, phase.x);
                else lobe = 0.0f;
                if (0.0f < phase.z)
                {
                    float x = saturate(Mul(1.25f, h));
                    float3 s = Mul(cloudPhase, phase.z);
                    lobe = float3(mad(s.x, x, lobe.x), mad(s.y, x, lobe.y), mad(s.z, x, lobe.z));
                }
                float open = saturate((cloudLit + -0.5f) * 2.0f);
                float3 lobeOpen = Mul(open, lobe);
                float3 beam = Mul(lampK.y, Mul(Mul(shade, cloudLit), lamp));
                beam = Mul(beam, float3(mad(open, lobe.x, phaseHaze), mad(open, lobe.y, phaseHaze), mad(open, lobe.z, phaseHaze)));
#if LOCAL_FOG
                round0 = Mul(moon, Mul(Mul(Mul(Mul(seen, phaseC), shade), hueK), bright));
#else
                round0 = Mul(moon, Mul(Mul(Mul(seen, phaseC), shade), bright));
#endif
                scatter = Mul(round0, mad(0.5f, 1.0f - cloudLit, cloudLit));
                if (clouded)
                {
                    inner = Mul(exposure.y, inner);
                    float openness = saturate(Mul(1.1111112f, (-0.1f + transIn) + transEdge));
                    float3 s = -0.01f + through;
                    float3 in1 = float3(saturate(Mul(1.010101f, s.x)), saturate(Mul(1.010101f, s.y)), saturate(Mul(1.010101f, s.z)));
                    float3 out1 = float3(saturate(Mul(-s.x, 1.010101f) + 1.0f), saturate(Mul(-s.y, 1.010101f) + 1.0f), saturate(Mul(-s.z, 1.010101f) + 1.0f));
                    float mc = Max3(cloud);
                    gain = Mul(float3(mad(0.5f, out1.x, in1.x), mad(0.5f, out1.y, in1.y), mad(0.5f, out1.z, in1.z)), round0);
                    float3 y = float3(mad(openness, tint.x, -1.0f), mad(openness, tint.y, -1.0f), mad(openness, tint.z, -1.0f));
                    float ak = abs(FOG(0x45c));
                    y = float3(mad(ak, y.x, 1.0f), mad(ak, y.y, 1.0f), mad(ak, y.z, 1.0f));
                    float3 o = Mul(y, in1);
                    o = float3(mad(0.75f, mad(-y.x, in1.x, 1.0f), o.x), mad(0.75f, mad(-y.y, in1.y, 1.0f), o.y), mad(0.75f, mad(-y.z, in1.z, 1.0f), o.z));
                    float3 k = float3(saturate(mad(mc, FOG(0x820), FOG(0x830))), saturate(mad(mc, FOG(0x824), FOG(0x834))), saturate(mad(mc, FOG(0x828), FOG(0x838))));
                    float kd = mad(0.31830987f, k.y, Mul(k.x, phaseD));
                    float3 fr = Mul(Mul(lampFar, in1), kd + lobeOpen);
                    float3 st = Mul(openness, tint);
                    float3 ig = Mul(k.z, inner);
                    gain = float3(mad(fr.x, st.x, gain.x), mad(fr.y, st.y, gain.y), mad(fr.z, st.z, gain.z));
                    gain = float3(mad(ig.x, o.x, gain.x), mad(ig.y, o.y, gain.y), mad(ig.z, o.z, gain.z));
                }
                beam = float3(mad(vis, bounce.x, beam.x), mad(vis, bounce.y, beam.y), mad(vis, bounce.z, beam.z));
                scatter = sky + scatter;
                scatter = float3(mad(beam.x, seen, scatter.x), mad(beam.y, seen, scatter.y), mad(beam.z, seen, scatter.z));
            }
            bounce = Mul(bounce, seen);
            float3 source;
            {
                float x = saturate(Mul(1.3333334f, -0.25f + cloudLit));
                float3 glowLit = Mul(Mul(glow, shade), x);
                glowLit = Mul(float3(min(max(glowLit.x, glowRange.x), glowRange.y), min(max(glowLit.y, glowRange.x), glowRange.y), min(max(glowLit.z, glowRange.x), glowRange.y)), seen);
                direct = float3(mad(bounce.x, vis, direct.x), mad(bounce.y, vis, direct.y), mad(bounce.z, vis, direct.z));
                source = Mul(gain, cloud);
                source = float3(mad(direct.x, scatA.x, source.x), mad(direct.y, scatA.y, source.y), mad(direct.z, scatA.z, source.z));
                source = float3(mad(scatter.x, mist.x, source.x), mad(scatter.y, mist.y, source.y), mad(scatter.z, mist.z, source.z));
                source = float3(mad(glowLit.x, vis, source.x), mad(glowLit.y, vis, source.y), mad(glowLit.z, vis, source.z));
            }
            float thick = Max3((cloud + scatA) + mist);
            float3 sure = float3(rcp(max(1.0e-6f, ext.x)), rcp(max(1.0e-6f, ext.y)), rcp(max(1.0e-6f, ext.z)));
            if (t < capture && capture < next)
            {
                float g = Mul(-1.442695f, capture - t);
                float3 z = Mul(g, ext);
                float3 e = float3(exp2(z.x), exp2(z.y), exp2(z.z));
                float3 s = Mul(Mul(1.0f - e, source), sure);
                capLight = float3(mad(s.x, fade.x, light.x), mad(s.y, fade.y, light.y), mad(s.z, fade.z, light.z));
                capFade = Mul(e, fade);
                captured = true;
            }
            turns = STEPS(1.0f + turns);
            {
                float g = Mul(-1.442695f, step);
                float3 z = Mul(g, ext);
                float3 e = float3(exp2(z.x), exp2(z.y), exp2(z.z));
                float3 s = Mul(Mul(1.0f - e, source), sure);
                light = float3(mad(s.x, fade.x, light.x), mad(s.y, fade.y, light.y), mad(s.z, fade.z, light.z));
                fade = Mul(e, fade);
                float mass = max(1.0e-12f, Max3(s));
                float3 way = 0;
                float inv = rcp(speed);
                if (0.0f < speed) way = Mul(drift, inv);
                weightDist = mad(mass, t, weightDist);
                weight = mass + weight;
                motion = float3(mad(way.x, mass, motion.x), mad(way.y, mass, motion.y), mad(way.z, mass, motion.z));
                float f2 = Mul(fade.x, fade.x);
                centre = mad(Mul(f2, f2), t - centre, centre);
                weight2 = mass + weight2;
            }
            if (1.0f > along2) step = min(nextGate, Mul(mad(0.1f, 1.0f - Max3(fade), 1.0f), nextRoom));
            step = max(0.1f, step);

            if (writesCell)
            {
                int stop = int(Mul(sliceK.x, log2(mad(saturate(Mul(next, sliceK.y)), sliceK.z, 1.0f))));
                [loop]
                for (int i = max(slicesDone, -4096); i < min(stop, 4096); ++i)
                {
                    lightSlices[uint3(cell, i)] = float4(light, 0.0f);
                    fadeSlices[uint3(cell, i)] = float4(fade, 1.0f);
                }
                slicesDone = stop;
            }
            bool done = all(FOG(0x418) >= fade) || next > end || hit != 0.0f;
            ++turn;
            top = next > coarse ? top : max(top, thick);
            if (done || turn >= 4096) break;
            t = next;
        }
        last = next;
    }

    if (writesCell)
    {
        float k = MulZero(68.0f, FRAME(0x250));
        float inv = rcp(FRAME(0x240));
        int i = int(MulZero(k, log2(mad(saturate(MulZero(next, inv)), FRAME(0x254), 1.0f))));
        if (68 > i)
        {
            int stop = int(MulZero(k, log2(mad(saturate(MulZero(end, inv)), FRAME(0x254), 1.0f))));
            [loop]
            for (i = max(i, -4096); i != 68; ++i)
            {
                lightSlices[uint3(cell, i)] = float4(light, 0.0f);
                fadeSlices[uint3(cell, i)] = float4(fade, i > stop ? 0.0f : 1.0f);
            }
        }
    }

    float inv = rcp(1.0f - FOG(0x418));
    if (isinf(inv)) inv = abs(inv);
    float3 left = float3(saturate(MulZero(inv, fade.x - FOG(0x418))), saturate(MulZero(inv, fade.y - FOG(0x418))), saturate(MulZero(inv, fade.z - FOG(0x418))));
    float3 capLeft = float3(saturate(MulZero(inv, capFade.x - FOG(0x418))), saturate(MulZero(inv, capFade.y - FOG(0x418))), saturate(MulZero(inv, capFade.z - FOG(0x418))));
    if (0.0f < hit && PASS(0x38) < last)
    {
        float2 at = float2(mad(last, ray.x, eye.x), mad(last, ray.y, eye.y));
        float3 c = MulZero(EXPO(0x08), surfaceTex.SampleLevel(clampSamp, float2(mad(SCENE(0x6e0), at.x, SCENE(0x6ec)), mad(SCENE(0x6e4), at.y, SCENE(0x6f0))), 0).xyz);
        float f = max(0.05f, saturate(mad(last, FOG(0xa10), FOG(0xa14))));
        float3 s = MulZero(c, left);
        float mass = Max3(c);
        light = float3(mad(s.x, f, light.x), mad(s.y, f, light.y), mad(s.z, f, light.z));
        weightDist = mad(mass, last, weightDist);
        weight = mass + weight;
        left = 0;
        centre = last;
    }
    bool whole = !wantCapture || captured;
    float3 outLeft = whole ? capLeft : left;
    float3 outLight = whole ? capLight : light;
    float depth = centre > start ? min(centre, farEnd) : farEnd;
    if (FOG(0x91c) + FOG(0x91c) > farEnd)
    {
        float f = max(0.05f, saturate(mad(farEnd, FOG(0xa10), FOG(0xa14))));
        left = MulZero(f, left);
    }
    float meanDist = 0.0f < weight ? MulZero(weightDist, rcp(weight)) : weightDist;
    depth = weight != 0.0f ? meanDist : depth;
    float3 mv = 0.0f < weight2 ? MulZero(motion, rcp(weight2)) : 0.0f;
    float3 at = float3(mad(depth, ray.x, eye.x), mad(depth, ray.y, eye.y), mad(depth, ray.z, eye.z)) + mv;
    at = float3(VIEW(0xc0) + at.x, VIEW(0xc4) + at.y, VIEW(0xc8) + at.z);
    float cw = VIEW(0x1dc) + mad(VIEW(0x1cc), at.z, mad(VIEW(0x1bc), at.y, MulZero(VIEW(0x1ac), at.x)));
    float cx = VIEW(0x1d0) + mad(VIEW(0x1c0), at.z, mad(VIEW(0x1b0), at.y, MulZero(VIEW(0x1a0), at.x)));
    float cy = VIEW(0x1d4) + mad(VIEW(0x1c4), at.z, mad(VIEW(0x1b4), at.y, MulZero(VIEW(0x1a4), at.x)));
    float iw = rcp(cw);
    float expo = EXPO(0x04);
    float3 final = MulZero(expo, light);
    float capF = max(0.05f, saturate(mad(capture, FOG(0xa10), FOG(0xa14))));
    RWTexture2D<float4> lightOut = ResourceDescriptorHeap[ViewSlot(table1, 0x200u)];
    RWTexture2D<float4> clearOut = ResourceDescriptorHeap[ViewSlot(table1, 0x220u)];
    lightOut[pixel] = float4(final, 0.0f);
    captureLightOut[pixel] = float4(MulZero(expo, outLight), 0.0f);
    fadeOut[pixel] = float4(left, 0.0f);
    captureFadeOut[pixel] = float4(MulZero(capF, outLeft), 0.0f);
    float lum = mad(0.0721f, final.z, mad(0.2125f, final.x, MulZero(0.7154f, final.y)));
    float weightMean = MulZero(weight, rcp(max(1.0f, turns)));
    motionOut[pixel] = float4(mad(0.5f, MulZero(cx, iw), 0.5f - u), mad(-0.5f, MulZero(cy, iw), 0.5f - v), meanDist, weightMean);
    float3 was = densityOut[pixel].yzw;
    densityOut[pixel] = float4(max(1.0e-6f, top), was);
    float4 temp = tempOut[pixel];
    tempOut[pixel] = float4(mad(temp.x, Max3(left), lum), temp.yzw);
    clearOut[pixel] = 0.0f;
}
